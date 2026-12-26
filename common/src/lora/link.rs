//! Shares the dongle between the range test and text messages: one thing is
//! sent at a time, and nothing new while an answer may still come. All times
//! are ms since power-on.
//!
//! The dongle drops a packet when the channel stays busy for 100 ms. Whether
//! that is why an answer is missing, only its status tells. But asking for
//! that loses whatever the dongle is receiving, so it waits until the moment
//! something else would be sent, which would lose it anyway.

use std::collections::VecDeque;

use super::chat::{Chat, Out};
use super::csv::{Note, Row};
use super::e220::coap::Post;
use super::frame::{Kind, Packet, Rx, Text};
use super::net::{self, Got};
use super::range::Range;

/// An acknowledgement needs up to 0.5 s (SF9); nothing answers it.
const ACK_QUIET_MS: u64 = 600;
/// After the dongle gets power, its LoRa module needs a moment to start.
const START_MS: u64 = 1000;
/// After a piece of an IP packet: the next one, as long as they can be, is in
/// by then.
const MORE_MS: u64 = 1800;
/// Between an IP answer and the next thing sent.
const ANSWERED_MS: u64 = 100;
/// A ping due this soon after an IP answer goes out right away. Later, it would
/// often meet the other side's next packet.
const EARLY_MS: u64 = 3000;
/// Home asks its dongle for the status up to 1.3 s after an answer. A long
/// packet would be lost then.
const SETTLE_MS: u64 = 1200;
/// Before home is asked again for the time.
const SYNC_AGAIN_MS: u64 = 600_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tx {
    Ping(Packet),
    Ack(Packet),
    Text(Text),
    /// To whom, message ID, and the radio packet.
    Coap(u8, u16, Vec<u8>),
}

impl Tx {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Tx::Ping(p) | Tx::Ack(p) => p.encode().to_vec(),
            Tx::Text(t) => t.encode(),
            Tx::Coap(_, _, packet) => packet.clone(),
        }
    }

    /// For the log.
    pub fn name(&self) -> String {
        match self {
            Tx::Ping(p) => format!("PING seq={}", p.seq),
            Tx::Ack(p) => format!("ACK seq={}", p.seq),
            Tx::Text(t) => format!("TEXT seq={}", t.seq),
            Tx::Coap(to, mid, _) => format!("COAP POST to={to} mid={mid}"),
        }
    }

    pub fn to(&self) -> u8 {
        match self {
            Tx::Ping(p) | Tx::Ack(p) => p.to,
            Tx::Text(t) => t.to,
            Tx::Coap(to, ..) => *to,
        }
    }
}

/// What was sent last, if no answer has shown that it went out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unsure {
    Ping,
    Text,
    Ack,
}

/// The question to the dongle for its status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ask {
    No,
    Wanted,
    Out,
}

pub struct Link {
    me: u8,
    home: u8,
    pub range: Range,
    /// One for each station, home first.
    pub chats: Vec<Chat>,
    /// Whose message was sent last.
    talking: usize,
    seed: u32,
    /// Not before then another ping for the time.
    next_sync: u64,
    /// Messages to confirm: from whom, number and RSSI.
    acks: VecDeque<(u8, u16, Option<i16>)>,
    ready: Option<u64>,
    quiet_until: u64,
    /// Nothing new until then, because of IP packets.
    held_until: u64,
    unsure: Option<Unsure>,
    ask: Ask,
    /// When something last came in.
    heard: Option<u64>,
    /// Messages for the log; the caller takes them out.
    pub notes: Vec<Note>,
}

impl Link {
    /// See [`Chat::new`] for `seed`.
    pub fn new(me: u8, home: u8, seed: u32) -> Self {
        Self {
            me,
            home,
            range: Range::new(me, home),
            chats: vec![Chat::new(me, home, seed)],
            talking: 0,
            seed,
            next_sync: 0,
            acks: VecDeque::new(),
            ready: None,
            quiet_until: 0,
            held_until: 0,
            unsure: None,
            ask: Ask::No,
            heard: None,
            notes: Vec::new(),
        }
    }

    /// The station that answers the range test.
    pub fn home(&self) -> u8 {
        self.home
    }

    /// The messages with a station.
    pub fn chat(&mut self, peer: u8) -> &mut Chat {
        let i = self.chats.iter().position(|c| c.peer() == peer).unwrap_or_else(|| {
            let seed = self.seed.wrapping_add((peer as u32) << 16);
            self.chats.push(Chat::new(self.me, peer, seed));
            self.chats.len() - 1
        });
        &mut self.chats[i]
    }

    /// Sends a message as soon as that station is in range.
    pub fn say(&mut self, to: u8, text: String, now: u64) {
        self.note(&text, true, now);
        let written = self.unix(now).unwrap_or(0) as u32;
        self.chat(to).queue(text, written);
    }

    /// Something valid came from a station by IP. Without the time, home is
    /// asked for it.
    pub fn heard_from(&mut self, from: u8, now: u64) {
        self.chat(from).heard(now, false);
        if from == self.home && !self.range.clock.synced() && now >= self.next_sync {
            self.next_sync = now + SYNC_AGAIN_MS;
            self.range.once(now);
        }
    }

    /// Whether nothing else is to be sent or expected, so that a ping by IP may
    /// go out.
    pub fn idle(&mut self, now: u64) -> bool {
        !self.waiting(now)
            && now >= self.held_until
            && self.acks.is_empty()
            && !self.range.due(now)
            && !self.chats.iter().any(|c| c.due(now))
    }

    /// A ping by IP went out; its answer may take `wait_ms`.
    pub fn ip_pinged(&mut self, now: u64, wait_ms: u64) {
        self.held_until = now + wait_ms;
        self.resume();
    }

    /// Unix time in s, if known.
    fn unix(&self, now: u64) -> Option<u64> {
        let clock = &self.range.clock;
        clock.is_set().then(|| clock.unix_ms(now) / 1000)
    }

    /// For those who ask over the network.
    pub fn status_text(&self, now: u64) -> String {
        let rssi = self.range.last.and_then(|r| r.reply).and_then(|r| r.rssi_tab5);
        format!(
            "rssi={} waiting={} uptime={}",
            rssi.map_or("none".into(), |r| r.to_string()),
            self.chats.iter().map(Chat::waiting_count).sum::<usize>(),
            now / 1000
        )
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
            self.chats.iter_mut().for_each(Chat::disconnected);
            self.acks.clear();
            self.ready = None;
            self.unsure = None;
            self.ask = Ask::No;
            return None;
        }
        let ready = *self.ready.get_or_insert(now + START_MS);
        if self.waiting(now) || now < self.held_until {
            return None;
        }
        if self.acks.is_empty() && !self.range.due(now) && (now < ready || !self.chats.iter().any(|c| c.due(now))) {
            return None;
        }
        if self.unsure.is_some() {
            self.ask = Ask::Wanted;
            return None;
        }
        if let Some((to, seq, home_rssi)) = self.acks.pop_front() {
            self.quiet_until = now + ACK_QUIET_MS;
            self.unsure = Some(Unsure::Ack);
            let unix = self.range.packet_time(now);
            let ack = Packet { kind: Kind::Ack, from: self.me, to, seq, unix, home_rssi, home_count: 0 };
            return Some(Tx::Ack(ack));
        }
        if let Some(p) = self.range.ping(now, true) {
            self.unsure = Some(Unsure::Ping);
            return Some(Tx::Ping(p));
        }
        if now < ready {
            return None;
        }
        // In turn, so that one who takes nothing doesn't hold up the others.
        let n = self.chats.len();
        let i = (1..=n).map(|i| (self.talking + i) % n).find(|&i| self.chats[i].due(now))?;
        self.talking = i;
        let peer = self.chats[i].peer();
        let out = self.chats[i].next(now)?;
        self.unsure = Some(Unsure::Text);
        Some(match out {
            Out::Old(text) => Tx::Text(text),
            Out::Coap(mid, request) => Tx::Coap(peer, mid, net::request(self.me, peer, mid as u8, &request)),
        })
    }

    /// Whether an answer, also the dongle's, may still come. Sending would
    /// lose it.
    pub fn waiting(&self, now: u64) -> bool {
        self.range.waiting() || self.chats.iter().any(Chat::waiting) || now < self.quiet_until || self.ask != Ask::No
    }

    /// Part of an IP packet came in, and the rest will follow.
    pub fn ip_begun(&mut self, now: u64) {
        self.heard = Some(now);
        self.held_until = now + MORE_MS;
    }

    /// An IP packet is complete. A message in it is shown.
    pub fn ip_done(&mut self, got: Option<Got>, now: u64) {
        self.heard = Some(now);
        self.held_until = 0;
        match got {
            Some(Got::Text(from, text)) => {
                self.note(&text, false, now);
                self.chat(from).show(text);
            }
            Some(Got::Post(from, post)) => {
                self.chat(from).heard(now, false);
                self.post(from, &post, now);
            }
            Some(Got::Request(from)) => self.chat(from).heard(now, false),
            Some(Got::Answer(from, data)) => {
                let chat = self.chat(from);
                if chat.answer(&data, now).is_some() {
                    chat.heard(now, false);
                    if self.unsure == Some(Unsure::Text) && self.chats[self.talking].peer() == from {
                        self.unsure = None;
                    }
                }
            }
            Some(Got::Pinged(_) | Got::Pong(..)) | None => {}
        }
    }

    fn post(&mut self, from: u8, post: &Post, now: u64) {
        let unix = self.unix(now);
        if self.chat(from).receive(from, post, unix) {
            self.note(&post.text, false, now);
        }
    }

    /// An IP answer, or a part of it, is on the air for `air_ms`. If it didn't because of a busy
    /// channel, that says nothing about the next ping.
    pub fn ip_sent(&mut self, now: u64, air_ms: u64) {
        self.held_until = now + air_ms + ANSWERED_MS;
        self.range.hurry(self.held_until, EARLY_MS);
        self.resume();
    }

    /// Instead of `next`, before a throughput test: whether everything has
    /// been answered and settled. May want the status first.
    pub fn pause(&mut self, now: u64) -> bool {
        if self.waiting(now) || now < self.held_until {
            return false;
        }
        if self.unsure.is_some() {
            self.ask = Ask::Wanted;
            return false;
        }
        self.heard.is_none_or(|t| now >= t + SETTLE_MS)
    }

    /// After a throughput test: whether the channel was busy then says nothing
    /// about the next packet, so the dongle is asked before that.
    pub fn resume(&mut self) {
        self.unsure = self.unsure.or(Some(Unsure::Ack));
    }

    /// Whether the dongle should be asked for its status now. Then call
    /// `asked`, and `status` with the answer.
    pub fn wants_status(&self) -> bool {
        self.ask == Ask::Wanted
    }

    pub fn asked(&mut self) {
        self.ask = Ask::Out;
    }

    /// Takes whether the last packet was dropped for a busy channel, `None` if
    /// the dongle didn't say: the row of a ping that went unanswered.
    pub fn status(&mut self, busy: Option<bool>, now: u64) -> Option<Row> {
        self.ask = Ask::No;
        let busy = busy == Some(true);
        match self.unsure.take()? {
            Unsure::Ping => self.range.settle(busy),
            Unsure::Text => {
                if busy {
                    self.chats[self.talking].busy(now);
                }
                None
            }
            Unsure::Ack => None, // home repeats its message
        }
    }

    /// `tx` could not be handed to the dongle. A lost acknowledgement needs
    /// nothing: home repeats its message.
    pub fn not_sent(&mut self, tx: &Tx, now: u64) {
        self.unsure = None;
        match tx {
            Tx::Ping(_) => self.range.not_sent(),
            Tx::Text(_) | Tx::Coap(..) => self.chats[self.talking].not_sent(now),
            Tx::Ack(_) => {}
        }
    }

    /// Takes something received: the row of the ping it answers, if any, and
    /// a line for the log.
    pub fn receive(&mut self, rx: Rx, now: u64) -> (Option<Row>, String) {
        self.heard = Some(now);
        let ours = |from, to| from == self.home && to == self.me;
        match &rx {
            Rx::Text(t, rssi) if ours(t.from, t.to) => {
                let mut line = self.range.log_line(&rx);
                self.chat(t.from).heard(now, true);
                self.chat(t.from).interrupted();
                self.acks.push_back((t.from, t.seq, *rssi));
                if self.chat(t.from).receive_old(t.seq, &t.text) {
                    self.note(&t.text, false, now);
                } else {
                    line += " (repeated)";
                }
                (None, line)
            }
            Rx::Packet(p, _) if p.kind == Kind::Ack && ours(p.from, p.to) => {
                self.chat(p.from).heard(now, true);
                let mut line = self.range.log_line(&rx);
                if !self.chat(p.from).ack(p.seq) {
                    line += " (late or repeated)";
                } else if self.unsure == Some(Unsure::Text) {
                    self.unsure = None;
                }
                (None, line)
            }
            _ => {
                if matches!(&rx, Rx::Packet(p, _) if p.kind == Kind::Pong && ours(p.from, p.to)) {
                    self.chats[0].heard(now, true);
                }
                let (row, line) = self.range.receive(rx, now);
                if row.is_some() {
                    self.unsure = None;
                }
                (row, line)
            }
        }
    }

    /// Stops waiting for what has gone unanswered for too long. Call after
    /// passing on everything received up to `now`.
    pub fn timeout(&mut self, now: u64) {
        self.chats.iter_mut().for_each(|c| c.timeout(now));
        self.range.timeout(now);
    }
}

#[cfg(test)]
mod tests {
    use super::super::chat::State;
    use super::*;

    /// What is sent next by a dongle that always finds the channel free.
    fn next(l: &mut Link, now: u64, connected: bool) -> Option<Tx> {
        let tx = l.next(now, connected);
        if !l.wants_status() {
            return tx;
        }
        l.asked();
        assert_eq!(l.next(now, connected), None);
        l.status(Some(false), now);
        l.next(now, connected)
    }

    fn text(seq: u16, s: &str) -> Rx {
        Rx::Text(Text { from: 1, to: 3, seq, text: s.into() }, Some(-70))
    }

    fn answer(kind: Kind, seq: u16) -> Rx {
        let p = Packet { kind, from: 1, to: 3, seq, unix: 1_798_254_000, home_rssi: Some(-90), home_count: 1 };
        Rx::Packet(p, Some(-80))
    }

    /// Home's answer to a CoAP request, as it comes out of the network code.
    fn taken(tx: &Tx) -> Option<Got> {
        let Tx::Coap(_, mid, _) = tx else { panic!("{tx:?}") };
        Some(Got::Answer(1, [[0x60, 0x44], mid.to_be_bytes()].concat()))
    }

    fn is_coap(tx: &Option<Tx>, text: &str) -> bool {
        matches!(tx, Some(Tx::Coap(_, _, p)) if p.windows(text.len()).any(|w| w == text.as_bytes()))
    }

    /// Ping 1 is out since 1000.
    fn started() -> Link {
        let mut l = Link::new(3, 1, 500);
        assert_eq!(next(&mut l, 0, true), None);
        assert!(matches!(next(&mut l, 1000, true), Some(Tx::Ping(_))));
        l
    }

    #[test]
    fn a_message_waits_for_the_ping_and_the_ping_for_the_message() {
        let mut l = started();
        l.say(1, "hi".into(), 1100);
        assert_eq!(next(&mut l, 1100, true), None);
        assert!(l.receive(answer(Kind::Pong, 1), 1500).0.is_some());
        l.say(1, "next".into(), 1500);
        let tx = next(&mut l, 4000, true);
        assert!(is_coap(&tx, "hi"));
        // The next ping is due at 6000.
        l.timeout(6500);
        assert_eq!(next(&mut l, 6500, true), None);
        l.ip_done(taken(&tx.unwrap()), 6600);
        assert_eq!(l.chats[0].messages().next().unwrap().state, State::Delivered);
        assert!(matches!(next(&mut l, 6600, true), Some(Tx::Ping(p)) if p.seq == 2));
    }

    /// Home answers one ping and then is gone: whatever is sent, the one before
    /// has timed out.
    #[test]
    fn one_at_a_time_and_pings_go_on() {
        let mut l = Link::new(3, 1, 0);
        l.say(1, "a".into(), 0);
        l.say(1, "b".into(), 0);
        let mut sent: Vec<(u64, Tx)> = Vec::new();
        for now in (0..60_000).step_by(50) {
            if now == 1500 {
                l.receive(answer(Kind::Pong, 1), now);
                sent.clear();
            }
            l.timeout(now);
            if let Some(tx) = next(&mut l, now, true) {
                if let Some((at, last)) = sent.last() {
                    let wait = if matches!(last, Tx::Ping(_)) { 2000 } else { 3000 };
                    assert!(now - at >= wait, "{last:?} at {at}, {tx:?} at {now}");
                }
                sent.push((now, tx));
            }
        }
        let texts = sent.iter().filter(|(_, tx)| matches!(tx, Tx::Coap(..))).count();
        assert_eq!(texts, 3);
        assert!(sent.len() - texts >= 11, "{} pings", sent.len() - texts);
        assert!(l.chats[0].messages().all(|m| m.state == State::Queued));
    }

    #[test]
    fn messages_from_home_are_confirmed_every_time_and_noted_once() {
        let mut l = started();
        l.receive(answer(Kind::Pong, 1), 1500);
        for now in [2000, 3000] {
            l.receive(text(9, "come home"), now);
            let Some(Tx::Ack(a)) = next(&mut l, now, true) else { panic!() };
            assert_eq!((a.kind, a.from, a.to, a.seq, a.home_rssi), (Kind::Ack, 3, 1, 9, Some(-70)));
        }
        assert_eq!(l.notes.len(), 1);
        assert_eq!((l.notes[0].sent, l.notes[0].synced, l.notes[0].text.as_str()), (false, true, "come home"));
        // The confirmation gets time to go out.
        l.say(1, "ok".into(), 3010);
        assert_eq!(next(&mut l, 3599, true), None);
        assert!(is_coap(&next(&mut l, 3600, true), "ok"));
        // Home talks instead of confirming: answer it, then try again.
        l.receive(text(10, "hello?"), 4000);
        l.timeout(4000);
        assert!(matches!(next(&mut l, 4000, true), Some(Tx::Ack(_))));
        assert_eq!(next(&mut l, 4600, true), None);
        assert!(l.receive(answer(Kind::Pong, 9), 4700).0.is_none());
        let again = (4700..10_000).find_map(|now| next(&mut l, now, true));
        assert!(matches!(again, Some(Tx::Ping(_)))); // due at 6000
    }

    #[test]
    fn other_peoples_messages_are_other_data() {
        let mut l = started();
        for (from, to) in [(2, 3), (1, 4)] {
            l.receive(Rx::Text(Text { from, to, seq: 1, text: "x".into() }, None), 1100);
        }
        assert_eq!(l.chats[0].messages().count(), 0);
        assert!(l.range.other.is_some() && l.notes.is_empty());
    }

    #[test]
    fn unplugging_keeps_the_message() {
        let mut l = started();
        l.receive(answer(Kind::Pong, 1), 1500);
        l.say(1, "hi".into(), 1500);
        assert!(is_coap(&next(&mut l, 1500, true), "hi"));
        assert_eq!(next(&mut l, 1600, false), None);
        assert_eq!(l.chats[0].messages().next().unwrap().state, State::Queued);
        assert_eq!(next(&mut l, 9000, true), None);
        assert!(matches!(next(&mut l, 10_000, true), Some(Tx::Ping(p)) if p.seq == 2));
        l.receive(answer(Kind::Pong, 2), 11_000);
        let tx = next(&mut l, 12_000, true).unwrap();
        l.not_sent(&tx, 12_000);
        assert_eq!(next(&mut l, 12_999, true), None);
        assert_eq!(next(&mut l, 13_000, true), Some(tx));
    }

    /// The status is only asked for when something would be sent, never while
    /// an answer may come.
    #[test]
    fn a_ping_on_a_busy_channel() {
        let mut l = started();
        for now in 1001..6000 {
            l.timeout(now);
            assert_eq!((l.next(now, true), l.wants_status()), (None, false), "{now}");
        }
        assert_eq!((l.next(6000, true), l.wants_status()), (None, true));
        l.asked();
        assert_eq!((l.next(6001, true), l.wants_status()), (None, false));
        assert!(l.status(Some(true), 6010).unwrap().busy);
        assert!(matches!(l.next(6010, true), Some(Tx::Ping(p)) if p.seq == 2));
        // No status counts as lost, as without this.
        l.timeout(8010);
        assert_eq!((l.next(11_000, true), l.wants_status()), (None, true));
        assert!(!l.status(None, 11_400).unwrap().busy);
    }

    #[test]
    fn a_message_on_a_busy_channel_is_repeated_soon() {
        let mut l = started();
        l.receive(answer(Kind::Pong, 1), 1500);
        l.say(1, "hi".into(), 1500);
        let first = l.next(1500, true);
        assert!(is_coap(&first, "hi"));
        l.timeout(4500);
        // Asked when the message or the ping at 6000 is due.
        let at = (4500..=6000).find(|&t| l.next(t, true).is_none() && l.wants_status()).unwrap();
        assert_eq!(l.status(Some(true), at), None);
        assert_eq!(l.next(at + 299, true).filter(|t| is_coap(&Some(t.clone()), "")), None);
        l.receive(answer(Kind::Pong, 2), at + 400);
        assert_eq!(l.next(at + 600, true).or_else(|| next(&mut l, at + 600, true)), first);
        // An answer makes the question unnecessary.
        l.ip_done(taken(&first.unwrap()), 10_990);
        assert!(matches!(l.next(11_000, true), Some(Tx::Ping(_))));
    }

    #[test]
    fn coap_messages_are_shown_and_noted_once() {
        let mut l = started();
        let post = Post { id: Some(5), written: 1_798_250_400, text: "later".into() };
        l.receive(answer(Kind::Pong, 1), 1500);
        l.ip_done(Some(Got::Post(1, post.clone())), 2000);
        l.ip_done(Some(Got::Post(1, post.clone())), 9000);
        l.ip_done(Some(Got::Post(2, post)), 9000); // another station's number
        let shown: Vec<_> = l.chats[0].messages().map(|m| m.text.clone()).collect();
        assert_eq!(shown, ["(11:00) later"]);
        assert_eq!((l.chat(2).messages().count(), l.chat(2).unread), (1, 1));
        assert_eq!((l.notes.len(), l.notes[0].text.as_str()), (2, "later"));
        assert_eq!(l.status_text(9999), "rssi=-80 waiting=0 uptime=9");
    }

    #[test]
    fn ip_packets_hold_back_pings_and_show_their_text() {
        let mut l = Link::new(3, 1, 500);
        assert_eq!(next(&mut l, 0, true), None);
        l.ip_begun(900);
        assert_eq!(next(&mut l, 1000, true), None);
        assert!(!l.waiting(1000)); // so an answer may go out
        l.ip_done(Some(Got::Text(1, "from a program".into())), 1100);
        assert_eq!(l.chats[0].messages().next().unwrap().state, State::Received);
        assert_eq!((l.notes.len(), l.notes[0].sent), (1, false));
        l.ip_sent(1200, 800);
        assert_eq!(next(&mut l, 2000, true), None);
        // The dongle is asked first, to forget about the answer.
        assert_eq!(l.next(3000, true), None);
        assert!(l.wants_status());
        assert!(matches!(next(&mut l, 3000, true), Some(Tx::Ping(_))));
        assert!(l.waiting(3100));
        // If the rest never comes, pings go on.
        l.receive(answer(Kind::Pong, 1), 3700);
        l.ip_begun(5000);
        assert!(matches!(next(&mut l, 8000, true), Some(Tx::Ping(_))));
        // After an answer, the ping due at 13000 comes early.
        l.receive(answer(Kind::Pong, 2), 8700);
        l.ip_sent(9500, 800);
        assert!(matches!(next(&mut l, 10_400, true), Some(Tx::Ping(_))));
    }

    #[test]
    fn stations_take_turns_and_only_those_that_are_there() {
        let mut l = Link::new(3, 1, 500);
        l.range.run(false);
        l.say(1, "to one".into(), 0);
        l.say(2, "to two".into(), 0);
        l.say(2, "again".into(), 0);
        assert!((0..5000).all(|now| next(&mut l, now, true).is_none()));
        l.heard_from(2, 5000);
        assert!(!l.idle(5000));
        let tx = next(&mut l, 5000, true);
        assert!(is_coap(&tx, "to two") && tx.as_ref().unwrap().to() == 2);
        // Only from that station.
        l.ip_done(taken(tx.as_ref().unwrap()), 5500);
        assert!(l.waiting(5500));
        let Some(Got::Answer(_, data)) = taken(&tx.unwrap()) else { panic!() };
        l.ip_done(Some(Got::Answer(2, data)), 5600);
        assert_eq!(l.chat(2).messages().next().unwrap().state, State::Delivered);
        assert_eq!(l.chat(1).messages().next().unwrap().state, State::Queued);
        // Home is there, too: its message, before the second one to the other
        // station, and the time.
        l.heard_from(1, 5700);
        assert!(matches!(next(&mut l, 5700, true), Some(Tx::Ping(_))));
        l.receive(answer(Kind::Pong, 1), 6300);
        assert_eq!(next(&mut l, 6300, true).unwrap().to(), 1);
        assert!(l.range.clock.synced());
    }

    #[test]
    fn one_who_takes_no_messages_is_bothered_less_and_less() {
        let mut l = Link::new(3, 1, 500);
        l.range.run(false);
        l.say(2, "x".into(), 0);
        let mut sent = 0;
        for now in (0..3_600_000).step_by(100) {
            if now % 30_000 == 0 {
                l.heard_from(2, now);
            }
            l.timeout(now);
            sent += next(&mut l, now, true).is_some() as u32;
        }
        assert!((6..45).contains(&sent), "{sent}");
        assert!(l.chat(2).no_service() && l.chat(2).waiting_count() == 1);
    }
}
