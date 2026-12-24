//! News app screens for the M5Paper held upright (540x960, 16 gray levels): a paged list
//! of headlines, one article's summary, and a QR code of its address.

use embedded_graphics::pixelcolor::{BinaryColor, Gray4, GrayColor};
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::Rectangle;
use qrcodegen::{QrCode, QrCodeEcc};
use u8g2_fonts::types::{FontColor, VerticalPosition};
use u8g2_fonts::{fonts, FontRenderer};

use crate::rss::{short_date, Feed, Item};
use crate::ui::{HEIGHT, WIDTH};

// The LAN monitor's landscape screen, turned upright.
const W: i32 = HEIGHT as i32;
const H: i32 = WIDTH as i32;
const MARGIN: i32 = 14;
const HEADER_H: i32 = 76;
/// Headlines per list page.
pub const ROWS: usize = 6;
const ROW_H: i32 = (H - HEADER_H) / ROWS as i32;
const GRAY: Gray4 = Gray4::new(6);
const LINE_GRAY: Gray4 = Gray4::new(10);

/// Text size in halves of the 16 px font.
#[derive(Clone, Copy)]
struct Scale(i32);
const BODY: Scale = Scale(3); // 24 px
const TITLE: Scale = Scale(4); // 32 px

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    Tap(i32, i32),
    /// Side wheel: -1 = up, +1 = down.
    Wheel(i32),
    WheelPush,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    Redraw,
    /// Fetch the feed now.
    Reload,
}

/// What is on the screen.
#[derive(Default)]
pub struct News {
    feed: Feed,
    /// First visible headline (a multiple of `ROWS`), or the open article.
    index: usize,
    open: bool,
    /// The open article shows its QR code instead of the summary.
    qr: bool,
    /// Shown in the header instead of the update time.
    notice: Option<String>,
}

impl News {
    /// Take a freshly fetched feed. Returns whether the screen changes.
    pub fn set_feed(&mut self, feed: Feed) -> bool {
        if self.open {
            // Stay on the article being read; keep the old feed if it is gone.
            let link = &self.feed.items[self.index].link;
            let Some(i) = feed.items.iter().position(|i| i.link == *link) else { return false };
            let changed = feed.items[i] != self.feed.items[self.index] || self.notice.is_some();
            self.index = i;
            self.feed = feed;
            self.notice = None;
            return changed;
        }
        let changed = feed != self.feed || self.notice.is_some();
        self.feed = feed;
        self.notice = None;
        self.index = self.index.min(self.feed.items.len().saturating_sub(1) / ROWS * ROWS);
        changed
    }

    /// Show `text` in the header until the next feed. Returns whether the
    /// screen changes.
    pub fn set_notice(&mut self, text: &str) -> bool {
        let changed = self.notice.as_deref() != Some(text);
        self.notice = Some(text.into());
        changed
    }

    pub fn input(&mut self, input: Input) -> Action {
        let n = self.feed.items.len();
        let step = if self.open { 1 } else { ROWS };
        match input {
            Input::Wheel(dir) => {
                let next = self.index as i32 + dir * step as i32;
                if next < 0 || next as usize >= n {
                    return Action::None;
                }
                self.index = next as usize;
                self.qr = false;
            }
            Input::WheelPush if self.open => {
                if self.feed.items[self.index].link.is_empty() {
                    return Action::None;
                }
                self.qr = !self.qr;
            }
            Input::Tap(..) if self.qr => self.qr = false,
            Input::Tap(..) if self.open => {
                self.open = false;
                self.index = self.index / ROWS * ROWS;
            }
            Input::WheelPush => return Action::Reload,
            Input::Tap(_, y) => {
                let i = self.index + ((y - HEADER_H) / ROW_H) as usize;
                if y < HEADER_H || y >= HEADER_H + ROWS as i32 * ROW_H || i >= n {
                    return Action::None;
                }
                self.index = i;
                self.open = true;
            }
        }
        Action::Redraw
    }

    pub fn draw<D: DrawTarget<Color = Gray4>>(&self, d: &mut D, battery: Option<u8>) -> Result<(), D::Error> {
        d.clear(Gray4::WHITE)?;
        self.draw_header(d, battery)?;
        if self.feed.items.is_empty() {
            let s = if self.notice.is_some() { "記事がありません" } else { "読み込み中です" };
            return text(d, s, Point::new((W - width(s, TITLE)) / 2, H / 2), TITLE, Gray4::BLACK);
        }
        if self.qr {
            draw_qr(d, &self.feed.items[self.index])
        } else if self.open {
            draw_article(d, &self.feed.items[self.index])
        } else {
            self.draw_list(d)
        }
    }

    fn draw_header<D: DrawTarget<Color = Gray4>>(&self, d: &mut D, battery: Option<u8>) -> Result<(), D::Error> {
        d.fill_solid(&Rectangle::new(Point::zero(), Size::new(W as u32, HEADER_H as u32)), Gray4::BLACK)?;
        let mut line = |y: i32, left: &str, right: &str| {
            let x = W - MARGIN - width(right, BODY);
            text(d, right, Point::new(x, y), BODY, Gray4::WHITE)?;
            let left = wrap(left, x - 2 * MARGIN, BODY, 1);
            text(d, left.first().map_or("", String::as_str), Point::new(MARGIN, y), BODY, Gray4::WHITE)
        };
        let n = self.feed.items.len();
        let page = match (n, self.open) {
            (0, _) => String::new(),
            (_, true) => format!("{}/{n}", self.index + 1),
            (_, false) => format!("{}/{}", self.index / ROWS + 1, n.div_ceil(ROWS)),
        };
        line(8, &self.feed.title, &page)?;
        let status = match &self.notice {
            Some(n) => n.clone(),
            None => short_date(&self.feed.date).map_or(String::new(), |t| format!("{t} 更新")),
        };
        line(40, &status, &battery.map_or(String::new(), |b| format!("電池{b}%")))
    }

    fn draw_list<D: DrawTarget<Color = Gray4>>(&self, d: &mut D) -> Result<(), D::Error> {
        for (row, item) in self.feed.items[self.index..].iter().take(ROWS).enumerate() {
            let top = HEADER_H + row as i32 * ROW_H;
            if row > 0 {
                d.fill_solid(&Rectangle::new(Point::new(MARGIN, top), Size::new((W - 2 * MARGIN) as u32, 1)), LINE_GRAY)?;
            }
            if let Some(date) = short_date(&item.date) {
                text(d, &date, Point::new(MARGIN, top + 4), BODY, GRAY)?;
            }
            for (i, line) in wrap(&item.title, W - 2 * MARGIN, TITLE, 3).iter().enumerate() {
                text(d, line, Point::new(MARGIN, top + 32 + i as i32 * 37), TITLE, Gray4::BLACK)?;
            }
        }
        Ok(())
    }
}

fn draw_article<D: DrawTarget<Color = Gray4>>(d: &mut D, item: &Item) -> Result<(), D::Error> {
    const BODY_LINE: i32 = 36;
    let max = W - 2 * MARGIN;
    let mut y = HEADER_H + 20;
    for line in wrap(&item.title, max, TITLE, 6) {
        text(d, &line, Point::new(MARGIN, y), TITLE, Gray4::BLACK)?;
        y += 42;
    }
    if let Some(date) = short_date(&item.date) {
        text(d, &date, Point::new(MARGIN, y + 4), BODY, GRAY)?;
    }
    y += 40;
    d.fill_solid(&Rectangle::new(Point::new(MARGIN, y), Size::new(max as u32, 1)), LINE_GRAY)?;
    y += 14;
    let lines = ((H - y) / BODY_LINE).max(0) as usize;
    for line in wrap(&item.description, max, BODY, lines) {
        text(d, &line, Point::new(MARGIN, y), BODY, Gray4::BLACK)?;
        y += BODY_LINE;
    }
    Ok(())
}

fn draw_qr<D: DrawTarget<Color = Gray4>>(d: &mut D, item: &Item) -> Result<(), D::Error> {
    let max = W - 2 * MARGIN;
    for (i, line) in wrap(&item.title, max, TITLE, 4).iter().enumerate() {
        text(d, line, Point::new(MARGIN, HEADER_H + 20 + i as i32 * 42), TITLE, Gray4::BLACK)?;
    }
    let top = HEADER_H + 220;
    let Ok(qr) = QrCode::encode_text(&item.link, QrCodeEcc::Medium) else {
        return text(d, "URL が長すぎます", Point::new(MARGIN, top), BODY, Gray4::BLACK);
    };
    // Four modules of white are required on each side.
    let module = W / (qr.size() + 8);
    let left = (W - qr.size() * module) / 2;
    for y in 0..qr.size() {
        for x in (0..qr.size()).filter(|&x| qr.get_module(x, y)) {
            let at = Point::new(left + x * module, top + y * module);
            d.fill_solid(&Rectangle::new(at, Size::new(module as u32, module as u32)), Gray4::BLACK)?;
        }
    }
    let y = top + (qr.size() + 4) * module;
    for (i, line) in wrap(&item.link, max, BODY, 3).iter().enumerate() {
        text(d, line, Point::new(MARGIN, y + i as i32 * 32), BODY, GRAY)?;
    }
    Ok(())
}

fn font() -> FontRenderer {
    FontRenderer::new::<fonts::u8g2_font_b16_t_japanese3>()
}

/// Unscaled advance of `c`, None if the font lacks it.
fn advance(font: &FontRenderer, c: char) -> Option<i32> {
    font.get_rendered_dimensions(c, Point::zero(), VerticalPosition::Top).ok().map(|r| r.advance.x)
}

/// Replace characters the font lacks with lookalikes, or 〓.
fn printable(font: &FontRenderer, c: char) -> char {
    if advance(font, c).is_some() {
        return c;
    }
    match c {
        '“' => '〝',
        '”' => '〟',
        '‘' | '’' => '\'',
        '—' | '―' | '─' | '–' => '－',
        '…' | '‥' => '・',
        '剥' => '剝',
        '\u{a0}' => ' ',
        _ => '〓',
    }
}

fn width(s: &str, scale: Scale) -> i32 {
    let f = font();
    let w: i32 = s.chars().filter_map(|c| advance(&f, printable(&f, c))).sum();
    (w * scale.0 + 1) / 2
}

/// Must not start a line; hangs over the right margin instead.
fn hangs(c: char) -> bool {
    "、。，．".contains(c)
}

fn no_line_start(c: char) -> bool {
    hangs(c) || "）」』】］〕〉》”’！？：；・ー々ぁぃぅぇぉっゃゅょァィゥェォッャュョヶ％…‥)]!?:;,.%".contains(c)
}

fn no_line_end(c: char) -> bool {
    "（「『【［〔〈《“‘([".contains(c)
}

/// Whether a line may be broken between `a` and `b`.
fn can_break(a: char, b: char) -> bool {
    let word = |c: char| c.is_ascii_graphic();
    !(no_line_end(a) || no_line_start(b) || word(a) && word(b))
}

/// Split `s` into at most `max_lines` lines of `max` pixels. The last one
/// ends in "..." if the text goes on.
fn wrap(s: &str, max: i32, scale: Scale, max_lines: usize) -> Vec<String> {
    let f = font();
    let max = max * 2 / scale.0;
    let chars: Vec<(char, i32)> = s
        .chars()
        .map(|c| printable(&f, c))
        .map(|c| (c, advance(&f, c).unwrap_or(0)))
        .collect();
    let text = |r: &[(char, i32)]| r.iter().map(|c| c.0).collect::<String>().trim_end().to_string();
    let mut lines = Vec::new();
    let mut start = 0;
    while start < chars.len() && lines.len() < max_lines {
        let mut used = 0;
        let mut end = start;
        while end < chars.len() && used + chars[end].1 <= max {
            used += chars[end].1;
            end += 1;
        }
        if end < chars.len() && hangs(chars[end].0) {
            end += 1;
        }
        if end < chars.len() && lines.len() + 1 == max_lines {
            let dots = 3 * advance(&f, '.').unwrap_or(0);
            while end > start && used + dots > max {
                end -= 1;
                used -= chars[end].1;
            }
            lines.push(text(&chars[start..end]) + "...");
            break;
        }
        if end < chars.len() {
            // Back up to a legal break; a long unbroken run is cut anywhere.
            end = (start + 1..=end).rev().find(|&i| can_break(chars[i - 1].0, chars[i].0)).unwrap_or(end.max(start + 1));
        }
        lines.push(text(&chars[start..end]));
        start = end;
        while start < chars.len() && chars[start].0 == ' ' {
            start += 1;
        }
    }
    lines
}

/// One line of text in font pixels, to be scaled when copied to the screen.
struct Mask {
    width: i32,
    bits: Vec<bool>,
}

const MASK_H: i32 = 20;
/// The font's `Top` is that of Latin capitals; kanji and brackets rise above it.
const MASK_TOP: i32 = 3;

impl Mask {
    fn get(&self, x: i32, y: i32) -> bool {
        x < self.width && y < MASK_H && self.bits[(y * self.width + x) as usize]
    }
}

impl OriginDimensions for Mask {
    fn size(&self) -> Size {
        Size::new(self.width as u32, MASK_H as u32)
    }
}

impl DrawTarget for Mask {
    type Color = BinaryColor;
    type Error = core::convert::Infallible;

    fn draw_iter<I: IntoIterator<Item = Pixel<BinaryColor>>>(&mut self, pixels: I) -> Result<(), Self::Error> {
        for Pixel(p, c) in pixels {
            if p.x >= 0 && p.x < self.width && p.y >= 0 && p.y < MASK_H {
                self.bits[(p.y * self.width + p.x) as usize] = c.is_on();
            }
        }
        Ok(())
    }
}

/// Draw one line with its top left at `at`, on white (dark colors) or on
/// black (white). Uneven scales are smoothed with gray levels.
fn text<D: DrawTarget<Color = Gray4>>(d: &mut D, s: &str, at: Point, scale: Scale, color: Gray4) -> Result<(), D::Error> {
    let f = font();
    let s: String = s.chars().map(|c| printable(&f, c)).collect();
    let w = s.chars().filter_map(|c| advance(&f, c)).sum::<i32>() + 1;
    let mut mask = Mask { width: w, bits: vec![false; (w * MASK_H) as usize] };
    f.render(s.as_str(), Point::new(0, MASK_TOP), VerticalPosition::Top, FontColor::Transparent(BinaryColor::On), &mut mask).ok();

    let paper: i32 = if color == Gray4::WHITE { 0 } else { 15 };
    let ink = color.luma() as i32;
    // Four samples per screen pixel are exact for scales of n/2.
    let src = |dst: i32, k: i32| (4 * dst + k) / (2 * scale.0);
    let (dw, dh) = ((w * scale.0 + 1) / 2, MASK_H * scale.0 / 2);
    let pixels = (0..dh).flat_map(|y| (0..dw).map(move |x| (x, y))).filter_map(|(x, y)| {
        let n: i32 = [(1, 1), (3, 1), (1, 3), (3, 3)].iter().map(|&(i, j)| mask.get(src(x, i), src(y, j)) as i32).sum();
        (n > 0).then(|| Pixel(at + Point::new(x, y), Gray4::new((paper + (ink - paper) * n / 4) as u8)))
    });
    d.draw_iter(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fb::{Framebuffer, Portrait};

    fn feed(n: usize) -> Feed {
        let items = (0..n)
            .map(|i| Item { title: format!("記事{i}"), link: format!("https://example.com/{i}"), ..Default::default() })
            .collect();
        Feed { title: "見本".into(), date: "2026-12-25T04:11:02+09:00".into(), items }
    }

    #[test]
    fn navigates_pages_and_articles() {
        let mut n = News::default();
        assert_eq!(n.input(Input::Wheel(1)), Action::None);
        assert_eq!(n.input(Input::Tap(100, 100)), Action::None);
        assert!(n.set_feed(feed(8)));
        assert_eq!(n.input(Input::Wheel(1)), Action::Redraw);
        assert_eq!(n.input(Input::Wheel(1)), Action::None);
        assert_eq!(n.input(Input::Tap(100, HEADER_H + 2 * ROW_H)), Action::None); // empty row
        assert_eq!(n.input(Input::Tap(100, HEADER_H + ROW_H)), Action::Redraw);
        assert_eq!((n.open, n.index), (true, 7));
        assert_eq!(n.input(Input::Wheel(1)), Action::None);
        n.input(Input::Wheel(-1));
        n.input(Input::Wheel(-1));
        assert_eq!(n.index, 5);
        n.input(Input::WheelPush);
        assert!(n.qr && n.open);
        n.input(Input::WheelPush);
        assert!(!n.qr && n.open);
        n.input(Input::WheelPush);
        n.input(Input::Tap(0, 0));
        assert!(!n.qr && n.open);
        assert_eq!(n.input(Input::Tap(0, 0)), Action::Redraw);
        assert_eq!((n.open, n.index), (false, 0)); // the page with article 5
        assert_eq!(n.input(Input::WheelPush), Action::Reload);
    }

    #[test]
    fn new_feed_keeps_the_open_article() {
        let mut n = News::default();
        n.set_feed(feed(7));
        n.input(Input::Tap(100, HEADER_H));
        let mut newer = feed(7);
        newer.items.insert(0, Item { link: "new".into(), ..Default::default() });
        assert!(!n.set_feed(newer));
        assert_eq!(n.feed.items[n.index].title, "記事0");
        assert!(!n.set_feed(feed(0)));
        assert_eq!(n.feed.items[n.index].title, "記事0");
    }

    #[test]
    fn shrinking_feed_keeps_the_page_valid() {
        let mut n = News::default();
        n.set_feed(feed(18));
        n.input(Input::Wheel(1));
        n.input(Input::Wheel(1));
        n.set_feed(feed(7));
        assert_eq!(n.index, 6);
        n.set_feed(feed(0));
        assert_eq!(n.index, 0);
        n.draw(&mut Portrait(&mut Framebuffer::new(WIDTH, HEIGHT)), None).unwrap();
    }

    #[test]
    fn wraps_with_kinsoku() {
        // 160 px hold five 32 px characters.
        assert_eq!(wrap("あいうえお。かき", 160, TITLE, 9), ["あいうえお。", "かき"]);
        assert_eq!(wrap("あいうえ「おか」", 160, TITLE, 9), ["あいうえ", "「おか」"]);
        assert_eq!(wrap("あいうえおかきくけこさ", 160, TITLE, 2)[1], "かきく...");
        assert_eq!(wrap("あいうえ SSD", 160, TITLE, 9), ["あいうえ", "SSD"]);
        let long = "x".repeat(100);
        assert_eq!(wrap(&long, 160, TITLE, 99).concat(), long);
        assert!(wrap("", 160, TITLE, 2).is_empty());
        assert!(wrap("あ", 160, TITLE, 0).is_empty());
    }

    #[test]
    fn glyphs_fit_the_mask() {
        let f = font();
        let all = ('\u{20}'..='\u{ffef}').filter(|&c| advance(&f, c).is_some());
        let (mut top, mut bottom, mut left, mut right) = (0, 0, 0, 0);
        for c in all {
            let r = f.get_rendered_dimensions(c, Point::new(0, MASK_TOP), VerticalPosition::Top).unwrap();
            let Some(b) = r.bounding_box else { continue };
            top = top.min(b.top_left.y);
            left = left.min(b.top_left.x);
            bottom = bottom.max(b.top_left.y + b.size.height as i32);
            right = right.max(b.top_left.x + b.size.width as i32 - r.advance.x);
        }
        assert!(top >= 0 && bottom <= MASK_H && left >= 0 && right <= 1, "{top} {bottom} {left} {right}");
    }

    #[test]
    fn substitutes_missing_glyphs() {
        let f = font();
        for c in "“”‘’—―─–…‥剥\u{a0}濱".chars() {
            assert!(advance(&f, printable(&f, c)).is_some(), "{c}");
        }
    }
}
