//! LoRa range test, portable side: an E220 dongle on the Tab5's USB-A port.
//! Pings home every 5 seconds, shows and logs whether the answer came, and
//! writes a CSV row per ping to the microSD card. The logic and the screen
//! are in `m5_common::lora`. No WiFi.
//!
//! The picture follows the accelerometer, except in the keyboard.
//!
//! With the Tab5 Keyboard, typed messages go home, and to a CSV of their own.
//! Messages from home are shown with or without it.

#[allow(dead_code)]
#[path = "../display.rs"]
mod display;
#[path = "../keyboard.rs"]
mod keyboard;
#[path = "../lora_serial.rs"]
mod lora_serial;
#[path = "../sdcard.rs"]
mod sdcard;

use std::path::Path;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use embedded_graphics::geometry::OriginDimensions;
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::sys;
use m5_common::lora::clock::{from_rtc, to_rtc};
use m5_common::lora::csv::{CsvLog, Row};
use m5_common::lora::e220;
use m5_common::lora::frame::{Decoder, Rx};
use m5_common::lora::input::{Input, Key};
use m5_common::lora::link::Link;
use m5_common::lora::range::hex;
use m5_common::lora::screen::{draw_input, input_area, Sd, Usb, View};
use m5_common::turn::{AutoTurn, Turn, Turned, KEYBOARD};

use display::{Lcd, Offscreen, HEIGHT};
use keyboard::Keyboard;
use lora_serial::{LoraReader, LoraSerial, State, DONGLE};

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
const CHANNEL: u8 = 0;

/// The module sends a packet's bytes back to back, so this long a pause
/// means it is over.
const READ_MS: u32 = 50;
const WRITE_MS: u32 = 500;
/// The main loop's pace while nothing arrives.
const LOOP_MS: u64 = 30;
const TILT_EVERY_MS: u64 = 100;

fn main() -> anyhow::Result<()> {
    sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    log::info!("lora_range: this dongle is address {SELF}, home is {HOME}, channel {CHANNEL}");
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

    let mut link = Link::new(SELF, HOME, unsafe { sys::esp_random() } as u16);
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

    let (serial, received) = match LoraSerial::start(e220::BAUD) {
        Ok((serial, reader)) => (Some(serial), Some(start_reader(reader, now)?)),
        Err(e) => {
            log::error!("usb: {e}");
            (None, None)
        }
    };
    let mut decoder = Decoder::default();
    let mut shown: Option<(View, Turn)> = None;
    let mut shown_input = Input::default();
    let mut last_usb = None;
    loop {
        let usb = serial.as_ref().map_or(Usb::Failed, |s| usb_state(s.state()));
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
        for key in keyboard.poll(now()).iter().flat_map(|event| Key::parse(event)) {
            if let Some(text) = input.key(key) {
                link.say(text, now());
            }
        }

        let view = (View::new(usb, sd, &link, &input, now()), auto_turn.turn());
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

        let (Some(serial), Some(received)) = (&serial, &received) else {
            std::thread::sleep(Duration::from_millis(LOOP_MS));
            continue;
        };
        if let Some(tx) = link.next(now(), usb == Usb::Connected) {
            let packet = tx.encode();
            match serial.write(&e220::fixed(HOME as u16, CHANNEL, &packet), WRITE_MS) {
                Ok(()) => log::info!("tx {} hex={}", tx.name(), hex(&packet)),
                Err(e) => {
                    log::warn!("tx {}: {e}", tx.name());
                    link.not_sent(&tx, now());
                }
            }
        }

        // Everything that arrived before this is taken in before the timeout.
        let checked = now();
        let mut rows: Vec<Row> = Vec::new();
        let mut next = received.recv_timeout(Duration::from_millis(LOOP_MS)).ok();
        while let Some((at, bytes)) = next {
            let out = |rx: Rx| {
                let (answered, line) = link.receive(rx, at);
                log::info!("{line}");
                rows.extend(answered);
            };
            if bytes.is_empty() {
                decoder.idle(out);
            } else {
                decoder.feed(&bytes, out);
            }
            next = received.try_recv().ok();
        }
        rows.extend(link.timeout(checked));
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
            if let Some(Err(e)) = notes.as_mut().map(CsvLog::flush) {
                log::error!("sd: notes: {e}");
                sd = Sd::Failed;
            }
        }
    }
}

/// Receives in a thread of its own, noting the time, so that drawing and the
/// SD card don't lengthen the measured round trip. An empty message is the
/// pause after a packet.
fn start_reader(
    mut reader: LoraReader,
    now: impl Fn() -> u64 + Send + 'static,
) -> anyhow::Result<Receiver<(u64, Vec<u8>)>> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new().name("lora-rx".into()).stack_size(4096).spawn(move || {
        let mut buf = [0u8; 512];
        let mut in_packet = false;
        loop {
            let n = reader.read(&mut buf, READ_MS);
            if n > 0 || in_packet {
                let _ = tx.send((now(), buf[..n].to_vec()));
            }
            in_packet = n > 0;
        }
    })?;
    Ok(rx)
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
