//! Passes bytes between the USB-C port and an ESP32-C6 on the USB-A port, which
//! it first puts into its boot loader. So the computer can flash the C6 without
//! moving it:
//!
//! ```sh
//! make fwup BOARD=tab5 APP=bridge MONITOR=0
//! espflash flash --before no-reset --after no-reset --chip esp32c6 ELF
//! ```
//!
//! The C6 starts normally once nothing has passed for a while.

#[allow(dead_code)]
#[path = "../display.rs"]
mod display;
#[allow(dead_code)]
#[path = "../lora_serial.rs"]
mod lora_serial;

use std::thread::sleep;
use std::time::{Duration, Instant};

use esp_idf_svc::sys;
use lora_serial::{LoraSerial, State};
use m5_common::lora::e220::Transport;

const IDLE: Duration = Duration::from_secs(5);
/// More than a mere attempt to connect.
const FLASHED: usize = 50_000;

fn main() -> anyhow::Result<()> {
    sys::link_patches();
    // The port is for the data alone.
    unsafe { sys::esp_log_level_set(c"*".as_ptr(), sys::esp_log_level_t_ESP_LOG_NONE) };
    // Also turns on what switches the USB-A port's power.
    let _lcd = display::Lcd::new()?;
    let mut usb = sys::usb_serial_jtag_driver_config_t { tx_buffer_size: 32768, rx_buffer_size: 65536 };
    sys::esp!(unsafe { sys::usb_serial_jtag_driver_install(&mut usb) })?;
    let start = Instant::now();
    let mut port = LoraSerial::start(115_200, move || start.elapsed().as_millis() as u64)?;
    while port.state() != State::Connected {
        sleep(Duration::from_millis(50));
    }
    // As esptool does it.
    let lines = |steps: &[(bool, bool, u64)]| {
        for (dtr, rts, ms) in steps {
            port.lines(*dtr, *rts).ok();
            sleep(Duration::from_millis(*ms));
        }
    };
    lines(&[(false, false, 100), (true, false, 100), (true, true, 0), (false, true, 100), (false, false, 300)]);

    let mut buffer = vec![0u8; 4096];
    let (mut passed, mut last, mut done) = (0, Instant::now(), false);
    loop {
        let n = unsafe { sys::usb_serial_jtag_read_bytes(buffer.as_mut_ptr().cast(), 4096, 1) }.max(0) as usize;
        if n > 0 {
            port.write(&buffer[..n]).ok();
            (passed, last) = (passed + n, Instant::now());
        }
        loop {
            let n = port.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            let mut rest = &buffer[..n];
            while !rest.is_empty() {
                let n = unsafe { sys::usb_serial_jtag_write_bytes(rest.as_ptr().cast(), rest.len(), 200) };
                if n <= 0 {
                    break;
                }
                rest = &rest[n as usize..];
            }
            last = Instant::now();
        }
        if !done && passed > FLASHED && last.elapsed() > IDLE {
            done = true;
            port.lines(false, true).ok();
            sleep(Duration::from_millis(100));
            port.lines(false, false).ok();
        }
    }
}
