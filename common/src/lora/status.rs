//! The screen of the lora0 app: whether the dongle works, the beacon that goes
//! out, the beacons that came, and the latest lines of the log.

use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;

use super::screen::{cells, cut, fill, printable, text, BAD, BG, CELL, GOOD, HEADER_H, INK, LINE_H, MARGIN, OFF, PALE};

const LABEL_W: i32 = 9 * CELL * 2;
const BANNER_H: i32 = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Dongle {
    #[default]
    Absent,
    /// It is there, but no answer from the modem yet.
    Silent,
    Ready,
}

/// The latest beacon of one station.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heard {
    pub from: u8,
    pub text: String,
    pub count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Status {
    pub address: String,
    pub dongle: Dongle,
    /// Japan time, if the clock is set.
    pub clock: Option<String>,
    /// The value of the own beacon and the seconds between two of them.
    pub beacon: Option<(String, u64)>,
    pub sent: u32,
    pub heard: Vec<Heard>,
    /// Oldest first.
    pub log: Vec<String>,
}

/// For a portrait screen.
pub fn draw<D: DrawTarget<Color = Rgb565> + OriginDimensions>(d: &mut D, s: &Status) {
    let (width, height) = (d.size().width as i32, d.size().height as i32);
    fill(d, (0, 0, width, height), BG);
    fill(d, (0, 0, width, HEADER_H), INK);
    text(d, &format!("lora0 {}", s.address), MARGIN, 20, 2, BG);
    let clock = s.clock.as_deref().unwrap_or("--:--");
    text(d, clock, width - MARGIN - cells(clock) * CELL * 2, 20, 2, BG);

    let (color, words) = match (s.dongle, &s.beacon) {
        (Dongle::Absent, _) => (BAD, "ドングル未接続"),
        (Dongle::Silent, _) => (OFF, "ドングルを準備中"),
        (Dongle::Ready, Some(_)) => (GOOD, "ビーコン送信中"),
        (Dongle::Ready, None) => (GOOD, "受信中"),
    };
    fill(d, (0, HEADER_H, width, BANNER_H), color);
    text(d, words, MARGIN, HEADER_H + 30, 4, BG);

    let mut y = HEADER_H + BANNER_H + 28;
    if let Some((value, every)) = &s.beacon {
        for (label, big, after) in [("値", value.clone(), format!("{every}秒おき")), ("送信", s.sent.to_string(), "回".into())] {
            text(d, label, MARGIN, y + 48, 2, OFF);
            let x = MARGIN + LABEL_W;
            text(d, &big, x, y, 7, INK);
            text(d, &after, x + (cells(&big) * 7 + 2) * CELL, y + 48, 2, OFF);
            y += 128;
        }
    }
    y = section(d, y, "受信したビーコン");
    if s.heard.is_empty() {
        text(d, "まだありません", MARGIN, y, 2, OFF);
        y += LINE_H;
    }
    for h in s.heard.iter().rev().take(4) {
        // The value; the time of sending comes after it.
        let value = printable(h.text.split(' ').next().unwrap_or_default().as_bytes());
        text(d, &cut(&format!("{}番から  値{value}  {}回", h.from, h.count), width, 2), MARGIN, y, 2, INK);
        y += LINE_H;
    }
    y = section(d, y + 16, "記録");
    let room = ((height - 12 - y) / LINE_H).max(0) as usize;
    for line in &s.log[s.log.len().saturating_sub(room)..] {
        text(d, &cut(&printable(line.as_bytes()), width, 2), MARGIN, y, 2, INK);
        y += LINE_H;
    }
}

/// A line across with a heading below it. Gives where its contents begin.
fn section<D: DrawTarget<Color = Rgb565>>(d: &mut D, y: i32, title: &str) -> i32 {
    let width = d.bounding_box().size.width as i32;
    fill(d, (MARGIN, y, width - 2 * MARGIN, 2), PALE);
    text(d, title, MARGIN, y + 16, 2, OFF);
    y + 16 + LINE_H + 6
}
