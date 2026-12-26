//! Range test screen (720x1280 portrait, RGB565): black on white and large,
//! to be readable outdoors.

use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::Rectangle;
use u8g2_fonts::types::{FontColor, VerticalPosition};
use u8g2_fonts::{fonts, FontRenderer};

use super::frame::Kind;
use super::range::{hex, Range};

pub const WIDTH: i32 = 720;
pub const HEIGHT: i32 = 1280;

const MARGIN: i32 = 28;
/// Width of an ASCII character of the 16 px font; kanji are twice as wide.
const CELL: i32 = 8;
const RIGHT: i32 = WIDTH / 2 + MARGIN;
const MAX_HEX_LINES: usize = 10;

const BG: Rgb565 = Rgb565::WHITE;
const INK: Rgb565 = Rgb565::BLACK;
const DIM: Rgb565 = Rgb565::new(12, 24, 12);
const GOOD: Rgb565 = Rgb565::new(0, 32, 6);
const WAIT: Rgb565 = Rgb565::new(24, 26, 0);
const BAD: Rgb565 = Rgb565::new(24, 0, 0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Usb {
    /// The USB host could not be started.
    Failed,
    Empty,
    /// The dongle was seen but isn't ready.
    Opening,
    /// Some other device.
    Other { vid: u16, pid: u16 },
    Connected,
}

impl Usb {
    fn label(&self) -> (String, Rgb565) {
        match self {
            Usb::Failed => ("USB: 起動できません".into(), BAD),
            Usb::Empty => ("USB: 未接続".into(), WAIT),
            Usb::Opening => ("USB: 準備中".into(), WAIT),
            Usb::Other { vid, pid } => (format!("USB: 別の機器 {vid:04x}:{pid:04x}"), BAD),
            Usb::Connected => ("USB: 接続中".into(), GOOD),
        }
    }
}

/// Everything shown, as text; redraw when it changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    usb: Usb,
    received: String,
    rssi: String,
    pings: String,
    title: String,
    detail: String,
    text: String,
    hex: String,
}

impl View {
    pub fn new(usb: Usb, r: &Range, now: u64) -> Self {
        let pings = format!("PING送信 {}  PONG受信 {}", r.sent, r.pongs);
        let received = r.received.to_string();
        let Some(l) = &r.last else {
            let none = String::new;
            let title = "まだ受信していません".into();
            return Self { usb, received, rssi: "--".into(), pings, title, detail: none(), text: none(), hex: none() };
        };
        let name = match l.packet {
            Some(p) if p.kind == Kind::Pong => format!("PONG {}", p.seq),
            Some(p) => format!("PING {}", p.seq),
            None => format!("データ {}バイト", l.payload.len()),
        };
        let home = l.packet.filter(|p| p.kind == Kind::Pong).and_then(|p| p.home_rssi);
        Self {
            usb,
            received,
            rssi: l.rssi.map_or("--".into(), |d| d.to_string()),
            pings,
            title: format!("{name}  {}", age(now.saturating_sub(l.at_ms) / 1000)),
            detail: home.map_or(String::new(), |d| format!("家での受信 {d} dBm")),
            // Only other programs' data is meant to be read.
            text: if l.packet.is_none() { printable(&l.payload) } else { String::new() },
            hex: hex(&l.payload),
        }
    }

    pub fn draw<D: DrawTarget<Color = Rgb565>>(&self, d: &mut D) {
        d.clear(BG).ok();
        text(d, "LoRa 受信テスト", MARGIN, 24, 2, DIM);

        let (usb, color) = self.usb.label();
        d.fill_solid(&Rectangle::new(Point::new(0, 80), Size::new(WIDTH as u32, 130)), color).ok();
        text(d, &usb, MARGIN, 116, if cells(&usb) > 20 { 3 } else { 4 }, BG);

        text(d, "受信", MARGIN, 244, 3, DIM);
        text(d, &self.received, MARGIN, 310, if self.received.len() > 6 { 4 } else { 6 }, INK);
        text(d, "RSSI dBm", RIGHT, 244, 3, DIM);
        text(d, &self.rssi, RIGHT, 310, 6, INK);
        text(d, &self.pings, MARGIN, 440, 2, DIM);

        d.fill_solid(&Rectangle::new(Point::new(0, 500), Size::new(WIDTH as u32, 4)), DIM).ok();
        text(d, &self.title, MARGIN, 530, 3, INK);
        let mut y = 600;
        for line in wrap(&self.detail, 3).iter().chain(wrap(&self.text, 3).iter().take(3)) {
            text(d, line, MARGIN, y, 3, INK);
            y += 60;
        }
        y += 10;
        let lines = wrap_hex(&self.hex);
        for (i, line) in lines.iter().take(MAX_HEX_LINES).enumerate() {
            let more = i + 1 == MAX_HEX_LINES && lines.len() > MAX_HEX_LINES;
            text(d, if more { "..." } else { line }, MARGIN, y, 2, DIM);
            y += 42;
        }
    }
}

fn age(s: u64) -> String {
    match s {
        0..=59 => format!("{s}秒前"),
        60..=3599 => format!("{}分前", s / 60),
        _ => format!("{}時間前", s / 3600),
    }
}

fn font() -> FontRenderer {
    FontRenderer::new::<fonts::u8g2_font_b16_t_japanese3>()
}

/// Received bytes as text the font can draw.
fn printable(bytes: &[u8]) -> String {
    let font = font();
    let known = |c: char| font.get_rendered_dimensions(c, Point::zero(), VerticalPosition::Top).is_ok();
    String::from_utf8_lossy(bytes).chars().map(|c| if !c.is_control() && known(c) { c } else { '.' }).collect()
}

fn cells(s: &str) -> i32 {
    s.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum()
}

fn wrap(s: &str, scale: i32) -> Vec<String> {
    let max = (WIDTH - 2 * MARGIN) / (CELL * scale);
    let mut lines: Vec<String> = Vec::new();
    for c in s.chars() {
        match lines.last_mut() {
            Some(l) if cells(l) + cells(c.encode_utf8(&mut [0; 4])) <= max => l.push(c),
            _ => lines.push(c.into()),
        }
    }
    lines
}

/// Eight bytes per line, so positions are easy to count.
fn wrap_hex(s: &str) -> Vec<String> {
    let bytes: Vec<&str> = s.split(' ').collect();
    bytes.chunks(8).map(|c| c.join(" ")).collect()
}

/// The 16 px font with every pixel drawn as a `scale`² square.
fn text<D: DrawTarget<Color = Rgb565>>(d: &mut D, s: &str, x: i32, y: i32, scale: i32, color: Rgb565) {
    let mut scaled = Scaled { d, origin: Point::new(x, y), scale };
    font().render(s, Point::zero(), VerticalPosition::Top, FontColor::Transparent(color), &mut scaled).ok();
}

struct Scaled<'a, D> {
    d: &'a mut D,
    origin: Point,
    scale: i32,
}

impl<D: DrawTarget<Color = Rgb565>> OriginDimensions for Scaled<'_, D> {
    fn size(&self) -> Size {
        Size::new((WIDTH / self.scale) as u32, (HEIGHT / self.scale) as u32)
    }
}

impl<D: DrawTarget<Color = Rgb565>> DrawTarget for Scaled<'_, D> {
    type Color = Rgb565;
    type Error = D::Error;

    fn draw_iter<I: IntoIterator<Item = Pixel<Rgb565>>>(&mut self, pixels: I) -> Result<(), D::Error> {
        let square = Size::new_equal(self.scale as u32);
        for Pixel(p, c) in pixels {
            self.d.fill_solid(&Rectangle::new(self.origin + p * self.scale, square), c)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::frame::Rx;
    use super::*;

    #[test]
    fn labels_have_glyphs() {
        let mut r = Range::new(3, 1);
        r.receive(Rx::Raw(b"x\xC7".to_vec()), 0);
        let v = View::new(Usb::Empty, &r, 0);
        let all = [Usb::Failed, Usb::Empty, Usb::Opening, Usb::Other { vid: 1, pid: 2 }, Usb::Connected]
            .map(|u| u.label().0)
            .concat()
            + &v.pings
            + &v.title
            + "LoRa 受信テストまだ受信していませんRSSI dBm家での受信分前時間前";
        assert_eq!(printable(all.as_bytes()), all);
    }

    #[test]
    fn unprintable_bytes_become_dots() {
        assert_eq!(printable(b"A\x00\nB"), "A..B");
        assert_eq!(printable("家".as_bytes()), "家");
    }

    #[test]
    fn wraps_by_width() {
        assert_eq!(wrap(&"a".repeat(28), 3), ["a".repeat(27), "a".into()]);
        assert_eq!(wrap(&"家".repeat(14), 3).len(), 2);
        assert!(wrap("", 3).is_empty());
    }

    #[test]
    fn view_changes_once_a_second() {
        let mut r = Range::new(3, 1);
        r.receive(Rx::Raw(b"HELLO\xC7".to_vec()), 1000);
        let v = View::new(Usb::Connected, &r, 1000);
        assert_eq!((v.rssi.as_str(), v.text.as_str(), v.hex.as_str()), ("-57", "HELLO", "48 45 4c 4c 4f"));
        assert_eq!(v, View::new(Usb::Connected, &r, 1999));
        assert_ne!(v, View::new(Usb::Connected, &r, 2000));
    }
}
