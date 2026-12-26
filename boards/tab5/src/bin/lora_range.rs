//! LoRa range test, portable side: an E220 dongle on the Tab5's USB-A port.
//! Shows and logs every packet received, and pings home every few seconds.
//! Packets, state and screen are in `m5_common::lora`. No WiFi.

#[allow(dead_code)]
#[path = "../display.rs"]
mod display;
#[path = "../lora_serial.rs"]
mod lora_serial;

use std::time::Instant;

use esp_idf_svc::sys;
use m5_common::lora::frame::Decoder;
use m5_common::lora::range::{hex, Range};
use m5_common::lora::screen::{Usb, View};
use m5_common::lora::e220;

use display::{Lcd, Offscreen, HEIGHT};
use lora_serial::{LoraSerial, State, DONGLE};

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

    let mut lcd = Lcd::new()?;
    let mut canvas = Offscreen::new(0..HEIGHT as i32);
    let mut serial = LoraSerial::start(e220::BAUD).inspect_err(|e| log::error!("usb: {e}")).ok();

    let mut range = Range::new(SELF, HOME);
    let mut decoder = Decoder::default();
    let mut shown: Option<View> = None;
    let mut last_usb = None;
    let mut buf = [0u8; 512];
    let boot = Instant::now();
    loop {
        let usb = serial.as_ref().map_or(Usb::Failed, |s| usb_state(s.state()));
        if last_usb != Some(usb) {
            log::info!("usb: {usb:?}");
            last_usb = Some(usb);
        }

        let now = boot.elapsed().as_millis() as u64;
        let view = View::new(usb, &range, now);
        if shown.as_ref() != Some(&view) {
            view.draw(&mut canvas);
            lcd.blit(&canvas);
            if shown.is_none() {
                lcd.brightness(80)?;
            }
            shown = Some(view);
        }

        let Some(serial) = &mut serial else {
            std::thread::sleep(std::time::Duration::from_secs(1));
            continue;
        };
        if let Some(ping) = range.tick(now, usb == Usb::Connected) {
            match serial.write(&e220::fixed(HOME as u16, CHANNEL, &ping.encode()), WRITE_MS) {
                Ok(()) => log::info!("tx PING seq={} hex={}", ping.seq, hex(&ping.encode())),
                Err(e) => log::warn!("tx PING seq={}: {e}", ping.seq),
            }
        }
        let n = serial.read(&mut buf, READ_MS);
        let now = boot.elapsed().as_millis() as u64;
        let received = |rx| log::info!("{}", range.receive(rx, now));
        if n > 0 {
            decoder.feed(&buf[..n], received);
        } else {
            decoder.idle(received);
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
