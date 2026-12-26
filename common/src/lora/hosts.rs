//! The other stations of the IP network over LoRa: who is there, how well they
//! are heard, and when to ask with a ping. A station that doesn't answer is
//! nothing unusual, as on any network; it is just away. All times are ms since
//! power-on.

use std::collections::VecDeque;

/// How long the answer to a ping may take. It has 28 bytes and needs about 1 s
/// (SF9), but the other side may have something else to send first.
pub const WAIT_MS: u64 = 3500;
/// Between pings to a station that is there, one that has just missed a ping,
/// and one that is away.
const THERE_MS: u64 = 30_000;
const MISSED_MS: u64 = 10_000;
const AWAY_MS: u64 = 60_000;
/// The same with a message waiting for it.
const EAGER_MS: u64 = 20_000;
/// Between any two pings that nobody asked for.
const APART_MS: u64 = 5000;
/// After so many unanswered pings, a station is away.
const MISSES: u32 = 3;
/// Or after hearing nothing for so long, for when no pings are sent.
const SILENT_MS: u64 = 300_000;
/// Stations on the list; more are not noticed.
const MAX: usize = 8;
/// Lines kept for the screen.
const LOG: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    There,
    /// It was heard before.
    Away,
    /// Not heard since power-on.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Station {
    pub address: u8,
    pub name: String,
    pub heard: Option<u64>,
    pub rssi: Option<i16>,
    pub rtt_ms: Option<u32>,
    misses: u32,
    next: u64,
    /// A message waits for it.
    eager: bool,
    /// Whether it was there when last looked at.
    was_there: bool,
}

impl Station {
    fn new(address: u8, name: String) -> Self {
        Self { address, name, heard: None, rssi: None, rtt_ms: None, misses: 0, next: 0, eager: false, was_there: false }
    }

    pub fn presence(&self, now: u64) -> Presence {
        match self.heard {
            None => Presence::Unknown,
            Some(t) if self.misses < MISSES && now < t + SILENT_MS => Presence::There,
            Some(_) => Presence::Away,
        }
    }
}

/// Something that happened, how often in a row, and when last.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub at: u64,
    pub text: String,
    pub count: u32,
}

/// A ping on its way.
struct Pending {
    address: u8,
    seq: u16,
    sent: u64,
    /// Somebody wants to know the result.
    asked: bool,
}

pub struct Hosts {
    me: u8,
    own_name: String,
    stations: Vec<Station>,
    pending: Option<Pending>,
    /// Asked for on the screen.
    wanted: Option<u8>,
    seq: u16,
    quiet_until: u64,
    log: VecDeque<Entry>,
}

impl Hosts {
    /// `names` such as "1=lager,2=session,3=tab5": the stations known from the
    /// start, and this one.
    pub fn new(me: u8, names: &str) -> Self {
        let known: Vec<Station> = names.split(',').filter_map(|s| {
            let (address, name) = s.split_once('=')?;
            Some(Station::new(address.trim().parse().ok()?, name.trim().into()))
        }).collect();
        let own_name = known.iter().find(|s| s.address == me).map_or("tab5".into(), |s| s.name.clone());
        let stations = known.into_iter().filter(|s| s.address != me && valid(s.address)).take(MAX).collect();
        Self { me, own_name, stations, pending: None, wanted: None, seq: 0, quiet_until: 0, log: VecDeque::new() }
    }

    pub fn iter(&self) -> impl Iterator<Item = &Station> {
        self.stations.iter()
    }

    pub fn own_name(&self) -> &str {
        &self.own_name
    }

    pub fn name(&self, address: u8) -> String {
        let known = self.stations.iter().find(|s| s.address == address);
        known.map_or_else(|| format!("{address}番"), |s| s.name.clone())
    }

    pub fn log(&self) -> impl DoubleEndedIterator<Item = &Entry> {
        self.log.iter()
    }

    pub fn note(&mut self, text: String, now: u64) {
        if let Some(e) = self.log.back_mut().filter(|e| e.text == text) {
            (e.at, e.count) = (now, e.count + 1);
            return;
        }
        if self.log.len() == LOG {
            self.log.pop_front();
        }
        self.log.push_back(Entry { at: now, text, count: 1 });
    }

    /// Whether a ping to this station has been asked for and not finished.
    pub fn pinging(&self, address: u8) -> bool {
        self.wanted == Some(address) || self.pending.as_ref().is_some_and(|p| p.asked && p.address == address)
    }

    /// Somebody wants to ping it now.
    pub fn ask(&mut self, address: u8) {
        self.wanted = Some(address);
    }

    /// Whether a message waits for it, so that it is looked for more often.
    pub fn eager(&mut self, address: u8, eager: bool, now: u64) {
        if let Some(s) = self.stations.iter_mut().find(|s| s.address == address) {
            if eager && !s.eager {
                s.next = now;
            }
            s.eager = eager;
        }
    }

    /// Something valid came from a station, which may be a new one.
    pub fn heard(&mut self, address: u8, rssi: Option<i16>, now: u64) {
        if address == self.me || !valid(address) {
            return;
        }
        if !self.stations.iter().any(|s| s.address == address) {
            if self.stations.len() == MAX {
                return;
            }
            self.stations.push(Station::new(address, format!("{address}番")));
        }
        let Some(s) = self.stations.iter_mut().find(|s| s.address == address) else { return };
        (s.heard, s.misses, s.next) = (Some(now), 0, now + THERE_MS);
        s.rssi = rssi.or(s.rssi);
        self.changes(now);
    }

    /// The station to ping now. `quiet`: only if somebody asked for it.
    pub fn due(&self, now: u64, quiet: bool) -> Option<u8> {
        if self.pending.is_some() {
            return None;
        }
        if self.wanted.is_some() {
            return self.wanted;
        }
        if quiet || now < self.quiet_until {
            return None;
        }
        self.stations.iter().filter(|s| now >= s.next).min_by_key(|s| s.next).map(|s| s.address)
    }

    /// The number for the next ping.
    pub fn seq(&self) -> u16 {
        self.seq.wrapping_add(1)
    }

    /// The ping with number `seq()` went out.
    pub fn sent(&mut self, address: u8, now: u64) {
        self.seq = self.seq();
        let asked = self.wanted.take_if(|w| *w == address).is_some();
        self.pending = Some(Pending { address, seq: self.seq, sent: now, asked });
        self.quiet_until = now + APART_MS;
    }

    /// It could not be sent; not again right away.
    pub fn not_sent(&mut self, now: u64) {
        self.wanted = None;
        self.quiet_until = now + APART_MS;
    }

    /// The answer to a ping came in. Call `heard` as well.
    pub fn answered(&mut self, address: u8, seq: u16, rssi: Option<i16>, now: u64) {
        let Some(p) = self.pending.take_if(|p| (p.address, p.seq) == (address, seq)) else { return };
        let rtt = (now - p.sent) as u32;
        if let Some(s) = self.stations.iter_mut().find(|s| s.address == address) {
            s.rtt_ms = Some(rtt);
        }
        if p.asked {
            let rssi = rssi.map_or(String::new(), |r| format!(" {r}dBm"));
            self.note(format!("{}へping 往復{}{rssi}", self.name(address), seconds(rtt)), now);
        }
    }

    /// Call after passing on everything received up to `now`.
    pub fn update(&mut self, now: u64, connected: bool) {
        if !connected {
            // Says nothing about the others.
            (self.pending, self.wanted) = (None, None);
        }
        if let Some(p) = self.pending.take_if(|p| now >= p.sent + WAIT_MS) {
            if let Some(s) = self.stations.iter_mut().find(|s| s.address == p.address) {
                s.misses = s.misses.saturating_add(1);
                let there = s.presence(now) == Presence::There;
                let pause = if there { MISSED_MS } else if s.eager { EAGER_MS } else { AWAY_MS };
                s.next = now + pause;
            }
            if p.asked {
                self.note(format!("{}へping 返事なし", self.name(p.address)), now);
            }
        }
        self.changes(now);
    }

    fn changes(&mut self, now: u64) {
        let mut lines = Vec::new();
        for s in &mut self.stations {
            let there = s.presence(now) == Presence::There;
            if there != s.was_there {
                s.was_there = there;
                lines.push(format!("{} {}", s.name, if there { "オンライン" } else { "不在" }));
            }
        }
        lines.into_iter().for_each(|l| self.note(l, now));
    }
}

fn valid(address: u8) -> bool {
    !matches!(address, 0 | 255)
}

/// "1.7秒"
pub fn seconds(ms: u32) -> String {
    format!("{}.{}秒", ms / 1000, ms % 1000 / 100)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hosts() -> Hosts {
        Hosts::new(3, "1=lager, 2=session,3=tab5,0=x,bad")
    }

    fn presence(h: &Hosts, address: u8, now: u64) -> Presence {
        h.iter().find(|s| s.address == address).unwrap().presence(now)
    }

    #[test]
    fn known_from_the_start_but_not_oneself() {
        let h = hosts();
        assert_eq!(h.iter().map(|s| (s.address, s.name.as_str())).collect::<Vec<_>>(), [(1, "lager"), (2, "session")]);
        assert_eq!(presence(&h, 1, 0), Presence::Unknown);
        assert_eq!((h.name(2), h.name(9)), ("session".into(), "9番".into()));
    }

    /// Station 2 answers until `gone`, station 1 never does.
    fn run(h: &mut Hosts, from: u64, end: u64, gone: u64) -> Vec<(u64, u8)> {
        let mut sent = Vec::new();
        let mut answer = None;
        for now in (from..end).step_by(100) {
            if let Some((at, seq)) = answer.filter(|a: &(u64, u16)| now >= a.0) {
                assert!(at >= from);
                h.answered(2, seq, Some(-40), now);
                h.heard(2, Some(-40), now);
                answer = None;
            }
            h.update(now, true);
            if let Some(a) = h.due(now, false) {
                let seq = h.seq();
                h.sent(a, now);
                sent.push((now, a));
                if a == 2 && now < gone {
                    answer = Some((now + 900, seq));
                }
            }
        }
        sent
    }

    #[test]
    fn one_absent_station_does_not_matter_to_the_other() {
        let mut h = hosts();
        let sent = run(&mut h, 0, 600_000, 300_000);
        assert!(sent.windows(2).all(|w| w[1].0 - w[0].0 >= APART_MS));
        // Little air time: one ping every 20 s on average.
        assert!(sent.len() < 35, "{}", sent.len());
        assert_eq!(presence(&h, 1, 600_000), Presence::Unknown);
        assert_eq!(presence(&h, 2, 600_000), Presence::Away);
        let log: Vec<_> = h.log().map(|e| e.text.as_str()).collect();
        assert_eq!(log, ["session オンライン", "session 不在"]);
        let gone = h.log().last().unwrap().at;
        assert!((310_000..400_000).contains(&gone), "{gone}");
        // Back again.
        h.heard(2, None, 600_000);
        assert_eq!(presence(&h, 2, 600_000), Presence::There);
        assert_eq!(h.iter().nth(1).unwrap().rtt_ms, Some(900));
    }

    #[test]
    fn one_missed_ping_is_not_absence() {
        let mut h = hosts();
        h.heard(1, Some(-90), 0);
        h.heard(2, Some(-90), 0);
        h.ask(1);
        assert_eq!(h.due(100, true), Some(1));
        h.sent(1, 100);
        assert!(h.pinging(1));
        h.update(100 + WAIT_MS, true);
        assert_eq!(presence(&h, 1, 4000), Presence::There);
        assert!(!h.pinging(1) && h.log().last().unwrap().text.ends_with("返事なし"));
        assert_eq!(h.due(13_599, false), None);
        assert_eq!(h.due(13_600, false), Some(1));
    }

    #[test]
    fn asked_for_pings_and_late_answers() {
        let mut h = hosts();
        h.ask(2);
        h.sent(2, 1000);
        h.answered(2, 7, None, 1500); // another number
        h.answered(1, 1, None, 1500); // another station
        assert!(h.pinging(2));
        h.answered(2, 1, Some(-29), 2730);
        assert_eq!(h.log().last().unwrap().text, "sessionへping 往復1.7秒 -29dBm");
        assert!(!h.pinging(2));
        h.ask(2);
        h.update(3000, false);
        assert_eq!(h.due(3000, true), None);
    }

    #[test]
    fn new_stations_and_repeated_lines() {
        let mut h = hosts();
        for a in [3, 0, 255, 9, 9] {
            h.heard(a, Some(-50), 100);
        }
        assert_eq!(h.iter().count(), 3);
        assert_eq!(presence(&h, 9, 100), Presence::There);
        (0..5).for_each(|i| h.note("9番からping".into(), 200 + i));
        let last = h.log().last().unwrap();
        assert_eq!((last.at, last.count), (204, 5));
        (0..20).for_each(|i| h.note(i.to_string(), i));
        assert_eq!(h.log().count(), LOG);
        (10..100).for_each(|a| h.heard(a, None, 300));
        assert_eq!(h.iter().count(), MAX);
    }

    #[test]
    fn looks_harder_for_someone_with_a_message() {
        let count = |eager| {
            let mut h = Hosts::new(3, "1=lager");
            h.eager(1, eager, 0);
            run(&mut h, 0, 300_000, 0).len()
        };
        assert!(count(true) > 2 * count(false));
    }
}
