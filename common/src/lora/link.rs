//! Shares the dongle between the range test and text messages: one thing is
//! sent at a time, and nothing new while an answer may still come. All times
//! are ms since power-on.

use std::collections::VecDeque;

use super::chat::Chat;
use super::csv::{Note, Row};
use super::frame::{Kind, Packet, Rx, Text};
use super::range::Range;

/// An acknowledgement needs about 0.2 s; nothing answers it.
const ACK_QUIET_MS: u64 = 400;
/// After the dongle gets power, its LoRa module needs a moment to start.
const START_MS: u64 = 1000;
/// Pause after the dongle refused a message.
const REFUSED_MS: u64 = 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tx {
    Ping(Packet),
    Ack(Packet),
    Text(Text),
}

impl Tx {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Tx::Ping(p) | Tx::Ack(p) => p.encode().to_vec(),
            Tx::Text(t) => t.encode(),
        }
    }

    /// For the log.
    pub fn name(&self) -> String {
        match self {
            Tx::Ping(p) => format!("PING seq={}", p.seq),
            Tx::Ack(p) => format!("ACK seq={}", p.seq),
            Tx::Text(t) => format!("TEXT seq={}", t.seq),
        }
    }
}

pub struct Link {
    me: u8,
    home: u8,
    pub range: Range,
    pub chat: Chat,
    /// Messages to confirm: number and RSSI.
    acks: VecDeque<(u16, Option<i16>)>,
    ready: Option<u64>,
    quiet_until: u64,
    /// Messages for the log; the caller takes them out.
    pub notes: Vec<Note>,
}

impl Link {
    /// See [`Chat::new`] for `first_seq`.
    pub fn new(me: u8, home: u8, first_seq: u16) -> Self {
        Self {
            me,
            home,
            range: Range::new(me, home),
            chat: Chat::new(me, home, first_seq),
            acks: VecDeque::new(),
            ready: None,
            quiet_until: 0,
            notes: Vec::new(),
        }
    }

    /// Sends a typed message as soon as possible.
    pub fn say(&mut self, text: String, now: u64) {
        self.note(&text, true, now);
        self.chat.queue(text);
    }

    fn note(&mut self, text: &str, sent: bool, now: u64) {
        let clock = &self.range.clock;
        self.notes.push(Note { unix_ms: clock.unix_ms(now), synced: clock.synced(), sent, text: text.into() });
    }

    /// What to send now. A due ping goes before messages, so that retries
    /// don't stop the range test.
    pub fn next(&mut self, now: u64, connected: bool) -> Option<Tx> {
        if !connected {
            self.range.ping(now, false);
            self.chat.not_sent();
            self.acks.clear();
            self.ready = None;
            return None;
        }
        let ready = *self.ready.get_or_insert(now + START_MS);
        if self.range.waiting() || self.chat.waiting() || now < self.quiet_until {
            return None;
        }
        if let Some((seq, home_rssi)) = self.acks.pop_front() {
            self.quiet_until = now + ACK_QUIET_MS;
            let unix = self.range.packet_time(now);
            let ack = Packet { kind: Kind::Ack, from: self.me, to: self.home, seq, unix, home_rssi, home_count: 0 };
            return Some(Tx::Ack(ack));
        }
        if let Some(p) = self.range.ping(now, true) {
            return Some(Tx::Ping(p));
        }
        if now < ready {
            return None;
        }
        self.chat.next(now).map(Tx::Text)
    }

    /// `tx` could not be handed to the dongle. A lost acknowledgement needs
    /// nothing: home repeats its message.
    pub fn not_sent(&mut self, tx: &Tx, now: u64) {
        match tx {
            Tx::Ping(_) => self.range.not_sent(),
            Tx::Text(_) => {
                self.chat.not_sent();
                self.quiet_until = now + REFUSED_MS;
            }
            Tx::Ack(_) => {}
        }
    }

    /// Takes something received: the row of the ping it answers, if any, and
    /// a line for the log.
    pub fn receive(&mut self, rx: Rx, now: u64) -> (Option<Row>, String) {
        let ours = |from, to| from == self.home && to == self.me;
        match &rx {
            Rx::Text(t, rssi) if ours(t.from, t.to) => {
                let mut line = self.range.log_line(&rx);
                self.chat.interrupted(now);
                self.acks.push_back((t.seq, *rssi));
                if self.chat.receive(t.seq, &t.text) {
                    self.note(&t.text, false, now);
                } else {
                    line += " (repeated)";
                }
                (None, line)
            }
            Rx::Packet(p, _) if p.kind == Kind::Ack && ours(p.from, p.to) => {
                let mut line = self.range.log_line(&rx);
                if !self.chat.ack(p.seq) {
                    line += " (late or repeated)";
                }
                (None, line)
            }
            _ => self.range.receive(rx, now),
        }
    }

    /// Ends what has gone unanswered for too long: the row of a lost ping.
    /// Call after passing on everything received up to `now`.
    pub fn timeout(&mut self, now: u64) -> Option<Row> {
        self.chat.timeout(now);
        self.range.timeout(now)
    }
}

#[cfg(test)]
mod tests {
    use super::super::chat::State;
    use super::*;

    fn text(seq: u16, s: &str) -> Rx {
        Rx::Text(Text { from: 1, to: 3, seq, text: s.into() }, Some(-70))
    }

    fn answer(kind: Kind, seq: u16) -> Rx {
        let p = Packet { kind, from: 1, to: 3, seq, unix: 1_798_254_000, home_rssi: Some(-90), home_count: 1 };
        Rx::Packet(p, Some(-80))
    }

    /// Ping 1 is out since 1000.
    fn started() -> Link {
        let mut l = Link::new(3, 1, 500);
        assert_eq!(l.next(0, true), None);
        assert!(matches!(l.next(1000, true), Some(Tx::Ping(_))));
        l
    }

    #[test]
    fn a_message_waits_for_the_ping_and_the_ping_for_the_message() {
        let mut l = started();
        l.say("hi".into(), 1100);
        assert_eq!(l.next(1100, true), None);
        assert!(l.receive(answer(Kind::Pong, 1), 1500).0.is_some());
        l.say("next".into(), 1500);
        assert!(matches!(l.next(4000, true), Some(Tx::Text(t)) if t.seq == 500 && t.text == "hi"));
        // The next ping is due at 6000.
        l.timeout(6500);
        assert_eq!(l.next(6500, true), None);
        l.receive(answer(Kind::Ack, 500), 6600);
        assert_eq!(l.chat.messages().next().unwrap().state, State::Delivered);
        assert!(matches!(l.next(6600, true), Some(Tx::Ping(p)) if p.seq == 2));
    }

    /// Nobody answers: whatever is sent, the one before has timed out.
    #[test]
    fn one_at_a_time_and_pings_go_on() {
        let mut l = Link::new(3, 1, 0);
        l.say("a".into(), 0);
        l.say("b".into(), 0);
        let mut sent: Vec<(u64, Tx)> = Vec::new();
        for now in (0..60_000).step_by(50) {
            l.timeout(now);
            if let Some(tx) = l.next(now, true) {
                if let Some((at, last)) = sent.last() {
                    let wait = if matches!(last, Tx::Ping(_)) { 2000 } else { 3000 };
                    assert!(now - at >= wait, "{last:?} at {at}, {tx:?} at {now}");
                }
                sent.push((now, tx));
            }
        }
        let texts = sent.iter().filter(|(_, tx)| matches!(tx, Tx::Text(_))).count();
        assert_eq!(texts, 8);
        assert!(sent.len() - texts >= 11, "{} pings", sent.len() - texts);
        assert!(l.chat.messages().all(|m| m.state == State::Failed));
    }

    #[test]
    fn messages_from_home_are_confirmed_every_time_and_noted_once() {
        let mut l = started();
        l.receive(answer(Kind::Pong, 1), 1500);
        for now in [2000, 3000] {
            l.receive(text(9, "come home"), now);
            let Some(Tx::Ack(a)) = l.next(now, true) else { panic!() };
            assert_eq!((a.kind, a.from, a.to, a.seq, a.home_rssi), (Kind::Ack, 3, 1, 9, Some(-70)));
        }
        assert_eq!(l.notes.len(), 1);
        assert_eq!((l.notes[0].sent, l.notes[0].synced, l.notes[0].text.as_str()), (false, true, "come home"));
        // The confirmation gets time to go out.
        l.say("ok".into(), 3010);
        assert_eq!(l.next(3399, true), None);
        assert!(matches!(l.next(3400, true), Some(Tx::Text(_))));
        // Home talks instead of confirming: answer it, then try again.
        l.receive(text(10, "hello?"), 4000);
        l.timeout(4000);
        assert!(matches!(l.next(4000, true), Some(Tx::Ack(_))));
        assert!(matches!(l.next(4400, true), Some(Tx::Text(_))));
    }

    #[test]
    fn other_peoples_messages_are_other_data() {
        let mut l = started();
        for (from, to) in [(2, 3), (1, 4)] {
            l.receive(Rx::Text(Text { from, to, seq: 1, text: "x".into() }, None), 1100);
        }
        assert_eq!(l.chat.messages().count(), 0);
        assert!(l.range.other.is_some() && l.notes.is_empty());
    }

    #[test]
    fn unplugging_keeps_the_message() {
        let mut l = started();
        l.receive(answer(Kind::Pong, 1), 1500);
        l.say("hi".into(), 1500);
        assert!(matches!(l.next(1500, true), Some(Tx::Text(_))));
        assert_eq!(l.next(1600, false), None);
        assert_eq!(l.chat.messages().next().unwrap().state, State::Queued);
        assert_eq!(l.next(9000, true), None);
        assert!(matches!(l.next(10_000, true), Some(Tx::Ping(_))));
        l.timeout(12_000);
        let tx = l.next(12_000, true).unwrap();
        l.not_sent(&tx, 12_000);
        assert_eq!(l.next(12_999, true), None);
        assert_eq!(l.next(13_000, true), Some(tx));
    }
}
