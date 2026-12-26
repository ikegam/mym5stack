//! LoRa range test, portable side: an E220 dongle on the Tab5's USB-A port.
//! Pings home every 5 seconds, shows and logs whether the answer came, and
//! writes a CSV row per ping to the microSD card. The logic and the screen
//! are in `m5_common::lora`. No WiFi.
//!
//! The picture follows the accelerometer, except in the keyboard.
//!
//! With the Tab5 Keyboard, typed messages go home, and to a CSV of their own.
//! They wait on the card until home has them, also over a restart. Messages
//! from home are shown with or without it.
//!
//! On the IP network over LoRa it is 10.220.0.N, N being its address: it answers
//! pings and CoAP requests (/msg, /status), and shows text sent to UDP port 5000.
//!
//! A button on the screen, or Enter, measures the throughput to home and back.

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
use m5_common::lora::bench::Bench;
use m5_common::lora::clock::{from_rtc, to_rtc};
use m5_common::lora::csv::{CsvLog, Row};
use m5_common::lora::e220::coap::{Outbox, Seen};
use m5_common::lora::e220::{Config, Error, Event, MayLosePacket, Modem, Target, BROADCAST};
use m5_common::lora::frame::{split_rssi, Decoder, Rx};
use m5_common::lora::input::{Input, Key};
use m5_common::lora::link::{Link, Tx};
use m5_common::lora::net::{Host, Taken};
use m5_common::lora::range::hex;
use m5_common::lora::screen::{button_area, draw_input, input_area, Sd, Usb, View};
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
/// What the dongle must be set to: 115200 baud, SF9/125 kHz, channel 0, Strict
/// Mode with 100 ms for a free channel.
const CONFIG: Config = Config::range_test(SELF as u16);

/// The main loop's pace while nothing arrives.
const LOOP_MS: u32 = 30;
const TILT_EVERY_MS: u64 = 100;

/// Holding Enter down, or hitting it once more after a message, doesn't count
/// for the throughput test.
const ENTER_PAUSE_MS: u64 = 1000;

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

    let mut link = Link::new(SELF, HOME, unsafe { sys::esp_random() });
    // The messages that wait, and the ids of those received.
    let mut stores = csv.as_ref().map(|_| ["outbox", "seen"].map(|n| Store::new(Path::new("/sd"), n)));
    if let Some([outbox, seen]) = &stores {
        link.chat.restore(outbox.load(Outbox::decode), seen.load(Seen::decode));
        log::info!("chat: {} messages waiting", link.chat.waiting_count());
    }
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

        let tapped = touch.as_ref().and_then(Touch::take_tap).is_some_and(|(x, y)| {
            let turn = auto_turn.turn();
            !input.is_open() && button_area(turn.size(lcd.size())).contains(turn.from_panel(Point::new(x, y), lcd.size()))
        });
        if tapped && usb == Usb::Connected {
            bench.toggle(now(), &link);
        }
        for key in keyboard.poll(now()).iter().flat_map(|event| Key::parse(event)) {
            if key == Key::Enter {
                let again = last_enter.replace(now()).is_some_and(|t| now() < t + ENTER_PAUSE_MS);
                if !input.is_open() && !again && usb == Usb::Connected {
                    bench.toggle(now(), &link);
                }
            }
            if let Some(text) = input.key(key) {
                link.say(text, now());
            }
        }

        let view = (View::new(usb, sd, &link, &bench, &input, now()), auto_turn.turn());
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

        let changed = [link.chat.save_outbox(), link.chat.save_seen()];
        for (store, changed) in stores.iter_mut().flatten().zip(changed) {
            let saved = match changed {
                Some(contents) => store.save(contents, now()),
                None => store.retry(now()),
            };
            if let Err(e) = saved {
                log::error!("sd: messages: {e}");
                sd = Sd::Failed;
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
        let hold = usb == Usb::Connected && (benching || bench.starting());
        if benching || usb != Usb::Connected {
            host.drop_answer();
        }
        if let Some((to, piece)) = host.packet(now()).filter(|_| !link.waiting(now())) {
            match modem.send(now(), Target::Address { address: to as u16, channel: CONFIG.channel }, piece) {
                Ok(us) => {
                    log::info!("tx IP to={to} len={}", piece.len());
                    link.ip_sent(now(), us as u64 / 1000);
                    host.sent();
                }
                Err(Error::Busy { .. }) => {} // the piece before is still going out
                Err(e) => {
                    log::warn!("tx IP: {e}");
                    host.drop_answer();
                }
            }
        }
        if let Some(tx) = (!hold && !host.busy()).then(|| link.next(now(), usb == Usb::Connected)).flatten() {
            let packet = tx.encode();
            // Everyone may listen to pings, to see where they still arrive. Only
            // home answers, as they carry its address.
            let address = if matches!(tx, Tx::Ping(_)) { BROADCAST } else { HOME as u16 };
            match modem.send(now(), Target::Address { address, channel: CONFIG.channel }, &packet) {
                Ok(_) => log::info!("tx {} hex={}", tx.name(), hex(&packet)),
                Err(e) => {
                    log::warn!("tx {}: {e}", tx.name());
                    link.not_sent(&tx, now());
                }
            }
        }

        if link.wants_status() && !benching {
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
                    if matches!(&item, Rx::Raw(raw) if bench.receive(raw, at_ms)) {
                        continue;
                    }
                    if let Rx::Raw(raw) = &item {
                        let (data, rssi) = split_rssi(raw);
                        let taken = host.receive(data, at_ms, || link.status_text(at_ms));
                        if taken != Taken::Other {
                            log::info!("rx IP len={} rssi={rssi:?} {taken:?}", data.len());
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
