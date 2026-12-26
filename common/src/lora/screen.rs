//! Range test screen (1280x720 or 720x1280, RGB565): black on white and
//! large, to be readable outdoors. `crate::turn` puts it onto the panel.

use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::Rectangle;
use u8g2_fonts::types::{FontColor, VerticalPosition};
use u8g2_fonts::{fonts, FontRenderer};

use super::chat::{Message, State};
use super::input::Input;
use super::link::Link;
use super::range::{hex, RECENT};

const MARGIN: i32 = 28;
/// Width of an ASCII character of the 16 px font; kanji are twice as wide.
const CELL: i32 = 8;
const STATUS_H: i32 = 80;
/// Messages and the input line: double-size text after a label.
const LINE_H: i32 = 40;
const LABEL_W: i32 = 8 * CELL * 2;
const INPUT_H: i32 = 2 * LINE_H + 16;

/// Where things go, as x, y, width, height.
struct Layout {
    width: i32,
    /// The big word.
    head: Area,
    /// Two by two numbers.
    numbers: Area,
    status: [Area; 2],
    /// The rest, down to the bottom.
    rest: i32,
}

type Area = (i32, i32, i32, i32);

impl Layout {
    /// With messages (`chat`), the big word and the numbers are smaller.
    fn new(size: Size, chat: bool) -> Self {
        let width = size.width as i32;
        if size.width > size.height {
            let (half, top) = (width / 2, if chat { 300 } else { 480 });
            let status = [0, half].map(|x| (x, top + 10, half, STATUS_H));
            Self { width, head: (0, 0, half, top), numbers: (half, 0, half, top), status, rest: top + 100 }
        } else {
            let (head, numbers) = if chat { (300, 310) } else { (440, 420) };
            let y = if chat { 615 } else { 850 };
            let status = [y, y + 90].map(|y| (0, y, width, STATUS_H));
            let numbers = (0, y - numbers, width, numbers);
            Self { width, head: (0, 0, width, head), numbers, status, rest: y + 190 }
        }
    }

    /// The narrowest these areas get, for checking that texts fit.
    #[cfg(test)]
    const NARROWEST: i32 = 640;
}

const BG: Rgb565 = Rgb565::WHITE;
const INK: Rgb565 = Rgb565::BLACK;
const INPUT_BG: Rgb565 = Rgb565::new(31, 62, 22);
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

/// Everything shown but the input line; redraw when it changes.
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
    messages: Vec<Message>,
    /// Whether the input line covers the bottom.
    input: bool,
}

impl View {
    pub fn new(usb: Usb, sd: Sd, link: &Link, input: &Input, now: u64) -> Self {
        let r = &link.range;
        let reply = r.last.and_then(|l| l.reply);
        let head = match (usb, r.last) {
            (Usb::Failed, _) => ("USB起動失敗".into(), 7, BAD),
            (Usb::Empty, _) => ("USB未接続".into(), 7, BAD),
            (Usb::Opening, _) => ("USB準備中".into(), 7, INK),
            (Usb::Other { .. }, _) => ("別のUSB機器".into(), 7, BAD),
            (Usb::Connected, None) => ("待機中".into(), 10, INK),
            (Usb::Connected, Some(_)) if reply.is_some() => ("OK".into(), 18, GOOD),
            (Usb::Connected, Some(l)) if l.busy => ("混雑".into(), 14, INK),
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
            messages: link.chat.messages().cloned().collect(),
            input: input.is_open(),
        }
    }

    pub fn draw<D: DrawTarget<Color = Rgb565> + OriginDimensions>(&self, d: &mut D) {
        let chat = self.input || !self.messages.is_empty();
        let layout = Layout::new(d.size(), chat);
        let bottom = d.size().height as i32;
        d.clear(BG).ok();
        let (head, scale, color) = &self.head;
        let scale = &if chat { (*scale).min(12) } else { *scale };
        fill(d, layout.head, *color);
        let (x, y, w, h) = layout.head;
        text(d, head, x + (w - cells(head) * CELL * scale) / 2, y + h * 2 / 5 - 8 * scale, *scale, BG);
        text(d, &self.under, x + MARGIN, y + h - 80, 3, BG);

        let recent = format!("直近{RECENT}回");
        let numbers = [("Tab5 dBm", &self.tab5), ("家 dBm", &self.home), (&recent, &self.rate), ("連続LOST", &self.lost)];
        let big = if chat { 5 } else { 7 };
        let (x, y, w, h) = layout.numbers;
        for (i, (label, value)) in (0..).zip(numbers) {
            let (x, y) = (x + i % 2 * w / 2 + MARGIN, y + if chat { 14 } else { 30 } + i / 2 * h / 2);
            text(d, label, x, y, 3, INK);
            text(d, value, x, y + if chat { 50 } else { 64 }, if cells(value) > 5 { 5 } else { big }, INK);
        }

        let (sd, sd_ok) = self.sd.label();
        status(d, layout.status[0], &sd, sd_ok);
        status(d, layout.status[1], &self.clock.0, self.clock.1);

        if !chat {
            if let Some((line, hex)) = &self.other {
                for (l, y) in [(line, layout.rest), (hex, layout.rest + 50)] {
                    text(d, &cut(l, layout.width, 2), MARGIN, y, 2, INK);
                }
            }
            return;
        }
        let mut bottom = bottom - if self.input { INPUT_H } else { 0 };
        if let (Some((line, _)), false) = (&self.other, self.input) {
            bottom -= LINE_H;
            text(d, &cut(line, layout.width, 2), MARGIN, bottom, 2, INK);
        }
        self.draw_messages(d, &layout, bottom);
    }

    /// The newest messages that fit above `bottom`.
    fn draw_messages<D: DrawTarget<Color = Rgb565>>(&self, d: &mut D, layout: &Layout, bottom: i32) {
        let mut space = (bottom - layout.rest) / LINE_H;
        let mut blocks: Vec<(&Message, Vec<String>)> = Vec::new();
        for m in self.messages.iter().rev() {
            let lines = wrap(&printable(m.text.as_bytes()), layout.width);
            space -= lines.len() as i32;
            if space < 0 {
                break;
            }
            blocks.push((m, lines));
        }
        let mut y = layout.rest;
        for (m, lines) in blocks.iter().rev() {
            let (label, color) = label(m.state);
            text(d, label, MARGIN, y, 2, color);
            for l in lines {
                text(d, l, MARGIN + LABEL_W, y, 2, INK);
                y += LINE_H;
            }
        }
    }
}

fn label(state: State) -> (&'static str, Rgb565) {
    match state {
        State::Received => ("家から", INK),
        State::Queued => ("待ち", INK),
        State::Sent => ("送信中", INK),
        State::Delivered => ("届いた", GOOD),
        State::Failed => ("失敗", BAD),
    }
}

/// The part of the screen with the input line.
pub fn input_area(size: Size) -> Rectangle {
    Rectangle::new(Point::new(0, size.height as i32 - INPUT_H), Size::new(size.width, INPUT_H as u32))
}

/// Draws the input line by itself, to keep up with typing.
pub fn draw_input<D: DrawTarget<Color = Rgb565> + OriginDimensions>(d: &mut D, input: &Input) {
    let area = input_area(d.size());
    let (width, y) = (area.size.width as i32, area.top_left.y);
    fill(d, (0, y, width, INPUT_H), INPUT_BG);
    fill(d, (0, y, width, 3), INK);
    text(d, if input.is_kana() { "かな" } else { "英数" }, MARGIN, y + 12, 2, INK);
    // The caret takes a cell of its own.
    let lines = wrap(&format!("{} ", input.shown()), width);
    let hidden = lines.len().saturating_sub(2);
    let mut end = (MARGIN + LABEL_W, y + 12);
    for (i, l) in (0..).zip(&lines[hidden..]) {
        end = (MARGIN + LABEL_W + (cells(l) - 1) * CELL * 2, y + 12 + i * LINE_H);
        text(d, l, MARGIN + LABEL_W, end.1, 2, INK);
    }
    fill(d, (end.0, end.1, 4, 32), INK);
}

/// A status line; one that needs attention is white on red.
fn status<D: DrawTarget<Color = Rgb565>>(d: &mut D, area: Area, s: &str, good: bool) {
    if !good {
        fill(d, area, BAD);
    }
    text(d, s, area.0 + MARGIN, area.1 + 16, 3, if good { INK } else { BG });
}

fn fill<D: DrawTarget<Color = Rgb565>>(d: &mut D, (x, y, w, h): Area, color: Rgb565) {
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

/// As much of `s` as fits on a line across a screen of this width.
fn cut(s: &str, width: i32, scale: i32) -> String {
    let mut left = (width - 2 * MARGIN) / (CELL * scale);
    let fits = |c: &char| {
        left -= if c.is_ascii() { 1 } else { 2 };
        left >= 0
    };
    s.chars().take_while(fits).collect()
}

/// Double-size lines beside a label.
fn wrap(s: &str, width: i32) -> Vec<String> {
    let max = (width - 2 * MARGIN - LABEL_W) / (CELL * 2);
    let mut lines = vec![String::new()];
    for c in s.chars() {
        let one = c.to_string();
        if lines.last().is_some_and(|l| cells(l) + cells(&one) > max) {
            lines.push(String::new());
        }
        if let Some(l) = lines.last_mut() {
            l.push(c);
        }
    }
    lines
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

impl<D: DrawTarget<Color = Rgb565>> Dimensions for Scaled<'_, D> {
    fn bounding_box(&self) -> Rectangle {
        let all = self.d.bounding_box();
        Rectangle::new((all.top_left - self.origin) / self.scale, all.size / self.scale as u32)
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
    fn answered() -> Link {
        let mut link = Link::new(3, 1, 0);
        let r = &mut link.range;
        r.ping(0, true);
        r.ping(1000, true);
        let pong = Packet { kind: Kind::Pong, from: 1, to: 3, seq: 1, unix: 1_798_254_000, home_rssi: Some(-93), home_count: 1 };
        r.receive(Rx::Packet(pong, Some(-101)), 1500);
        link
    }

    fn view(usb: Usb, sd: Sd, link: &Link, now: u64) -> View {
        View::new(usb, sd, link, &Input::default(), now)
    }

    /// A blank screen that only knows what was drawn outside it or `area`.
    struct Checked {
        size: Size,
        area: Rectangle,
        ink: usize,
    }

    impl OriginDimensions for Checked {
        fn size(&self) -> Size {
            self.size
        }
    }

    impl DrawTarget for Checked {
        type Color = Rgb565;
        type Error = core::convert::Infallible;

        fn draw_iter<I: IntoIterator<Item = Pixel<Rgb565>>>(&mut self, pixels: I) -> Result<(), Self::Error> {
            for Pixel(p, c) in pixels {
                assert!(self.area.contains(p), "{p} is outside {:?}", self.area);
                self.ink += (c == INK) as usize;
            }
            Ok(())
        }
    }

    /// No text may be missing glyphs or run off the screen.
    #[test]
    fn labels_have_glyphs_and_fit() {
        let mut waiting = Link::new(3, 1, 0);
        waiting.range.receive(Rx::Raw(b"x\xC7".to_vec()), 0);
        let mut guessed = Link::new(3, 1, 0);
        guessed.range.clock.set_from_rtc(1_798_254_000, 0);
        for r in [&waiting, &guessed, &answered()] {
            for (usb, sd) in ALL_USB.iter().flat_map(|u| ALL_SD.map(|s| (*u, s))) {
                let v = view(usb, sd, r, 0);
                assert!(cells(&v.head.0) * CELL * v.head.1 <= Layout::NARROWEST, "{}", v.head.0);
                for (s, scale) in [(&v.head.0, 0), (&v.under, 3), (&v.sd.label().0, 3), (&v.clock.0, 3)] {
                    assert_eq!(&printable(s.as_bytes()), s);
                    assert!(MARGIN + cells(s) * CELL * scale <= Layout::NARROWEST, "{s}");
                }
            }
        }
        let states = [State::Received, State::Queued, State::Sent, State::Delivered, State::Failed];
        for s in states.map(|s| label(s).0) {
            assert!(cells(s) < 8);
            assert_eq!(printable(s.as_bytes()), s);
        }
        for s in ["家 dBm", "直近", "回", "連続LOST", "他の受信", "かな英数ーっ、。ゃゅょぁぃぅぇぉ"] {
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
        assert_eq!(cut(&"a".repeat(80), 1280, 2), "a".repeat(76));
        assert_eq!(cut(&"家".repeat(80), 1280, 2), "家".repeat(38));
        assert_eq!(cut("家", 720, 2), "家");
    }

    #[test]
    fn shows_the_last_ping() {
        let sd = Sd::Logging { rows: 1 };
        let mut r = answered();
        let v = view(Usb::Connected, sd, &r, 1500);
        assert_eq!((v.head.0.as_str(), v.tab5.as_str(), v.home.as_str()), ("OK", "-101", "-93"));
        assert_eq!((v.rate.as_str(), v.clock.0.as_str()), ("1/1", "時計 12:00 同期済み"));
        r.range.ping(6000, true);
        r.range.timeout(8000);
        assert_eq!(view(Usb::Connected, sd, &r, 8000).head.0, "LOST");
        r.range.settle(false);
        let v = view(Usb::Connected, sd, &r, 8000);
        assert_eq!((v.head.0.as_str(), v.tab5.as_str(), v.home.as_str()), ("LOST", "--", "--"));
        assert_eq!((v.rate.as_str(), v.lost.as_str()), ("1/2", "1"));
        assert_eq!(view(Usb::Empty, sd, &r, 8000).head.0, "USB未接続");
        // Nothing to redraw until something changes.
        assert_eq!(v, view(Usb::Connected, sd, &r, 9000));
        r.range.ping(11_000, true);
        r.range.timeout(13_000);
        r.range.settle(true);
        let v = view(Usb::Connected, sd, &r, 13_000);
        assert_eq!((v.head.0.as_str(), v.rate.as_str(), v.lost.as_str()), ("混雑", "1/2", "1"));
        assert!(cells(&v.head.0) * CELL * v.head.1 <= Layout::NARROWEST);
        assert_eq!(printable(v.head.0.as_bytes()), v.head.0);
    }

    fn typed(s: &str) -> Input {
        let mut input = Input::default();
        for c in s.chars() {
            input.key(super::super::input::Key::Char(c));
        }
        input
    }

    /// Everything stays on the screen, and the input line in its place.
    #[test]
    fn messages_and_input_fit() {
        let mut link = answered();
        for i in 0..12 {
            link.say(if i % 2 == 0 { "あ".repeat(40) } else { "x".repeat(120) }, 0);
        }
        for size in [Size::new(1280, 720), Size::new(720, 1280)] {
            let all = Rectangle::new(Point::zero(), size);
            for input in [Input::default(), typed("hello")] {
                let mut d = Checked { size, area: all, ink: 0 };
                View::new(Usb::Connected, Sd::Missing, &link, &input, 0).draw(&mut d);
                assert!(d.ink > 0);
            }
            for s in ["a", &"x".repeat(120)] {
                let mut d = Checked { size, area: input_area(size), ink: 0 };
                draw_input(&mut d, &typed(s));
                assert!(d.ink > 0);
            }
        }
    }

    #[test]
    fn typing_changes_only_the_input_line() {
        let link = answered();
        let v = |s: &str| View::new(Usb::Connected, Sd::Missing, &link, &typed(s), 0);
        assert!(v("a") == v("ab") && v("") != v("a"));
    }

    #[test]
    fn wraps_by_width() {
        assert_eq!(wrap(&"a".repeat(70), 1280), ["a".repeat(68), "aa".into()]);
        assert_eq!(wrap(&"家".repeat(40), 1280).len(), 2);
        assert_eq!(wrap("", 1280), [""]);
    }
}
