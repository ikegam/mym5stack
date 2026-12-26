//! State of a range test on the portable side, which runs only when wanted: when to ping, which pings
//! were answered, what else was heard. All times are ms since power-on.

use std::collections::VecDeque;

use super::clock::{Clock, Sync};
use super::csv::{Reply, Row};
use super::frame::{split_rssi, Kind, Packet, Rx};

pub const PING_EVERY_MS: u64 = 5000;
/// A pong normally takes about 0.8 s (SF9, 125 kHz, 16-byte packets).
pub const TIMEOUT_MS: u64 = 2000;
/// After the dongle gets power, its LoRa module needs a moment to start.
const FIRST_PING_MS: u64 = 1000;
/// Pings the delivery rate is taken over.
pub const RECENT: usize = 20;

/// Something received that wasn't the answer to a ping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Other {
    pub payload: Vec<u8>,
    pub rssi: Option<i16>,
}

pub struct Range {
    me: u8,
    home: u8,
    /// Whether pings go out by themselves.
    running: bool,
    next_ping: Option<u64>,
    seq: u16,
    /// The ping being waited for: number and when it was sent.
    pending: Option<(u16, u64)>,
    /// It has taken too long. It still needs its row, once it is known
    /// whether it was sent at all: see `settle`.
    expired: bool,
    recent: VecDeque<bool>,
    received: u32,
    pub clock: Clock,
    /// The latest finished ping.
    pub last: Option<Row>,
    /// Pings lost since the last answer.
    pub lost_in_a_row: u32,
    pub other: Option<Other>,
}

impl Range {
    pub fn new(me: u8, home: u8) -> Self {
        Self {
            me,
            home,
            running: true,
            next_ping: None,
            seq: 0,
            pending: None,
            expired: false,
            recent: VecDeque::new(),
            received: 0,
            clock: Clock::default(),
            last: None,
            lost_in_a_row: 0,
            other: None,
        }
    }

    pub fn running(&self) -> bool {
        self.running
    }

    /// Starts a new test, or stops it.
    pub fn run(&mut self, running: bool) {
        self.running = running;
        self.next_ping = None;
        if running {
            self.recent.clear();
            (self.last, self.lost_in_a_row) = (None, 0);
        }
    }

    /// A single ping, for the time in the answer.
    pub fn once(&mut self, now: u64) {
        self.next_ping = self.next_ping.or(Some(now));
    }

    /// Whether an answer may still come.
    pub fn waiting(&self) -> bool {
        self.pending.is_some() && !self.expired
    }

    /// Whether it is time for a ping.
    pub fn due(&mut self, now: u64) -> bool {
        if self.running {
            self.next_ping.get_or_insert(now + FIRST_PING_MS);
        }
        self.next_ping.is_some_and(|t| now >= t)
    }

    /// Makes the next ping due now if it would be within `ms`.
    pub fn hurry(&mut self, now: u64, ms: u64) {
        self.next_ping = self.next_ping.map(|t| if t <= now + ms { t.min(now) } else { t });
    }

    /// Answered and total among the last pings.
    pub fn delivery(&self) -> (usize, usize) {
        (self.recent.iter().filter(|&&ok| ok).count(), self.recent.len())
    }

    /// The ping to send now, if one is due.
    pub fn ping(&mut self, now: u64, connected: bool) -> Option<Packet> {
        if !connected {
            self.next_ping = None;
            self.pending = None; // says nothing about the radio link
            return None;
        }
        if !self.due(now) || self.pending.is_some() {
            return None;
        }
        let due = self.next_ping.unwrap_or(now);
        // Keeps the rhythm, but doesn't catch up after a long pause.
        self.next_ping = self.running.then_some((due + PING_EVERY_MS).max(now + TIMEOUT_MS));
        self.seq = self.seq.wrapping_add(1);
        self.pending = Some((self.seq, now));
        self.expired = false;
        Some(Packet::ping(self.me, self.home, self.seq, self.packet_time(now)))
    }

    /// The time for a packet; 0 while the clock isn't set from a pong.
    pub fn packet_time(&self, now: u64) -> u32 {
        if self.clock.synced() { (self.clock.unix_ms(now) / 1000) as u32 } else { 0 }
    }

    /// The ping could not be handed to the dongle, so it doesn't count.
    pub fn not_sent(&mut self) {
        self.pending = None;
    }

    /// Stops waiting for an answer that takes too long. Call after passing on
    /// everything received up to `now`.
    pub fn timeout(&mut self, now: u64) {
        let Some((seq, sent)) = self.pending.filter(|_| !self.expired) else { return };
        if now >= sent + TIMEOUT_MS {
            self.expired = true;
            // Already on the screen; counted when it is settled.
            self.last = Some(self.row(seq, sent, None, false));
        }
    }

    /// The row of a ping that went unanswered. `busy`: the dongle never sent
    /// it, which says nothing about the distance and doesn't count as lost.
    pub fn settle(&mut self, busy: bool) -> Option<Row> {
        let (seq, sent) = self.pending.take_if(|_| self.expired)?;
        if busy {
            self.last = Some(self.row(seq, sent, None, true));
            return self.last;
        }
        Some(self.finish(seq, sent, None))
    }

    /// Takes something received: the row of the ping it answers, if any, and
    /// a line for the log.
    pub fn receive(&mut self, rx: Rx, now: u64) -> (Option<Row>, String) {
        let mut line = self.log_line(&rx);
        let (packet, (payload, rssi)) = (if let Rx::Packet(p, _) = &rx { Some(*p) } else { None }, payload(&rx));
        let answer = packet.filter(|p| p.kind == Kind::Pong && p.from == self.home && p.to == self.me);
        let Some(p) = answer else {
            self.other = Some(Other { payload, rssi });
            return (None, line);
        };
        let Some((seq, sent)) = self.pending.filter(|&(seq, _)| seq == p.seq && !self.expired) else {
            line += " (late or repeated)";
            return (None, line);
        };
        self.pending = None;
        match self.clock.sync(p.unix, sent, now) {
            Sync::First => line += " (clock set)",
            Sync::Stepped(ms) => line += &format!(" (clock corrected by {ms} ms)"),
            Sync::Kept | Sync::Ignored => {}
        }
        let reply = Reply { rssi_tab5: rssi, rssi_home: p.home_rssi, rtt_ms: (now - sent) as u32, home_count: p.home_count };
        (Some(self.finish(seq, sent, Some(reply))), line)
    }

    /// Counts something received and describes it for the log.
    pub fn log_line(&mut self, rx: &Rx) -> String {
        self.received += 1;
        let (payload, rssi) = payload(rx);
        format!(
            "rx #{} {} rssi={} len={} hex={} text={:?}",
            self.received,
            describe(rx),
            rssi.map_or("none".into(), |r| format!("{r}dBm")),
            payload.len(),
            hex(&payload),
            String::from_utf8_lossy(&payload),
        )
    }

    fn finish(&mut self, seq: u16, sent: u64, reply: Option<Reply>) -> Row {
        if self.recent.len() == RECENT {
            self.recent.pop_front();
        }
        self.recent.push_back(reply.is_some());
        self.lost_in_a_row = if reply.is_some() { 0 } else { self.lost_in_a_row + 1 };
        let row = self.row(seq, sent, reply, false);
        self.last = Some(row);
        row
    }

    fn row(&self, seq: u16, sent: u64, reply: Option<Reply>, busy: bool) -> Row {
        Row { unix_ms: self.clock.unix_ms(sent), synced: self.clock.synced(), seq, reply, busy }
    }
}

fn payload(rx: &Rx) -> (Vec<u8>, Option<i16>) {
    match rx {
        Rx::Packet(p, rssi) => (p.encode().to_vec(), *rssi),
        Rx::Text(t, rssi) => (t.encode(), *rssi),
        Rx::Raw(b) => {
            let (payload, rssi) = split_rssi(b);
            (payload.to_vec(), rssi)
        }
    }
}

fn describe(rx: &Rx) -> String {
    match rx {
        Rx::Packet(p, _) if p.kind == Kind::Ping => format!("PING seq={} from={} unix={}", p.seq, p.from, p.unix),
        Rx::Packet(p, _) => format!(
            "{} seq={} from={} home_rssi={} home_count={} unix={}",
            if p.kind == Kind::Pong { "PONG" } else { "ACK" },
            p.seq,
            p.from,
            p.home_rssi.map_or("none".into(), |r| format!("{r}dBm")),
            p.home_count,
            p.unix
        ),
        Rx::Text(t, _) => format!("TEXT seq={} from={}", t.seq, t.from),
        Rx::Raw(_) => "DATA".into(),
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: u32 = 1_798_254_000;

    fn pong(seq: u16) -> Packet {
        Packet { kind: Kind::Pong, from: 1, to: 3, seq, unix: T, home_rssi: Some(-90), home_count: 4 }
    }

    /// Times out a ping that did go out.
    fn lose(r: &mut Range, now: u64) -> Option<Row> {
        r.timeout(now);
        r.settle(false)
    }

    /// A range test whose first ping went out at 1000.
    fn started() -> Range {
        let mut r = Range::new(3, 1);
        assert_eq!(r.ping(0, true), None);
        assert_eq!(r.ping(1000, true), Some(Packet::ping(3, 1, 1, 0)));
        r
    }

    #[test]
    fn answered_ping() {
        let mut r = started();
        assert!(r.waiting());
        let (row, line) = r.receive(Rx::Packet(pong(1), Some(-80)), 1500);
        let reply = Reply { rssi_tab5: Some(-80), rssi_home: Some(-90), rtt_ms: 500, home_count: 4 };
        // Sent 250 ms before the middle of the second T.
        assert_eq!(row, Some(Row { unix_ms: T as u64 * 1000 + 250, synced: true, seq: 1, reply: Some(reply), busy: false }));
        assert!(line.contains("PONG seq=1") && line.ends_with("(clock set)"), "{line}");
        assert!(!r.waiting());
        assert_eq!(lose(&mut r, 9000), None);
        // The next ping carries the time.
        assert_eq!(r.ping(6000, true), Some(Packet::ping(3, 1, 2, T + 5)));
    }

    #[test]
    fn lost_ping_and_its_late_answer() {
        let mut r = started();
        assert_eq!(lose(&mut r, 2999), None);
        assert_eq!(lose(&mut r, 3000), Some(Row { unix_ms: 1000, synced: false, seq: 1, reply: None, busy: false }));
        assert_eq!(lose(&mut r, 3001), None);
        let (row, line) = r.receive(Rx::Packet(pong(1), Some(-80)), 3100);
        assert!(row.is_none() && line.ends_with("(late or repeated)"));
        assert!(!r.clock.synced());
        assert_eq!(r.lost_in_a_row, 1);
    }

    #[test]
    fn a_ping_that_was_never_sent_is_not_lost() {
        let mut r = started();
        assert_eq!(r.settle(true), None); // the answer may still come
        r.timeout(3000);
        assert!(!r.waiting() && r.last.is_some_and(|l| !l.busy));
        assert_eq!(r.ping(6000, true), None); // needs its row first
        assert_eq!(r.settle(true), Some(Row { unix_ms: 1000, synced: false, seq: 1, reply: None, busy: true }));
        assert_eq!((r.delivery(), r.lost_in_a_row, r.last.unwrap().busy), ((0, 0), 0, true));
        assert_eq!(r.ping(6000, true).unwrap().seq, 2);
    }

    #[test]
    fn only_our_own_answer_counts() {
        let mut r = started();
        for p in [Packet { to: 4, ..pong(1) }, Packet { from: 2, ..pong(1) }, pong(2), Packet::ping(1, 3, 1, 0)] {
            assert_eq!(r.receive(Rx::Packet(p, None), 1200).0, None);
        }
        assert!(r.waiting());
        assert!(r.receive(Rx::Packet(pong(1), None), 1300).0.is_some());
        assert_eq!(r.receive(Rx::Packet(pong(1), None), 1400).0, None);
    }

    #[test]
    fn steady_rhythm_while_connected() {
        let mut r = started();
        for i in 1..10u64 {
            let due = 1000 + i * 5000;
            lose(&mut r, due - 1);
            assert_eq!(r.ping(due - 1, true), None);
            assert!(r.ping(due + i, true).is_some()); // a little late each time
        }
        // A long pause isn't followed by a burst.
        lose(&mut r, 100_000);
        assert!(r.ping(100_000, true).is_some());
        lose(&mut r, 102_000);
        assert!(r.ping(102_000, true).is_some());
    }

    #[test]
    fn unplugging_is_not_a_loss() {
        let mut r = started();
        assert_eq!(r.ping(1500, false), None);
        assert_eq!(lose(&mut r, 9000), None);
        // Replugged: the module starts again, the numbers go on.
        assert_eq!(r.ping(10_000, true), None);
        assert_eq!(r.ping(11_000, true).unwrap().seq, 2);
        r.not_sent();
        assert_eq!(lose(&mut r, 20_000), None);
        assert_eq!(r.delivery(), (0, 0));
    }

    #[test]
    fn stopped_and_started_again() {
        let mut r = started();
        r.run(false);
        lose(&mut r, 9000);
        assert!((9000..99_000).all(|now| r.ping(now, true).is_none()));
        r.once(99_000);
        assert_eq!(r.ping(99_000, true).unwrap().seq, 2);
        lose(&mut r, 102_000);
        assert_eq!(r.ping(200_000, true), None);
        r.run(true);
        assert_eq!((r.delivery(), r.lost_in_a_row, r.last), ((0, 0), 0, None));
        assert_eq!(r.ping(200_000, true), None);
        assert_eq!(r.ping(201_000, true).unwrap().seq, 3);
    }

    #[test]
    fn rate_over_the_last_twenty() {
        let mut r = Range::new(3, 1);
        r.ping(0, true);
        for i in 1..=30u16 {
            let now = r.next_ping.unwrap();
            assert_eq!(r.ping(now, true).unwrap().seq, i);
            if i <= 25 {
                r.receive(Rx::Packet(pong(i), Some(-80)), now + 500);
            } else {
                lose(&mut r, now + 2000);
            }
        }
        assert_eq!((r.delivery(), r.lost_in_a_row), ((15, 20), 5));
    }

    #[test]
    fn other_data_is_kept_and_logged() {
        let mut r = started();
        let (row, line) = r.receive(Rx::Raw(b"HELLO\xC7".to_vec()), 1100);
        assert_eq!(line, "rx #1 DATA rssi=-57dBm len=5 hex=48 45 4c 4c 4f text=\"HELLO\"");
        assert_eq!((row, r.other.unwrap().rssi), (None, Some(-57)));
    }
}
