//! Text messages to and from home: sending with retries, and dropping
//! repeats. `link` decides when a message may go out.

use std::collections::VecDeque;

use super::frame::Text;

/// A message of 120 bytes and its acknowledgement take about 1.5 s (SF9,
/// 125 kHz).
pub const ACK_TIMEOUT_MS: u64 = 3000;
/// The first time and 3 retries.
pub const TRIES: u32 = 4;
/// Messages kept for the screen; unfinished ones always stay.
const KEEP: usize = 8;
/// Received messages remembered to recognize a repeat.
const REMEMBER: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Received,
    Queued,
    /// Sent at least once, not confirmed yet.
    Sent,
    Delivered,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub text: String,
    pub state: State,
}

impl Message {
    fn unfinished(&self) -> bool {
        matches!(self.state, State::Queued | State::Sent)
    }
}

pub struct Chat {
    me: u8,
    home: u8,
    /// Number of the message whose turn it is.
    seq: u16,
    tries: u32,
    /// When to stop waiting for the acknowledgement.
    deadline: Option<u64>,
    messages: VecDeque<Message>,
    seen: VecDeque<(u16, String)>,
}

impl Chat {
    /// `first_seq` should be random: numbers that start over after a restart
    /// could make a new message look like a repeat.
    pub fn new(me: u8, home: u8, first_seq: u16) -> Self {
        Self {
            me,
            home,
            seq: first_seq,
            tries: 0,
            deadline: None,
            messages: VecDeque::new(),
            seen: VecDeque::new(),
        }
    }

    pub fn messages(&self) -> impl Iterator<Item = &Message> {
        self.messages.iter()
    }

    /// Whether a message is out and unconfirmed.
    pub fn waiting(&self) -> bool {
        self.deadline.is_some()
    }

    pub fn queue(&mut self, text: String) {
        self.add(text, State::Queued);
    }

    /// Shows a message that came some other way than through this protocol.
    pub fn show(&mut self, text: String) {
        self.add(text, State::Received);
    }

    fn add(&mut self, text: String, state: State) {
        self.messages.push_back(Message { text, state });
        while self.messages.len() > KEEP {
            let Some(i) = self.messages.iter().position(|m| !m.unfinished()) else { break };
            self.messages.remove(i);
        }
    }

    fn current(&mut self) -> Option<&mut Message> {
        self.messages.iter_mut().find(|m| m.unfinished())
    }

    /// Whether `next` has something to send, or to give up.
    pub fn due(&self) -> bool {
        !self.waiting() && self.messages.iter().any(Message::unfinished)
    }

    /// The packet to send now, if there is one and none is out.
    pub fn next(&mut self, now: u64) -> Option<Text> {
        if self.waiting() {
            return None;
        }
        let m = self.current()?;
        m.state = State::Sent;
        let text = m.text.clone();
        self.tries += 1;
        self.deadline = Some(now + ACK_TIMEOUT_MS);
        Some(Text { from: self.me, to: self.home, seq: self.seq, text })
    }

    /// The packet didn't get out, so the attempt doesn't count.
    pub fn not_sent(&mut self) {
        if self.deadline.take().is_some() {
            self.uncount();
        }
    }

    fn uncount(&mut self) {
        self.tries = self.tries.saturating_sub(1);
        if self.tries == 0 {
            if let Some(m) = self.current() {
                m.state = State::Queued;
            }
        }
    }

    /// Home sent a message instead of confirming: stop waiting, so that it
    /// can be answered.
    pub fn interrupted(&mut self, now: u64) {
        self.deadline = self.deadline.map(|_| now);
    }

    /// Call after passing on everything received up to `now`.
    pub fn timeout(&mut self, now: u64) {
        if self.deadline.is_some_and(|t| now >= t) {
            self.deadline = None;
        }
    }

    /// Call after a timeout, before the next try. `busy`: the dongle never
    /// sent the packet, so the attempt doesn't count.
    pub fn settle(&mut self, busy: bool) {
        if self.waiting() {
            return;
        }
        if busy {
            self.uncount();
        } else if self.tries >= TRIES {
            self.finish(State::Failed);
        }
    }

    /// Takes an acknowledgement, even a late one; false if it isn't for the
    /// message being sent.
    pub fn ack(&mut self, seq: u16) -> bool {
        let ours = seq == self.seq && self.tries > 0;
        if ours {
            self.finish(State::Delivered);
        }
        ours
    }

    fn finish(&mut self, state: State) {
        if let Some(m) = self.current() {
            m.state = state;
        }
        self.deadline = None;
        self.tries = 0;
        self.seq = self.seq.wrapping_add(1);
    }

    /// Takes a message from home; false if it is a repeat.
    pub fn receive(&mut self, seq: u16, text: &str) -> bool {
        if self.seen.iter().any(|(s, t)| *s == seq && t == text) {
            return false;
        }
        if self.seen.len() == REMEMBER {
            self.seen.pop_front();
        }
        self.seen.push_back((seq, text.into()));
        self.add(text.into(), State::Received);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn states(c: &Chat) -> Vec<State> {
        c.messages().map(|m| m.state).collect()
    }

    #[test]
    fn delivered_in_order() {
        let mut c = Chat::new(3, 1, 0xFFFF);
        assert_eq!(c.next(0), None);
        c.queue("a".into());
        c.queue("b".into());
        assert_eq!(c.next(0), Some(Text { from: 3, to: 1, seq: 0xFFFF, text: "a".into() }));
        assert_eq!(c.next(1), None);
        assert_eq!(states(&c), [State::Sent, State::Queued]);
        assert!(!c.ack(5) && c.ack(0xFFFF) && !c.ack(0xFFFF));
        assert_eq!(c.next(2).map(|t| (t.seq, t.text)), Some((0, "b".into())));
        assert_eq!(states(&c), [State::Delivered, State::Sent]);
    }

    #[test]
    fn three_retries_then_failed() {
        let mut c = Chat::new(3, 1, 7);
        c.queue("a".into());
        for i in 0..4 {
            let now = i * 10_000;
            assert_eq!(c.next(now).unwrap().seq, 7);
            c.timeout(now + ACK_TIMEOUT_MS - 1);
            assert!(c.waiting());
            c.timeout(now + ACK_TIMEOUT_MS);
            assert!(!c.waiting() && c.due());
            c.settle(false);
        }
        assert_eq!((c.next(90_000), states(&c)), (None, vec![State::Failed]));
        assert!(!c.ack(7));
        c.queue("b".into());
        assert_eq!(c.next(90_000).unwrap().seq, 8);
    }

    #[test]
    fn a_late_ack_counts_and_an_unsent_try_does_not() {
        let mut c = Chat::new(3, 1, 7);
        c.queue("a".into());
        assert!(!c.ack(7));
        for _ in 0..10 {
            c.next(0);
            c.not_sent();
            assert_eq!(states(&c), [State::Queued]);
        }
        c.next(0);
        c.timeout(3000);
        assert!(c.ack(7));
        assert_eq!(states(&c), [State::Delivered]);
    }

    #[test]
    fn a_busy_channel_costs_no_try() {
        let mut c = Chat::new(3, 1, 7);
        c.queue("a".into());
        for i in 0..20 {
            assert_eq!(c.next(i * 5000).unwrap().seq, 7);
            c.timeout(i * 5000 + 3000);
            c.settle(true);
        }
        assert_eq!(states(&c), [State::Queued]);
    }

    #[test]
    fn repeats_are_dropped() {
        let mut c = Chat::new(3, 1, 0);
        assert!(c.receive(1, "x"));
        assert!(!c.receive(1, "x"));
        assert!(c.receive(2, "x"));
        assert!(c.receive(1, "y"));
        assert_eq!(c.messages().count(), 3);
    }

    #[test]
    fn old_messages_go_but_never_unsent_ones() {
        let mut c = Chat::new(3, 1, 0);
        for i in 0..20 {
            c.queue(i.to_string());
            c.receive(i, "in");
        }
        assert_eq!(states(&c).iter().filter(|s| **s == State::Queued).count(), 20);
        for i in 0..20 {
            assert_eq!(c.next(0).unwrap().text, i.to_string());
            c.ack(i);
        }
        c.receive(99, "last");
        assert_eq!(c.messages().count(), KEEP);
        assert_eq!(c.messages().last().unwrap().text, "last");
    }
}
