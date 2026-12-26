//! The Tab5 as station 10.220.0.N of the IP network over LoRa (`e220 net` on
//! the computers): it answers pings, and shows text sent to UDP port 5000.
//! Nothing more, so it needs no IP stack.

use std::collections::VecDeque;

use super::e220::ip::{self, Assembler, Filter, Piece};
use super::e220::{Config, GAP_MS};
use super::frame::TEXT_MAX;

pub const NET: [u8; 3] = [10, 220, 0];
pub const PORT: u16 = 5000;
const ARRIVED: &str = "Tab5に届きました\n";
const REFUSED: &str = "UTF-8の文字を120バイトまで送れます\n";

#[derive(Debug, PartialEq, Eq)]
pub enum Taken {
    /// Not an IP packet.
    Other,
    /// More of it follows. Sending now would lose that.
    More,
    /// A whole packet, or a useless one, and the text to show.
    Done(Option<String>),
}

pub struct Host {
    filter: Filter,
    assembler: Assembler,
    /// Longest radio packet.
    max: usize,
    id: u8,
    /// Radio packets of the answer, and for whom.
    out: VecDeque<(u8, Vec<u8>)>,
    send_at: u64,
}

impl Host {
    /// `id` should be random, see [`ip::split`].
    pub fn new(config: &Config, id: u8) -> Self {
        Self {
            filter: Filter { net: NET, me: config.address as u8, ports: vec![PORT] },
            assembler: Assembler::default(),
            max: config.max_payload(config.channel),
            id,
            out: VecDeque::new(),
            send_at: 0,
        }
    }

    /// Takes a payload without a format, without its RSSI.
    pub fn receive(&mut self, data: &[u8], now: u64) -> Taken {
        let (from, packet) = match self.assembler.feed(data) {
            Piece::Other => return Taken::Other,
            Piece::More => return Taken::More,
            Piece::Useless => return Taken::Done(None),
            Piece::Done { from, packet } => (from, packet),
        };
        if !self.filter.incoming(from, &packet) {
            return Taken::Done(None);
        }
        if let Some(reply) = ip::echo_reply(&packet) {
            self.answer(from, &reply, now);
            return Taken::Done(None);
        }
        let Some(d) = ip::datagram(&packet).filter(|d| d.destination.1 == PORT) else { return Taken::Done(None) };
        let text = printable(d.data);
        // Two stations that answer each other's answers would never stop.
        if d.source.1 != PORT {
            let answer = if text.is_some() { ARRIVED } else { REFUSED };
            if let Some(p) = ip::udp_packet(d.destination, d.source, answer.as_bytes()) {
                self.answer(from, &p, now);
            }
        }
        Taken::Done(text)
    }

    /// An answer that is still waiting is out of date by now.
    fn answer(&mut self, to: u8, packet: &[u8], now: u64) {
        self.id = self.id.wrapping_add(1);
        let pieces = ip::split(packet, self.filter.me, self.id, self.max).unwrap_or_default();
        self.out = pieces.into_iter().map(|p| (to, p)).collect();
        self.send_at = now + GAP_MS;
    }

    /// Whether an answer is to be sent.
    pub fn busy(&self) -> bool {
        !self.out.is_empty()
    }

    /// The radio packet to send now, and to whom. Then call `sent`.
    pub fn packet(&self, now: u64) -> Option<(u8, &[u8])> {
        self.out.front().filter(|_| now >= self.send_at).map(|(to, p)| (*to, &p[..]))
    }

    pub fn sent(&mut self) {
        self.out.pop_front();
    }

    pub fn drop_answer(&mut self) {
        self.out.clear();
    }
}

/// The text of a message, if it is one: like those typed at home, but it comes
/// from any program, so nothing about it is certain.
fn printable(data: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(data).ok()?.trim();
    let good = !text.is_empty() && text.len() <= TEXT_MAX;
    good.then(|| text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: ([u8; 4], u16) = ([10, 220, 0, 3], PORT);
    const PC: ([u8; 4], u16) = ([10, 220, 0, 1], 40000);

    fn host() -> Host {
        Host::new(&Config::range_test(3), 7)
    }

    /// Passes on a packet from station 1; what came of its last piece.
    fn give(h: &mut Host, packet: &[u8]) -> Taken {
        let pieces = ip::split(packet, 1, 9, 197).unwrap();
        let (last, first) = pieces.split_last().unwrap();
        for p in first {
            assert_eq!(h.receive(p, 100), Taken::More);
        }
        h.receive(last, 100)
    }

    /// The answer, put together by the other side.
    fn answer(h: &mut Host) -> Option<Vec<u8>> {
        let mut a = Assembler::default();
        let mut whole = None;
        while let Some((1, p)) = h.packet(100 + GAP_MS) {
            if let Piece::Done { from: 3, packet } = a.feed(p) {
                whole = Some(packet);
            }
            h.sent();
        }
        assert!(!h.busy());
        whole
    }

    #[test]
    fn text_is_shown_and_confirmed() {
        let mut h = host();
        let p = ip::udp_packet(PC, ME, "こんにちは\x1b[2J\n".as_bytes()).unwrap();
        assert_eq!(give(&mut h, &p), Taken::Done(Some("こんにちは [2J".into())));
        assert_eq!(h.packet(100), None); // a moment for the other modem
        let a = answer(&mut h).unwrap();
        let d = ip::datagram(&a).unwrap();
        assert_eq!((d.source, d.destination, d.data), (ME, PC, ARRIVED.as_bytes()));
    }

    #[test]
    fn what_is_no_message_is_refused() {
        let long = "あ".repeat(41);
        for bad in [&b"\xFF\xFE"[..], b"", b" \n", long.as_bytes()] {
            let mut h = host();
            assert_eq!(give(&mut h, &ip::udp_packet(PC, ME, bad).unwrap()), Taken::Done(None));
            assert_eq!(ip::datagram(&answer(&mut h).unwrap()).unwrap().data, REFUSED.as_bytes());
        }
    }

    #[test]
    fn some_get_no_answer() {
        let mut h = host();
        let from_port_5000 = ip::udp_packet((PC.0, PORT), ME, b"a").unwrap();
        assert_eq!(give(&mut h, &from_port_5000), Taken::Done(Some("a".into())));
        assert!(!h.busy());
        let mut damaged = ip::udp_packet(PC, ME, b"a").unwrap();
        *damaged.last_mut().unwrap() ^= 1;
        let someone_else = ip::udp_packet(([10, 220, 0, 2], 40000), ME, b"a").unwrap();
        let not_us = ip::udp_packet(PC, ([10, 220, 0, 2], PORT), b"a").unwrap();
        let other_port = ip::udp_packet(PC, (ME.0, 22), b"a").unwrap();
        for p in [damaged, someone_else, not_us, other_port] {
            assert_eq!(give(&mut h, &p), Taken::Done(None));
            assert!(!h.busy());
        }
        assert_eq!(h.receive(b"LBE12", 0), Taken::Other);
    }
}
