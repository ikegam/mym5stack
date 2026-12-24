//! Shared sketchbook: Tab5 and M5Paper draw on one canvas over a serial link.
//!
//! The two boards are joined by a Grove cable between their Port A sockets.
//! The two signal wires (normally I2C SDA/SCL) are used as a UART instead:
//! the cable is straight-through, so each side transmits on the wire the
//! other receives on (Tab5 TX = SDA G53, Paper TX = SCL G32).
//!
//! Wire format, one frame per message:
//! `0xA5, type, len, payload[len], crc8(type, len, payload)`.
//!
//! Text typed on the Tab5 keyboard travels as glyphs (one character at a
//! canvas position), drawn on both sides from the same bitmap font.
//!
//! The canvas is a landscape sheet in logical units chosen so both screens
//! are integer scalings of it: Tab5 pixels = units / 3 (1280x612 of its
//! 1280x720, turned sideways), M5Paper pixels = units / 4 (960x459 of 960x540).

use embedded_graphics::mono_font::ascii::FONT_10X20;
use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::pixelcolor::{Gray4, GrayColor, Rgb888};
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Circle, Line as EgLine, PrimitiveStyle, Rectangle};
use embedded_graphics::text::{Alignment, Baseline, Text, TextStyleBuilder};

pub const BAUD: u32 = 115_200;
pub const CANVAS_W: u16 = 3840;
pub const CANVAS_H: u16 = 1836;

/// Hello is sent this often; it is the link heartbeat.
pub const HELLO_EVERY_MS: u64 = 500;
/// The link counts as down after this long without hearing from the peer.
pub const LINK_TIMEOUT_MS: u64 = 2000;
/// Strokes kept for replaying to a peer that (re)joins.
pub const MAX_HISTORY: usize = 40_000;

const SYNC: u8 = 0xA5;
const MAX_PAYLOAD: usize = 16;
const T_HELLO: u8 = 1;
const T_LINE: u8 = 2;
const T_CLEAR: u8 = 3;
const T_GLYPH: u8 = 4;

// ---------------------------------------------------------------- pens

/// Ink colors by index. The last one is the eraser (paper white).
pub const PALETTE: [Rgb888; 6] = [
    Rgb888::new(20, 20, 20),
    Rgb888::new(220, 40, 40),
    Rgb888::new(40, 90, 220),
    Rgb888::new(30, 160, 60),
    Rgb888::new(240, 140, 20),
    Rgb888::new(255, 255, 255),
];
pub const ERASER: u8 = PALETTE.len() as u8 - 1;
pub const PAPER: Rgb888 = Rgb888::new(255, 255, 255);

/// A design color on the 16-level e-paper.
pub fn gray(c: Rgb888) -> Gray4 {
    let l = (c.r() as u32 * 30 + c.g() as u32 * 59 + c.b() as u32 * 11) / 100;
    Gray4::new((l / 17) as u8)
}

/// How ink of palette index `color` shows on e-paper: fast (DU) refreshes
/// are black and white only, so every color is black.
pub fn paper_ink(color: u8) -> Gray4 {
    if color == ERASER { Gray4::WHITE } else { Gray4::BLACK }
}

/// Stroke widths in canvas units.
pub const THIN: u8 = 12;
pub const THICK: u8 = 36;
pub const ERASER_WIDTH: u8 = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pen {
    pub color: u8,
    pub width: u8,
}

/// One straight piece of a stroke, in canvas units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Line {
    pub x0: u16,
    pub y0: u16,
    pub x1: u16,
    pub y1: u16,
    pub pen: Pen,
}

/// One character of typed text. `x, y` is the top-left of its cell. A
/// glyph in the eraser color blanks the cell instead (backspace).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Glyph {
    pub x: u16,
    pub y: u16,
    pub ch: u8,
    pub pen: Pen,
}

/// Font pixels of FONT_10X20 per glyph cell.
const FONT_W: u16 = 10;
const FONT_H: u16 = 20;

impl Glyph {
    /// Canvas units per font pixel: thick pens type large text.
    pub fn block(pen: Pen) -> u16 {
        if pen.width >= THICK { 12 } else { 6 }
    }

    pub fn cell(pen: Pen) -> (u16, u16) {
        (FONT_W * Self::block(pen), FONT_H * Self::block(pen))
    }
}

/// Something drawn on the canvas, kept in the history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Line(Line),
    Glyph(Glyph),
}

impl Mark {
    pub fn color(&self) -> u8 {
        match self {
            Mark::Line(l) => l.pen.color,
            Mark::Glyph(g) => g.pen.color,
        }
    }

    fn msg(self) -> Msg {
        match self {
            Mark::Line(l) => Msg::Line(l),
            Mark::Glyph(g) => Msg::Glyph(g),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Board {
    Tab5 = 1,
    Paper = 2,
}

impl Board {
    fn from_u8(b: u8) -> Option<Self> {
        match b {
            1 => Some(Board::Tab5),
            2 => Some(Board::Paper),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Board::Tab5 => "TAB5",
            Board::Paper => "PAPER",
        }
    }
}

// ---------------------------------------------------------------- wire format

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Msg {
    /// Heartbeat. `session` is random per boot, so a peer can tell a reboot.
    Hello { board: Board, session: u32 },
    Line(Line),
    Clear,
    Glyph(Glyph),
}

fn crc8(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 { crc << 1 ^ 0x07 } else { crc << 1 };
        }
    }
    crc
}

impl Msg {
    /// Appends the framed message to `out`.
    pub fn encode(&self, out: &mut Vec<u8>) {
        let mut p = [0u8; MAX_PAYLOAD];
        let (t, n) = match *self {
            Msg::Hello { board, session } => {
                p[0] = board as u8;
                p[1..5].copy_from_slice(&session.to_le_bytes());
                (T_HELLO, 5)
            }
            Msg::Line(l) => {
                for (i, v) in [l.x0, l.y0, l.x1, l.y1].into_iter().enumerate() {
                    p[i * 2..i * 2 + 2].copy_from_slice(&v.to_le_bytes());
                }
                p[8] = l.pen.color;
                p[9] = l.pen.width;
                (T_LINE, 10)
            }
            Msg::Clear => (T_CLEAR, 0),
            Msg::Glyph(g) => {
                p[0..2].copy_from_slice(&g.x.to_le_bytes());
                p[2..4].copy_from_slice(&g.y.to_le_bytes());
                p[4] = g.ch;
                p[5] = g.pen.color;
                p[6] = g.pen.width;
                (T_GLYPH, 7)
            }
        };
        let start = out.len();
        out.extend_from_slice(&[SYNC, t, n as u8]);
        out.extend_from_slice(&p[..n]);
        let crc = crc8(&out[start + 1..]);
        out.push(crc);
    }

    fn decode(t: u8, p: &[u8]) -> Option<Msg> {
        let u16_at = |i: usize| u16::from_le_bytes([p[i], p[i + 1]]);
        match (t, p.len()) {
            (T_HELLO, 5) => Some(Msg::Hello {
                board: Board::from_u8(p[0])?,
                session: u32::from_le_bytes([p[1], p[2], p[3], p[4]]),
            }),
            (T_LINE, 10) => Some(Msg::Line(Line {
                x0: u16_at(0).min(CANVAS_W - 1),
                y0: u16_at(2).min(CANVAS_H - 1),
                x1: u16_at(4).min(CANVAS_W - 1),
                y1: u16_at(6).min(CANVAS_H - 1),
                pen: Pen { color: p[8].min(ERASER), width: p[9] },
            })),
            (T_CLEAR, 0) => Some(Msg::Clear),
            (T_GLYPH, 7) => {
                let pen = Pen { color: p[5].min(ERASER), width: p[6] };
                let (w, h) = Glyph::cell(pen);
                Some(Msg::Glyph(Glyph {
                    x: u16_at(0).min(CANVAS_W - w),
                    y: u16_at(2).min(CANVAS_H - h),
                    ch: p[4],
                    pen,
                }))
            }
            _ => None,
        }
    }
}

/// Byte-at-a-time frame decoder. Bad frames are dropped and it resyncs on
/// the next `0xA5`.
#[derive(Default)]
pub struct Decoder {
    buf: Vec<u8>,
    /// Frames dropped for a bad checksum or unknown content.
    pub errors: u32,
}

impl Decoder {
    pub fn push(&mut self, b: u8) -> Option<Msg> {
        if self.buf.is_empty() {
            if b == SYNC {
                self.buf.push(b);
            }
            return None;
        }
        self.buf.push(b);
        if self.buf.len() == 3 && self.buf[2] as usize > MAX_PAYLOAD {
            return self.reject();
        }
        if self.buf.len() < 4 || self.buf.len() < 4 + self.buf[2] as usize {
            return None;
        }
        let n = self.buf[2] as usize;
        let ok = crc8(&self.buf[1..3 + n]) == self.buf[3 + n];
        let msg = if ok { Msg::decode(self.buf[1], &self.buf[3..3 + n]) } else { None };
        match msg {
            Some(m) => {
                self.buf.clear();
                Some(m)
            }
            None => self.reject(),
        }
    }

    /// Drops the current frame, then rescans its bytes for a later sync.
    fn reject(&mut self) -> Option<Msg> {
        self.errors += 1;
        let rest: Vec<u8> = self.buf.drain(..).skip(1).collect();
        let mut out = None;
        for b in rest {
            out = out.or(self.push(b));
        }
        out
    }

    pub fn feed(&mut self, bytes: &[u8], mut f: impl FnMut(Msg)) {
        for &b in bytes {
            if let Some(m) = self.push(b) {
                f(m);
            }
        }
    }
}

// ---------------------------------------------------------------- session

/// What the receiver should do with a message from the peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Apply {
    Draw(Mark),
    Clear,
}

/// Link state and stroke history. The history lets a peer that rebooted,
/// or was unplugged for a while, catch up with what was drawn.
pub struct Session {
    pub me: Board,
    id: u32,
    history: Vec<Mark>,
    /// `history[..synced]` is known to be on the peer.
    synced: usize,
    /// A clear happened while the link was down.
    clear_pending: bool,
    peer: Option<(Board, u32)>,
    last_rx: Option<u64>,
    next_hello: u64,
    up: bool,
}

impl Session {
    pub fn new(me: Board, id: u32) -> Self {
        Self {
            me,
            id,
            history: Vec::new(),
            synced: 0,
            clear_pending: false,
            peer: None,
            last_rx: None,
            next_hello: 0,
            up: false,
        }
    }

    pub fn is_up(&self) -> bool {
        self.up
    }

    /// The board on the other end while the link is up.
    pub fn peer(&self) -> Option<Board> {
        self.peer.filter(|_| self.up).map(|p| p.0)
    }

    pub fn history(&self) -> &[Mark] {
        &self.history
    }

    fn record(&mut self, m: Mark) {
        if self.history.len() >= MAX_HISTORY {
            let n = MAX_HISTORY / 4;
            self.history.drain(..n);
            self.synced = self.synced.saturating_sub(n);
        }
        self.history.push(m);
    }

    /// A line or glyph drawn here. Returns what to send.
    pub fn local(&mut self, m: Mark) -> Option<Msg> {
        self.record(m);
        if self.up {
            self.synced = self.history.len();
            Some(m.msg())
        } else {
            None
        }
    }

    pub fn local_clear(&mut self) -> Option<Msg> {
        self.history.clear();
        self.synced = 0;
        if self.up {
            Some(Msg::Clear)
        } else {
            self.clear_pending = true;
            None
        }
    }

    /// Handles a message from the peer; `out` collects replies to send.
    pub fn receive(&mut self, msg: Msg, now: u64, out: &mut Vec<Msg>) -> Option<Apply> {
        if msg == self.hello() {
            // Our own heartbeat coming back (crosstalk, or a loopback plug).
            return None;
        }
        self.last_rx = Some(now);
        match msg {
            Msg::Hello { board, session } => {
                let same_peer = self.peer.is_some_and(|p| p.1 == session);
                if !same_peer {
                    // New peer or it rebooted: its canvas is empty.
                    self.clear_pending = false;
                    self.synced = 0;
                } else if !self.up && self.clear_pending {
                    out.push(Msg::Clear);
                    self.clear_pending = false;
                    self.synced = 0;
                }
                if !same_peer || !self.up {
                    out.extend(self.history[self.synced..].iter().map(|m| m.msg()));
                    self.synced = self.history.len();
                    // Answer at once so the peer sees the link without waiting.
                    out.push(self.hello());
                }
                self.peer = Some((board, session));
                self.up = true;
                None
            }
            Msg::Line(l) => Some(self.received(Mark::Line(l))),
            Msg::Glyph(g) => Some(self.received(Mark::Glyph(g))),
            Msg::Clear => {
                self.history.clear();
                self.synced = 0;
                self.clear_pending = false;
                Some(Apply::Clear)
            }
        }
    }

    fn received(&mut self, m: Mark) -> Apply {
        self.record(m);
        if self.up {
            self.synced = self.history.len();
        }
        Apply::Draw(m)
    }

    fn hello(&self) -> Msg {
        Msg::Hello { board: self.me, session: self.id }
    }

    /// Call often. Returns a heartbeat to send when one is due, and notices
    /// a silent peer.
    pub fn tick(&mut self, now: u64) -> Option<Msg> {
        if self.up && self.last_rx.is_none_or(|t| now.saturating_sub(t) > LINK_TIMEOUT_MS) {
            self.up = false;
        }
        if now >= self.next_hello {
            self.next_hello = now + HELLO_EVERY_MS;
            Some(self.hello())
        } else {
            None
        }
    }

    /// Milliseconds until `tick` next has something to do.
    pub fn next_tick_in(&self, now: u64) -> u64 {
        self.next_hello.saturating_sub(now).min(250)
    }
}

// ---------------------------------------------------------------- views

/// A screen's canvas area: screen pixels = canvas units / `scale`.
#[derive(Debug, Clone, Copy)]
pub struct View {
    pub scale: u16,
}

pub const TAB5_VIEW: View = View { scale: 3 };
pub const PAPER_VIEW: View = View { scale: 4 };

impl View {
    pub fn size(&self) -> Size {
        Size::new((CANVAS_W / self.scale) as u32, (CANVAS_H / self.scale) as u32)
    }

    pub fn contains(&self, p: Point) -> bool {
        Rectangle::new(Point::zero(), self.size()).contains(p)
    }

    /// Screen pixel to canvas units (clamped to the canvas).
    pub fn to_canvas(&self, p: Point) -> (u16, u16) {
        let s = self.scale as i32;
        let x = (p.x * s + s / 2).clamp(0, CANVAS_W as i32 - 1);
        let y = (p.y * s + s / 2).clamp(0, CANVAS_H as i32 - 1);
        (x as u16, y as u16)
    }

    fn to_px(&self, x: u16, y: u16) -> Point {
        Point::new((x / self.scale) as i32, (y / self.scale) as i32)
    }

    /// Draws `l` with round ends. Returns the screen area it touched.
    pub fn draw_line<D, C>(&self, d: &mut D, l: &Line, color: C) -> Rectangle
    where
        D: DrawTarget<Color = C>,
        C: PixelColor,
    {
        let w = (l.pen.width as u32 / self.scale as u32).max(1);
        let (a, b) = (self.to_px(l.x0, l.y0), self.to_px(l.x1, l.y1));
        let fill = PrimitiveStyle::with_fill(color);
        // Circles at both ends make joints between segments round.
        let _ = Circle::with_center(a, w).into_styled(fill).draw(d);
        if a != b {
            let _ = EgLine::new(a, b).into_styled(PrimitiveStyle::with_stroke(color, w)).draw(d);
            let _ = Circle::with_center(b, w).into_styled(fill).draw(d);
        }
        let r = w as i32 / 2 + 2;
        let tl = Point::new(a.x.min(b.x) - r, a.y.min(b.y) - r);
        let br = Point::new(a.x.max(b.x) + r, a.y.max(b.y) + r);
        Rectangle::with_corners(tl, br).intersection(&Rectangle::new(Point::zero(), self.size()))
    }
}

impl View {
    /// Draws one character, or blanks its cell for an eraser-colored glyph.
    /// Returns the screen area it touched.
    pub fn draw_glyph<D, C>(&self, d: &mut D, g: &Glyph, color: C) -> Rectangle
    where
        D: DrawTarget<Color = C>,
        C: PixelColor,
    {
        let (w, h) = Glyph::cell(g.pen);
        let s = self.scale as i32;
        let cell = Rectangle::with_corners(
            Point::new(g.x as i32 / s, g.y as i32 / s),
            Point::new((g.x + w) as i32 / s - 1, (g.y + h) as i32 / s - 1),
        );
        if g.pen.color == ERASER {
            let _ = d.fill_solid(&cell, color);
        } else if (0x21..0x7f).contains(&g.ch) {
            let s = [g.ch];
            let text = core::str::from_utf8(&s).unwrap_or(" ");
            let mut blocks = Blocks { d, view: *self, x: g.x as i32, y: g.y as i32, block: Glyph::block(g.pen) as i32 };
            let _ = Text::with_baseline(text, Point::zero(), MonoTextStyle::new(&FONT_10X20, color), Baseline::Top)
                .draw(&mut blocks);
        }
        cell
    }

    /// Draws a line or a glyph in the color `color` gives for its palette index.
    pub fn draw_mark<D, C>(&self, d: &mut D, m: &Mark, color: impl Fn(u8) -> C) -> Rectangle
    where
        D: DrawTarget<Color = C>,
        C: PixelColor,
    {
        match m {
            Mark::Line(l) => self.draw_line(d, l, color(l.pen.color)),
            Mark::Glyph(g) => self.draw_glyph(d, g, color(g.pen.color)),
        }
    }
}

/// Font pixels blown up to `block` x `block` canvas units at canvas `x, y`,
/// so both screens draw the same letter shapes at their own scale.
struct Blocks<'a, D> {
    d: &'a mut D,
    view: View,
    x: i32,
    y: i32,
    block: i32,
}

impl<D: DrawTarget> OriginDimensions for Blocks<'_, D> {
    fn size(&self) -> Size {
        Size::new(FONT_W as u32, FONT_H as u32)
    }
}

impl<D: DrawTarget> DrawTarget for Blocks<'_, D> {
    type Color = D::Color;
    type Error = D::Error;

    fn draw_iter<I: IntoIterator<Item = Pixel<D::Color>>>(&mut self, pixels: I) -> Result<(), D::Error> {
        let s = self.view.scale as i32;
        for Pixel(p, c) in pixels {
            let (ux, uy) = (self.x + p.x * self.block, self.y + p.y * self.block);
            let tl = Point::new(ux / s, uy / s);
            let br = Point::new(((ux + self.block) / s).max(tl.x + 1), ((uy + self.block) / s).max(tl.y + 1));
            self.d.fill_solid(&Rectangle::with_corners(tl, br - Point::new(1, 1)), c)?;
        }
        Ok(())
    }
}

/// Keys that matter for typing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(u8),
    Enter,
    Backspace,
}

impl Key {
    /// Keys in a Tab5 keyboard character-mode string (UTF-8; only ASCII is
    /// drawn, other characters are dropped).
    pub fn parse(s: &[u8]) -> Vec<Key> {
        s.iter()
            .filter_map(|&b| match b {
                b'\r' | b'\n' => Some(Key::Enter),
                0x08 | 0x7f => Some(Key::Backspace),
                b'\t' => Some(Key::Char(b' ')),
                0x20..=0x7e => Some(Key::Char(b)),
                _ => None,
            })
            .collect()
    }
}

/// Where typed text goes. A tap on the canvas moves it there; Enter goes
/// back to that column one line down. Backspace takes back what was typed.
pub struct TextCursor {
    home_x: u16,
    x: u16,
    y: u16,
    /// Glyphs typed since the cursor was last placed, for backspace.
    typed: Vec<Glyph>,
}

impl Default for TextCursor {
    fn default() -> Self {
        Self { home_x: 60, x: 60, y: 60, typed: Vec::new() }
    }
}

impl TextCursor {
    pub fn place(&mut self, (x, y): (u16, u16)) {
        self.home_x = x;
        self.x = x;
        self.y = y;
        self.typed.clear();
    }

    /// The cell the next character goes into, in canvas units.
    pub fn at(&self, pen: Pen) -> (u16, u16, u16, u16) {
        let (x, y) = self.fit(pen);
        let (w, h) = Glyph::cell(pen);
        (x, y, w, h)
    }

    /// The cursor moved onto the canvas for a cell of this pen's size.
    fn fit(&self, pen: Pen) -> (u16, u16) {
        let (w, h) = Glyph::cell(pen);
        let (mut x, mut y) = (self.x, self.y);
        if x + w > CANVAS_W {
            x = if self.home_x + w <= CANVAS_W { self.home_x } else { 0 };
            y += h;
        }
        if y + h > CANVAS_H {
            y = 0;
        }
        (x, y)
    }

    /// Returns what to draw for `key`.
    pub fn key(&mut self, key: Key, pen: Pen) -> Option<Glyph> {
        let (w, h) = Glyph::cell(pen);
        match key {
            Key::Char(ch) => {
                let (x, y) = self.fit(pen);
                let g = Glyph { x, y, ch, pen };
                self.x = x + w;
                self.y = y;
                self.typed.push(g);
                Some(g)
            }
            Key::Enter => {
                self.x = if self.home_x + w <= CANVAS_W { self.home_x } else { 0 };
                self.y = if self.y + 2 * h <= CANVAS_H { self.y + h } else { 0 };
                None
            }
            Key::Backspace => {
                let g = self.typed.pop()?;
                self.x = g.x;
                self.y = g.y;
                Some(Glyph { pen: Pen { color: ERASER, width: g.pen.width }, ..g })
            }
        }
    }
}

/// Turns touch samples into line segments.
#[derive(Default)]
pub struct Stroke {
    last: Option<(u16, u16)>,
}

impl Stroke {
    /// Feed the current touch position in canvas units (None = lifted).
    pub fn update(&mut self, p: Option<(u16, u16)>, pen: Pen) -> Option<Line> {
        let prev = self.last;
        self.last = p;
        let (x1, y1) = p?;
        let (x0, y0) = prev.unwrap_or((x1, y1));
        Some(Line { x0, y0, x1, y1, pen })
    }

    pub fn end(&mut self) {
        self.last = None;
    }
}

/// Smallest rectangle containing both.
pub fn union(a: Option<Rectangle>, b: Rectangle) -> Option<Rectangle> {
    if b.is_zero_sized() {
        return a;
    }
    let Some(a) = a.filter(|a| !a.is_zero_sized()) else { return Some(b) };
    let (abr, bbr) = (a.bottom_right().unwrap(), b.bottom_right().unwrap());
    Some(Rectangle::with_corners(
        Point::new(a.top_left.x.min(b.top_left.x), a.top_left.y.min(b.top_left.y)),
        Point::new(abr.x.max(bbr.x), abr.y.max(bbr.y)),
    ))
}

// ---------------------------------------------------------------- toolbar

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Color(u8),
    Eraser,
    Width,
    Clear,
    Link,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tools {
    pub color: u8,
    pub eraser: bool,
    pub thick: bool,
}

impl Default for Tools {
    fn default() -> Self {
        Self { color: 0, eraser: false, thick: false }
    }
}

impl Tools {
    /// The pen for typed text: the current color (black while erasing),
    /// large for the thick pen.
    pub fn text_pen(&self) -> Pen {
        let color = if self.eraser { 0 } else { self.color };
        Pen { color, width: if self.thick { THICK } else { THIN } }
    }

    pub fn pen(&self) -> Pen {
        if self.eraser {
            Pen { color: ERASER, width: ERASER_WIDTH }
        } else {
            Pen { color: self.color, width: if self.thick { THICK } else { THIN } }
        }
    }

    /// Applies a toolbar tap. Returns true for Clear.
    pub fn press(&mut self, b: Button) -> bool {
        match b {
            Button::Color(c) => {
                self.color = c;
                self.eraser = false;
            }
            Button::Eraser => self.eraser = !self.eraser,
            Button::Width => {
                self.thick = !self.thick;
                self.eraser = false;
            }
            Button::Clear => return true,
            Button::Link => {}
        }
        false
    }
}

pub struct Toolbar {
    pub area: Rectangle,
    pub buttons: &'static [Button],
}

/// Tab5 held sideways (1280x720).
pub const TAB5_TOOLBAR: Toolbar = Toolbar {
    area: Rectangle::new(Point::new(0, 616), Size::new(1280, 104)),
    buttons: &[
        Button::Color(0),
        Button::Color(1),
        Button::Color(2),
        Button::Color(3),
        Button::Color(4),
        Button::Eraser,
        Button::Width,
        Button::Clear,
        Button::Link,
    ],
};

/// M5Paper in landscape (960x540); e-paper shows ink in black only.
pub const PAPER_TOOLBAR: Toolbar = Toolbar {
    area: Rectangle::new(Point::new(0, 464), Size::new(960, 76)),
    buttons: &[Button::Color(0), Button::Eraser, Button::Width, Button::Clear, Button::Link],
};

const BAR_BG: Rgb888 = Rgb888::new(230, 230, 230);
const FRAME: Rgb888 = Rgb888::new(0, 0, 0);
const DIM: Rgb888 = Rgb888::new(150, 150, 150);
const LINK_ON: Rgb888 = Rgb888::new(30, 170, 60);

impl Toolbar {
    fn cell(&self, i: usize) -> Rectangle {
        let n = self.buttons.len() as i32;
        let w = self.area.size.width as i32;
        let x0 = self.area.top_left.x + w * i as i32 / n;
        let x1 = self.area.top_left.x + w * (i as i32 + 1) / n;
        Rectangle::new(Point::new(x0, self.area.top_left.y), Size::new((x1 - x0) as u32, self.area.size.height))
    }

    pub fn hit(&self, p: Point) -> Option<Button> {
        (0..self.buttons.len()).find(|&i| self.cell(i).contains(p)).map(|i| self.buttons[i])
    }

    /// Draws the toolbar; `color` maps the RGB design colors to the panel's.
    pub fn draw<D, C>(&self, d: &mut D, tools: &Tools, link: Option<Board>, color: impl Fn(Rgb888) -> C)
    where
        D: DrawTarget<Color = C>,
        C: PixelColor,
    {
        let _ = self.area.into_styled(PrimitiveStyle::with_fill(color(BAR_BG))).draw(d);
        let _ = Rectangle::new(self.area.top_left - Point::new(0, 4), Size::new(self.area.size.width, 4))
            .into_styled(PrimitiveStyle::with_fill(color(if link.is_some() { LINK_ON } else { DIM })))
            .draw(d);
        let font = MonoTextStyle::new(&FONT_10X20, color(FRAME));
        let center = TextStyleBuilder::new().alignment(Alignment::Center).baseline(Baseline::Bottom).build();
        for (i, &b) in self.buttons.iter().enumerate() {
            let cell = self.cell(i);
            let icon_r = (cell.size.height as i32 - 34).min(cell.size.width as i32 - 16) / 2;
            let icon = cell.top_left + Point::new(cell.size.width as i32 / 2, 6 + icon_r);
            let label_at = cell.top_left + Point::new(cell.size.width as i32 / 2, cell.size.height as i32 - 4);
            let selected = match b {
                Button::Color(c) => !tools.eraser && tools.color == c,
                Button::Eraser => tools.eraser,
                _ => false,
            };
            let disc = |d: &mut D, r: i32, c: Rgb888| {
                let _ = Circle::with_center(icon, (r * 2).max(1) as u32)
                    .into_styled(PrimitiveStyle::with_fill(color(c)))
                    .draw(d);
            };
            let label = match b {
                Button::Color(c) => {
                    disc(d, icon_r, PALETTE[c as usize]);
                    ""
                }
                Button::Eraser => {
                    disc(d, icon_r, FRAME);
                    disc(d, icon_r - 3, PAPER);
                    "ERASE"
                }
                Button::Width => {
                    let r = if tools.thick { THICK } else { THIN } as i32 / 3;
                    disc(d, r.min(icon_r), PALETTE[if tools.eraser { 0 } else { tools.color as usize }]);
                    if tools.thick { "THICK" } else { "THIN" }
                }
                Button::Clear => {
                    let s = icon_r * 2 / 3;
                    let style = PrimitiveStyle::with_stroke(color(FRAME), 4);
                    let _ = EgLine::new(icon + Point::new(-s, -s), icon + Point::new(s, s)).into_styled(style).draw(d);
                    let _ = EgLine::new(icon + Point::new(-s, s), icon + Point::new(s, -s)).into_styled(style).draw(d);
                    "CLEAR"
                }
                Button::Link => {
                    disc(d, icon_r * 2 / 3, if link.is_some() { LINK_ON } else { DIM });
                    link.map_or("NO LINK", Board::name)
                }
            };
            let _ = Text::with_text_style(label, label_at, font, center).draw(d);
            if selected {
                let _ = cell
                    .offset(-4)
                    .into_styled(PrimitiveStyle::with_stroke(color(FRAME), 4))
                    .draw(d);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(x: u16) -> Line {
        Line { x0: x, y0: 2, x1: 3, y1: 4, pen: Pen { color: 1, width: THIN } }
    }

    fn roundtrip(m: Msg) -> Vec<Msg> {
        let mut bytes = Vec::new();
        m.encode(&mut bytes);
        let mut d = Decoder::default();
        let mut out = Vec::new();
        d.feed(&bytes, |m| out.push(m));
        out
    }

    #[test]
    fn frames_roundtrip() {
        let g = Glyph { x: 100, y: 200, ch: b'A', pen: Pen { color: 2, width: THICK } };
        for m in [Msg::Hello { board: Board::Paper, session: 0xdeadbeef }, Msg::Line(line(1)), Msg::Clear, Msg::Glyph(g)] {
            assert_eq!(roundtrip(m), vec![m]);
        }
    }

    #[test]
    fn decoder_resyncs_after_garbage_and_corruption() {
        let mut bytes = vec![0x00, 0xA5, 0xff, 0x13];
        let mut bad = Vec::new();
        Msg::Line(line(7)).encode(&mut bad);
        bad[5] ^= 0x40;
        bytes.extend(&bad);
        Msg::Line(line(9)).encode(&mut bytes);
        Msg::Clear.encode(&mut bytes);
        let mut d = Decoder::default();
        let mut out = Vec::new();
        d.feed(&bytes, |m| out.push(m));
        assert_eq!(out, vec![Msg::Line(line(9)), Msg::Clear]);
        assert!(d.errors > 0);
    }

    #[test]
    fn decoder_finds_frame_inside_rejected_one() {
        // A stray 0xA5 starts a bogus frame that swallows the real one's start.
        let mut bytes = vec![0xA5, T_CLEAR, 0];
        Msg::Clear.encode(&mut bytes);
        let mut d = Decoder::default();
        let mut out = Vec::new();
        d.feed(&bytes, |m| out.push(m));
        assert_eq!(out, vec![Msg::Clear]);
    }

    fn hello(s: u32) -> Msg {
        Msg::Hello { board: Board::Tab5, session: s }
    }

    #[test]
    fn new_peer_gets_history() {
        let mut s = Session::new(Board::Paper, 1);
        assert_eq!(s.local(Mark::Line(line(1))), None);
        assert!(!s.is_up());
        let mut out = Vec::new();
        s.receive(hello(42), 0, &mut out);
        assert!(s.is_up());
        assert_eq!(out[0], Msg::Line(line(1)));
        assert!(matches!(out.last(), Some(Msg::Hello { .. })));
        // Live lines go straight out, repeated hellos send nothing.
        assert_eq!(s.local(Mark::Line(line(2))), Some(Msg::Line(line(2))));
        out.clear();
        s.receive(hello(42), 100, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn reconnect_sends_only_missed_lines_and_pending_clear() {
        let mut s = Session::new(Board::Paper, 1);
        let mut out = Vec::new();
        s.receive(hello(42), 0, &mut out);
        s.local(Mark::Line(line(1)));
        s.tick(5000);
        assert!(!s.is_up());
        s.local(Mark::Line(line(2)));
        out.clear();
        s.receive(hello(42), 5100, &mut out);
        assert_eq!(out[0], Msg::Line(line(2)));
        assert_eq!(out.len(), 2);

        s.tick(10_000);
        s.local_clear();
        s.local(Mark::Line(line(3)));
        out.clear();
        s.receive(hello(42), 10_100, &mut out);
        assert_eq!(&out[..2], &[Msg::Clear, Msg::Line(line(3))]);

        // The peer rebooted: everything again, no clear needed.
        out.clear();
        s.receive(hello(43), 10_200, &mut out);
        assert_eq!(out[0], Msg::Line(line(3)));
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn received_lines_are_kept_for_replay() {
        let mut a = Session::new(Board::Tab5, 1);
        let mut out = Vec::new();
        a.receive(hello(7), 0, &mut out);
        assert_eq!(a.receive(Msg::Line(line(5)), 10, &mut out), Some(Apply::Draw(Mark::Line(line(5)))));
        out.clear();
        a.receive(hello(8), 20, &mut out);
        assert_eq!(out[0], Msg::Line(line(5)));
        assert_eq!(a.receive(Msg::Clear, 30, &mut out), Some(Apply::Clear));
        assert!(a.history().is_empty());
    }

    #[test]
    fn own_echo_is_not_a_peer() {
        let mut s = Session::new(Board::Tab5, 9);
        let mut out = Vec::new();
        s.receive(Msg::Hello { board: Board::Tab5, session: 9 }, 0, &mut out);
        assert!(!s.is_up());
        assert!(out.is_empty());
    }

    #[test]
    fn heartbeat_and_timeout() {
        let mut s = Session::new(Board::Tab5, 1);
        assert!(s.tick(0).is_some());
        assert!(s.tick(100).is_none());
        assert!(s.tick(HELLO_EVERY_MS).is_some());
        let mut out = Vec::new();
        s.receive(hello(2), 600, &mut out);
        s.tick(600 + LINK_TIMEOUT_MS);
        assert!(s.is_up());
        s.tick(601 + LINK_TIMEOUT_MS);
        assert!(!s.is_up());
        assert_eq!(s.peer(), None);
    }

    #[test]
    fn views_share_the_canvas() {
        assert_eq!(TAB5_VIEW.size(), Size::new(1280, 612));
        assert_eq!(PAPER_VIEW.size(), Size::new(960, 459));
        assert!(TAB5_VIEW.size().height <= TAB5_TOOLBAR.area.top_left.y as u32 - 3);
        assert!(PAPER_VIEW.size().height <= PAPER_TOOLBAR.area.top_left.y as u32 - 4);
        let (x, y) = TAB5_VIEW.to_canvas(Point::new(1279, 611));
        assert!(x < CANVAS_W && y < CANVAS_H);
        assert_eq!(PAPER_VIEW.to_px(x, y), Point::new(959, 458));
    }

    #[test]
    fn stroke_segments() {
        let pen = Tools::default().pen();
        let mut s = Stroke::default();
        assert_eq!(s.update(Some((10, 10)), pen).map(|l| (l.x0, l.x1)), Some((10, 10)));
        assert_eq!(s.update(Some((20, 10)), pen).map(|l| (l.x0, l.x1)), Some((10, 20)));
        assert_eq!(s.update(None, pen), None);
        assert_eq!(s.update(Some((5, 5)), pen).map(|l| (l.x0, l.x1)), Some((5, 5)));
    }

    #[test]
    fn keyboard_strings() {
        assert_eq!(Key::parse(b"a\r\x08"), vec![Key::Char(b'a'), Key::Enter, Key::Backspace]);
        assert_eq!(Key::parse("あ".as_bytes()), vec![]);
    }

    #[test]
    fn typing_moves_wraps_and_backspaces() {
        let pen = Tools::default().text_pen();
        let (w, h) = Glyph::cell(pen);
        let mut c = TextCursor::default();
        c.place((1000, 500));
        let a = c.key(Key::Char(b'a'), pen).unwrap();
        let b = c.key(Key::Char(b'b'), pen).unwrap();
        assert_eq!((a.x, a.y, b.x, b.y), (1000, 500, 1000 + w, 500));
        assert_eq!(c.key(Key::Enter, pen), None);
        let n = c.key(Key::Char(b'c'), pen).unwrap();
        assert_eq!((n.x, n.y), (1000, 500 + h));
        // Backspace blanks the last cells in reverse, then stops.
        let e = c.key(Key::Backspace, pen).unwrap();
        assert_eq!((e.x, e.y, e.pen.color), (1000, 500 + h, ERASER));
        assert_eq!(c.key(Key::Backspace, pen).unwrap().x, 1000 + w);
        assert_eq!(c.key(Key::Backspace, pen).unwrap().x, 1000);
        assert_eq!(c.key(Key::Backspace, pen), None);
        // Running off the right edge continues under the home column.
        c.place((CANVAS_W - w - 1, 0));
        c.key(Key::Char(b'x'), pen);
        let wrapped = c.key(Key::Char(b'y'), pen).unwrap();
        assert_eq!((wrapped.x, wrapped.y), (CANVAS_W - w - 1, h));
        // Every glyph stays on the canvas.
        c.place((CANVAS_W - 1, CANVAS_H - 1));
        for _ in 0..500 {
            let g = c.key(Key::Char(b'z'), pen).unwrap();
            assert!(g.x + w <= CANVAS_W && g.y + h <= CANVAS_H);
        }
    }

    #[test]
    fn glyphs_replay_like_lines() {
        let mut s = Session::new(Board::Tab5, 1);
        let g = Glyph { x: 0, y: 0, ch: b'Q', pen: Pen { color: 0, width: THIN } };
        s.local(Mark::Glyph(g));
        let mut out = Vec::new();
        s.receive(Msg::Hello { board: Board::Paper, session: 5 }, 0, &mut out);
        assert_eq!(out[0], Msg::Glyph(g));
    }

    #[test]
    fn toolbar_hits() {
        let t = &TAB5_TOOLBAR;
        assert_eq!(t.hit(Point::new(5, 650)), Some(Button::Color(0)));
        assert_eq!(t.hit(Point::new(1275, 719)), Some(Button::Link));
        assert_eq!(t.hit(Point::new(300, 100)), None);
        let mut tools = Tools::default();
        tools.press(Button::Eraser);
        assert_eq!(tools.pen().color, ERASER);
        tools.press(Button::Color(2));
        assert_eq!(tools.pen(), Pen { color: 2, width: THIN });
        assert!(tools.press(Button::Clear));
    }
}
