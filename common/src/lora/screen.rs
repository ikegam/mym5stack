//! Range test screen (1280x720 landscape, RGB565): black on white and large,
//! to be readable outdoors. `crate::landscape` turns it onto the panel.

use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::Rectangle;
use u8g2_fonts::types::{FontColor, VerticalPosition};
use u8g2_fonts::{fonts, FontRenderer};

use super::range::{hex, Range, RECENT};

pub const WIDTH: i32 = 1280;
pub const HEIGHT: i32 = 720;

const MARGIN: i32 = 28;
/// Width of an ASCII character of the 16 px font; kanji are twice as wide.
const CELL: i32 = 8;
/// The big word is on the left half, the numbers are on the right.
const HALF: i32 = WIDTH / 2;
/// Height of the big word and the numbers beside it.
const TOP: i32 = 480;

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
        fill(d, 0, 0, HALF, TOP, *color);
        let x = (HALF - cells(head) * CELL * scale) / 2;
        text(d, head, x, 200 - 8 * scale, *scale, BG);
        text(d, &self.under, MARGIN, 400, 3, BG);

        let recent = format!("直近{RECENT}回");
        let numbers = [("Tab5 dBm", &self.tab5), ("家 dBm", &self.home), (&recent, &self.rate), ("連続LOST", &self.lost)];
        for (i, (label, value)) in numbers.into_iter().enumerate() {
            let i = i as i32;
            let (x, y) = (HALF + i % 2 * HALF / 2 + MARGIN, 30 + i / 2 * TOP / 2);
            text(d, label, x, y, 3, INK);
            text(d, value, x, y + 64, if cells(value) > 5 { 5 } else { 7 }, INK);
        }

        let (sd, sd_ok) = self.sd.label();
        status(d, 0, &sd, sd_ok);
        status(d, HALF, &self.clock.0, self.clock.1);

        if let Some((line, hex)) = &self.other {
            for (l, y) in [(line, 600), (hex, 650)] {
                text(d, &cut(l, 2), MARGIN, y, 2, INK);
            }
        }
    }
}

/// A status line; one that needs attention is white on red.
fn status<D: DrawTarget<Color = Rgb565>>(d: &mut D, x: i32, s: &str, good: bool) {
    let y = TOP + 10;
    if !good {
        fill(d, x, y, HALF, 80, BAD);
    }
    text(d, s, x + MARGIN, y + 16, 3, if good { INK } else { BG });
}

fn fill<D: DrawTarget<Color = Rgb565>>(d: &mut D, x: i32, y: i32, w: i32, h: i32, color: Rgb565) {
    d.fill_solid(&Rectangle::new(Point::new(x, y), Size::new(w as u32, h as u32)), color).ok();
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

/// As much of `s` as fits on a line.
fn cut(s: &str, scale: i32) -> String {
    let mut left = (WIDTH - 2 * MARGIN) / (CELL * scale);
    let fits = |c: &char| {
        left -= if c.is_ascii() { 1 } else { 2 };
        left >= 0
    };
    s.chars().take_while(fits).collect()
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
                assert!(cells(&v.head.0) * CELL * v.head.1 <= HALF, "{}", v.head.0);
                for (s, scale) in [(&v.head.0, 0), (&v.under, 3), (&v.sd.label().0, 3), (&v.clock.0, 3)] {
                    assert_eq!(&printable(s.as_bytes()), s);
                    assert!(MARGIN + cells(s) * CELL * scale <= HALF, "{s}");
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
    fn cuts_by_width() {
        assert_eq!(cut(&"a".repeat(80), 2), "a".repeat(76));
        assert_eq!(cut(&"家".repeat(80), 2), "家".repeat(38));
        assert_eq!(cut("家", 2), "家");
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
