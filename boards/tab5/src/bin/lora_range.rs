//! The Tab5 as a station of the IP network over LoRa, with an E220 dongle on
//! its USB-A port. The logic and the screen are in `m5_common::lora`. No WiFi.
//!
//! It is a test instrument: it starts with the page of the tests and sends
//! nothing that wasn't asked for. The records on the card can be fetched over
//! USB-C with `make records`, also during a test.
//!
//! It is 10.220.0.N, N being its address: it answers pings and CoAP requests
//! (/msg, /status), and shows text sent to UDP port 5000. While the page with
//! the stations is open, it pings them now and then and shows who is there.
//!
//! Messages, typed on the Tab5 Keyboard or picked on the screen, go to the
//! chosen station. They wait on the card until it has them, also over a restart.
//!
//! The range test pings home every 5 seconds while it is switched on and writes
//! a CSV row per ping to the microSD card. Another button measures the
//! throughput to home and back.
//!
//! A third one listens to the beacon of the one-way test, sends nothing
//! meanwhile, and goes on after a restart. The screen goes dark in the bag.
//!
//! The picture follows the accelerometer, except in the keyboard.

#[allow(dead_code)]
#[path = "../display.rs"]
mod display;
#[path = "../keyboard.rs"]
mod keyboard;
#[path = "../lora_serial.rs"]
mod lora_serial;
#[path = "../sdcard.rs"]
mod sdcard;
#[allow(dead_code)]
#[path = "../touch.rs"]
mod touch;

use std::path::Path;
use std::time::{Duration, Instant};

use embedded_graphics::geometry::{OriginDimensions, Point};
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::sys;
use m5_common::lora::beacons::Beacons;
use m5_common::lora::bench::Bench;
use m5_common::lora::clock::{from_rtc, to_rtc};
use m5_common::lora::csv::{CsvLog, Row};
use m5_common::lora::e220::coap::{Outbox, Seen};
use m5_common::lora::hosts::{Hosts, WAIT_MS};
use m5_common::lora::e220::{Config, Error, Event, MayLosePacket, Modem, Target, BROADCAST};
use m5_common::lora::frame::{split_rssi, Decoder, Kind, Rx, EVERYONE};
use m5_common::lora::input::{Input, Key};
use m5_common::lora::link::{Link, Tx};
use m5_common::lora::net::{Got, Host, Taken};
use m5_common::lora::range::hex;
use m5_common::lora::records::{self, Command, Records};
use m5_common::lora::screen::{draw_input, input_area, Action, Page, Sd, Ui, Usb, View, PHRASES};
use m5_common::lora::store::Store;
use m5_common::turn::{AutoTurn, Turn, Turned, KEYBOARD};

use display::{Lcd, Offscreen, HEIGHT};
use keyboard::Keyboard;
use lora_serial::{LoraSerial, State, DONGLE};
use touch::Touch;

extern "C" {
    fn tab5_rtc_read(time: *mut u8) -> sys::esp_err_t;
    fn tab5_rtc_write(time: *const u8) -> sys::esp_err_t;
    fn tab5_imu_init() -> sys::esp_err_t;
    fn tab5_imu_accel(xyz: *mut i16) -> sys::esp_err_t;
}

/// E220 addresses: the dongle in the Tab5, and the one at home. Set
/// LORA_SELF / LORA_HOME in `.env` or on the `make` command line.
const SELF: u8 = address(option_env!("LORA_SELF"), 3);
const HOME: u8 = address(option_env!("LORA_HOME"), 1);
/// The stations known from the start. Others are added when they are heard.
const HOSTS: &str = match option_env!("LORA_HOSTS") {
    Some(s) if !s.is_empty() => s,
    _ => "1=lager,2=session,3=tab5",
};
/// What the dongle must be set to: 115200 baud, SF9/125 kHz, channel 0, Strict
/// Mode with 100 ms for a free channel.
const CONFIG: Config = Config::range_test(SELF as u16);

/// The main loop's pace while nothing arrives.
const LOOP_MS: u32 = 30;
const TILT_EVERY_MS: u64 = 100;

/// Holding Enter down, or hitting it once more after a message, doesn't count
/// for the throughput test.
const ENTER_PAUSE_MS: u64 = 1000;

/// Is there while the Tab5 listens to the beacon.
const LISTENING: &str = "/sd/listen.txt";

fn main() -> anyhow::Result<()> {
    sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    log::info!("lora_range: this dongle is address {SELF}, home is {HOME}, channel {}", CONFIG.channel);
    let boot = Instant::now();
    let now = move || boot.elapsed().as_millis() as u64;

    let mut lcd = Lcd::new()?;
    let mut canvas = Offscreen::new(0..HEIGHT as i32);
    let p = Peripherals::take()?;
    // Stays mounted as long as this lives.
    let card = sdcard::mount(p.sdmmc0, p.pins).inspect_err(|e| log::error!("sd: {e}")).ok();
    let mut csv = card.as_ref().and_then(|_| {
        CsvLog::create(Path::new("/sd")).inspect_err(|e| log::error!("sd: can't create a log: {e}")).ok()
    });
    let mut sd = match &csv {
        Some(c) => {
            log::info!("sd: logging to {}", c.path().display());
            Sd::Logging { rows: 0 }
        }
        None => Sd::Missing,
    };

    let mut notes = csv.as_ref().map(CsvLog::notes);
    let mut bench_csv = csv.as_ref().map(CsvLog::bench);
    let mut beacon_csv = csv.as_ref().map(CsvLog::beacons);
    let mut beacons = Beacons::default();
    let mut lit = true;

    let mut link = Link::new(SELF, HOME, unsafe { sys::esp_random() });
    link.range.run(false);
    let mut hosts = Hosts::new(SELF, HOSTS);
    for s in hosts.iter() {
        link.chat(s.address);
    }
    // For each station the messages that wait, and the ids of those received.
    let mut stores: Vec<[Store; 2]> = Vec::new();
    let first = hosts.iter().map(|s| s.address).find(|&a| a != HOME).unwrap_or(HOME);
    let mut ui = Ui { page: Page::Range, peer: first };
    let mut input = Input::default();
    let mut time = [0u8; 7];
    match unsafe { tab5_rtc_read(time.as_mut_ptr()) } {
        sys::ESP_OK => {
            let unix = from_rtc(time);
            log::info!("rtc: {unix:?}");
            if let Some(unix) = unix {
                link.range.clock.set_from_rtc(unix, now());
            }
        }
        e => log::info!("rtc: no usable time ({e:#x})"),
    }

    if card.is_some() && Path::new(LISTENING).exists() {
        log::info!("beacons: listening again");
        beacons.start(&link.range.clock, now());
    }
    let mut console = Records::new(Path::new("/sd"));
    let mut files = Vec::new();

    let has_imu = sys::esp!(unsafe { tab5_imu_init() }).inspect_err(|e| log::error!("imu: {e}")).is_ok();
    let mut auto_turn = AutoTurn::new(KEYBOARD);
    let mut next_tilt = 0;
    let mut keyboard = Keyboard::new();
    let touch = Touch::start().inspect_err(|e| log::error!("touch: {e}")).ok();
    let mut last_enter = None;

    let mut modem = match LoraSerial::start(CONFIG.baud.bps(), now) {
        Ok(port) => Some(Modem::with_framer(port, CONFIG, Decoder::new(&CONFIG))?),
        Err(e) => {
            log::error!("usb: {e}");
            None
        }
    };
    let mut shown: Option<(View, Turn)> = None;
    let mut shown_input = Input::default();
    let mut last_usb = None;
    let mut bench = Bench::new(SELF, unsafe { sys::esp_random() } as u16);
    let mut host = Host::new(&CONFIG, unsafe { sys::esp_random() } as u8);
    loop {
        let usb = modem.as_ref().map_or(Usb::Failed, |m| usb_state(m.transport().state()));
        if last_usb != Some(usb) {
            log::info!("usb: {usb:?}");
            last_usb = Some(usb);
        }

        if keyboard.attached() {
            auto_turn.lock(KEYBOARD);
        } else if has_imu && now() >= next_tilt {
            next_tilt = now() + TILT_EVERY_MS;
            let (mut xyz, was) = ([0i16; 3], auto_turn.turn());
            if unsafe { tab5_imu_accel(xyz.as_mut_ptr()) } == sys::ESP_OK && auto_turn.update(xyz, now()) != was {
                log::info!("turn: {was:?} -> {:?}, acceleration {xyz:?}", auto_turn.turn());
            }
        }
        // Before drawing, which takes time that would count as the radio's.
        if let Some(modem) = &mut modem {
            if let Some(packet) = bench.packet() {
                match modem.send(now(), Target::Address { address: HOME as u16, channel: CONFIG.channel }, packet) {
                    Ok(_) => bench.sent(now()),
                    Err(Error::Busy { .. }) => {} // the packet before is still going out
                    Err(e) => {
                        log::warn!("bench: {e}");
                        bench.failed(now(), &link);
                    }
                }
            }
        }

        // What was tapped is what the screen showed.
        // In the dark, it only brings back the light.
        let tap = touch.as_ref().and_then(Touch::take_tap).filter(|_| beacons.touched(now()));
        let tapped = tap.zip(shown.as_ref()).and_then(|((x, y), (view, turn))| {
            view.tapped(turn.from_panel(Point::new(x, y), lcd.size()), turn.size(lcd.size()))
        });
        if let Some(action) = tapped {
            log::info!("tap: {action:?}");
        }
        let mut typed = [0u8; 64];
        let n = unsafe { sys::read(0, typed.as_mut_ptr().cast(), typed.len() as _) };
        let mut print = |line: &str| println!("{line}");
        let wanted = usize::try_from(n).ok().and_then(|n| console.input(&typed[..n], &mut print));
        console.poll(&mut print);
        if let Some(Command::Beacons(on)) = wanted {
            println!("@beacon {}", if on { "on" } else { "off" });
        }
        let tapped = match wanted {
            Some(Command::Beacons(on)) if on != beacons.listening() => {
                if !on {
                    beacons.stop(&link.range.clock, now()); // the first of two
                }
                ui.page = Page::Range;
                Some(Action::Beacons)
            }
            _ => tapped,
        };
        if tapped == Some(Action::Show(Page::Records)) && card.is_some() {
            files = records::list(Path::new("/sd")).inspect_err(|e| log::error!("sd: {e}")).unwrap_or_default();
        }
        match tapped {
            Some(Action::Show(page)) => ui.page = page,
            Some(Action::Open(peer)) => ui = Ui { page: Page::Messages, peer },
            Some(Action::Ping(address)) if usb == Usb::Connected => hosts.ask(address),
            Some(Action::Phrase(i)) => link.say(ui.peer, PHRASES[i].into(), now()),
            Some(Action::Range) if usb == Usb::Connected || link.range.running() => {
                let run = !link.range.running();
                link.range.run(run);
            }
            Some(Action::Beacons) if !beacons.listening() => {
                link.range.run(false);
                if bench.busy(now()) || bench.starting() {
                    bench.toggle(now(), &link);
                }
                beacons.start(&link.range.clock, now());
                if card.is_some() {
                    if let Err(e) = std::fs::write(LISTENING, "1") {
                        log::error!("sd: beacons: {e}");
                        sd = Sd::Failed;
                    }
                }
            }
            Some(Action::Beacons) => {
                if beacons.stop(&link.range.clock, now()) && card.is_some() {
                    std::fs::remove_file(LISTENING).inspect_err(|e| log::error!("sd: beacons: {e}")).ok();
                }
            }
            Some(Action::Bench) if usb == Usb::Connected => bench.toggle(now(), &link),
            _ => {}
        }
        for key in keyboard.poll(now()).iter().flat_map(|event| Key::parse(event)) {
            if beacons.listening() {
                beacons.touched(now());
                continue;
            }
            if key == Key::Enter {
                let again = last_enter.replace(now()).is_some_and(|t| now() < t + ENTER_PAUSE_MS);
                if !input.is_open() && !again && usb == Usb::Connected && ui.page == Page::Range {
                    bench.toggle(now(), &link);
                }
            }
            if let Some(text) = input.key(key) {
                link.say(ui.peer, text, now());
            }
            if input.is_open() {
                ui.page = Page::Messages;
            }
        }
        if ui.page == Page::Messages {
            link.chat(ui.peer).unread = 0;
        }

        let view = (View::new(ui, SELF, usb, sd, &hosts, &link, &bench, &beacons, &files, &input, now()), auto_turn.turn());
        if shown.as_ref() != Some(&view) {
            let mut turned = Turned(&mut canvas, view.1);
            view.0.draw(&mut turned);
            if input.is_open() {
                draw_input(&mut turned, &input);
            }
            lcd.blit(&canvas);
            if shown.is_none() {
                lcd.brightness(100)?;
            }
            shown = Some(view);
            shown_input = input.clone();
        } else if input.is_open() && input != shown_input {
            // Typing redraws only its own line.
            let mut turned = Turned(&mut canvas, view.1);
            draw_input(&mut turned, &input);
            let area = view.1.area_to_panel(&input_area(turned.size()), lcd.size());
            lcd.blit_area(&canvas, &area);
            shown_input = input.clone();
        }
        if lit != beacons.lit(now()) {
            lit = !lit;
            lcd.brightness(if lit { 100 } else { 0 })?;
        }
        if let Some(unix) = link.range.clock.save_due(now()) {
            match sys::esp!(unsafe { tab5_rtc_write(to_rtc(unix).as_ptr()) }) {
                Ok(()) => log::info!("rtc: set to {unix}"),
                Err(e) => log::warn!("rtc: {e}"),
            }
        }

        for note in std::mem::take(&mut link.notes) {
            log::info!("note {}", note.csv());
            if let Some(Err(e)) = notes.as_mut().map(|n| n.push(note.csv())) {
                log::error!("sd: notes: {e}");
                sd = Sd::Failed;
            }
        }

        for (i, chat) in link.chats.iter_mut().enumerate() {
            if csv.is_none() {
                break;
            }
            if stores.len() == i {
                // Home's have no number, as before there were others.
                let peer = chat.peer();
                let name = |n: &str| if peer == HOME { n.into() } else { format!("{n}-{peer}") };
                let new = [name("outbox"), name("seen")].map(|n| Store::new(Path::new("/sd"), &n));
                chat.restore(new[0].load(Outbox::decode), new[1].load(Seen::decode));
                log::info!("chat {peer}: {} messages waiting", chat.waiting_count());
                stores.push(new);
            }
            let changed = [chat.save_outbox(), chat.save_seen()];
            for (store, changed) in stores[i].iter_mut().zip(changed) {
                let saved = match changed {
                    Some(contents) => store.save(contents, now()),
                    None => store.retry(now()),
                };
                if let Err(e) = saved {
                    log::error!("sd: messages: {e}");
                    sd = Sd::Failed;
                }
            }
            hosts.eager(chat.peer(), chat.waiting_count() > 0, now());
        }

        beacons.update(&link.range.clock, now(), usb == Usb::Connected);
        for row in std::mem::take(&mut beacons.rows) {
            log::info!("beacon {row}");
            if let Some(result) = beacon_csv.as_mut().map(|b| b.push(row)) {
                sd = match result {
                    Ok(()) => Sd::Logging { rows: beacon_csv.as_ref().map_or(0, |b| b.rows) },
                    Err(e) => {
                        log::error!("sd: beacons: {e}");
                        Sd::Failed
                    }
                };
            }
        }

        for row in std::mem::take(&mut bench.rows) {
            log::info!("bench {}", row.csv());
            if let Some(Err(e)) = bench_csv.as_mut().map(|b| b.push(row.csv())) {
                log::error!("sd: bench: {e}");
                sd = Sd::Failed;
            }
        }

        let Some(modem) = &mut modem else {
            std::thread::sleep(Duration::from_millis(LOOP_MS as u64));
            continue;
        };
        let mut rows: Vec<Row> = Vec::new();
        let benching = bench.busy(now());
        let hold = beacons.listening() || (usb == Usb::Connected && (benching || bench.starting()));
        if benching || beacons.listening() || usb != Usb::Connected {
            host.drop_answer();
        }
        // Nothing unasked beside a measurement.
        let open = matches!(ui.page, Page::Network | Page::Messages);
        if open && !hold && !host.busy() && usb == Usb::Connected && link.idle(now()) {
            if let Some(address) = hosts.due(now(), link.range.running()) {
                host.ping(address, hosts.seq(), now());
            }
        }
        if let Some((to, piece)) = host.packet(now()).filter(|_| !link.waiting(now()) && !beacons.listening()) {
            match modem.send(now(), Target::Address { address: to as u16, channel: CONFIG.channel }, piece) {
                Ok(us) => {
                    log::info!("tx IP to={to} len={}{}", piece.len(), if host.pinging() { " ping" } else { "" });
                    if host.pinging() {
                        hosts.sent(to, now());
                        link.ip_pinged(now(), WAIT_MS);
                    } else {
                        link.ip_sent(now(), us as u64 / 1000);
                    }
                    host.sent();
                }
                Err(Error::Busy { .. }) => {} // the piece before is still going out
                Err(e) => {
                    log::warn!("tx IP: {e}");
                    if host.pinging() {
                        hosts.not_sent(now());
                    }
                    host.drop_answer();
                }
            }
        }
        if let Some(tx) = (!hold && !host.busy()).then(|| link.next(now(), usb == Usb::Connected)).flatten() {
            let packet = tx.encode();
            // Everyone may listen to pings, to see where they still arrive. Only
            // home answers, as they carry its address.
            let address = if matches!(tx, Tx::Ping(_)) && link.range.running() { BROADCAST } else { tx.to() as u16 };
            match modem.send(now(), Target::Address { address, channel: CONFIG.channel }, &packet) {
                Ok(_) => log::info!("tx {} hex={}", tx.name(), hex(&packet)),
                Err(e) => {
                    log::warn!("tx {}: {e}", tx.name());
                    link.not_sent(&tx, now());
                }
            }
        }

        if link.wants_status() && !benching && !beacons.listening() {
            match modem.ask_status(now(), MayLosePacket) {
                Ok(()) => link.asked(),
                Err(Error::Busy { .. }) => {} // next time around
                Err(e) => {
                    log::warn!("status: {e}");
                    rows.extend(link.status(None, now()));
                }
            }
        }

        // Everything that arrived before this is taken in before the timeout.
        modem.wait(if benching { 2 } else { LOOP_MS });
        let checked = now();
        loop {
            match modem.poll(checked) {
                Ok(Some(Event::Received { at_ms, item })) => {
                    if beacons.listening() {
                        let clock = &link.range.clock;
                        match &item {
                            Rx::Packet(p, rssi) => beacons.receive(clock, &p.encode(), *rssi, at_ms),
                            Rx::Text(t, rssi) => beacons.receive(clock, &t.encode(), *rssi, at_ms),
                            Rx::Raw(raw) => {
                                let (data, rssi) = split_rssi(raw);
                                beacons.receive(clock, data, rssi, at_ms);
                            }
                        }
                        continue;
                    }
                    if matches!(&item, Rx::Raw(raw) if bench.receive(raw, at_ms)) {
                        continue;
                    }
                    if let Rx::Raw(raw) = &item {
                        let (data, rssi) = split_rssi(raw);
                        let taken = host.receive(data, at_ms, || link.status_text(at_ms));
                        if taken != Taken::Other {
                            log::info!("rx IP len={} rssi={rssi:?} {taken:?}", data.len());
                            // The CRC was right, so this is the sender.
                            let from = data[2];
                            hosts.heard(from, rssi, at_ms);
                            link.heard_from(from, at_ms);
                            let name = hosts.name(from);
                            match &taken {
                                Taken::Done(Some(Got::Pong(_, seq))) => hosts.answered(from, *seq, rssi, at_ms),
                                Taken::Done(Some(Got::Pinged(_))) => hosts.note(format!("{name}からping"), at_ms),
                                Taken::Done(Some(Got::Text(..) | Got::Post(..))) => {
                                    hosts.note(format!("{name}からメッセージ"), at_ms)
                                }
                                Taken::Done(Some(Got::Request(_))) => hosts.note(format!("{name}からCoAP"), at_ms),
                                _ => {}
                            }
                        }
                        match taken {
                            Taken::Other => {}
                            Taken::More => {
                                link.ip_begun(at_ms);
                                continue;
                            }
                            Taken::Done(got) => {
                                link.ip_done(got, at_ms);
                                continue;
                            }
                        }
                    }
                    let sender = match &item {
                        Rx::Packet(p, rssi) => Some((p.from, *rssi)),
                        Rx::Text(t, rssi) => Some((t.from, *rssi)),
                        Rx::Raw(_) => None,
                    };
                    if let Some((from, rssi)) = sender {
                        hosts.heard(from, rssi, at_ms);
                    }
                    if let Rx::Packet(p, rssi) = &item {
                        if p.kind == Kind::Ping && (p.to == SELF || p.to == EVERYONE) {
                            log::info!("rx ping from={} seq={} rssi={rssi:?}", p.from, p.seq);
                            hosts.note(format!("{}からping", hosts.name(p.from)), at_ms);
                            host.pinged(p, *rssi, at_ms);
                            link.heard_from(p.from, at_ms);
                            link.ip_done(None, at_ms);
                            continue;
                        }
                    }
                    let (answered, line) = link.receive(item, at_ms);
                    log::info!("{line}");
                    rows.extend(answered);
                }
                Ok(Some(Event::Status(s))) => {
                    log::info!("status: {s:?}");
                    rows.extend(link.status(s.carrier_sense_timeout(), now()));
                }
                Ok(Some(_)) => {
                    log::warn!("status: no answer (is the dongle in Strict Mode?)");
                    rows.extend(link.status(None, now()));
                }
                Ok(None) => break,
                Err(e) => {
                    log::warn!("rx: {e}");
                    break;
                }
            }
        }
        link.timeout(checked);
        hosts.update(checked, usb == Usb::Connected);
        bench.update(checked, usb == Usb::Connected, &mut link);
        for row in rows {
            log::info!("csv {}", row.csv());
            if let Some(csv) = &mut csv {
                sd = match csv.push(row.csv()) {
                    Ok(()) => Sd::Logging { rows: csv.rows },
                    Err(e) => {
                        log::error!("sd: {e}");
                        Sd::Failed
                    }
                };
            }
            // Messages that couldn't be written get another chance.
            if let Some(Err(e)) = notes.iter_mut().chain(&mut bench_csv).map(CsvLog::flush).find(Result::is_err) {
                log::error!("sd: notes: {e}");
                sd = Sd::Failed;
            }
        }
    }
}

fn usb_state(s: State) -> Usb {
    match s {
        State::Empty => Usb::Empty,
        State::Attached(vid, pid) if (vid, pid) == DONGLE => Usb::Opening,
        State::Attached(vid, pid) => Usb::Other { vid, pid },
        State::Connected => Usb::Connected,
    }
}

/// A decimal address from the build environment; a bad one stops the build.
const fn address(s: Option<&str>, default: u8) -> u8 {
    let digits = match s {
        Some(s) => s.as_bytes(),
        None => return default,
    };
    if digits.is_empty() {
        return default;
    }
    let (mut n, mut i) = (0u32, 0);
    while i < digits.len() {
        assert!(digits[i].is_ascii_digit(), "LORA_SELF / LORA_HOME must be 0 to 255");
        n = n * 10 + (digits[i] - b'0') as u32;
        assert!(n <= 255, "LORA_SELF / LORA_HOME must be 0 to 255");
        i += 1;
    }
    n as u8
}
