//! Screen of the LoRa app (1280x720 or 720x1280, RGB565): black on white and
//! large, to be readable outdoors. `crate::turn` puts it onto the panel.
//!
//! It is for measuring: the page with the tests comes first, then the records on
//! the card, the stations of the network, and the messages with one of them. That a station is away is normal and shown in grey; red is
//! only for what is wrong with this device.

use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::Rectangle;
use u8g2_fonts::types::{FontColor, VerticalPosition};
use u8g2_fonts::{fonts, FontRenderer};

use super::beacons::Beacons;
use super::bench::{Bench, End, Shown, ROUNDS};
use super::chat::{Message, State};
use super::hosts::{seconds, Hosts, Presence};
use super::input::Input;
use super::link::Link;
use super::net::NET;
use super::range::RECENT;

pub(super) const MARGIN: i32 = 28;
/// Width of an ASCII character of the 16 px font; kanji are twice as wide.
pub(super) const CELL: i32 = 8;
/// Messages and the input line: double-size text after a label.
pub(super) const LINE_H: i32 = 40;
const LABEL_W: i32 = 8 * CELL * 2;
const INPUT_H: i32 = 2 * LINE_H + 16;
pub(super) const HEADER_H: i32 = 72;
const ALERT_H: i32 = 52;
const TABS_H: i32 = 88;
const CARD_H: i32 = 112;
const PING_W: i32 = 150;
const CHIP_H: i32 = 64;
const PHRASE_H: i32 = 68;
const BUTTON_H: i32 = 84;
const BENCH_LINE_H: i32 = 50;

pub(super) const BG: Rgb565 = Rgb565::WHITE;
pub(super) const INK: Rgb565 = Rgb565::BLACK;
const INPUT_BG: Rgb565 = Rgb565::new(31, 62, 22);
pub(super) const GOOD: Rgb565 = Rgb565::new(0, 28, 4);
pub(super) const BAD: Rgb565 = Rgb565::new(22, 0, 0);
pub(super) const OFF: Rgb565 = Rgb565::new(15, 30, 15);
pub(super) const PALE: Rgb565 = Rgb565::new(27, 55, 27);

/// Ready to send without a keyboard.
pub const PHRASES: [&str; 4] = ["了解", "いまどこ？", "これから帰ります", "少し遅れます"];

pub(super) type Area = (i32, i32, i32, i32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// The tests: there and back, throughput, beacon.
    Range,
    Records,
    Network,
    Messages,
}

/// What the user is looking at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ui {
    pub page: Page,
    /// Whose messages are shown, and who gets what is typed.
    pub peer: u8,
}

/// What a tap asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Show(Page),
    /// The messages with this station.
    Open(u8),
    Ping(u8),
    /// One of `PHRASES`.
    Phrase(usize),
    /// Starts or stops the range test.
    Range,
    /// The same for the throughput test.
    Bench,
    /// The same for listening to the beacon; stopping takes two taps.
    Beacons,
}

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

#[derive(Debug, Clone, PartialEq, Eq)]
struct Card {
    address: u8,
    name: String,
    presence: Presence,
    detail: String,
    unread: u32,
    waiting: usize,
    pinging: bool,
}

/// The range test page.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Test {
    running: bool,
    /// The big word, its size and its background.
    head: (String, i32, Rgb565),
    under: String,
    /// Label and value.
    numbers: [(String, String); 4],
    bench: Shown,
    /// While listening to the beacon: whether the next tap stops it.
    beacons: Option<bool>,
}

/// Everything shown but the input line; redraw when it changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    ui: Ui,
    title: String,
    clock: String,
    /// What is wrong with this device.
    alert: Option<String>,
    sd: Option<String>,
    cards: Vec<Card>,
    log: Vec<String>,
    /// The files on the card with their sizes, the newest first.
    records: Vec<(String, u64)>,
    messages: Vec<Message>,
    hint: Option<String>,
    test: Option<Test>,
    connected: bool,
    /// Whether the input line covers the bottom.
    input: bool,
}

struct Button {
    area: Area,
    label: String,
    scale: i32,
    fill: Rgb565,
    ink: Rgb565,
    action: Action,
}

impl View {
    #[allow(clippy::too_many_arguments)]
    pub fn new(ui: Ui, me: u8, usb: Usb, sd: Sd, hosts: &Hosts, link: &Link, bench: &Bench, beacons: &Beacons, records: &[(String, u64)], input: &Input, now: u64) -> Self {
        let clock = &link.range.clock;
        // Japan time; minutes are enough to compare with a watch.
        let time = |at: u64| {
            let minutes = clock.unix_ms(at) / 60_000 + 9 * 60;
            format!("{:02}:{:02}", minutes / 60 % 24, minutes % 60)
        };
        let [a, b, c] = NET;
        let alert = match usb {
            Usb::Failed => Some("USBを起動できません".into()),
            Usb::Empty => Some("ドングル未接続 USB-Aに挿してください".into()),
            Usb::Opening => Some("ドングルを準備中".into()),
            Usb::Other { vid, pid } => Some(format!("別のUSB機器です {vid:04x}:{pid:04x}")),
            Usb::Connected => None,
        };
        let sd = match sd {
            Sd::Missing => Some("SDなし 電源を切ると未送信分は消えます".into()),
            Sd::Failed => Some("SDに書き込めません".into()),
            Sd::Logging { .. } => None,
        };
        let chat = |peer| link.chats.iter().find(|c| c.peer() == peer);
        let cards: Vec<Card> = hosts
            .iter()
            .map(|s| {
                let presence = s.presence(now);
                let rssi = s.rssi.map_or(String::new(), |r| format!("  {r}dBm"));
                let rtt = s.rtt_ms.map_or(String::new(), |r| format!("  往復{}", seconds(r)));
                let detail = match (presence, s.heard) {
                    (Presence::There, _) => format!("オンライン{rssi}{rtt}"),
                    (Presence::Away, Some(t)) => format!("不在  最後は{}", ago(now - t.min(now))),
                    _ => "未確認".into(),
                };
                let (unread, waiting) = chat(s.address).map_or((0, 0), |c| (c.unread, c.waiting_count()));
                let pinging = hosts.pinging(s.address);
                Card { address: s.address, name: s.name.clone(), presence, detail, unread, waiting, pinging }
            })
            .collect();
        let log = hosts.log().rev().map(|e| {
            let count = if e.count > 1 { format!(" x{}", e.count) } else { String::new() };
            let at = if clock.is_set() { time(e.at) } else { "--:--".into() };
            format!("{at} {}{count}", e.text)
        });
        let peer = chat(ui.peer);
        let away = cards.iter().any(|c| c.address == ui.peer && c.presence != Presence::There);
        let hint = match peer {
            Some(c) if c.waiting_count() > 0 && away => Some("相手が見えたら自動で送ります"),
            Some(c) if c.waiting_count() > 0 && c.no_service() => Some("相手はいますが 受信プログラムの返事なし"),
            _ => None,
        };
        // Only what the page shows, so that nothing else makes it redraw.
        Self {
            title: format!("{} {a}.{b}.{c}.{me}", hosts.own_name()),
            clock: if clock.is_set() { time(now) } else { "--:--".into() },
            alert,
            sd,
            log: if ui.page == Page::Network { log.collect() } else { Vec::new() },
            records: if ui.page == Page::Records { records.to_vec() } else { Vec::new() },
            messages: match (ui.page, peer) {
                (Page::Messages, Some(c)) => c.messages().cloned().collect(),
                _ => Vec::new(),
            },
            hint: hint.map(String::from).filter(|_| ui.page == Page::Messages),
            test: (ui.page == Page::Range).then(|| {
                let test = Test::new(usb, &hosts.name(link.home()), link, bench);
                if beacons.listening() { test.listening(usb, beacons, clock.is_set().then_some(&time), now) } else { test }
            }),
            connected: usb == Usb::Connected,
            input: input.is_open(),
            cards,
            ui,
        }
    }

    /// Top and bottom of what lies between the header and the tabs.
    fn middle(&self, size: Size) -> (i32, i32) {
        let top = HEADER_H + if self.alert.is_some() { ALERT_H } else { 0 };
        let bottom = if self.input { INPUT_H } else { TABS_H };
        (top + 8, size.height as i32 - bottom - 8)
    }

    /// Where the station cards go; those that don't fit are left out.
    fn card_areas(&self, size: Size) -> impl Iterator<Item = (&Card, Area)> {
        let ((top, bottom), w) = (self.middle(size), size.width as i32);
        let room = ((bottom - top - 3 * LINE_H) / CARD_H).max(1);
        self.cards.iter().take(room as usize).zip(0..).map(move |(c, i)| (c, (0, top + i * CARD_H, w, CARD_H)))
    }

    fn buttons(&self, size: Size) -> Vec<Button> {
        let (w, h) = (size.width as i32, size.height as i32);
        let wide = w > h;
        let (top, bottom) = self.middle(size);
        let mut all = Vec::new();
        let mut add = |area, label: String, scale, (fill, ink), action| {
            all.push(Button { area, label, scale, fill, ink, action });
        };
        if let Some(stopping) = self.test.as_ref().and_then(|t| t.beacons) {
            let label = if stopping { "もう一度押すと止まる" } else { "聞くのをやめる" };
            add((MARGIN, bottom - BUTTON_H, w - 2 * MARGIN, BUTTON_H), label.into(), 3, (if stopping { BAD } else { INK }, BG), Action::Beacons);
            return all;
        }
        if !self.input {
            let unread: u32 = self.cards.iter().map(|c| c.unread).sum();
            let messages = if unread > 0 { format!("新着{}件", unread.min(999)) } else { "文字".into() };
            let tabs = [
                (Page::Range, "測定".into()),
                (Page::Records, "記録".into()),
                (Page::Network, "局の一覧".into()),
                (Page::Messages, messages),
            ];
            for (i, (page, label)) in (0..).zip(tabs) {
                let colors = if page == self.ui.page { (INK, BG) } else { (PALE, INK) };
                let area = (w * i / 4 + 2, h - TABS_H, w / 4 - 4, TABS_H);
                add(area, label, if wide { 3 } else { 2 }, colors, Action::Show(page));
            }
        }
        match self.ui.page {
            Page::Network => {
                for (c, (x, y, w, h)) in self.card_areas(size) {
                    add((x, y, w - PING_W - MARGIN, h), String::new(), 2, (BG, INK), Action::Open(c.address));
                    let colors = if self.connected && !c.pinging { (INK, BG) } else { (OFF, BG) };
                    let label = if c.pinging { "..." } else { "ping" };
                    add((w - PING_W - MARGIN, y + 16, PING_W, h - 32), label.into(), 3, colors, Action::Ping(c.address));
                }
            }
            Page::Messages => {
                let n = self.cards.len().clamp(1, if wide { 6 } else { 4 }) as i32;
                let chip = ((w - 2 * MARGIN) / n).min(260);
                for (i, c) in (0..n).zip(&self.cards) {
                    let there = c.presence == Presence::There;
                    let colors = match (c.address == self.ui.peer, there) {
                        (true, true) => (GOOD, BG),
                        (true, false) => (OFF, BG),
                        (false, true) => (PALE, GOOD),
                        (false, false) => (PALE, OFF),
                    };
                    let unread = if c.unread > 0 { format!("({})", c.unread) } else { String::new() };
                    let label: String = fit(&format!("{}{unread}", c.name), (chip - 24) / (CELL * 2));
                    add((MARGIN + i * chip, top, chip - 12, CHIP_H), label, 2, colors, Action::Open(c.address));
                }
                if !self.input {
                    let (columns, rows) = if wide { (4, 1) } else { (2, 2) };
                    let phrase = (w - 2 * MARGIN) / columns;
                    for (i, p) in (0..).zip(PHRASES) {
                        let y = bottom - (rows - i / columns) * (PHRASE_H + 8);
                        let area = (MARGIN + i % columns * phrase + 4, y, phrase - 8, PHRASE_H);
                        add(area, p.into(), 2, (PALE, INK), Action::Phrase(i as usize));
                    }
                }
            }
            Page::Records => {}
            Page::Range => {
                if let (Some(t), false) = (&self.test, self.input) {
                    let third = (w - 2 * MARGIN) / 3;
                    let scale = if wide { 3 } else { 2 };
                    let on = |stop| match (stop, self.connected) {
                        (true, _) => (BAD, BG),
                        (_, true) => (INK, BG),
                        _ => (OFF, BG),
                    };
                    let y = bottom - BUTTON_H;
                    let label = if t.running { "往復を止める" } else { "往復" };
                    add((MARGIN, y, third - 8, BUTTON_H), label.into(), scale, on(t.running), Action::Range);
                    let idle = matches!(t.bench, Shown::Idle(_));
                    let label = if idle { "速度" } else { "速度を中止" };
                    add((MARGIN + third + 4, y, third - 8, BUTTON_H), label.into(), scale, on(!idle), Action::Bench);
                    // Also without the dongle, which may come later.
                    let area = (MARGIN + 2 * third + 8, y, third - 8, BUTTON_H);
                    add(area, "ビーコン".into(), scale, (INK, BG), Action::Beacons);
                }
            }
        }
        all
    }

    /// What a tap at `p` asks for.
    pub fn tapped(&self, p: Point, size: Size) -> Option<Action> {
        let hit = |b: &Button| rectangle(b.area).offset(4).contains(p);
        // The last one is on top.
        self.buttons(size).iter().rev().find(|b| hit(b)).map(|b| b.action)
    }

    pub fn draw<D: DrawTarget<Color = Rgb565> + OriginDimensions>(&self, d: &mut D) {
        let size = d.size();
        let w = size.width as i32;
        d.clear(BG).ok();
        fill(d, (0, 0, w, HEADER_H), INK);
        text(d, &self.title, MARGIN, 14, 3, BG);
        text(d, &self.clock, w - MARGIN - cells(&self.clock) * CELL * 3, 14, 3, BG);
        if let Some(alert) = &self.alert {
            fill(d, (0, HEADER_H, w, ALERT_H), BAD);
            text(d, alert, MARGIN, HEADER_H + 10, 2, BG);
        }
        for b in self.buttons(size).iter().filter(|b| !b.label.is_empty()) {
            fill(d, b.area, b.fill);
            let (x, y, w, h) = b.area;
            let width = cells(&b.label) * CELL * b.scale;
            text(d, &b.label, x + (w - width) / 2, y + h / 2 - 8 * b.scale, b.scale, b.ink);
        }
        match self.ui.page {
            Page::Network => self.draw_network(d),
            Page::Records => self.draw_records(d),
            Page::Messages => self.draw_messages(d),
            Page::Range => self.draw_test(d),
        }
    }

    fn draw_network<D: DrawTarget<Color = Rgb565> + OriginDimensions>(&self, d: &mut D) {
        let size = d.size();
        let (mut y, bottom) = self.middle(size);
        let w = size.width as i32;
        let [a, b, c] = NET;
        for (card, (_, top, w, h)) in self.card_areas(size) {
            let there = card.presence == Presence::There;
            fill(d, (0, top + 8, 12, h - 16), if there { GOOD } else { PALE });
            let ink = if there { INK } else { OFF };
            let name = fit(&card.name, 10);
            text(d, &name, MARGIN, top + 8, 3, ink);
            let x = MARGIN + (cells(&name) + 1) * CELL * 3;
            text(d, &format!("{a}.{b}.{c}.{}", card.address), x, top + 20, 2, ink);
            let mut detail = card.detail.clone();
            if card.unread > 0 {
                detail += &format!("  新着{}", card.unread);
            }
            if card.waiting > 0 {
                detail += &format!("  送信待ち{}", card.waiting);
            }
            let room = (w - PING_W - 3 * MARGIN) / (CELL * 2);
            text(d, &fit(&detail, room), MARGIN, top + 66, 2, if there { GOOD } else { OFF });
            fill(d, (MARGIN, top + h - 2, w - 2 * MARGIN, 2), PALE);
            y = top + h;
        }
        y += 12;
        for (line, ink) in self.sd.iter().map(|s| (s, OFF)).chain(self.log.iter().map(|l| (l, INK))) {
            if y + LINE_H > bottom {
                break;
            }
            text(d, &cut(line, w, 2), MARGIN, y, 2, ink);
            y += LINE_H;
        }
    }

    fn draw_records<D: DrawTarget<Color = Rgb565> + OriginDimensions>(&self, d: &mut D) {
        let size = d.size();
        let w = size.width as i32;
        let (mut y, bottom) = self.middle(size);
        text(d, "USB-CでPCにつなぎ make records で取り出す", MARGIN, y, 2, OFF);
        y += LINE_H + 8;
        if let Some(sd) = &self.sd {
            text(d, sd, MARGIN, y, 2, BAD);
            y += LINE_H;
        }
        let columns = if w > size.height as i32 { 2 } else { 1 };
        let rows = (bottom - y) / LINE_H;
        for (i, (name, bytes)) in (0..rows * columns).zip(&self.records) {
            let x = MARGIN + i / rows * w / columns;
            text(d, &fit(name, 20), x, y + i % rows * LINE_H, 2, INK);
            let bytes = if *bytes < 10_000 { format!("{bytes}B") } else { format!("{}KB", bytes / 1000) };
            text(d, &bytes, x + 21 * CELL * 2, y + i % rows * LINE_H, 2, OFF);
        }
    }

    /// The newest messages that fit.
    fn draw_messages<D: DrawTarget<Color = Rgb565> + OriginDimensions>(&self, d: &mut D) {
        let size = d.size();
        let (w, wide) = (size.width as i32, size.width > size.height);
        let (top, mut bottom) = self.middle(size);
        let top = top + CHIP_H + 16;
        if !self.input {
            bottom -= if wide { 1 } else { 2 } * (PHRASE_H + 8);
        }
        if let Some(hint) = &self.hint {
            bottom -= LINE_H;
            text(d, &cut(hint, w, 2), MARGIN, bottom, 2, OFF);
        }
        let mut space = (bottom - top) / LINE_H;
        let mut blocks: Vec<(&Message, Vec<String>)> = Vec::new();
        for m in self.messages.iter().rev() {
            let lines = wrap(&printable(m.text.as_bytes()), w);
            space -= lines.len() as i32;
            if space < 0 {
                break;
            }
            blocks.push((m, lines));
        }
        if self.messages.is_empty() {
            text(d, "まだメッセージはありません", MARGIN, top, 2, OFF);
        }
        let mut y = top;
        for (m, lines) in blocks.iter().rev() {
            let (label, color) = label(m.state);
            text(d, label, MARGIN, y, 2, color);
            for l in lines {
                text(d, l, MARGIN + LABEL_W, y, 2, INK);
                y += LINE_H;
            }
        }
    }

    fn draw_test<D: DrawTarget<Color = Rgb565> + OriginDimensions>(&self, d: &mut D) {
        let Some(t) = &self.test else { return };
        let size = d.size();
        let (w, wide) = (size.width as i32, size.width > size.height);
        let (top, bottom) = self.middle(size);
        // Without the input line, there is room for the lines above the buttons.
        let bottom = bottom - if self.input { 0 } else { BUTTON_H + 2 * BENCH_LINE_H + 16 };
        let (head, numbers): (Area, Area) = if wide {
            ((0, top - 8, w / 2, bottom - top), (w / 2, top, w / 2, bottom - top))
        } else {
            let h = (bottom - top) / 2;
            ((0, top - 8, w, h), (0, top + h, w, h))
        };
        let (word, scale, color) = &t.head;
        fill(d, head, *color);
        let (x, y, w, h) = head;
        text(d, word, x + (w - cells(word) * CELL * scale) / 2, y + (h - 60) / 2 - 8 * scale, *scale, BG);
        text(d, &t.under, x + MARGIN, y + h - 60, 3, BG);
        let (x, y, w, h) = numbers;
        for (i, (label, value)) in (0..).zip(&t.numbers) {
            let (x, y) = (x + i % 2 * w / 2 + MARGIN, y + 8 + i / 2 * h / 2);
            text(d, label, x, y, 2, INK);
            text(d, value, x, y + 40, 5, INK);
        }
        if !self.input {
            for (i, l) in (0..).zip(bench_lines(t.bench)) {
                text(d, &l, MARGIN, bottom + 8 + i * BENCH_LINE_H, 3, INK);
            }
        }
    }
}

impl Test {
    fn new(usb: Usb, home: &str, link: &Link, bench: &Bench) -> Self {
        let r = &link.range;
        let last = r.last.filter(|_| r.running() && usb == Usb::Connected);
        let reply = last.and_then(|l| l.reply);
        let head = match last {
            _ if !r.running() => ("停止中", 8, OFF),
            None => ("待機中", 8, INK),
            Some(_) if reply.is_some() => ("OK", 14, GOOD),
            Some(l) if l.busy => ("混雑", 12, INK),
            // Not here is one of the results of a range test.
            Some(_) => ("返事なし", 8, OFF),
        };
        let under = match last {
            _ if !r.running() => format!("{}へ5秒おきにping", fit(home, 10)),
            Some(l) => format!("PING {}{}", l.seq, reply.map_or(String::new(), |p| format!(" 往復{}", seconds(p.rtt_ms)))),
            None => String::new(),
        };
        let dbm = |v: Option<i16>| v.map_or("--".into(), |v| v.to_string());
        let (ok, total) = r.delivery();
        let rate = if total == 0 { "--".into() } else { format!("{ok}/{total}") };
        Self {
            running: r.running(),
            head: (head.0.into(), head.1, head.2),
            under,
            numbers: [
                ("こちら dBm".into(), dbm(reply.and_then(|p| p.rssi_tab5))),
                ("相手 dBm".into(), dbm(reply.and_then(|p| p.rssi_home))),
                (format!("直近{RECENT}回"), rate),
                ("連続で返事なし".into(), r.lost_in_a_row.to_string()),
            ],
            bench: bench.shown(),
            beacons: None,
        }
    }

    /// The same page while listening to the beacon.
    fn listening(self, usb: Usb, b: &Beacons, time: Option<&dyn Fn(u64) -> String>, now: u64) -> Self {
        let head = match b.count {
            _ if usb != Usb::Connected => ("待機中".into(), 8, OFF),
            0 => ("聞いています".into(), 6, INK),
            n => (format!("{n}回"), if n < 1000 { 12 } else { 8 }, GOOD),
        };
        let under = match b.last {
            None => "ビーコンはまだ0回".into(),
            Some(_) if b.confirmed => "ビーコン受信 値は確定".into(),
            Some(_) => "ビーコン受信 値は未確定".into(),
        };
        let none = || String::from("--");
        let at = b.last.map_or_else(none, |l| time.map_or_else(|| format!("{}分前", (now.saturating_sub(l.at) / 60_000).min(999)), |t| t(l.at)));
        Self {
            running: false,
            head,
            under,
            numbers: [
                ("値".into(), b.last.map_or_else(none, |l| l.beacon.value.to_string())),
                ("最後の dBm".into(), b.last.and_then(|l| l.rssi).map_or_else(none, |r| r.to_string())),
                ("最後の時刻".into(), at),
                (format!("聞いた分 ほか{}", b.others.min(9999)), b.minutes(now).to_string()),
            ],
            bench: Shown::Idle(None),
            beacons: Some(b.stopping(now)),
        }
    }
}

/// "3分前", in steps that don't redraw the screen all the time.
fn ago(ms: u64) -> String {
    match ms / 60_000 {
        0 => "1分以内".into(),
        m @ 1..60 => format!("{m}分前"),
        m => format!("{}時間前", m / 60),
    }
}

fn bench_lines(bench: Shown) -> [String; 2] {
    let report = match bench {
        Shown::Idle(None) => return Default::default(),
        Shown::Starting => return ["まもなく測ります".into(), String::new()],
        Shown::Running { over, ok } => {
            return [format!("測定中 {over}/{ROUNDS}"), format!("届いた {ok}")];
        }
        Shown::Idle(Some(r)) => r,
    };
    let start = match report.end {
        End::Done => "",
        End::Cancelled => "中止 ",
        End::Failed => "失敗 ",
    };
    if report.sent == 0 {
        return [start.into(), String::new()];
    }
    let bps = report.bps();
    let rssi = report.rssi.map_or("--".into(), |v| v.to_string());
    let rtt = report.rtt_ms.map_or("--".into(), |v| v.to_string());
    [
        format!("片道{bps} 合計{} bps", 2 * bps),
        format!("{start}{}/{} {rssi}dBm 往復{rtt}ms", report.ok, report.sent),
    ]
}

fn label(state: State) -> (&'static str, Rgb565) {
    match state {
        State::Received => ("受信", INK),
        State::Queued => ("待ち", OFF),
        State::Sent => ("送信中", INK),
        State::Delivered => ("届いた", GOOD),
        State::Failed => ("失敗", BAD),
    }
}

/// As much of `s` as fits into so many cells.
fn fit(s: &str, mut room: i32) -> String {
    let fits = |c: &char| {
        room -= if c.is_ascii() { 1 } else { 2 };
        room >= 0
    };
    s.chars().take_while(fits).collect()
}

fn rectangle((x, y, w, h): Area) -> Rectangle {
    Rectangle::new(Point::new(x, y), Size::new(w as u32, h as u32))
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

pub(super) fn fill<D: DrawTarget<Color = Rgb565>>(d: &mut D, (x, y, w, h): Area, color: Rgb565) {
    d.fill_solid(&rectangle((x, y, w.max(0), h.max(0))), color).ok();
}

fn font() -> FontRenderer {
    FontRenderer::new::<fonts::u8g2_font_b16_t_japanese3>()
}

/// Received bytes as text the font can draw.
pub(super) fn printable(bytes: &[u8]) -> String {
    let font = font();
    let known = |c: char| font.get_rendered_dimensions(c, Point::zero(), VerticalPosition::Top).is_ok();
    String::from_utf8_lossy(bytes).chars().map(|c| if !c.is_control() && known(c) { c } else { '.' }).collect()
}

pub(super) fn cells(s: &str) -> i32 {
    s.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum()
}

/// As much of `s` as fits on a line across a screen of this width.
pub(super) fn cut(s: &str, width: i32, scale: i32) -> String {
    fit(s, (width - 2 * MARGIN) / (CELL * scale))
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
pub(super) fn text<D: DrawTarget<Color = Rgb565>>(d: &mut D, s: &str, x: i32, y: i32, scale: i32, color: Rgb565) {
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
    use super::super::bench::Report;
    use super::super::frame::{Kind, Packet, Rx};
    use super::super::input::Key;
    use super::*;

    const ALL_USB: [Usb; 5] = [Usb::Failed, Usb::Empty, Usb::Opening, Usb::Other { vid: 1, pid: 2 }, Usb::Connected];
    const SIZES: [Size; 2] = [Size::new(1280, 720), Size::new(720, 1280)];
    const PAGES: [Page; 4] = [Page::Records, Page::Network, Page::Messages, Page::Range];

    fn records() -> Vec<(String, u64)> {
        (0..99).map(|i| (format!("a-longer-name-than-any-{i}.csv"), 1_234_567_890 >> (i % 31))).collect()
    }

    /// A range test with one answered ping.
    fn answered() -> Link {
        let mut link = Link::new(3, 1, 0);
        let r = &mut link.range;
        r.ping(0, true);
        r.ping(1000, true);
        let pong = Packet { kind: Kind::Pong, from: 1, to: 3, seq: 1, unix: 1_798_254_000, home_rssi: Some(-93), home_count: 1 };
        r.receive(Rx::Packet(pong, Some(-101)), 1500);
        link
    }

    fn hosts(more: u8) -> Hosts {
        let mut h = Hosts::new(3, "1=lager,2=session,3=tab5");
        h.heard(2, Some(-101), 1000);
        (0..more).for_each(|i| h.heard(100 + i, Some(-120), 1000));
        h
    }

    fn typed(s: &str) -> Input {
        let mut input = Input::default();
        s.chars().for_each(|c| drop(input.key(Key::Char(c))));
        input
    }

    fn view(page: Page, usb: Usb, hosts: &Hosts, link: &Link, input: &Input, now: u64) -> View {
        View::new(Ui { page, peer: 1 }, 3, usb, Sd::Missing, hosts, link, &Bench::new(3, 0), &Beacons::default(), &records(), input, now)
    }

    /// Fails for anything drawn outside `area`.
    struct Checked {
        size: Size,
        area: Rectangle,
        pixels: usize,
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
            for Pixel(p, _) in pixels {
                assert!(self.area.contains(p), "{p} is outside {:?}", self.area);
                self.pixels += 1;
            }
            Ok(())
        }

        fn fill_solid(&mut self, area: &Rectangle, _: Rgb565) -> Result<(), Self::Error> {
            let inside = area.intersection(&self.area) == *area;
            assert!(inside || area.is_zero_sized(), "{area:?} is outside {:?}", self.area);
            self.pixels += 1;
            Ok(())
        }
    }

    fn check(v: &View, size: Size) {
        let mut d = Checked { size, area: Rectangle::new(Point::zero(), size), pixels: 0 };
        v.draw(&mut d);
        assert!(d.pixels > 0);
        let buttons = v.buttons(size);
        for b in &buttons {
            assert_eq!(printable(b.label.as_bytes()), b.label);
            assert!(cells(&b.label) * CELL * b.scale <= b.area.2, "{} {:?}", b.label, b.area);
            assert_eq!(v.tapped(rectangle(b.area).center(), size), Some(b.action));
            for c in &buttons {
                let shared = rectangle(b.area).intersection(&rectangle(c.area));
                assert!(b.area == c.area || shared.is_zero_sized(), "{} {}", b.label, c.label);
            }
        }
        for s in v.log.iter().chain([&v.title, &v.clock]).chain(&v.alert).chain(&v.sd).chain(&v.hint) {
            assert_eq!(&printable(s.as_bytes()), s);
        }
        let width = size.width as i32;
        for s in v.alert.iter().chain(&v.sd).chain(&v.hint) {
            assert_eq!(&cut(s, width, 2), s);
        }
        assert!((cells(&v.title) + 1 + cells(&v.clock)) * CELL * 3 + 2 * MARGIN <= width);
        for c in &v.cards {
            assert_eq!(printable(c.detail.as_bytes()), c.detail);
            assert!(cells(&c.detail) <= (width - PING_W - 3 * MARGIN) / (CELL * 2), "{}", c.detail);
        }
        if let Some(t) = &v.test {
            let head = if width > size.height as i32 { width / 2 } else { width };
            assert!(cells(&t.head.0) * CELL * t.head.1 <= head);
            assert!(cells(&t.under) * CELL * 3 + MARGIN <= head, "{}", t.under);
            for (label, value) in &t.numbers {
                assert_eq!(&printable(label.as_bytes()), label);
                assert!(cells(label) * CELL * 2 + MARGIN <= head / 2 && cells(value) * CELL * 5 + MARGIN <= head / 2);
            }
        }
    }

    #[test]
    fn everything_fits_and_can_be_tapped() {
        let mut link = answered();
        for i in 0..12 {
            link.say(1, if i % 2 == 0 { "あ".repeat(40) } else { "x".repeat(120) }, 0);
        }
        for (h, link) in [(hosts(0), Link::new(3, 1, 0)), (hosts(6), link)] {
            for (size, page) in SIZES.iter().flat_map(|s| PAGES.map(|p| (*s, p))) {
                for usb in ALL_USB {
                    check(&view(page, usb, &h, &link, &Input::default(), 2000), size);
                }
                check(&view(page, Usb::Empty, &h, &link, &typed("hello"), 9_000_000), size);
            }
        }
    }

    #[test]
    fn a_missing_station_is_no_fault() {
        let mut link = Link::new(3, 1, 0);
        link.range.run(false);
        for page in PAGES {
            let v = view(page, Usb::Connected, &hosts(0), &link, &Input::default(), 2000);
            assert_eq!(v.alert, None);
            assert!(v.buttons(SIZES[0]).iter().all(|b| b.fill != BAD));
            assert!(v.test.is_none_or(|t| t.head.2 != BAD));
        }
        let v = view(Page::Network, Usb::Connected, &hosts(0), &link, &Input::default(), 2000);
        assert_eq!(v.cards.iter().map(|c| c.detail.as_str()).collect::<Vec<_>>(), ["未確認", "オンライン  -101dBm"]);
        let later = view(Page::Network, Usb::Connected, &hosts(0), &link, &Input::default(), 601_000);
        assert_eq!(later.cards[1].detail, "不在  最後は10分前");
    }

    #[test]
    fn redraws_only_for_a_reason() {
        let (h, link) = (hosts(0), answered());
        for page in PAGES {
            let v = |input: &str, now| view(page, Usb::Connected, &h, &link, &typed(input), now);
            assert!(v("", 2000) == v("", 3000));
            assert!(v("a", 2000) == v("ab", 2000) && v("", 2000) != v("a", 2000));
        }
    }

    #[test]
    fn hints_for_messages_that_wait() {
        let mut link = Link::new(3, 1, 0);
        let hint = |link: &Link| view(Page::Messages, Usb::Connected, &hosts(0), link, &Input::default(), 2000).hint;
        assert_eq!(hint(&link), None);
        link.say(1, "x".into(), 0);
        assert!(hint(&link).unwrap().contains("自動で"));
    }

    #[test]
    fn shows_the_last_ping() {
        let mut link = answered();
        let head = |link: &Link| view(Page::Range, Usb::Connected, &hosts(0), link, &Input::default(), 2000).test.unwrap();
        let t = head(&link);
        assert_eq!((t.head.0.as_str(), t.numbers[0].1.as_str(), t.numbers[1].1.as_str()), ("OK", "-101", "-93"));
        link.range.ping(6000, true);
        link.range.timeout(8000);
        link.range.settle(false);
        let t = head(&link);
        assert_eq!((t.head.0.as_str(), t.numbers[2].1.as_str(), t.numbers[3].1.as_str()), ("返事なし", "1/2", "1"));
        link.range.ping(11_000, true);
        link.range.timeout(13_000);
        link.range.settle(true);
        assert_eq!(head(&link).head.0, "混雑");
        link.range.run(false);
        assert_eq!(head(&link).head.0, "停止中");
    }

    #[test]
    fn listening_leaves_only_the_way_out() {
        use super::super::{clock::Clock, e220::beacon::Beacon};
        let (h, link, clock) = (hosts(0), Link::new(3, 1, 0), Clock::default());
        let mut b = Beacons::default();
        b.start(&clock, 0);
        for i in 0..3u16 {
            for (size, usb) in SIZES.iter().flat_map(|s| ALL_USB.map(|u| (*s, u))) {
                for now in [3000, 59_000_000] {
                    let ui = Ui { page: Page::Range, peer: 1 };
                    let v = View::new(ui, 3, usb, Sd::Missing, &h, &link, &Bench::new(3, 0), &b, &[], &Input::default(), now);
                    check(&v, size);
                    assert!(v.buttons(size).iter().map(|b| b.action).eq([Action::Beacons]));
                }
            }
            b.receive(&clock, &Beacon { value: 15, seq: i }.encode(), Some(-141), 1000);
            assert!(!b.stop(&clock, 2000 + 5000 * i as u64));
            b.count += 5000 * i as u32;
        }
    }

    #[test]
    fn input_line_stays_in_its_place() {
        for size in SIZES {
            for s in ["a", &"x".repeat(120)] {
                let mut d = Checked { size, area: input_area(size), pixels: 0 };
                draw_input(&mut d, &typed(s));
                assert!(d.pixels > 0);
            }
        }
    }

    #[test]
    fn throughput_lines_fit() {
        let report = Report { end: End::Done, sent: 6, ok: 6, elapsed_ms: 18_144, rssi: Some(-110), rtt_ms: Some(3024) };
        assert_eq!(bench_lines(Shown::Idle(Some(report))), ["片道521 合計1042 bps", "6/6 -110dBm 往復3024ms"]);
        let nothing = Report { ok: 0, rssi: None, rtt_ms: None, ..report };
        let shown = [
            Shown::Idle(None),
            Shown::Starting,
            Shown::Running { over: 6, ok: 6 },
            Shown::Idle(Some(nothing)),
            Shown::Idle(Some(Report { end: End::Cancelled, ..report })),
            Shown::Idle(Some(Report { end: End::Failed, sent: 0, ..nothing })),
        ];
        for s in shown.into_iter().flat_map(bench_lines) {
            assert_eq!(printable(s.as_bytes()), s);
            assert!(cells(&s) * CELL * 3 + 2 * MARGIN <= 720, "{s}");
        }
    }

    #[test]
    fn texts_have_glyphs() {
        let states = [State::Received, State::Queued, State::Sent, State::Delivered, State::Failed];
        let labels = states.map(|s| label(s).0);
        assert!(labels.iter().all(|s| cells(s) < 8));
        for s in labels.iter().chain(&["かな英数ーっ、。ゃゅょぁぃぅぇぉ", "まだメッセージはありません", "新着送信待ち", "へping 返事なし往復"]) {
            assert_eq!(printable(s.as_bytes()), *s);
        }
        assert_eq!(printable(b"A\x00\nB"), "A..B");
        assert_eq!([0, 59, 60, 3599, 7200].map(|s| ago(s * 1000)), ["1分以内", "1分以内", "1分前", "59分前", "2時間前"]);
    }

    #[test]
    fn cuts_and_wraps_by_width() {
        assert_eq!(cut(&"家".repeat(80), 1280, 2), "家".repeat(38));
        assert_eq!(wrap(&"a".repeat(70), 1280), ["a".repeat(68), "aa".into()]);
        assert_eq!(wrap(&"家".repeat(40), 1280).len(), 2);
        assert_eq!(wrap("", 1280), [""]);
    }
}
