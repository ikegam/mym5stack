//! Text messages to and from one other station, called home here. Typed ones
//! wait in a queue until it has confirmed them, and go out when it can be heard.
//! `link` has one `Chat` for each station and decides when something may be sent.
//!
//! They go by CoAP to the program at home. If home answers pings but not CoAP
//! (a firewall, or no `lora0` there), they go as the older text packets, which
//! don't tell when the message was written.

use std::collections::VecDeque;

use super::clock::to_rtc;
use super::e220::coap::{Answer, Exchange, Outbox, Post, Seen};
use super::frame::Text;

/// A message of 120 bytes and its confirmation take up to 2.2 s (CoAP, SF9,
/// 125 kHz).
pub const ACK_TIMEOUT_MS: u64 = 3000;
/// Old packets: the first time and 3 retries.
pub const TRIES: u32 = 4;
/// Home counts as in range for so long after it was heard. It answers a ping
/// every 5 s.
const IN_RANGE_MS: u64 = 8000;
/// Before CoAP is tried again when only the old packets worked.
const OLD_WAY_MS: u64 = 600_000;
/// Before trying again on a busy channel: at least this, and at most as much
/// again, so that two senders don't keep colliding.
const BUSY_MS: u64 = 300;
/// After both ways have failed although home can be heard.
const PAUSE_MS: u64 = 30_000;
/// Pause after the dongle refused a message.
const REFUSED_MS: u64 = 1000;
/// Messages kept for the screen; unfinished ones always stay.
const KEEP: usize = 8;
/// Received old packets remembered to recognize a repeat.
const REMEMBER: usize = 8;
/// A message that took longer is shown with the time it was written.
const LATE_S: u64 = 60;
/// Japan.
const ZONE_S: u32 = 9 * 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Received,
    Queued,
    /// Sent at least once, not confirmed yet.
    Sent,
    Delivered,
    /// Refused by home, or no room to keep it.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    id: Option<u32>,
    pub text: String,
    pub state: State,
}

/// One try after the other, as long as home is in range.
enum Attempt {
    Coap(Exchange),
    Old { tries: u32, next: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Out {
    /// A CoAP request and its message ID.
    Coap(u16, Vec<u8>),
    Old(Text),
}

pub struct Chat {
    me: u8,
    home: u8,
    outbox: Outbox,
    seen: Seen,
    messages: VecDeque<Message>,
    old_seen: VecDeque<(u16, String)>,
    attempt: Option<Attempt>,
    /// Whether home has taken the last one that went by CoAP.
    coap_works: bool,
    /// Use the old packets until then.
    old_until: Option<u64>,
    /// When something was sent, and how long an answer to that may take.
    sent: Option<u64>,
    answer_until: Option<u64>,
    /// When home was last heard, and when by an old packet such as a pong.
    heard: Option<u64>,
    old_heard: Option<u64>,
    gave_up: Option<u64>,
    mid: u16,
    random: u32,
    unsaved: (bool, bool),
    /// How often in a row it was heard, but didn't take a message by CoAP.
    failures: u32,
    /// Received and not looked at yet.
    pub unread: u32,
}

impl Chat {
    /// `seed` should be random: ids that start over after a restart could
    /// make a new message look like a repeat.
    pub fn new(me: u8, home: u8, seed: u32) -> Self {
        Self {
            me,
            home,
            outbox: Outbox::default(),
            seen: Seen::default(),
            messages: VecDeque::new(),
            old_seen: VecDeque::new(),
            attempt: None,
            coap_works: false,
            old_until: None,
            sent: None,
            answer_until: None,
            heard: None,
            old_heard: None,
            gave_up: None,
            mid: (seed >> 8) as u16,
            random: seed,
            unsaved: (false, false),
            failures: 0,
            unread: 0,
        }
    }

    /// The address of the other station.
    pub fn peer(&self) -> u8 {
        self.home
    }

    /// Whether it seems to have no program that takes messages.
    pub fn no_service(&self) -> bool {
        self.failures > 0
    }

    /// Continues with what an earlier run has saved.
    pub fn restore(&mut self, outbox: Option<Outbox>, seen: Option<Seen>) {
        self.seen = seen.unwrap_or_default();
        self.outbox = outbox.unwrap_or_default();
        for p in self.outbox.iter() {
            self.messages.push_back(Message { id: p.id, text: p.text.clone(), state: State::Queued });
        }
    }

    /// The queue as a file, if it has changed since the last call.
    pub fn save_outbox(&mut self) -> Option<String> {
        std::mem::take(&mut self.unsaved.0).then(|| self.outbox.encode())
    }

    /// The same for what was received.
    pub fn save_seen(&mut self) -> Option<String> {
        std::mem::take(&mut self.unsaved.1).then(|| self.seen.encode())
    }

    pub fn messages(&self) -> impl Iterator<Item = &Message> {
        self.messages.iter()
    }

    /// How many are not delivered yet.
    pub fn waiting_count(&self) -> usize {
        self.outbox.len()
    }

    fn random(&mut self) -> u32 {
        // Goes through all numbers before one comes again.
        self.random = self.random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        self.random
    }

    /// Queues a message. `written`: Unix time, 0 if unknown.
    pub fn queue(&mut self, text: String, written: u32) {
        let id = self.random();
        let kept = self.outbox.push(id, written, text.clone());
        self.unsaved.0 |= kept;
        self.add(kept.then_some(id), text, if kept { State::Queued } else { State::Failed });
    }

    /// Shows a message that came some other way than through this.
    pub fn show(&mut self, text: String) {
        self.unread += 1;
        self.add(None, text, State::Received);
    }

    fn add(&mut self, id: Option<u32>, text: String, state: State) {
        self.messages.push_back(Message { id, text, state });
        while self.messages.len() > KEEP {
            let finished = |m: &Message| !matches!(m.state, State::Queued | State::Sent);
            let Some(i) = self.messages.iter().position(finished) else { break };
            self.messages.remove(i);
        }
    }

    fn mark(&mut self, state: State) {
        let id = self.outbox.front().and_then(|p| p.id);
        if let Some(m) = self.messages.iter_mut().find(|m| id.is_some() && m.id == id) {
            m.state = state;
        }
    }

    /// Something valid came from the program at home. `old`: not by CoAP.
    pub fn heard(&mut self, now: u64, old: bool) {
        self.heard = Some(now);
        if old {
            self.old_heard = Some(now);
        }
    }

    /// Whether an answer may be on its way.
    pub fn waiting(&self) -> bool {
        self.answer_until.is_some()
    }

    /// Whether `next` has something to send.
    pub fn due(&self, now: u64) -> bool {
        if self.waiting() || self.outbox.is_empty() {
            return false;
        }
        match &self.attempt {
            Some(Attempt::Coap(e)) => e.due(now),
            Some(Attempt::Old { next, .. }) => now >= *next,
            // Not blindly: only where home has been heard since the last failure.
            None => self.heard.is_some_and(|t| now < t + IN_RANGE_MS && self.gave_up.is_none_or(|g| t > g)),
        }
    }

    /// What to send now, if something is due.
    pub fn next(&mut self, now: u64) -> Option<Out> {
        if !self.due(now) {
            return None;
        }
        let post = self.outbox.front()?.clone();
        if self.attempt.is_none() {
            self.old_until = self.old_until.filter(|&t| now < t);
            self.attempt = Some(if self.old_until.is_some() {
                Attempt::Old { tries: 0, next: now }
            } else {
                self.mid = self.mid.wrapping_add(1);
                let random = self.random() >> 8;
                Attempt::Coap(Exchange::new(&post, self.mid, random))
            });
        }
        self.mark(State::Sent);
        let spread = (self.random() >> 8) as u64 % ACK_TIMEOUT_MS;
        self.sent = Some(now);
        self.answer_until = Some(now + ACK_TIMEOUT_MS);
        Some(match self.attempt.as_mut()? {
            Attempt::Coap(e) => {
                e.sent(now);
                Out::Coap(self.mid, e.packet().to_vec())
            }
            Attempt::Old { tries, next } => {
                *tries += 1;
                *next = now + ACK_TIMEOUT_MS + spread;
                // The same number every time, also after a restart.
                Out::Old(Text { from: self.me, to: self.home, seq: post.id.unwrap_or(0) as u16, text: post.text })
            }
        })
    }

    /// The last packet didn't get out, so it doesn't count; again at `next`.
    fn uncount(&mut self, again: u64) {
        let none = match &mut self.attempt {
            Some(Attempt::Coap(e)) => {
                e.not_sent(again);
                e.tries() == 0
            }
            Some(Attempt::Old { tries, next }) => {
                *tries = tries.saturating_sub(1);
                *next = again;
                *tries == 0
            }
            None => return,
        };
        if none {
            self.mark(State::Queued);
        }
    }

    /// The dongle didn't take the packet.
    pub fn not_sent(&mut self, now: u64) {
        if self.answer_until.take().is_some() {
            self.uncount(now + REFUSED_MS);
        }
    }

    /// The dongle is gone.
    pub fn disconnected(&mut self) {
        self.answer_until = None;
        self.heard = None;
        if self.attempt.take().is_some() {
            self.mark(State::Queued);
        }
    }

    /// The dongle never sent the last packet, as the channel stayed busy.
    pub fn busy(&mut self, now: u64) {
        if !self.waiting() {
            let pause = BUSY_MS + (self.random() >> 8) as u64 % BUSY_MS;
            self.uncount(now + pause);
        }
    }

    /// Home sent something instead of confirming: stop waiting, so that it
    /// can be answered.
    pub fn interrupted(&mut self) {
        self.answer_until = None;
    }

    /// Call after passing on everything received up to `now`.
    pub fn timeout(&mut self, now: u64) {
        self.answer_until = self.answer_until.filter(|&t| now < t);
        if self.waiting() {
            return;
        }
        let since_sent = |t: Option<u64>| t.is_some_and(|t| self.sent.is_some_and(|s| t > s));
        match &self.attempt {
            // Home hears us, but doesn't take this. If it did before, a
            // collision is more likely.
            Some(Attempt::Coap(e)) if !self.coap_works && e.tries() >= 2 && since_sent(self.old_heard) => {
                self.old_until = Some(now + OLD_WAY_MS);
                self.attempt = None;
            }
            Some(Attempt::Coap(e)) if e.dead(now) => {
                self.coap_works = false;
                // It may answer pings and never take this: less and less often.
                let pause = if self.failures == 0 { 0 } else { PAUSE_MS << self.failures.min(5) };
                self.failures += 1;
                self.give_up(now + pause.min(OLD_WAY_MS));
            }
            Some(Attempt::Old { tries: TRIES.., .. }) => {
                self.old_until = None;
                self.give_up(now + PAUSE_MS);
            }
            _ => {}
        }
    }

    /// Until home is heard after `until`.
    fn give_up(&mut self, until: u64) {
        self.attempt = None;
        self.gave_up = Some(until);
        self.mark(State::Queued);
    }

    fn finish(&mut self, state: State) {
        self.mark(state);
        self.outbox.pop();
        self.unsaved.0 = true;
        self.attempt = None;
        self.answer_until = None;
        self.gave_up = None;
        self.failures = 0;
    }

    /// Takes the confirmation of an old packet, even a late one; false if it
    /// isn't for the message being sent.
    pub fn ack(&mut self, seq: u16) -> bool {
        let ours = matches!(self.attempt, Some(Attempt::Old { tries: 1.., .. }))
            && self.outbox.front().is_some_and(|p| p.id.unwrap_or(0) as u16 == seq);
        if ours {
            self.finish(State::Delivered);
        }
        ours
    }

    /// The same for CoAP.
    pub fn answer(&mut self, data: &[u8], now: u64) -> Option<Answer> {
        let Some(Attempt::Coap(e)) = &self.attempt else { return None };
        let answer = e.answer(data)?;
        self.coap_works = answer != Answer::NotNow;
        match answer {
            Answer::Taken => self.finish(State::Delivered),
            Answer::Refused => self.finish(State::Failed),
            Answer::NotNow => {
                self.answer_until = None;
                self.give_up(now);
            }
        }
        Some(answer)
    }

    /// Takes a message that came by CoAP; false if it is a repeat. `unix`: the
    /// time now, if known.
    pub fn receive(&mut self, from: u8, post: &Post, unix: Option<u64>) -> bool {
        if let Some(id) = post.id {
            if !self.seen.first(from, id) {
                return false;
            }
            self.unsaved.1 = true;
        }
        let late = post.written != 0 && unix.is_some_and(|u| u >= post.written as u64 + LATE_S);
        let written = if late { written_at(post.written, unix.unwrap_or(0)) } else { String::new() };
        self.show(written + &post.text);
        true
    }

    /// The same for an old packet from home.
    pub fn receive_old(&mut self, seq: u16, text: &str) -> bool {
        if self.old_seen.iter().any(|(s, t)| *s == seq && t == text) {
            return false;
        }
        if self.old_seen.len() == REMEMBER {
            self.old_seen.pop_front();
        }
        self.old_seen.push_back((seq, text.into()));
        self.show(text.into());
        true
    }
}

/// "(14:41) ", with the date if that was half a day ago or more.
fn written_at(written: u32, now: u64) -> String {
    let [_, minute, hour, _, day, month, _] = to_rtc(written.saturating_add(ZONE_S));
    if now - written as u64 >= 12 * 3600 {
        format!("({month:x}/{day:x} {hour:02x}:{minute:02x}) ")
    } else {
        format!("({hour:02x}:{minute:02x}) ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAKEN: [u8; 2] = [0x60, 0x44];

    fn states(c: &Chat) -> Vec<State> {
        c.messages().map(|m| m.state).collect()
    }

    fn chat() -> Chat {
        let mut c = Chat::new(3, 1, 12345);
        c.heard(0, true);
        c
    }

    fn reply(kind: [u8; 2], mid: u16) -> Vec<u8> {
        [kind, mid.to_be_bytes()].concat()
    }

    fn coap(o: Option<Out>) -> (u16, String) {
        let Some(Out::Coap(mid, p)) = o else { panic!("{o:?}") };
        (mid, String::from_utf8_lossy(&p[19..]).into())
    }

    #[test]
    fn delivered_in_order() {
        let mut c = chat();
        assert_eq!(c.next(0), None);
        c.queue("a".into(), 0);
        c.queue("b".into(), 0);
        let (mid, text) = coap(c.next(0));
        assert_eq!((text.as_str(), c.next(1)), ("a", None));
        assert_eq!(states(&c), [State::Sent, State::Queued]);
        assert_eq!(c.answer(&reply(TAKEN, mid.wrapping_add(1)), 2), None);
        assert_eq!(c.answer(&reply(TAKEN, mid), 2), Some(Answer::Taken));
        assert_eq!(c.answer(&reply(TAKEN, mid), 2), None);
        assert_eq!(coap(c.next(2)), (mid.wrapping_add(1), "b".into()));
        assert_eq!(states(&c), [State::Delivered, State::Sent]);
    }

    /// Runs until `end`, with a pong every 5 s if `pongs`: what was sent when.
    fn run(c: &mut Chat, from: u64, end: u64, pongs: bool) -> Vec<(u64, Out)> {
        let mut sent = vec![];
        for now in (from..end).step_by(100) {
            if pongs && now % 5000 == 0 {
                c.heard(now, true);
            }
            c.timeout(now);
            sent.extend(c.next(now).map(|o| (now, o)));
        }
        sent
    }

    #[test]
    fn out_of_range_it_waits_and_goes_when_home_is_heard() {
        let mut c = chat();
        c.queue("a".into(), 0);
        c.queue("b".into(), 0);
        // Three tries, then quiet for an hour.
        assert_eq!(run(&mut c, 0, 3_600_000, false).len(), 3);
        assert_eq!(states(&c), [State::Queued, State::Queued]);
        c.heard(3_600_000, true);
        let (mid, text) = coap(c.next(3_600_000));
        assert_eq!(text, "a");
        c.answer(&reply(TAKEN, mid), 3_601_000);
        // Heard long ago is not in range.
        assert_eq!(c.next(3_609_000), None);
        c.heard(3_700_000, false);
        assert_eq!(coap(c.next(3_700_000)).1, "b");
    }

    #[test]
    fn a_late_answer_counts() {
        let mut c = chat();
        c.queue("a".into(), 0);
        let (mid, _) = coap(c.next(0));
        c.timeout(ACK_TIMEOUT_MS);
        assert!(!c.waiting());
        assert_eq!(c.answer(&reply(TAKEN, mid), 3100), Some(Answer::Taken));
        assert_eq!(states(&c), [State::Delivered]);
    }

    #[test]
    fn the_old_way_if_home_hears_us_but_takes_no_coap() {
        let mut c = chat();
        c.queue("a".into(), 0);
        c.queue("b".into(), 0);
        let sent = run(&mut c, 0, 12_000, true);
        let Some((at, Out::Old(t))) = sent.iter().find(|s| matches!(s.1, Out::Old(_))) else { panic!("{sent:?}") };
        assert!((6000..=10_000).contains(at), "{at}");
        assert_eq!((t.from, t.to, t.text.as_str()), (3, 1, "a"));
        assert!(!c.ack(t.seq.wrapping_add(1)) && c.ack(t.seq) && !c.ack(t.seq));
        // The next goes that way at once.
        c.heard(20_000, true);
        let Some(Out::Old(b)) = c.next(20_000) else { panic!() };
        assert!(c.ack(b.seq));
        // Later, CoAP gets another chance.
        c.queue("c".into(), 0);
        c.heard(700_000, true);
        assert_eq!(coap(c.next(700_000)).1, "c");
        assert_eq!(states(&c), [State::Delivered, State::Delivered, State::Sent]);
    }

    #[test]
    fn collisions_do_not_lead_to_the_old_way() {
        let mut c = chat();
        c.queue("a".into(), 0);
        c.queue("b".into(), 0);
        let (mid, _) = coap(c.next(0));
        c.answer(&reply(TAKEN, mid), 100);
        let sent = run(&mut c, 100, 24_000, true);
        assert!(sent.len() == 3 && sent.iter().all(|s| matches!(s.1, Out::Coap(..))), "{sent:?}");
        // But not forever.
        assert!(run(&mut c, 24_000, 60_000, true).iter().any(|s| matches!(s.1, Out::Old(_))));
    }

    /// Neither way works although pongs come: it stays, at a moderate pace.
    #[test]
    fn never_lost_and_not_too_often() {
        let mut c = chat();
        c.queue("a".into(), 0);
        let sent = run(&mut c, 0, 600_000, true);
        assert!((50..90).contains(&sent.len()), "{}", sent.len());
        assert!(sent.windows(2).all(|w| w[1].0 - w[0].0 >= ACK_TIMEOUT_MS));
        assert_eq!(c.waiting_count(), 1);
    }

    #[test]
    fn refused_goes_away_and_no_service_waits() {
        let mut c = chat();
        c.queue("a".into(), 0);
        c.queue("b".into(), 0);
        let (mid, _) = coap(c.next(0));
        assert_eq!(c.answer(&reply([0x60, 0x80], mid), 1), Some(Answer::Refused));
        let (mid, _) = coap(c.next(2));
        assert_eq!(c.answer(&reply([0x70, 0], mid), 3), Some(Answer::NotNow));
        assert_eq!(states(&c), [State::Failed, State::Queued]);
        assert_eq!(c.next(4), None);
        c.heard(5, false);
        assert!(c.next(5).is_some());
    }

    #[test]
    fn a_packet_that_was_not_sent_costs_no_try() {
        let mut c = chat();
        c.queue("a".into(), 0);
        for i in 0..20 {
            let now = i * 5000;
            assert!(c.next(now).is_some());
            if i % 2 == 0 {
                c.not_sent(now);
                assert_eq!(c.next(now + 999), None);
            } else {
                c.timeout(now + ACK_TIMEOUT_MS);
                c.busy(now + ACK_TIMEOUT_MS);
                assert_eq!(c.next(now + ACK_TIMEOUT_MS + BUSY_MS - 1), None);
            }
            assert_eq!(states(&c), [State::Queued]);
        }
    }

    #[test]
    fn the_queue_survives_a_restart() {
        let mut c = chat();
        assert_eq!((c.save_outbox(), c.save_seen()), (None, None));
        for t in ["a", "b", "c"] {
            c.queue(t.into(), 7);
        }
        let (mid, _) = coap(c.next(0));
        c.answer(&reply(TAKEN, mid), 1);
        let p = Post { id: Some(9), written: 0, text: "x".into() };
        assert!(c.receive(1, &p, None));
        let (outbox, seen) = (c.save_outbox().unwrap(), c.save_seen().unwrap());
        assert_eq!((c.save_outbox(), c.save_seen()), (None, None));

        let mut c = Chat::new(3, 1, 999);
        c.restore(Outbox::decode(&outbox), Seen::decode(&seen));
        assert_eq!(states(&c), [State::Queued, State::Queued]);
        assert!(!c.receive(1, &p, None));
        c.heard(0, true);
        assert_eq!(coap(c.next(0)).1, "b");
    }

    #[test]
    fn late_messages_show_when_they_were_written() {
        let mut c = chat();
        let written = 1_798_254_000; // 2026-12-26 12:00 in Japan
        for (id, late) in [59, 60, 12 * 3600].into_iter().enumerate() {
            let p = Post { id: Some(id as u32), written, text: "x".into() };
            c.receive(1, &p, Some(written as u64 + late));
        }
        c.receive(1, &Post { id: Some(7), written, text: "x".into() }, None);
        let shown: Vec<_> = c.messages().map(|m| m.text.as_str()).collect();
        assert_eq!(shown, ["x", "(12:00) x", "(12/26 12:00) x", "x"]);
    }

    #[test]
    fn repeats_are_dropped() {
        let mut c = chat();
        assert!(c.receive_old(1, "x"));
        assert!(!c.receive_old(1, "x"));
        assert!(c.receive_old(2, "x") && c.receive_old(1, "y"));
        // From programs without ids, the same text may come twice.
        let p = Post { id: None, written: 0, text: "x".into() };
        assert!(c.receive(2, &p, None) && c.receive(2, &p, None));
        assert_eq!(c.messages().count(), 5);
    }

    #[test]
    fn old_messages_go_but_never_unsent_ones() {
        let mut c = chat();
        for i in 0..40 {
            c.queue(i.to_string(), 0);
            c.receive_old(i, "in");
        }
        let queued = states(&c).iter().filter(|s| **s == State::Queued).count();
        assert_eq!((queued, c.waiting_count()), (Outbox::MAX, Outbox::MAX));
        for i in 0..Outbox::MAX {
            c.heard(0, true);
            let (mid, text) = coap(c.next(0));
            assert_eq!(text, i.to_string());
            c.answer(&reply(TAKEN, mid), 0);
        }
        c.receive_old(99, "last");
        assert_eq!(c.messages().count(), KEEP);
        assert_eq!(c.messages().last().unwrap().text, "last");
    }
}
