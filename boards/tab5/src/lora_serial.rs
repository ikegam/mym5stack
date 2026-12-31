//! E220 LoRa dongle (CH340 USB-serial) on the USB-A port. The USB host side
//! is in C (`components/tab5_lora_serial`); it reopens the dongle by itself
//! when it is unplugged and plugged back in.

use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use esp_idf_svc::sys::{self, esp_err_t};
use m5_common::lora::e220::Transport;

extern "C" {
    fn lora_serial_start(baud: u32) -> esp_err_t;
    fn lora_serial_state(vid: *mut u16, pid: *mut u16) -> core::ffi::c_int;
    fn lora_serial_read(buf: *mut u8, cap: usize, timeout_ms: u32) -> usize;
    #[allow(dead_code)]
    fn lora_serial_lines(dtr: bool, rts: bool) -> esp_err_t;
    fn lora_serial_write(buf: *const u8, len: usize, timeout_ms: u32) -> esp_err_t;
}

const WRITE_MS: u32 = 500;
/// How long the receiving thread waits at a time.
const READ_MS: u32 = 50;

/// An ESP32-C6 with its own USB port, such as the IEEE 802.15.4 modem.
#[allow(dead_code)]
pub const ESPRESSIF: (u16, u16) = (0x303a, 0x1001);
/// The CH340 on the dongle.
pub const DONGLE: (u16, u16) = (0x1a86, 0x7523);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Empty,
    /// A device (VID, PID) that isn't the dongle, or the dongle before it is ready.
    Attached(u16, u16),
    Connected,
}

/// The port for the modem driver.
///
/// A thread receives and notes the time, so that drawing and the SD card
/// don't lengthen the measured round trip.
pub struct LoraSerial {
    received: Receiver<(u64, Vec<u8>)>,
    /// Taken from `received`, but not read yet.
    chunk: Vec<u8>,
    at_ms: Option<u64>,
}

impl LoraSerial {
    /// Powers the USB-A port and starts looking for the dongle. Works once
    /// per boot. Bring WiFi up before this, never after: powering the WiFi
    /// chip interrupts the port's 5 V. `now` gives ms.
    pub fn start(baud: u32, now: impl Fn() -> u64 + Send + 'static) -> anyhow::Result<Self> {
        sys::esp!(unsafe { lora_serial_start(baud) })?;
        let (tx, received) = mpsc::channel();
        std::thread::Builder::new().name("lora-rx".into()).stack_size(4096).spawn(move || {
            let mut buf = [0u8; 512];
            loop {
                // The C side allows only one reader, which is this thread.
                let n = unsafe { lora_serial_read(buf.as_mut_ptr(), buf.len(), READ_MS) };
                if n > 0 && tx.send((now(), buf[..n].to_vec())).is_err() {
                    return;
                }
            }
        })?;
        Ok(Self { received, chunk: Vec::new(), at_ms: None })
    }

    pub fn state(&self) -> State {
        let (mut vid, mut pid) = (0, 0);
        match unsafe { lora_serial_state(&mut vid, &mut pid) } {
            0 => State::Empty,
            2 => State::Connected,
            _ => State::Attached(vid, pid),
        }
    }

    /// Sets DTR and RTS, with which an ESP32 on USB is reset.
    #[allow(dead_code)]
    pub fn lines(&self, dtr: bool, rts: bool) -> Result<(), sys::EspError> {
        sys::esp!(unsafe { lora_serial_lines(dtr, rts) })
    }

    /// VID and PID of what is plugged in, 0 if nothing.
    #[allow(dead_code)]
    pub fn device(&self) -> (u16, u16) {
        let (mut vid, mut pid) = (0, 0);
        unsafe { lora_serial_state(&mut vid, &mut pid) };
        (vid, pid)
    }

    fn take(&mut self, chunk: Option<(u64, Vec<u8>)>) {
        if let Some((at, bytes)) = chunk {
            (self.at_ms, self.chunk) = (Some(at), bytes);
        }
    }
}

impl Transport for LoraSerial {
    type Error = sys::EspError;

    fn read(&mut self, buf: &mut [u8]) -> Result<usize, sys::EspError> {
        if self.chunk.is_empty() {
            let next = self.received.try_recv().ok();
            self.take(next);
        }
        let n = self.chunk.len().min(buf.len());
        buf[..n].copy_from_slice(&self.chunk[..n]);
        self.chunk.drain(..n);
        Ok(n)
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), sys::EspError> {
        sys::esp!(unsafe { lora_serial_write(bytes.as_ptr(), bytes.len(), WRITE_MS) })
    }

    fn wait(&mut self, ms: u32) {
        if self.chunk.is_empty() {
            let next = self.received.recv_timeout(Duration::from_millis(ms as u64)).ok();
            self.take(next);
        }
    }

    fn received_at(&self) -> Option<u64> {
        self.at_ms
    }
}
