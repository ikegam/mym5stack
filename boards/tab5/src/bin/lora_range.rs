//! LoRa range test, portable side: an E220 dongle on the Tab5's USB-A port.
//! Pings home every 5 seconds, shows and logs whether the answer came, and
//! writes a CSV row per ping to the microSD card. The logic and the screen
//! are in `m5_common::lora`. No WiFi.

#[allow(dead_code)]
#[path = "../display.rs"]
mod display;
#[path = "../lora_serial.rs"]
mod lora_serial;
#[path = "../sdcard.rs"]
mod sdcard;

use std::path::Path;
use std::time::Instant;

use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::sys;
use m5_common::landscape::Landscape;
use m5_common::lora::clock::{from_rtc, to_rtc};
use m5_common::lora::csv::{CsvLog, Row};
use m5_common::lora::e220;
use m5_common::lora::frame::{Decoder, Rx};
use m5_common::lora::range::{hex, Range};
use m5_common::lora::screen::{Sd, Usb, View};

use display::{Lcd, Offscreen, HEIGHT};
use lora_serial::{LoraSerial, State, DONGLE};

extern "C" {
    fn tab5_rtc_read(time: *mut u8) -> sys::esp_err_t;
    fn tab5_rtc_write(time: *const u8) -> sys::esp_err_t;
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

fn main() -> anyhow::Result<()> {
    sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    log::info!("lora_range: this dongle is address {SELF}, home is {HOME}, channel {CHANNEL}");
    let boot = Instant::now();
    let now = || boot.elapsed().as_millis() as u64;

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

    let mut range = Range::new(SELF, HOME);
    let mut time = [0u8; 7];
    match unsafe { tab5_rtc_read(time.as_mut_ptr()) } {
        sys::ESP_OK => {
            let unix = from_rtc(time);
            log::info!("rtc: {unix:?}");
            if let Some(unix) = unix {
                range.clock.set_from_rtc(unix, now());
            }
        }
        e => log::info!("rtc: no usable time ({e:#x})"),
    }

    let mut serial = LoraSerial::start(e220::BAUD).inspect_err(|e| log::error!("usb: {e}")).ok();
    let mut decoder = Decoder::default();
    let mut shown: Option<View> = None;
    let mut last_usb = None;
    let mut buf = [0u8; 512];
    loop {
        let usb = serial.as_ref().map_or(Usb::Failed, |s| usb_state(s.state()));
        if last_usb != Some(usb) {
            log::info!("usb: {usb:?}");
            last_usb = Some(usb);
        }

        // Drawing and the RTC wait while an answer may arrive: they would
        // lengthen the measured round trip.
        if !range.waiting() {
            let view = View::new(usb, sd, &range, now());
            if shown.as_ref() != Some(&view) {
                view.draw(&mut Landscape(&mut canvas));
                lcd.blit(&canvas);
                if shown.is_none() {
                    lcd.brightness(100)?;
                }
                shown = Some(view);
            }
            if let Some(unix) = range.clock.save_due(now()) {
                match sys::esp!(unsafe { tab5_rtc_write(to_rtc(unix).as_ptr()) }) {
                    Ok(()) => log::info!("rtc: set to {unix}"),
                    Err(e) => log::warn!("rtc: {e}"),
                }
            }
        }

        let Some(serial) = &mut serial else {
            std::thread::sleep(std::time::Duration::from_secs(1));
            continue;
        };
        if let Some(ping) = range.ping(now(), usb == Usb::Connected) {
            match serial.write(&e220::fixed(HOME as u16, CHANNEL, &ping.encode()), WRITE_MS) {
                Ok(()) => log::info!("tx PING seq={} hex={}", ping.seq, hex(&ping.encode())),
                Err(e) => {
                    log::warn!("tx PING seq={}: {e}", ping.seq);
                    range.not_sent();
                }
            }
        }

        let n = serial.read(&mut buf, READ_MS);
        let at = now();
        let mut row: Option<Row> = None;
        let received = |rx: Rx| {
            let (answered, line) = range.receive(rx, at);
            log::info!("{line}");
            row = row.or(answered);
        };
        if n > 0 {
            decoder.feed(&buf[..n], received);
        } else {
            decoder.idle(received);
        }
        // At most one ping is out at a time, so at most one row comes of it.
        if let Some(row) = row.or_else(|| range.timeout(at)) {
            log::info!("csv {}", row.csv());
            if let Some(csv) = &mut csv {
                sd = match csv.push(&row) {
                    Ok(()) => Sd::Logging { rows: csv.rows },
                    Err(e) => {
                        log::error!("sd: {e}");
                        Sd::Failed
                    }
                };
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
