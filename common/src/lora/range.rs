//! State of a range test on the portable side: when to ping, what was heard.

use super::frame::{split_rssi, Kind, Packet, Rx};

pub const PING_EVERY_MS: u64 = 5000;
/// After the dongle gets power, its LoRa module needs a moment to start.
const FIRST_PING_MS: u64 = 1000;

/// The packet received last.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Last {
    pub at_ms: u64,
    /// `None` for data that isn't a ping or pong.
    pub packet: Option<Packet>,
    pub payload: Vec<u8>,
    pub rssi: Option<i16>,
}

pub struct Range {
    me: u8,
    home: u8,
    next_ping: Option<u64>,
    pub sent: u16,
    pub received: u32,
    pub pongs: u32,
    pub last: Option<Last>,
}

impl Range {
    pub fn new(me: u8, home: u8) -> Self {
        Self { me, home, next_ping: None, sent: 0, received: 0, pongs: 0, last: None }
    }

    /// The ping to send now, if one is due.
    pub fn tick(&mut self, now: u64, connected: bool) -> Option<Packet> {
        if !connected {
            self.next_ping = None;
            return None;
        }
        let due = *self.next_ping.get_or_insert(now + FIRST_PING_MS);
        if now < due {
            return None;
        }
        self.next_ping = Some(now + PING_EVERY_MS);
        self.sent = self.sent.wrapping_add(1);
        Some(Packet::ping(self.me, self.home, self.sent, 0))
    }

    /// Takes something received; returns the line to log.
    pub fn receive(&mut self, rx: Rx, now: u64) -> String {
        let last = match rx {
            Rx::Packet(p, rssi) => Last { at_ms: now, packet: Some(p), payload: p.encode().to_vec(), rssi },
            Rx::Raw(b) => {
                let (payload, rssi) = split_rssi(&b);
                Last { at_ms: now, packet: None, payload: payload.to_vec(), rssi }
            }
        };
        self.received += 1;
        if last.packet.is_some_and(|p| p.kind == Kind::Pong && p.to == self.me) {
            self.pongs += 1;
        }
        let line = format!(
            "rx #{} {} rssi={} len={} hex={} text={:?}",
            self.received,
            title(last.packet.as_ref()),
            last.rssi.map_or("none".into(), |r| format!("{r}dBm")),
            last.payload.len(),
            hex(&last.payload),
            String::from_utf8_lossy(&last.payload),
        );
        self.last = Some(last);
        line
    }
}

fn title(p: Option<&Packet>) -> String {
    match p {
        Some(p) if p.kind == Kind::Pong => format!(
            "PONG seq={} from={} home_rssi={} home_count={} unix={}",
            p.seq,
            p.from,
            p.home_rssi.map_or("none".into(), |r| format!("{r}dBm")),
            p.home_count,
            p.unix
        ),
        Some(p) => format!("PING seq={} from={} unix={}", p.seq, p.from, p.unix),
        None => "DATA".into(),
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pings_on_schedule_while_connected() {
        let mut r = Range::new(3, 1);
        assert_eq!(r.tick(0, false), None);
        assert_eq!(r.tick(100, true), None);
        assert_eq!(r.tick(1100, true), Some(Packet::ping(3, 1, 1, 0)));
        assert_eq!(r.tick(6099, true), None);
        assert_eq!(r.tick(6100, true).unwrap().seq, 2);
        // Replugged: the module starts again, the numbers go on.
        assert_eq!(r.tick(6200, false), None);
        assert_eq!(r.tick(20_000, true), None);
        assert_eq!(r.tick(21_000, true).unwrap().seq, 3);
    }

    #[test]
    fn counts_and_logs_what_arrives() {
        let mut r = Range::new(3, 1);
        assert_eq!(r.receive(Rx::Raw(b"HELLO\xC7".to_vec()), 5), "rx #1 DATA rssi=-57dBm len=5 hex=48 45 4c 4c 4f text=\"HELLO\"");
        let pong = Packet { kind: Kind::Pong, from: 1, to: 3, seq: 8, unix: 9, home_rssi: Some(-90), home_count: 4 };
        let line = r.receive(Rx::Packet(pong, Some(-80)), 6);
        assert!(line.starts_with("rx #2 PONG seq=8 from=1 home_rssi=-90dBm home_count=4 unix=9 rssi=-80dBm len=16 hex=4c 52"));
        r.receive(Rx::Packet(Packet { to: 4, ..pong }, None), 7);
        assert_eq!((r.received, r.pongs), (3, 1));
        assert_eq!(r.last.unwrap().at_ms, 7);
    }
}
