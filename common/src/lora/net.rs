//! The Tab5 as station 10.220.0.N of the IP network over LoRa (`e220 net` on
//! the computers), and fd0a:dc00:e220::ff:fe00:N with 6LoWPAN: it answers pings
//! and CoAP requests, and shows text sent to UDP port 5000. Nothing more, so it
//! needs no IP stack.

use std::collections::VecDeque;

use super::e220::coap::{self, printable, Handled, Post, Server};
use super::e220::ip::{self, Assembler, Filter, Piece};
use super::e220::protocol::{turn_ms, Kind, Packet, EVERYONE, SHORT_KNOWN, SIX_KNOWN};
use super::e220::sixlowpan;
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
    /// It asked with a ping, which is being answered.
    Pinged(u8),
    /// The answer to our ping with this number.
    Pong(u8, u16),
    /// Text to port 5000.
    Text(u8, String),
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

const ICMP: u8 = 1;

/// A ping without contents, to spare the air.
fn echo_request(me: u8, to: u8, id: [u8; 2], seq: u16) -> [u8; 28] {
    fn checksum(b: &[u8]) -> [u8; 2] {
        let sum: u32 = b.chunks(2).map(|w| u16::from_be_bytes([w[0], w[1]]) as u32).sum();
        let sum = (sum & 0xFFFF) + (sum >> 16);
        (!((sum & 0xFFFF) + (sum >> 16)) as u16).to_be_bytes()
    }
    let mut p = [0; 28];
    p[..10].copy_from_slice(&[0x45, 0, 0, 28, 0, 0, 0x40, 0, 64, ICMP]);
    for (at, n) in [(12, me), (16, to)] {
        p[at..at + 3].copy_from_slice(&NET);
        p[at + 3] = n;
    }
    p[20] = 8;
    p[24..26].copy_from_slice(&id);
    p[26..].copy_from_slice(&seq.to_be_bytes());
    let (ip, icmp) = (checksum(&p[..20]), checksum(&p[20..]));
    p[10..12].copy_from_slice(&ip);
    p[22..24].copy_from_slice(&icmp);
    p
}

pub struct Host {
    filter: Filter,
    assembler: Assembler,
    six: sixlowpan::Assembler,
    /// The last packet came in the short form, so its sender knows that.
    short: bool,
    server: Server,
    /// Longest radio packet.
    max: usize,
    id: u8,
    /// Radio packets of the answer, and for whom.
    out: VecDeque<(u8, Vec<u8>)>,
    /// Whether that is a ping of ours instead.
    pinging: bool,
    /// Marks our pings.
    echo_id: [u8; 2],
    send_at: u64,
}

impl Host {
    /// `id` should be random, see [`ip::split`].
    pub fn new(config: &Config, id: u8) -> Self {
        Self {
            filter: Filter { net: NET, me: config.address as u8, ports: vec![PORT, coap::PORT] },
            assembler: Assembler::default(),
            six: Default::default(),
            short: false,
            server: Server::default(),
            max: config.max_payload(config.channel),
            id,
            out: VecDeque::new(),
            pinging: false,
            echo_id: [b'T', id],
            send_at: 0,
        }
    }

    /// Takes a payload without a format, without its RSSI. `status`: for those
    /// who ask.
    pub fn receive(&mut self, data: &[u8], now: u64, status: impl FnOnce() -> String) -> Taken {
        let me = self.filter.me;
        let whole = ip::lengthen(data, NET, me);
        self.short = whole.is_some();
        let piece = match whole {
            Some((from, packet)) => Piece::Done { from, packet },
            None if sixlowpan::sender(data).is_some() => self.six.feed(data, me),
            None => self.assembler.feed(data),
        };
        let (from, packet) = match piece {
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
            return Taken::Done(Some(Got::Pinged(from)));
        }
        if let Some(seq) = self.echo_answer(&packet) {
            return Taken::Done(Some(Got::Pong(from, seq)));
        }
        let (source, port, data) = match (sixlowpan::datagram(&packet), ip::datagram(&packet)) {
            (Some(d), _) => d,
            (_, Some(d)) => (d.source.1, d.destination.1, d.data),
            _ => return Taken::Done(None),
        };
        let six = ip::is_ipv6(&packet);
        let reply_with = |data: &[u8]| {
            if six {
                let at = sixlowpan::address;
                return sixlowpan::udp_packet((at(me), port), (at(from), source), data);
            }
            let at = |n| [NET[0], NET[1], NET[2], n];
            ip::udp_packet((at(me), port), (at(from), source), data)
        };
        if port == coap::PORT {
            // The first byte tells apart the two addresses of a station.
            let peer = ([six as u8, 0, 0, from], source);
            let Handled::Request { reply, post } = self.server.receive(now, peer, data, &status()) else {
                return Taken::Done(Some(Got::Answer(from, data.to_vec())));
            };
            if let Some(p) = reply.and_then(|r| reply_with(&r)) {
                self.answer(from, &p, now);
            }
            return Taken::Done(Some(post.map_or(Got::Request(from), |p| Got::Post(from, p))));
        }
        if port != PORT {
            return Taken::Done(None);
        }
        let text = printable(data);
        // Two stations that answer each other's answers would never stop.
        if source != PORT {
            let answer = if text.is_some() { ARRIVED } else { REFUSED };
            if let Some(p) = reply_with(answer.as_bytes()) {
                self.answer(from, &p, now);
            }
        }
        Taken::Done(text.map(|t| Got::Text(from, t)))
    }

    /// Answers a ping below IP, and says in it what we understand, if asked.
    pub fn pinged(&mut self, p: &Packet, rssi: Option<i16>, now: u64) {
        let known = [SHORT_KNOWN, SIX_KNOWN].contains(&p.home_count);
        let home_count = if known { p.home_count } else { 0 };
        let pong = Packet { kind: Kind::Pong, from: self.filter.me, to: p.from, home_rssi: rssi, home_count, ..*p };
        self.out = VecDeque::from([(p.from, pong.encode().to_vec())]);
        self.send_at = now + if p.to == EVERYONE { turn_ms(self.filter.me) } else { GAP_MS };
        self.pinging = false;
    }

    /// The number of our ping that `packet` answers. The filter has checked the
    /// addresses, and the radio packet's CRC the rest.
    fn echo_answer(&self, packet: &[u8]) -> Option<u16> {
        if ip::is_ipv6(packet) {
            return None; // ours are IPv4
        }
        let header = (*packet.first()? & 0xF) as usize * 4;
        let &[0, 0, _, _, a, b, hi, lo, ..] = packet.get(header..)? else { return None };
        (packet[9] == ICMP && [a, b] == self.echo_id).then_some(u16::from_be_bytes([hi, lo]))
    }

    /// Sends a ping, if there is nothing else to send.
    pub fn ping(&mut self, to: u8, seq: u16, now: u64) {
        if !self.busy() {
            let packet = echo_request(self.filter.me, to, self.echo_id, seq);
            self.answer(to, &packet, now);
            (self.pinging, self.send_at) = (true, now);
        }
    }

    /// Whether what is to be sent is a ping of ours.
    pub fn pinging(&self) -> bool {
        self.busy() && self.pinging
    }

    /// An answer that is still waiting is out of date by now.
    fn answer(&mut self, to: u8, packet: &[u8], now: u64) {
        self.id = self.id.wrapping_add(1);
        let me = self.filter.me;
        let pieces = if ip::is_ipv6(packet) {
            sixlowpan::split(packet, me, to, self.id as u16, self.max)
        } else {
            let short = ip::shorten(packet, me, self.max).filter(|_| self.short);
            short.map(|b| vec![b]).or_else(|| ip::split(packet, me, self.id, self.max))
        };
        self.out = pieces.unwrap_or_default().into_iter().map(|p| (to, p)).collect();
        self.send_at = now + GAP_MS;
        self.pinging = false;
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
        assert_eq!(give(&mut h, &p), Taken::Done(Some(Got::Text(1, "こんにちは [2J".into()))));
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

    /// Asked and answered by the same code that answers the computers.
    #[test]
    fn pings_both_ways() {
        let (mut h, mut other) = (host(), Host::new(&Config::range_test(1), 9));
        h.ping(1, 0x1234, 0);
        assert!(h.pinging());
        let (to, p) = h.packet(0).unwrap();
        assert_eq!((to, p.len()), (1, 28 + ip::OVERHEAD));
        let p = p.to_vec();
        h.sent();
        assert!(!h.pinging());
        assert_eq!(other.receive(&p, 0, String::new), Taken::Done(Some(Got::Pinged(3))));
        assert!(!other.pinging());
        let back = other.packet(GAP_MS).unwrap().1.to_vec();
        assert_eq!(h.receive(&back, 0, String::new), Taken::Done(Some(Got::Pong(1, 0x1234))));
        // Not ours.
        assert_eq!(Host::new(&Config::range_test(3), 8).receive(&back, 0, String::new), Taken::Done(None));
        // An answer goes first.
        h.receive(&ip::split(&ip::udp_packet(PC, ME, b"a").unwrap(), 1, 9, 197).unwrap()[0], 0, String::new);
        h.ping(1, 1, 0);
        assert!(h.busy() && !h.pinging());
    }

    #[test]
    fn some_get_no_answer() {
        let mut h = host();
        let from_port_5000 = ip::udp_packet((PC.0, PORT), ME, b"a").unwrap();
        assert_eq!(give(&mut h, &from_port_5000), Taken::Done(Some(Got::Text(1, "a".into()))));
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

    #[test]
    fn ipv6_and_the_short_form() {
        let mut h = host();
        let (me, pc) = (sixlowpan::address(3), sixlowpan::address(1));
        let post = Post { id: Some(1), written: 5, text: "公園".into() };
        let p = sixlowpan::udp_packet((pc, 40000), (me, coap::PORT), &post.request(77)).unwrap();
        for piece in sixlowpan::split(&p, 1, 3, 9, 197).unwrap() {
            assert_eq!(h.receive(&piece, 100, String::new), Taken::Done(Some(Got::Post(1, post.clone()))));
        }
        let (to, b) = h.packet(100 + GAP_MS).unwrap();
        let Piece::Done { from: 3, packet } = sixlowpan::Assembler::default().feed(b, 1) else { panic!() };
        assert_eq!((to, sixlowpan::datagram(&packet)), (1, Some((coap::PORT, 40000, &[0x60, 0x44, 0, 77][..]))));
        h.sent();

        let p = ip::udp_packet(PC, (ME.0, coap::PORT), &post.request(78)).unwrap();
        let short = ip::shorten(&p, 1, 197).unwrap();
        assert!(matches!(h.receive(&short, 100, String::new), Taken::Done(Some(Got::Post(1, _)))));
        let b = h.packet(100 + GAP_MS).unwrap().1.to_vec();
        assert_eq!(&b[..2], b"LC");
        let (from, back) = ip::lengthen(&b, NET, 1).unwrap();
        assert_eq!((from, ip::datagram(&back).unwrap().data), (3, &[0x60, 0x44, 0, 78][..]));
    }

    #[test]
    fn pings_below_ip() {
        let mut h = host();
        for (asked, told) in [(SIX_KNOWN, SIX_KNOWN), (SHORT_KNOWN, SHORT_KNOWN), (0, 0), (5, 0)] {
            h.pinged(&Packet { home_count: asked, ..Packet::ping(2, 3, 7, 0) }, Some(-50), 0);
            assert_eq!(h.packet(0), None);
            let (to, b) = h.packet(GAP_MS).unwrap();
            let p = Packet::decode(b).unwrap();
            assert_eq!((to, p.kind, p.from, p.to, p.seq), (2, Kind::Pong, 3, 2, 7));
            assert_eq!((p.home_rssi, p.home_count), (Some(-50), told));
        }
        h.pinged(&Packet::ping(2, EVERYONE, 7, 0), None, 0);
        assert_eq!(h.packet(turn_ms(3) - 1), None, "not its turn");
        assert_eq!(Packet::decode(h.packet(turn_ms(3)).unwrap().1).unwrap().from, 3);
    }
}
