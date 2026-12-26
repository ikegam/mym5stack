//! The Tab5 as station 10.220.0.N of the IP network over LoRa (`e220 net` on
//! the computers): it answers pings and CoAP requests, and shows text sent to UDP
//! port 5000. Nothing more, so it needs no IP stack.

use std::collections::VecDeque;

use super::e220::coap::{self, printable, Handled, Post, Server};
use super::e220::ip::{self, Assembler, Filter, Piece};
use super::e220::{Config, GAP_MS};

pub const NET: [u8; 3] = [10, 220, 0];
pub const PORT: u16 = 5000;
/// Longest payload of a radio packet.
const RADIO_MAX: usize = 197;
const ARRIVED: &str = "Tab5に届きました\n";
const REFUSED: &str = "UTF-8の文字を120バイトまで送れます\n";

#[derive(Debug, PartialEq, Eq)]
pub enum Taken {
    /// Not an IP packet.
    Other,
    /// More of it follows. Sending now would lose that.
    More,
    /// A whole packet, or a useless one, and what it brought.
    Done(Option<Got>),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Got {
    /// Text to port 5000.
    Text(String),
    /// A CoAP message from this station, already confirmed. May be a repeat.
    Post(u8, Post),
    /// A CoAP request that brought no message.
    Request(u8),
    /// Maybe the answer to a CoAP request of ours.
    Answer(u8, Vec<u8>),
}

/// A CoAP request to `home`, as a radio packet. It always fits into one.
pub fn request(me: u8, home: u8, id: u8, coap: &[u8]) -> Vec<u8> {
    let at = |n| ([NET[0], NET[1], NET[2], n], coap::PORT);
    let packet = ip::udp_packet(at(me), at(home), coap).unwrap_or_default();
    ip::split(&packet, me, id, RADIO_MAX).and_then(|p| p.into_iter().next()).unwrap_or_default()
}

pub struct Host {
    filter: Filter,
    assembler: Assembler,
    server: Server,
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
            filter: Filter { net: NET, me: config.address as u8, ports: vec![PORT, coap::PORT] },
            assembler: Assembler::default(),
            server: Server::default(),
            max: config.max_payload(config.channel),
            id,
            out: VecDeque::new(),
            send_at: 0,
        }
    }

    /// Takes a payload without a format, without its RSSI. `status`: for those
    /// who ask.
    pub fn receive(&mut self, data: &[u8], now: u64, status: impl FnOnce() -> String) -> Taken {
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
        let Some(d) = ip::datagram(&packet) else { return Taken::Done(None) };
        if d.destination.1 == coap::PORT {
            let Handled::Request { reply, post } = self.server.receive(now, d.source, d.data, &status()) else {
                return Taken::Done(Some(Got::Answer(from, d.data.to_vec())));
            };
            if let Some(p) = reply.and_then(|r| ip::udp_packet(d.destination, d.source, &r)) {
                self.answer(from, &p, now);
            }
            return Taken::Done(Some(post.map_or(Got::Request(from), |p| Got::Post(from, p))));
        }
        if d.destination.1 != PORT {
            return Taken::Done(None);
        }
        let text = printable(d.data);
        // Two stations that answer each other's answers would never stop.
        if d.source.1 != PORT {
            let answer = if text.is_some() { ARRIVED } else { REFUSED };
            if let Some(p) = ip::udp_packet(d.destination, d.source, answer.as_bytes()) {
                self.answer(from, &p, now);
            }
        }
        Taken::Done(text.map(Got::Text))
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
            assert_eq!(h.receive(p, 100, String::new), Taken::More);
        }
        h.receive(last, 100, || "rssi=-30".into())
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
        assert_eq!(give(&mut h, &p), Taken::Done(Some(Got::Text("こんにちは [2J".into()))));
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
    fn coap_from_and_to_home() {
        let (mut h, me) = (host(), (ME.0, coap::PORT));
        let post = Post { id: Some(1), written: 5, text: "公園".into() };
        let p = ip::udp_packet(PC, me, &post.request(77)).unwrap();
        for new in [true, false] {
            let got = if new { Got::Post(1, post.clone()) } else { Got::Request(1) };
            assert_eq!(give(&mut h, &p), Taken::Done(Some(got)));
            let a = answer(&mut h).unwrap();
            let d = ip::datagram(&a).unwrap();
            assert_eq!((d.source, d.destination, d.data), (me, PC, &[0x60, 0x44, 0, 77][..]));
        }
        let status = ip::udp_packet(PC, me, b"\x40\x01\x00\x01\xB6status").unwrap();
        assert_eq!(give(&mut h, &status), Taken::Done(Some(Got::Request(1))));
        assert!(ip::datagram(&answer(&mut h).unwrap()).unwrap().data.ends_with(b"\xFFrssi=-30"));
        // The other way.
        let home = (PC.0, coap::PORT);
        let ack = ip::udp_packet(home, me, &[0x60, 0x44, 0, 9]).unwrap();
        assert_eq!(give(&mut h, &ack), Taken::Done(Some(Got::Answer(1, vec![0x60, 0x44, 0, 9]))));
        assert!(!h.busy());
        let longest = Post { text: "あ".repeat(40), ..post };
        let sent = request(3, 1, 9, &longest.request(9));
        assert!(sent.len() <= RADIO_MAX);
        let Piece::Done { from: 3, packet } = Assembler::default().feed(&sent) else { panic!() };
        let d = ip::datagram(&packet).unwrap();
        assert_eq!((d.source, d.destination, d.data), (me, home, &longest.request(9)[..]));
    }

    #[test]
    fn some_get_no_answer() {
        let mut h = host();
        let from_port_5000 = ip::udp_packet((PC.0, PORT), ME, b"a").unwrap();
        assert_eq!(give(&mut h, &from_port_5000), Taken::Done(Some(Got::Text("a".into()))));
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
        assert_eq!(h.receive(b"LBE12", 0, String::new), Taken::Other);
    }
}
