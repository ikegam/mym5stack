//! Shared sketchbook, Tab5 side (held sideways): draw with a finger and the strokes show up
//! on an M5Paper joined by a Grove cable between the Port A sockets (and the
//! other way round). See `m5_common::sketch` for the link.
//!
//! Port A pins as a UART: TX = G53 (SDA wire), RX = G54 (SCL wire).
//!
//! With the Tab5 Keyboard attached, typed text appears at the blinking
//! caret (moved by touching the canvas) on both screens, in the current
//! color; the thick pen types large letters.

#[allow(dead_code)]
#[path = "../display.rs"]
mod display;

use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Instant;

use core::convert::Infallible;

use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::Rectangle;
use esp_idf_svc::hal::delay::{FreeRtos, BLOCK, NON_BLOCK};
use esp_idf_svc::hal::gpio::AnyIOPin;
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::hal::uart::{config::Config, UartDriver, UartRxDriver, UartTxDriver};
use esp_idf_svc::hal::units::Hertz;
use esp_idf_svc::sys;
use m5_common::sketch::{
    self, Apply, Board, Decoder, Key, Mark, Msg, Session, Stroke, TextCursor, Tools, TAB5_TOOLBAR, TAB5_VIEW,
};

use display::Lcd;

extern "C" {
    fn tab5_touch_init() -> sys::esp_err_t;
    fn tab5_touch_read(x: *mut u16, y: *mut u16) -> bool;
    fn tab5_keyboard_init() -> sys::esp_err_t;
    fn tab5_keyboard_read(modifier: *mut u8, buf: *mut u8, cap: i32) -> i32;
}

const POLL_MS: u32 = 8;
/// Look for a keyboard this often while none is attached.
const KEYBOARD_RETRY_MS: u64 = 5000;
const CARET_BLINK_MS: u64 = 500;
/// Which way the portrait panel is turned for landscape use. false: the
/// panel's top edge is on the left; true: on the right. Flip it if the
/// picture comes out upside down.
const FLIP: bool = true;
/// The landscape screen.
const LW: i32 = display::HEIGHT as i32;
const LH: i32 = display::WIDTH as i32;

fn main() -> anyhow::Result<()> {
    sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    log::info!("sketch: Tab5 side");

    let mut lcd = Lcd::new()?;
    sys::esp!(unsafe { tab5_touch_init() })?;
    let mut keyboard = Keyboard::new();
    let p = Peripherals::take()?;
    let uart = UartDriver::new(
        p.uart1,
        p.pins.gpio53,
        p.pins.gpio54,
        Option::<AnyIOPin>::None,
        Option::<AnyIOPin>::None,
        &Config::new().baudrate(Hertz(sketch::BAUD)).rx_fifo_size(8192),
    )?;
    let (tx, rx) = uart.into_split();
    let (out, rx_msgs) = start_link(tx, rx)?;

    let mut session = Session::new(Board::Tab5, unsafe { sys::esp_random() });
    let mut tools = Tools::default();
    let mut stroke = Stroke::default();
    // Where the current touch started: the canvas, the toolbar, or no touch.
    let mut touch_in_canvas: Option<bool> = None;
    let mut shown_link = None;
    let mut cursor = TextCursor::default();
    // The caret as currently inverted on screen.
    let mut caret: Option<Rectangle> = None;
    let mut typed_at = 0u64;
    let boot = Instant::now();

    clear_canvas(&mut lcd);
    TAB5_TOOLBAR.draw(&mut Landscape(&mut lcd), &tools, None, Rgb565::from);
    lcd.flush();
    lcd.brightness(80)?;

    let mut replies = Vec::new();
    loop {
        let now = boot.elapsed().as_millis() as u64;
        let mut dirty: Option<Rectangle> = None;
        let mut send = Vec::new();
        // Take the caret off so drawing never mixes with inverted pixels.
        let old_caret = caret.take();
        if let Some(c) = &old_caret {
            lcd.invert(&to_panel(c));
        }

        while let Ok(msg) = rx_msgs.try_recv() {
            match session.receive(msg, now, &mut replies) {
                Some(Apply::Draw(m)) => dirty = sketch::union(dirty, draw(&mut lcd, &m)),
                Some(Apply::Clear) => {
                    stroke.end();
                    clear_canvas(&mut lcd);
                    dirty = sketch::union(dirty, canvas_rect());
                }
                None => {}
            }
            for m in replies.drain(..) {
                m.encode(&mut send);
            }
        }
        if let Some(m) = session.tick(now) {
            m.encode(&mut send);
        }

        let (mut x, mut y) = (0u16, 0u16);
        let touch = unsafe { tab5_touch_read(&mut x, &mut y) }.then(|| from_panel(Point::new(x as i32, y as i32)));
        match (touch, touch_in_canvas) {
            (Some(p), None) => {
                let in_canvas = TAB5_VIEW.contains(p);
                touch_in_canvas = Some(in_canvas);
                if in_canvas {
                    cursor.place(TAB5_VIEW.to_canvas(p));
                }
                if !in_canvas {
                    if let Some(b) = TAB5_TOOLBAR.hit(p) {
                        if tools.press(b) {
                            clear_canvas(&mut lcd);
                            dirty = sketch::union(dirty, canvas_rect());
                            session.local_clear().inspect(|m| m.encode(&mut send));
                        }
                        log::info!("button {b:?} -> {tools:?}");
                        shown_link = None; // redraw the toolbar below
                    }
                }
            }
            (None, Some(_)) => {
                touch_in_canvas = None;
                stroke.end();
            }
            _ => {}
        }
        if let (Some(p), Some(true)) = (touch, touch_in_canvas) {
            if let Some(l) = stroke.update(Some(TAB5_VIEW.to_canvas(p)), tools.pen()) {
                let m = Mark::Line(l);
                dirty = sketch::union(dirty, draw(&mut lcd, &m));
                session.local(m).inspect(|m| m.encode(&mut send));
            }
        }

        for key in keyboard.poll(now) {
            typed_at = now;
            if let Some(g) = cursor.key(key, tools.text_pen()) {
                let m = Mark::Glyph(g);
                dirty = sketch::union(dirty, draw(&mut lcd, &m));
                session.local(m).inspect(|m| m.encode(&mut send));
            }
        }
        // Solid while typing, blinking otherwise; only with a keyboard.
        let blink_on = now.saturating_sub(typed_at) < CARET_BLINK_MS || (now / CARET_BLINK_MS) % 2 == 0;
        if keyboard.attached() && blink_on {
            let (x, y, _, h) = cursor.at(tools.text_pen());
            let c = Rectangle::new(Point::new(x as i32 / 3, y as i32 / 3), Size::new(3, h as u32 / 3))
                .intersection(&canvas_rect());
            lcd.invert(&to_panel(&c));
            caret = Some(c);
        }
        if caret != old_caret {
            for c in [caret, old_caret].into_iter().flatten() {
                dirty = sketch::union(dirty, c);
            }
        }

        let link = Some(session.peer());
        if shown_link != link {
            shown_link = link;
            TAB5_TOOLBAR.draw(&mut Landscape(&mut lcd), &tools, session.peer(), Rgb565::from);
            dirty = sketch::union(dirty, toolbar_rect());
            log::info!("link: {:?}", session.peer());
        }
        if let Some(r) = dirty.map(|r| to_panel(&r)) {
            lcd.flush_rows(r.top_left.y, r.top_left.y + r.size.height as i32);
        }
        if !send.is_empty() {
            let _ = out.send(send);
        }
        FreeRtos::delay_ms(POLL_MS);
    }
}

fn canvas_rect() -> Rectangle {
    Rectangle::new(Point::zero(), TAB5_VIEW.size())
}

/// The toolbar and the link strip above it.
fn toolbar_rect() -> Rectangle {
    let a = TAB5_TOOLBAR.area;
    Rectangle::new(a.top_left - Point::new(0, 4), a.size + Size::new(0, 4))
}

fn clear_canvas(lcd: &mut Lcd) {
    let _ = Landscape(lcd).fill_solid(&canvas_rect(), Rgb565::from(sketch::PAPER));
}

fn draw(lcd: &mut Lcd, m: &Mark) -> Rectangle {
    TAB5_VIEW.draw_mark(&mut Landscape(lcd), m, |c| Rgb565::from(sketch::PALETTE[c as usize]))
}

/// Panel pixel of landscape pixel `p`.
fn panel_point(p: Point) -> Point {
    if FLIP {
        Point::new(p.y, LW - 1 - p.x)
    } else {
        Point::new(LH - 1 - p.y, p.x)
    }
}

/// Landscape pixel of panel pixel `p` (touch).
fn from_panel(p: Point) -> Point {
    if FLIP {
        Point::new(LW - 1 - p.y, p.x)
    } else {
        Point::new(p.y, LH - 1 - p.x)
    }
}

fn to_panel(r: &Rectangle) -> Rectangle {
    match r.bottom_right() {
        Some(br) => {
            let (a, b) = (panel_point(r.top_left), panel_point(br));
            Rectangle::with_corners(a, b)
        }
        None => Rectangle::zero(),
    }
}

/// The panel seen sideways, LW x LH.
struct Landscape<'a>(&'a mut Lcd);

impl OriginDimensions for Landscape<'_> {
    fn size(&self) -> Size {
        Size::new(LW as u32, LH as u32)
    }
}

impl DrawTarget for Landscape<'_> {
    type Color = Rgb565;
    type Error = Infallible;

    fn draw_iter<I: IntoIterator<Item = Pixel<Rgb565>>>(&mut self, pixels: I) -> Result<(), Infallible> {
        self.0.draw_iter(
            pixels
                .into_iter()
                .filter(|Pixel(p, _)| p.x >= 0 && p.y >= 0 && p.x < LW && p.y < LH)
                .map(|Pixel(p, c)| Pixel(panel_point(p), c)),
        )
    }

    fn fill_solid(&mut self, area: &Rectangle, color: Rgb565) -> Result<(), Infallible> {
        let area = area.intersection(&self.bounding_box());
        self.0.fill_solid(&to_panel(&area), color)
    }
}

/// The Tab5 Keyboard, looked for again every few seconds while absent.
struct Keyboard {
    attached: bool,
    next_try: u64,
}

impl Keyboard {
    fn new() -> Self {
        let mut k = Self { attached: false, next_try: 0 };
        k.try_init(0);
        k
    }

    fn attached(&self) -> bool {
        self.attached
    }

    fn try_init(&mut self, now: u64) {
        self.next_try = now + KEYBOARD_RETRY_MS;
        let was = self.attached;
        self.attached = unsafe { tab5_keyboard_init() } == sys::ESP_OK;
        if self.attached != was || now == 0 {
            log::info!("keyboard: {}", if self.attached { "attached" } else { "not found" });
        }
    }

    /// Keys pressed since the last call.
    fn poll(&mut self, now: u64) -> Vec<Key> {
        if !self.attached {
            if now >= self.next_try {
                self.try_init(now);
            }
            return Vec::new();
        }
        let mut keys = Vec::new();
        // A few events per call at most, so a burst doesn't stall drawing.
        for _ in 0..8 {
            let (mut modifier, mut buf) = (0u8, [0u8; 10]);
            let n = unsafe { tab5_keyboard_read(&mut modifier, buf.as_mut_ptr(), buf.len() as i32) };
            if n < 0 {
                log::warn!("keyboard: read failed, detached?");
                self.attached = false;
                self.next_try = now + KEYBOARD_RETRY_MS;
                break;
            }
            if n == 0 {
                break;
            }
            let bytes = &buf[..n as usize];
            log::info!("key {:02x?} (modifier {modifier:02x})", bytes);
            keys.extend(Key::parse(bytes));
        }
        keys
    }
}

/// Starts the UART reader and writer threads. Writes never block the UI:
/// a full replay of the history can take a while at 115200 baud.
fn start_link(
    mut tx: UartTxDriver<'static>,
    rx: UartRxDriver<'static>,
) -> anyhow::Result<(Sender<Vec<u8>>, Receiver<Msg>)> {
    let (out, out_rx) = mpsc::channel::<Vec<u8>>();
    let (msg_tx, msgs) = mpsc::channel();
    std::thread::Builder::new().name("uart-tx".into()).stack_size(4096).spawn(move || {
        for bytes in out_rx {
            let mut rest = &bytes[..];
            while !rest.is_empty() {
                match tx.write(rest) {
                    Ok(n) => rest = &rest[n..],
                    Err(e) => {
                        log::warn!("uart write: {e}");
                        break;
                    }
                }
            }
        }
    })?;
    std::thread::Builder::new().name("uart-rx".into()).stack_size(4096).spawn(move || {
        let mut dec = Decoder::default();
        let mut buf = [0u8; 256];
        let mut errors = 0;
        loop {
            // Block for the first byte, then take whatever else is waiting.
            let got = rx.read(&mut buf[..1], BLOCK).and_then(|n| Ok(n + rx.read(&mut buf[n..], NON_BLOCK)?));
            match got {
                Ok(n) => dec.feed(&buf[..n], |m| {
                    let _ = msg_tx.send(m);
                }),
                Err(e) => log::warn!("uart read: {e}"),
            }
            if dec.errors != errors {
                errors = dec.errors;
                log::warn!("link: {errors} bad frames so far");
            }
        }
    })?;
    Ok((out, msgs))
}
