//! Range test screen (720x1280 portrait, RGB565): black on white and large,
//! to be readable outdoors.

use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::Rectangle;
use u8g2_fonts::types::{FontColor, VerticalPosition};
use u8g2_fonts::{fonts, FontRenderer};

use super::range::{hex, Range, RECENT};

pub const WIDTH: i32 = 720;
pub const HEIGHT: i32 = 1280;

const MARGIN: i32 = 28;
/// Width of an ASCII character of the 16 px font; kanji are twice as wide.
const CELL: i32 = 8;
const RIGHT: i32 = WIDTH / 2 + MARGIN;

const BG: Rgb565 = Rgb565::WHITE;
const INK: Rgb565 = Rgb565::BLACK;
const GOOD: Rgb565 = Rgb565::new(0, 28, 4);
const BAD: Rgb565 = Rgb565::new(22, 0, 0);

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sd {
    /// No card, or not a usable one.
    Missing,
    /// The last write failed.
    Failed,
    Logging { rows: u32 },
}

impl Sd {
    fn label(&self) -> (String, bool) {
        match self {
            Sd::Missing => ("SDなし 記録していません".into(), false),
            Sd::Failed => ("SD書き込みエラー".into(), false),
            Sd::Logging { rows } => (format!("SD 記録中 {rows}行"), true),
        }
    }
}

/// Everything shown; redraw when it changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    /// The big word, its size and its background.
    head: (String, i32, Rgb565),
    under: String,
    tab5: String,
    home: String,
    rate: String,
    lost: String,
    sd: Sd,
    clock: (String, bool),
    other: Option<(String, String)>,
}

impl View {
    pub fn new(usb: Usb, sd: Sd, r: &Range, now: u64) -> Self {
        let reply = r.last.and_then(|l| l.reply);
        let head = match (usb, r.last) {
            (Usb::Failed, _) => ("USB起動失敗".into(), 7, BAD),
            (Usb::Empty, _) => ("USB未接続".into(), 7, BAD),
            (Usb::Opening, _) => ("USB準備中".into(), 7, INK),
            (Usb::Other { .. }, _) => ("別のUSB機器".into(), 7, BAD),
            (Usb::Connected, None) => ("待機中".into(), 10, INK),
            (Usb::Connected, Some(_)) if reply.is_some() => ("OK".into(), 18, GOOD),
            (Usb::Connected, Some(_)) => ("LOST".into(), 18, BAD),
        };
        let under = match (usb, r.last) {
            (Usb::Other { vid, pid }, _) => format!("{vid:04x}:{pid:04x}"),
            (Usb::Connected, Some(l)) => {
                format!("PING {}{}", l.seq, reply.map_or(String::new(), |p| format!("  往復 {} ms", p.rtt_ms)))
            }
            (Usb::Connected, None) => "最初のPINGを送ります".into(),
            _ => "ドングルを確認".into(),
        };
        let dbm = |v: Option<i16>| v.map_or("--".into(), |v| v.to_string());
        let (ok, total) = r.delivery();
        // Japan time; minutes are enough to compare with a watch.
        let minutes = r.clock.unix_ms(now) / 60_000 + 9 * 60;
        let time = format!("{:02}:{:02}", minutes / 60 % 24, minutes % 60);
        let clock = match (r.clock.synced(), r.clock.is_set()) {
            (true, _) => (format!("時計 {time} 同期済み"), true),
            (false, true) => (format!("時計 {time} 未同期"), false),
            (false, false) => ("時計 未同期".into(), false),
        };
        Self {
            head,
            under,
            tab5: dbm(reply.and_then(|p| p.rssi_tab5)),
            home: dbm(reply.and_then(|p| p.rssi_home)),
            rate: if total == 0 { "--".into() } else { format!("{ok}/{total}") },
            lost: r.lost_in_a_row.to_string(),
            sd,
            clock,
            other: r.other.as_ref().map(|o| {
                let text = format!("他の受信 {} dBm {}", dbm(o.rssi), printable(&o.payload));
                (text, hex(&o.payload))
            }),
        }
    }

    pub fn draw<D: DrawTarget<Color = Rgb565>>(&self, d: &mut D) {
        d.clear(BG).ok();
        let (head, scale, color) = &self.head;
        fill(d, 0, 440, *color);
        let x = (WIDTH - cells(head) * CELL * scale) / 2;
        text(d, head, x, 180 - 8 * scale, *scale, BG);
        text(d, &self.under, MARGIN, 365, 3, BG);

        let mut pair = |y, left: (&str, &str), right: (&str, &str)| {
            for (x, (label, value)) in [(MARGIN, left), (RIGHT, right)] {
                text(d, label, x, y, 3, INK);
                text(d, value, x, y + 56, if cells(value) > 5 { 5 } else { 7 }, INK);
            }
        };
        pair(460, ("Tab5 dBm", &self.tab5), ("家 dBm", &self.home));
        pair(660, (&format!("直近{RECENT}回"), &self.rate), ("連続LOST", &self.lost));

        let (sd, sd_ok) = self.sd.label();
        status(d, 860, &sd, sd_ok);
        status(d, 950, &self.clock.0, self.clock.1);

        if let Some((line, hex)) = &self.other {
            for (i, l) in wrap(line, 2).iter().take(2).enumerate() {
                text(d, l, MARGIN, 1060 + i as i32 * 42, 2, INK);
            }
            for (i, l) in wrap_hex(hex).iter().take(2).enumerate() {
                text(d, l, MARGIN, 1160 + i as i32 * 42, 2, INK);
            }
        }
    }
}

/// A status line; one that needs attention is white on red.
fn status<D: DrawTarget<Color = Rgb565>>(d: &mut D, y: i32, s: &str, good: bool) {
    if !good {
        fill(d, y, 80, BAD);
    }
    text(d, s, MARGIN, y + 16, 3, if good { INK } else { BG });
}

fn fill<D: DrawTarget<Color = Rgb565>>(d: &mut D, y: i32, h: u32, color: Rgb565) {
    d.fill_solid(&Rectangle::new(Point::new(0, y), Size::new(WIDTH as u32, h)), color).ok();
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

/// Eight bytes per line, so positions are easy to count; the first two lines
/// hold a whole ping or pong.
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
    use super::super::frame::{Kind, Packet, Rx};
    use super::*;

    const ALL_USB: [Usb; 5] = [Usb::Failed, Usb::Empty, Usb::Opening, Usb::Other { vid: 1, pid: 2 }, Usb::Connected];
    const ALL_SD: [Sd; 3] = [Sd::Missing, Sd::Failed, Sd::Logging { rows: 1 }];

    /// A run with one answered ping.
    fn answered() -> Range {
        let mut r = Range::new(3, 1);
        r.ping(0, true);
        r.ping(1000, true);
        let pong = Packet { kind: Kind::Pong, from: 1, to: 3, seq: 1, unix: 1_798_254_000, home_rssi: Some(-93), home_count: 1 };
        r.receive(Rx::Packet(pong, Some(-101)), 1500);
        r
    }

    /// No text may be missing glyphs or run off the screen.
    #[test]
    fn labels_have_glyphs_and_fit() {
        let mut waiting = Range::new(3, 1);
        waiting.receive(Rx::Raw(b"x\xC7".to_vec()), 0);
        let mut guessed = Range::new(3, 1);
        guessed.clock.set_from_rtc(1_798_254_000, 0);
        for r in [&waiting, &guessed, &answered()] {
            for (usb, sd) in ALL_USB.iter().flat_map(|u| ALL_SD.map(|s| (*u, s))) {
                let v = View::new(usb, sd, r, 0);
                assert!(cells(&v.head.0) * CELL * v.head.1 <= WIDTH, "{}", v.head.0);
                for (s, scale) in [(&v.head.0, 0), (&v.under, 3), (&v.sd.label().0, 3), (&v.clock.0, 3)] {
                    assert_eq!(&printable(s.as_bytes()), s);
                    assert!(MARGIN + cells(s) * CELL * scale <= WIDTH, "{s}");
                }
            }
        }
        for s in ["家 dBm", "直近", "回", "連続LOST", "他の受信"] {
            assert_eq!(printable(s.as_bytes()), s);
        }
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
    fn shows_the_last_ping() {
        let sd = Sd::Logging { rows: 1 };
        let mut r = answered();
        let v = View::new(Usb::Connected, sd, &r, 1500);
        assert_eq!((v.head.0.as_str(), v.tab5.as_str(), v.home.as_str()), ("OK", "-101", "-93"));
        assert_eq!((v.rate.as_str(), v.clock.0.as_str()), ("1/1", "時計 12:00 同期済み"));
        r.ping(6000, true);
        r.timeout(8000);
        let v = View::new(Usb::Connected, sd, &r, 8000);
        assert_eq!((v.head.0.as_str(), v.tab5.as_str(), v.home.as_str()), ("LOST", "--", "--"));
        assert_eq!((v.rate.as_str(), v.lost.as_str()), ("1/2", "1"));
        assert_eq!(View::new(Usb::Empty, sd, &r, 8000).head.0, "USB未接続");
        // Nothing to redraw until something changes.
        assert_eq!(v, View::new(Usb::Connected, sd, &r, 9000));
    }
}
