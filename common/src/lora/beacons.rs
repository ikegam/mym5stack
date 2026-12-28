//! Listening for the beacon of the one-way test, while the Tab5 is carried in
//! a bag. Nothing is sent meanwhile, as that would drown beacons. What arrives,
//! and once a minute that it still listens, is a line in the log: the format is
//! in the parent project's `spec/log-format.md`. All times are ms since power-on.

use super::clock::Clock;
use super::e220::beacon::Beacon;
use super::range::hex;

pub const HEADER: &str = "unix_ms,time_synced,event,seq,value,rssi_dbm,detail";
/// Stations of the network 10.220.0.0/24 send theirs to this port.
const UDP_PORT: [u8; 2] = 5009u16.to_be_bytes();
const ALIVE_MS: u64 = 60_000;
/// The second tap that stops it must come this soon. A bag touches the screen.
const CONFIRM_MS: u64 = 4000;
/// The light goes out this long after a tap.
const LIGHT_MS: u64 = 60_000;

/// The latest beacon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Last {
    pub beacon: Beacon,
    pub rssi: Option<i16>,
    pub at: u64,
}

/// The beacon that is plain UDP to everyone, "VALUE UNIXTIME", as pipeattach
/// shortens it: form, from, to, ports, checksum, text. The number is the end of
/// the time.
fn from_udp(b: &[u8]) -> Option<Beacon> {
    let (&[0x81, from, 255, _, _, d, e, _, _], text) = b.split_first_chunk::<9>()? else { return None };
    // The UDP length was left out: 8 bytes of header, and the text.
    let len = u8::try_from(8 + text.len()).ok()?;
    let head = [10, 220, 0, from, 10, 220, 0, 255, 0, 17, 0, len, 0, len];
    let sum: u32 = head.chunks(2).chain(b[3..].chunks(2)).map(|w| (w[0] as u32) << 8 | *w.get(1).unwrap_or(&0) as u32).sum();
    let good = [d, e] == UDP_PORT && ((sum & 0xFFFF) + (sum >> 16)) % 0xFFFF == 0;
    let (value, time) = core::str::from_utf8(text).ok()?.trim_end().split_once(' ')?;
    let value = value.parse().ok().filter(|v| *v <= super::e220::beacon::MAX)?;
    good.then_some(Beacon { value, seq: time.parse::<u64>().ok()? as u16 })
}

#[derive(Default)]
pub struct Beacons {
    since: Option<u64>,
    /// Whether the dongle was there, once that is known.
    connected: Option<bool>,
    next_alive: u64,
    tapped: Option<u64>,
    lit_until: u64,
    pub count: u32,
    /// Radio packets that were no beacon.
    pub others: u32,
    pub last: Option<Last>,
    /// The same value came with two numbers.
    pub confirmed: bool,
    /// Lines for the log; the caller takes them out.
    pub rows: Vec<String>,
}

impl Beacons {
    pub fn listening(&self) -> bool {
        self.since.is_some()
    }

    /// Minutes since it began.
    pub fn minutes(&self, now: u64) -> u64 {
        self.since.map_or(0, |t| now.saturating_sub(t) / 60_000)
    }

    pub fn start(&mut self, clock: &Clock, now: u64) {
        *self = Self {
            since: Some(now),
            next_alive: now + ALIVE_MS,
            lit_until: now + LIGHT_MS,
            rows: std::mem::take(&mut self.rows),
            ..Self::default()
        };
        self.row(clock, now, "start", None, "");
    }

    /// A tap on the button that stops it: only the second one does.
    pub fn stop(&mut self, clock: &Clock, now: u64) -> bool {
        if !self.stopping(now) {
            self.tapped = Some(now);
            return false;
        }
        self.row(clock, now, "stop", None, &self.count.to_string());
        self.since = None;
        true
    }

    /// Whether another tap would stop it.
    pub fn stopping(&self, now: u64) -> bool {
        self.tapped.is_some_and(|t| now < t + CONFIRM_MS)
    }

    /// Whether the screen is to be lit.
    pub fn lit(&self, now: u64) -> bool {
        !self.listening() || now < self.lit_until
    }

    /// Any tap keeps the light on. One in the dark does nothing else: false.
    pub fn touched(&mut self, now: u64) -> bool {
        let lit = self.lit(now);
        self.lit_until = now + LIGHT_MS;
        lit
    }

    /// Call all the time.
    pub fn update(&mut self, clock: &Clock, now: u64, connected: bool) {
        if !self.listening() {
            return;
        }
        if self.connected != Some(connected) {
            self.connected = Some(connected);
            self.row(clock, now, if connected { "connect" } else { "disconnect" }, None, "");
        }
        if now >= self.next_alive {
            self.next_alive = now + ALIVE_MS;
            if connected {
                self.row(clock, now, "alive", None, &self.count.to_string());
            }
        }
    }

    /// Takes the payload of any radio packet.
    pub fn receive(&mut self, clock: &Clock, payload: &[u8], rssi: Option<i16>, at: u64) {
        let udp = from_udp(payload);
        let Some(beacon) = Beacon::decode(payload).or(udp) else {
            self.others += 1;
            let rssi = rssi.map_or(String::new(), |r| r.to_string());
            self.push(clock, at, &format!("other,,,{rssi},{}", hex(payload)));
            return;
        };
        self.confirmed |= self.last.is_some_and(|l| l.beacon.value == beacon.value && l.beacon.seq != beacon.seq);
        self.count += 1;
        let last = Last { beacon, rssi, at };
        self.last = Some(last);
        self.row(clock, at, "beacon", Some(last), if udp.is_some() { "udp" } else { "" });
    }

    fn row(&mut self, clock: &Clock, at: u64, event: &str, last: Option<Last>, detail: &str) {
        let fields = last.map_or(",,".into(), |l| {
            format!("{},{},{}", l.beacon.seq, l.beacon.value, l.rssi.map_or(String::new(), |r| r.to_string()))
        });
        self.push(clock, at, &format!("{event},{fields},{detail}"));
    }

    fn push(&mut self, clock: &Clock, at: u64, rest: &str) {
        self.rows.push(format!("{},{},{rest}", clock.unix_ms(at), clock.synced() as u8));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn beacon(seq: u16) -> [u8; 6] {
        Beacon { value: 9, seq }.encode()
    }

    #[test]
    fn keeps_what_it_hears() {
        let clock = Clock::default();
        let mut b = Beacons::default();
        b.update(&clock, 0, true);
        assert!(b.rows.is_empty() && !b.listening());
        b.start(&clock, 1000);
        b.update(&clock, 1000, true);
        b.receive(&clock, &beacon(7), Some(-139), 2000);
        assert!(!b.confirmed);
        b.receive(&clock, &beacon(7), Some(-139), 2100);
        assert!(!b.confirmed, "one number is one packet");
        b.receive(&clock, &beacon(9), None, 6000);
        assert!(b.confirmed);
        b.receive(&clock, b"V?", Some(-140), 7000);
        b.update(&clock, 61_000, true);
        b.update(&clock, 61_030, true);
        b.update(&clock, 62_000, false);
        assert_eq!((b.count, b.others, b.minutes(121_500)), (3, 1, 2));
        let rows: Vec<_> = b.rows.iter().map(|r| r.splitn(3, ',').nth(2).unwrap()).collect();
        assert_eq!(
            rows,
            ["start,,,,", "connect,,,,", "beacon,7,9,-139,", "beacon,7,9,-139,", "beacon,9,9,,", "other,,,-140,56 3f", "alive,,,,3", "disconnect,,,,"]
        );
        assert!(b.rows.iter().all(|r| r.split(',').count() == HEADER.split(',').count()));
    }

    #[test]
    fn counts_the_beacon_over_udp() {
        // From the air, 2026-12-28 17:24.
        let good = *b"\x81\x03\xff\x93\xa8\x13\x91\xf6\xa25 1798446278\x0a";
        assert_eq!(from_udp(&good), Some(Beacon { value: 5, seq: 7366 }));
        for i in 0..good.len() {
            let mut bad = good;
            bad[i] ^= 4;
            assert_eq!(from_udp(&bad), None, "byte {i}");
        }
        assert_eq!(from_udp(&good[..8]), None);
        let (clock, mut b) = (Clock::default(), Beacons::default());
        b.start(&clock, 0);
        b.receive(&clock, &good, Some(-47), 10);
        assert_eq!((b.count, b.others), (1, 0));
        assert!(b.rows[1].ends_with(",5,-47,udp"));
    }

    #[test]
    fn a_bag_does_not_stop_it() {
        let clock = Clock::default();
        let mut b = Beacons::default();
        b.start(&clock, 0);
        assert!(b.lit(LIGHT_MS - 1) && !b.lit(LIGHT_MS));
        assert!(!b.touched(LIGHT_MS), "only lights up");
        assert!(b.touched(LIGHT_MS + 1));
        assert!(!b.stop(&clock, 70_000));
        assert!(!b.stop(&clock, 70_000 + CONFIRM_MS), "too late");
        assert!(b.stop(&clock, 71_000 + CONFIRM_MS) && !b.listening() && b.lit(u64::MAX));
    }
}
