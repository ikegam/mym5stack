//! E220 LoRa dongle (CH340 USB-serial) on the USB-A port. The USB host side
//! is in C (`components/tab5_lora_serial`); it reopens the dongle by itself
//! when it is unplugged and plugged back in.

use esp_idf_svc::sys::{self, esp_err_t};

extern "C" {
    fn lora_serial_start(baud: u32) -> esp_err_t;
    fn lora_serial_state(vid: *mut u16, pid: *mut u16) -> core::ffi::c_int;
    fn lora_serial_read(buf: *mut u8, cap: usize, timeout_ms: u32) -> usize;
    fn lora_serial_write(buf: *const u8, len: usize, timeout_ms: u32) -> esp_err_t;
}

/// The CH340 on the dongle.
pub const DONGLE: (u16, u16) = (0x1a86, 0x7523);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Empty,
    /// A device (VID, PID) that isn't the dongle, or the dongle before it is ready.
    Attached(u16, u16),
    Connected,
}

pub struct LoraSerial(());

/// The receiving side; there is only one, as the C side requires.
pub struct LoraReader(());

impl LoraSerial {
    /// Powers the USB-A port and starts looking for the dongle. Works once
    /// per boot. Bring WiFi up before this, never after: powering the WiFi
    /// chip interrupts the port's 5 V.
    pub fn start(baud: u32) -> Result<(Self, LoraReader), sys::EspError> {
        sys::esp!(unsafe { lora_serial_start(baud) })?;
        Ok((Self(()), LoraReader(())))
    }

    pub fn state(&self) -> State {
        let (mut vid, mut pid) = (0, 0);
        match unsafe { lora_serial_state(&mut vid, &mut pid) } {
            0 => State::Empty,
            2 => State::Connected,
            _ => State::Attached(vid, pid),
        }
    }

    pub fn write(&self, bytes: &[u8], timeout_ms: u32) -> Result<(), sys::EspError> {
        sys::esp!(unsafe { lora_serial_write(bytes.as_ptr(), bytes.len(), timeout_ms) })
    }
}

impl LoraReader {
    /// Waits up to `timeout_ms` for data; 0 bytes if none came.
    pub fn read(&mut self, buf: &mut [u8], timeout_ms: u32) -> usize {
        unsafe { lora_serial_read(buf.as_mut_ptr(), buf.len(), timeout_ms) }
    }
}
