//! Throughput test. One side sends "LBE" packets, which the other sends back
//! as they came; "LBS" asks for a number of "LBD" packets. This has both the
//! side that asks (started on the Tab5) and the one that answers (for
//! `bench.rb` at home). Pings and messages pause meanwhile, and so do
//! questions for the dongle's status, which would lose a packet.

use std::collections::VecDeque;

use super::csv::BenchRow;
use super::link::Link;

pub const ROUNDS: u8 = 6;
/// The longest payload.
pub const SIZE: usize = 197;
/// An echo takes 3 s at SF9/125 kHz.
const ECHO_TIMEOUT_MS: u64 = 4000;
/// Answering ends when nothing has come for this long.
const ANSWER_PAUSE_MS: u64 = 4000;
/// Start of an echo packet: "LBE", index, sender, number of the run (2).
const HEAD: usize = 7;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Done,
    Cancelled,
    /// The dongle was unplugged or refused a packet.
    Failed,
}

/// The result of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    pub end: End,
    pub sent: u8,
    pub ok: u8,
    /// From the first packet to the last echo or timeout.
    pub elapsed_ms: u64,
    /// Medians of the echoes that came.
    pub rssi: Option<i16>,
    pub rtt_ms: Option<u32>,
}

impl Report {
    /// Payload bits per second in one direction. Lost time counts, too.
    pub fn bps(&self) -> u64 {
        self.ok as u64 * SIZE as u64 * 8 * 1000 / self.elapsed_ms.max(1)
    }
}

/// For the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    Idle(Option<Report>),
    /// Waiting for a ping or message to finish.
    Starting,
    /// Rounds that are over, and echoes that came.
    Running { over: u8, ok: u8 },
}

struct Run {
    started: Option<u64>,
    /// The last round's packet, and when it went out if its echo may still come.
    packet: Vec<u8>,
    out: Option<u64>,
    sent: u8,
    last_end: u64,
    rtts: Vec<u32>,
    rssis: Vec<i16>,
}

enum State {
    Idle,
    Starting,
    Running(Run),
    /// Cancelled while an echo may still come.
    Draining(u64),
}

pub struct Bench {
    me: u8,
    /// Number of the latest run.
    run: u16,
    state: State,
    last: Option<Report>,
    answers: VecDeque<Vec<u8>>,
    answering_until: u64,
    /// The link must be told that the test is over.
    resume: bool,
    /// Finished runs for the log; the caller takes them out.
    pub rows: Vec<BenchRow>,
}

impl Bench {
    /// `seed`: some random number, so that runs differ after a restart.
    pub fn new(me: u8, seed: u16) -> Self {
        Self {
            me,
            run: seed,
            state: State::Idle,
            last: None,
            answers: VecDeque::new(),
            answering_until: 0,
            resume: false,
            rows: Vec::new(),
        }
    }

    /// The button: starts a run, or cancels it.
    pub fn toggle(&mut self, now: u64, link: &Link) {
        match &self.state {
            State::Idle => self.state = State::Starting,
            State::Starting => self.state = State::Idle,
            State::Running(run) => {
                let drain = run.out.map(|t| t + ECHO_TIMEOUT_MS);
                self.finish(End::Cancelled, now, link);
                if let Some(until) = drain {
                    self.state = State::Draining(until);
                }
            }
            State::Draining(_) => {}
        }
    }

    /// Whether the link must not send or ask anything.
    pub fn busy(&self, now: u64) -> bool {
        self.active() || self.answering(now)
    }

    /// Whether the link should finish what it is doing and start nothing new.
    pub fn starting(&self) -> bool {
        matches!(self.state, State::Starting)
    }

    fn active(&self) -> bool {
        matches!(self.state, State::Running(_) | State::Draining(_))
    }

    fn answering(&self, now: u64) -> bool {
        !self.answers.is_empty() || now < self.answering_until
    }

    pub fn shown(&self) -> Shown {
        match &self.state {
            State::Idle | State::Draining(_) => Shown::Idle(self.last),
            State::Starting => Shown::Starting,
            State::Running(r) => Shown::Running { over: r.sent - r.out.is_some() as u8, ok: r.rtts.len() as u8 },
        }
    }

    /// The packet to send home now. Then call `sent` or `failed`, or neither
    /// if the dongle is still busy.
    pub fn packet(&mut self) -> Option<&[u8]> {
        match &mut self.state {
            State::Running(r) if r.out.is_none() => {
                r.packet = echo_packet(r.sent, self.me, self.run);
                Some(&r.packet)
            }
            State::Running(_) | State::Draining(_) => None,
            _ => self.answers.front().map(Vec::as_slice),
        }
    }

    /// The packet was handed to the dongle.
    pub fn sent(&mut self, now: u64) {
        if let State::Running(r) = &mut self.state {
            r.started.get_or_insert(now);
            r.out = Some(now);
            r.sent += 1;
        } else {
            self.answers.pop_front();
            self.answering_until = now + ANSWER_PAUSE_MS;
        }
    }

    pub fn failed(&mut self, now: u64, link: &Link) {
        if self.active() {
            self.finish(End::Failed, now, link);
        } else {
            self.answers.clear();
        }
    }

    /// Takes a received payload with its RSSI byte. Returns whether it
    /// belonged to a test.
    pub fn receive(&mut self, raw: &[u8], now: u64) -> bool {
        let Some((&rssi, data)) = raw.split_last() else { return false };
        match *data {
            [b'L', b'B', b'E', ..] => {
                if self.is_mine(data) {
                    // Never sent back, however late: that would go on forever.
                    self.echoed(data, rssi, now);
                } else if !self.active() {
                    self.answers.push_back(data.to_vec());
                    self.answering_until = now + ANSWER_PAUSE_MS;
                }
            }
            [b'L', b'B', b'S', count, size] | [b'L', b'B', b'S', count, size, _] => {
                if !self.active() {
                    self.answers = (0..count).map(|i| data_packet(i, size)).collect();
                    self.answering_until = now + ANSWER_PAUSE_MS;
                }
            }
            [b'L', b'B', b'D', ..] => {}
            _ => return false,
        }
        true
    }

    fn is_mine(&self, data: &[u8]) -> bool {
        data.get(4..HEAD) == Some(&tag(self.me, self.run))
    }

    fn echoed(&mut self, data: &[u8], rssi: u8, now: u64) {
        match &mut self.state {
            State::Running(r) if r.packet == data => {
                let Some(sent) = r.out.take() else { return };
                r.rtts.push(now.saturating_sub(sent) as u32);
                r.rssis.extend((rssi != 0).then(|| rssi as i16 - 256));
                r.last_end = now;
            }
            // Nothing else is on its way.
            State::Draining(_) => self.state = State::Idle,
            _ => {}
        }
    }

    /// Starts, times out and ends runs. Call after passing on everything
    /// received up to `now`.
    pub fn update(&mut self, now: u64, connected: bool, link: &mut Link) {
        if !connected {
            self.answers.clear();
            self.answering_until = 0;
            match self.state {
                State::Running(_) => self.finish(End::Failed, now, link),
                _ => self.state = State::Idle,
            }
        }
        let answering = self.answering(now);
        match &mut self.state {
            State::Starting if !answering && link.pause(now) => {
                self.run = self.run.wrapping_add(1);
                self.last = None;
                self.state = State::Running(Run {
                    started: None,
                    packet: Vec::new(),
                    out: None,
                    sent: 0,
                    last_end: now,
                    rtts: Vec::new(),
                    rssis: Vec::new(),
                });
            }
            State::Running(r) => {
                if r.out.is_some_and(|t| now >= t + ECHO_TIMEOUT_MS) {
                    r.out = None;
                    r.last_end = now;
                }
                if r.sent == ROUNDS && r.out.is_none() {
                    self.finish(End::Done, now, link);
                }
            }
            State::Draining(until) if now >= *until => self.state = State::Idle,
            _ => {}
        }
        // The dongle's note about a busy channel may be about the test.
        if self.busy(now) {
            self.resume = true;
        } else if std::mem::take(&mut self.resume) {
            link.resume();
        }
    }

    fn finish(&mut self, end: End, now: u64, link: &Link) {
        self.resume = true;
        let State::Running(mut r) = std::mem::replace(&mut self.state, State::Idle) else { return };
        let stop = if end == End::Done { r.last_end } else { now };
        // A round that was cut short is neither delivered nor lost.
        let sent = r.sent - r.out.is_some() as u8;
        let report = Report {
            end,
            sent,
            ok: r.rtts.len() as u8,
            elapsed_ms: if sent == r.sent { stop } else { r.last_end }.saturating_sub(r.started.unwrap_or(stop)),
            rssi: median(&mut r.rssis),
            rtt_ms: median(&mut r.rtts),
        };
        self.last = Some(report);
        if let Some(started) = r.started {
            let clock = &link.range.clock;
            self.rows.push(BenchRow { unix_ms: clock.unix_ms(started), synced: clock.synced(), report });
        }
    }
}

fn tag(me: u8, run: u16) -> [u8; 3] {
    [me, (run >> 8) as u8, run as u8]
}

fn echo_packet(index: u8, me: u8, run: u16) -> Vec<u8> {
    let mut p = vec![b'L', b'B', b'E', index];
    p.extend(tag(me, run));
    p.extend((p.len()..SIZE).map(|i| (i as u8).wrapping_mul(37) ^ index));
    p
}

fn data_packet(index: u8, size: u8) -> Vec<u8> {
    let mut p = vec![b'L', b'B', b'D', index];
    p.resize((size as usize).clamp(4, SIZE), index ^ 0x55);
    p
}

fn median<T: Ord + Copy>(values: &mut [T]) -> Option<T> {
    values.sort_unstable();
    values.get(values.len() / 2).copied()
}

#[cfg(test)]
mod tests {
    use super::super::frame::{Kind, Packet, Rx};
    use super::super::link::Tx;
    use super::*;

    /// Without the pings: a link that has nothing to do yet.
    fn running() -> (Bench, Link) {
        let (mut b, mut link) = (Bench::new(3, 0xFFFF), Link::new(3, 1, 0));
        b.toggle(0, &link);
        assert_eq!(b.shown(), Shown::Starting);
        b.update(0, true, &mut link);
        assert_eq!(b.shown(), Shown::Running { over: 0, ok: 0 });
        (b, link)
    }

    fn with_rssi(data: &[u8], rssi: u8) -> Vec<u8> {
        [data, &[rssi]].concat()
    }

    fn send(b: &mut Bench, now: u64) -> Vec<u8> {
        let p = b.packet().expect("a packet to send").to_vec();
        b.sent(now);
        p
    }

    #[test]
    fn a_run_with_a_lost_echo() {
        let (mut b, mut link) = running();
        let mut now = 1000;
        for i in 0..ROUNDS {
            let p = send(&mut b, now);
            assert_eq!((p.len(), &p[..7]), (SIZE, &[b'L', b'B', b'E', i, 3, 0, 0][..]));
            assert!(b.packet().is_none() && b.busy(now));
            if i == 2 {
                b.update(now + 3999, true, &mut link);
                assert!(b.packet().is_none());
                now += 4000;
            } else {
                now += 3000 + i as u64;
                assert!(b.receive(&with_rssi(&p, 160 + i), now));
                // Once is enough.
                assert!(b.receive(&with_rssi(&p, 160), now));
            }
            b.update(now, true, &mut link);
        }
        let r = Report { end: End::Done, sent: 6, ok: 5, elapsed_ms: 19_013, rssi: Some(-93), rtt_ms: Some(3003) };
        assert_eq!((b.shown(), r.bps()), (Shown::Idle(Some(r)), 414));
        assert!(!b.busy(now) && b.packet().is_none());
        assert_eq!(b.rows, [BenchRow { unix_ms: link.range.clock.unix_ms(1000), synced: false, report: r }]);
    }

    /// Both sides of the test use this code or its like: an echo that comes
    /// too late must not go back and forth.
    #[test]
    fn late_echoes_are_never_sent_back() {
        let (mut b, mut link) = running();
        let first = send(&mut b, 0);
        b.update(4000, true, &mut link);
        let second = send(&mut b, 4000);
        b.receive(&with_rssi(&first, 160), 4100);
        assert_eq!(b.shown(), Shown::Running { over: 1, ok: 0 });
        b.toggle(4200, &link);
        b.receive(&with_rssi(&second, 160), 6000);
        b.receive(&with_rssi(&first, 160), 6000);
        assert!(b.packet().is_none() && !b.busy(6000));
    }

    #[test]
    fn cancelling_waits_for_the_echo() {
        let (mut b, mut link) = running();
        let p = send(&mut b, 0);
        b.receive(&with_rssi(&p, 0), 3000);
        send(&mut b, 3000);
        b.toggle(3500, &link);
        let want = Report { end: End::Cancelled, sent: 1, ok: 1, elapsed_ms: 3000, rssi: None, rtt_ms: Some(3000) };
        assert_eq!(b.shown(), Shown::Idle(Some(want)));
        b.toggle(3600, &link);
        b.update(6999, true, &mut link);
        assert!(b.busy(6999) && b.packet().is_none());
        b.update(7000, true, &mut link);
        assert!(!b.busy(7000));
        // Before anything was sent, there is nothing to log.
        b.rows.clear();
        b.toggle(7000, &link);
        b.toggle(7001, &link);
        b.toggle(7002, &link);
        b.update(7003, true, &mut link);
        b.toggle(7004, &link);
        assert!(b.rows.is_empty() && !b.busy(7004));
    }

    #[test]
    fn unplugging_ends_it() {
        let (mut b, mut link) = running();
        send(&mut b, 0);
        b.update(100, false, &mut link);
        assert!(matches!(b.shown(), Shown::Idle(Some(Report { end: End::Failed, sent: 0, .. }))));
        assert!(!b.busy(100));
        b.toggle(200, &link);
        b.update(200, false, &mut link);
        assert!(!b.starting());
    }

    /// Home asks its dongle for the status a second after its answer, and
    /// would miss a packet then.
    #[test]
    fn waits_for_the_ping_and_the_pause_after_it() {
        let (mut b, mut link) = (Bench::new(3, 0), Link::new(3, 1, 0));
        link.next(0, true);
        let Some(Tx::Ping(ping)) = link.next(1000, true) else { panic!("no ping") };
        b.toggle(1100, &link);
        b.update(1100, true, &mut link);
        assert!(b.starting());
        let pong = Packet { kind: Kind::Pong, from: 1, to: 3, seq: ping.seq, unix: 0, home_rssi: None, home_count: 1 };
        link.receive(Rx::Packet(pong, None), 1600);
        b.update(2799, true, &mut link);
        assert!(b.starting());
        b.update(2800, true, &mut link);
        assert!(b.busy(2800));
    }

    #[test]
    fn a_lost_ping_is_settled_before_and_pings_go_on_after() {
        let (mut b, mut link) = (Bench::new(3, 0), Link::new(3, 1, 0));
        link.next(0, true);
        assert!(link.next(1000, true).is_some());
        b.toggle(1100, &link);
        link.timeout(3000);
        b.update(3000, true, &mut link);
        assert!(b.starting() && link.wants_status());
        link.asked();
        assert!(link.status(Some(false), 3050).is_some());
        b.update(3050, true, &mut link);
        assert!(b.busy(3050));
        send(&mut b, 3100);
        b.toggle(3200, &link);
        b.update(7100, true, &mut link);
        assert!(!b.busy(7100));
        // Clears the dongle's flags first.
        assert_eq!(link.next(7100, true), None);
        assert!(link.wants_status());
        link.asked();
        link.status(Some(true), 7150);
        assert!(matches!(link.next(7150, true), Some(Tx::Ping(_))));
    }

    #[test]
    fn answers_the_test_from_home() {
        let (mut b, mut link) = (Bench::new(3, 0), Link::new(3, 1, 0));
        let echo = b"LBE\x00 anything".to_vec();
        assert!(b.receive(&with_rssi(&echo, 160), 0));
        assert_eq!(send(&mut b, 10), echo);
        assert!(b.busy(4009) && !b.busy(4010));
        assert!(b.receive(b"LBS\x02\xFF\xA0", 5000));
        for i in 0..2 {
            let p = send(&mut b, 5000);
            assert_eq!((p.len(), &p[..5]), (SIZE, &[b'L', b'B', b'D', i, i ^ 0x55][..]));
        }
        assert!(b.packet().is_none());
        // Another size of the request, and what isn't one.
        assert!(b.receive(b"LBS\x01\x00\x01\xA0", 5000));
        assert_eq!(send(&mut b, 5000), b"LBD\0");
        assert!(!b.receive(b"HELLO\xA0", 5000) && !b.receive(b"", 5000));
        // Our own run waits until it is over.
        b.toggle(5000, &link);
        b.update(8999, true, &mut link);
        assert!(b.starting());
        b.update(9000, true, &mut link);
        assert!(!b.starting());
        assert!(b.receive(&with_rssi(&echo, 160), 9000));
        assert_ne!(b.packet().unwrap(), echo);
    }
}
