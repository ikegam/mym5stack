//! Shared sketchbook, M5Paper side (landscape, as the LAN monitor): strokes drawn
//! here appear on a Tab5 joined by a Grove cable between the Port A
//! sockets, and the Tab5's strokes appear here in black.
//!
//! Port A pins as a UART: TX = G32 (SCL wire), RX = G25 (SDA wire).
//! Pushing the side wheel toggles the eraser.

#[allow(dead_code)]
#[path = "../epd.rs"]
mod epd;
#[allow(dead_code)]
#[path = "../touch.rs"]
mod touch;

use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use anyhow::Result;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::Rectangle;
use esp_idf_svc::hal::delay::{FreeRtos, BLOCK, NON_BLOCK};
use esp_idf_svc::hal::gpio::{AnyIOPin, PinDriver, Pull};
use esp_idf_svc::hal::i2c::{I2cConfig, I2cDriver};
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::hal::spi::{self, Dma, SpiDeviceDriver, SpiDriver, SpiDriverConfig};
use esp_idf_svc::hal::uart::{config::Config, UartDriver, UartRxDriver, UartTxDriver};
use esp_idf_svc::hal::units::{FromValueType, Hertz};
use esp_idf_svc::sys;
use m5_common::fb::Framebuffer;
use m5_common::sketch::{self, Apply, Board, Decoder, Mark, Msg, Session, Stroke, Tools, PAPER_TOOLBAR, PAPER_VIEW};

use epd::{It8951, Mode};

enum Event {
    /// Touch position in screen (landscape) coordinates, None = lifted.
    Touch(Option<Point>),
    WheelPush,
    Rx(Msg),
}

/// Refresh once strokes have been quiet this long...
const SETTLE: Duration = Duration::from_millis(60);
/// ...or at the latest this long after the first unshown change.
const MAX_LAG: Duration = Duration::from_millis(250);
/// After this much idle time, redraw everything in 16-level mode to clear
/// the ghosting fast refreshes leave behind.
const CLEANUP_AFTER: Duration = Duration::from_secs(20);
const CLEANUP_MIN_UPDATES: u32 = 40;

fn main() -> Result<()> {
    sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    log::info!("sketch: M5Paper side");

    let p = Peripherals::take()?;
    // GPIO2 keeps the board powered on battery; GPIO23 powers the e-paper.
    let mut main_pwr = PinDriver::output(p.pins.gpio2)?;
    main_pwr.set_high()?;
    let mut epd_pwr = PinDriver::output(p.pins.gpio23)?;
    epd_pwr.set_high()?;
    FreeRtos::delay_ms(100);

    let spi_bus = SpiDriver::new(
        p.spi2,
        p.pins.gpio14,
        p.pins.gpio12,
        Some(p.pins.gpio13),
        &SpiDriverConfig::new().dma(Dma::Auto(4096)),
    )?;
    let spi_dev = |mhz: u32| {
        SpiDeviceDriver::new(&spi_bus, Option::<AnyIOPin>::None, &spi::config::Config::new().baudrate(mhz.MHz().into()))
    };
    let mut epd = It8951::new(
        spi_dev(10)?,
        spi_dev(2)?,
        PinDriver::output(p.pins.gpio15)?,
        PinDriver::input(p.pins.gpio27, Pull::Floating)?,
    )?;
    let mut fb = Framebuffer::new(epd.width, epd.height);

    let (tx, rx) = mpsc::channel();
    let uart = UartDriver::new(
        p.uart1,
        p.pins.gpio32,
        p.pins.gpio25,
        Option::<AnyIOPin>::None,
        Option::<AnyIOPin>::None,
        &Config::new().baudrate(Hertz(sketch::BAUD)).rx_fifo_size(8192),
    )?;
    let (uart_tx, uart_rx) = uart.into_split();
    let out = start_link(uart_tx, uart_rx, tx.clone())?;

    let i2c = I2cDriver::new(p.i2c0, p.pins.gpio21, p.pins.gpio22, &I2cConfig::new().baudrate(400.kHz().into()))?;
    let push = PinDriver::input(p.pins.gpio38, Pull::Floating)?;
    let input_tx = tx.clone();
    std::thread::Builder::new()
        .name("input".into())
        .stack_size(6144)
        .spawn(move || input_loop(i2c, push, input_tx))?;

    let mut session = Session::new(Board::Paper, unsafe { sys::esp_random() });
    let mut tools = Tools::default();
    let mut stroke = Stroke::default();
    let mut touch_in_canvas: Option<bool> = None;
    let boot = Instant::now();

    toolbar(&mut fb, &tools, None);
    epd.update_full(&fb, Mode::Init)?;
    epd.update_full(&fb, Mode::Gc16)?;

    // Screen area changed but not yet shown, and since when.
    let mut dirty: Option<Rectangle> = None;
    let mut dirty_since = Instant::now();
    let mut last_change = Instant::now();
    let mut toolbar_dirty = false;
    let mut full_refresh = false;
    let mut shown_link = Some(None);
    let mut fast_updates: u32 = 0;
    let mut last_update = Instant::now();
    let mut replies = Vec::new();
    loop {
        let now_ms = boot.elapsed().as_millis() as u64;
        let mut wait = Duration::from_millis(session.next_tick_in(now_ms));
        if dirty.is_some() {
            let due = (last_change + SETTLE).min(dirty_since + MAX_LAG);
            wait = wait.min(due.saturating_duration_since(Instant::now()));
        }
        let first = match rx.recv_timeout(wait) {
            Ok(ev) => Some(ev),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => anyhow::bail!("event channel closed"),
        };
        let mut send = Vec::new();
        // Take everything that is waiting before touching the slow panel.
        for ev in first.into_iter().chain(std::iter::from_fn(|| rx.try_recv().ok())) {
            let now_ms = boot.elapsed().as_millis() as u64;
            let mut changed: Option<Rectangle> = None;
            match ev {
                Event::Rx(msg) => {
                    match session.receive(msg, now_ms, &mut replies) {
                        Some(Apply::Draw(m)) => changed = Some(draw(&mut fb, &m)),
                        Some(Apply::Clear) => {
                            stroke.end();
                            clear_canvas(&mut fb, &tools, session.peer());
                            full_refresh = true;
                        }
                        None => {}
                    }
                    for m in replies.drain(..) {
                        m.encode(&mut send);
                    }
                }
                Event::WheelPush => {
                    tools.press(sketch::Button::Eraser);
                    toolbar_dirty = true;
                }
                Event::Touch(None) => {
                    touch_in_canvas = None;
                    stroke.end();
                }
                Event::Touch(Some(pt)) => {
                    if touch_in_canvas.is_none() {
                        let in_canvas = PAPER_VIEW.contains(pt);
                        touch_in_canvas = Some(in_canvas);
                        if let Some(b) = PAPER_TOOLBAR.hit(pt).filter(|_| !in_canvas) {
                            log::info!("button {b:?}");
                            if tools.press(b) {
                                stroke.end();
                                clear_canvas(&mut fb, &tools, session.peer());
                                full_refresh = true;
                                session.local_clear().inspect(|m| m.encode(&mut send));
                            }
                            toolbar_dirty = true;
                        }
                    }
                    if touch_in_canvas == Some(true) {
                        if let Some(l) = stroke.update(Some(PAPER_VIEW.to_canvas(pt)), tools.pen()) {
                            let m = Mark::Line(l);
                            changed = Some(draw(&mut fb, &m));
                            session.local(m).inspect(|m| m.encode(&mut send));
                        }
                    }
                }
            }
            if let Some(r) = changed {
                if dirty.is_none() {
                    dirty_since = Instant::now();
                }
                dirty = sketch::union(dirty, r);
                last_change = Instant::now();
            }
        }
        if let Some(m) = session.tick(boot.elapsed().as_millis() as u64) {
            m.encode(&mut send);
        }
        if !send.is_empty() {
            let _ = out.send(send);
        }

        if shown_link != Some(session.peer()) {
            shown_link = Some(session.peer());
            log::info!("link: {:?}", session.peer());
            toolbar_dirty = true;
        }

        let now = Instant::now();
        if full_refresh {
            full_refresh = false;
            dirty = None;
            toolbar_dirty = false;
            toolbar(&mut fb, &tools, session.peer());
            epd.update_full(&fb, Mode::Gc16)?;
            fast_updates = 0;
            last_update = now;
            continue;
        }
        if toolbar_dirty {
            toolbar_dirty = false;
            toolbar(&mut fb, &tools, session.peer());
            let a = PAPER_TOOLBAR.area;
            dirty = sketch::union(dirty, Rectangle::new(a.top_left - Point::new(0, 4), a.size + Size::new(0, 4)));
            dirty_since = now.checked_sub(MAX_LAG).unwrap_or(now);
        }
        if let Some(r) = dirty.filter(|_| now >= (last_change + SETTLE).min(dirty_since + MAX_LAG)) {
            dirty = None;
            let x0 = r.top_left.x.max(0) as u32 & !3;
            let x1 = ((r.top_left.x + r.size.width as i32) as u32 + 3 & !3).min(fb.width());
            let y0 = r.top_left.y.max(0) as u32;
            let y1 = ((r.top_left.y + r.size.height as i32) as u32).min(fb.height());
            if x1 > x0 && y1 > y0 {
                epd.update(&fb, x0, y0, x1 - x0, y1 - y0, Mode::Du)?;
                fast_updates += 1;
                last_update = now;
            }
        } else if dirty.is_none() && fast_updates >= CLEANUP_MIN_UPDATES && now - last_update > CLEANUP_AFTER {
            log::info!("cleanup refresh after {fast_updates} fast updates");
            epd.update_full(&fb, Mode::Gl16)?;
            fast_updates = 0;
            last_update = now;
        }
    }
}

fn draw(fb: &mut Framebuffer, m: &Mark) -> Rectangle {
    PAPER_VIEW.draw_mark(fb, m, sketch::paper_ink)
}

fn clear_canvas(fb: &mut Framebuffer, tools: &Tools, link: Option<Board>) {
    fb.clear_white();
    toolbar(fb, tools, link);
}

fn toolbar(fb: &mut Framebuffer, tools: &Tools, link: Option<Board>) {
    PAPER_TOOLBAR.draw(fb, tools, link, sketch::gray);
}

/// Touch panel and wheel push, polled on their own thread so strokes keep
/// their shape while the main task waits for the panel.
fn input_loop(i2c: I2cDriver<'static>, push: PinDriver<'static, esp_idf_svc::hal::gpio::Input>, tx: Sender<Event>) {
    let mut touch = match touch::Gt911::new(i2c) {
        Ok(t) => Some(t),
        Err(e) => {
            log::warn!("touch disabled: {e}");
            None
        }
    };
    let mut was_pushed = false;
    loop {
        if let Some(t) = touch.as_mut() {
            match t.poll() {
                Ok(Some(p)) => {
                    // The panel reports in portrait; turn it like the LAN monitor does.
                    let screen = p.map(|(x, y)| Point::new(y, m5_common::ui::HEIGHT as i32 - 1 - x));
                    let _ = tx.send(Event::Touch(screen));
                }
                Ok(None) => {}
                Err(e) => log::warn!("touch: {e}"),
            }
        }
        let pushed = push.is_low();
        if pushed && !was_pushed {
            let _ = tx.send(Event::WheelPush);
        }
        was_pushed = pushed;
        FreeRtos::delay_ms(10);
    }
}

/// UART reader and writer threads. Writes never block the UI: a full
/// replay of the history can take a while at 115200 baud.
fn start_link(mut tx: UartTxDriver<'static>, rx: UartRxDriver<'static>, events: Sender<Event>) -> Result<Sender<Vec<u8>>> {
    let (out, out_rx) = mpsc::channel::<Vec<u8>>();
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
                    let _ = events.send(Event::Rx(m));
                }),
                Err(e) => log::warn!("uart read: {e}"),
            }
            if dec.errors != errors {
                errors = dec.errors;
                log::warn!("link: {errors} bad frames so far");
            }
        }
    })?;
    Ok(out)
}
