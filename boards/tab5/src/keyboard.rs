//! The Tab5 Keyboard, looked for again every few seconds while absent. The
//! driver is in C (`components/tab5_display/tab5_keyboard.c`).

use esp_idf_svc::sys;

extern "C" {
    fn tab5_keyboard_init() -> sys::esp_err_t;
    fn tab5_keyboard_read(modifier: *mut u8, buf: *mut u8, cap: i32) -> i32;
}

/// Look for a keyboard this often while none is attached.
const RETRY_MS: u64 = 5000;

pub struct Keyboard {
    attached: bool,
    next_try: u64,
}

impl Keyboard {
    pub fn new() -> Self {
        let mut k = Self { attached: false, next_try: 0 };
        k.try_init(0);
        k
    }

    pub fn attached(&self) -> bool {
        self.attached
    }

    fn try_init(&mut self, now: u64) {
        self.next_try = now + RETRY_MS;
        let was = self.attached;
        self.attached = unsafe { tab5_keyboard_init() } == sys::ESP_OK;
        if self.attached != was || now == 0 {
            log::info!("keyboard: {}", if self.attached { "attached" } else { "not found" });
        }
    }

    /// The characters of each key event since the last call.
    pub fn poll(&mut self, now: u64) -> Vec<Vec<u8>> {
        if !self.attached {
            if now >= self.next_try {
                self.try_init(now);
            }
            return Vec::new();
        }
        let mut events = Vec::new();
        // A few events per call at most, so a burst doesn't stall drawing.
        for _ in 0..8 {
            let (mut modifier, mut buf) = (0u8, [0u8; 10]);
            let n = unsafe { tab5_keyboard_read(&mut modifier, buf.as_mut_ptr(), buf.len() as i32) };
            if n < 0 {
                log::warn!("keyboard: read failed, detached?");
                self.attached = false;
                self.next_try = now + RETRY_MS;
                break;
            }
            if n == 0 {
                break;
            }
            let bytes = &buf[..n as usize];
            log::info!("key {bytes:02x?} (modifier {modifier:02x})");
            events.push(bytes.to_vec());
        }
        events
    }
}
