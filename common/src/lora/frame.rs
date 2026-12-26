//! The packets, and finding them in the module's serial output.
//!
//! The module hands over each radio packet as its payload plus one RSSI
//! byte, with no length or delimiter, so bytes can go missing and packets can
//! arrive joined. Everything is big-endian. Pings, pongs and the
//! acknowledgements of text messages are `LEN` bytes:
//!
//! | offset | size | field                                              |
//! |--------|------|----------------------------------------------------|
//! | 0      | 2    | magic `4C 52` ("LR")                               |
//! | 2      | 1    | version (high 4 bits), kind (low 4 bits)           |
//! | 3      | 1    | sender's address                                   |
//! | 4      | 1    | receiver's address                                 |
//! | 5      | 2    | sequence number                                    |
//! | 7      | 4    | Unix time in seconds, 0 = unknown                  |
//! | 11     | 1    | pong: RSSI byte of the ping at home, 0 = none      |
//! | 12     | 2    | pong: pings home has received since it started      |
//! | 14     | 2    | CRC-16/CCITT-FALSE of bytes 0..14                  |
//!
//! An acknowledgement has the message's number at 5, its RSSI at 11 and 0 at
//! 12. A text message has the same first 7 bytes, then:
//!
//! | offset | size | field                                              |
//! |--------|------|----------------------------------------------------|
//! | 7      | 1    | length n of the text, 1 to 120 bytes               |
//! | 8      | n    | UTF-8 text                                         |
//! | 8 + n  | 2    | CRC of everything before it                        |

use super::e220;

pub const LEN: usize = 16;
pub const VERSION: u8 = 1;
/// The first byte can't be a real RSSI: it would mean -180 dBm. That tells a
/// packet whose RSSI byte got lost from the start of the next one.
const MAGIC: [u8; 2] = *b"LR";
/// Longest text message, in bytes.
pub const TEXT_MAX: usize = 120;
/// Bytes of a text packet besides the text.
const TEXT_EXTRA: usize = 10;
/// Version and kind of a text packet.
const TEXT_HEAD: u8 = VERSION << 4 | 3;
/// Unrecognized bytes held back while waiting for a pause: more than the
/// module's largest packet (200) plus its RSSI.
const MAX_RAW: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Ping = 1,
    Pong = 2,
    /// Confirms a text message (kind 3, see [`Text`]).
    Ack = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Packet {
    pub kind: Kind,
    pub from: u8,
    pub to: u8,
    /// An answer repeats the number of what it answers.
    pub seq: u16,
    /// Sender's clock, 0 if it isn't set.
    pub unix: u32,
    /// Pong and ack: how strongly what it answers was received, in dBm.
    pub home_rssi: Option<i16>,
    /// Pong: pings home has received so far (wraps).
    pub home_count: u16,
}

impl Packet {
    pub fn ping(from: u8, to: u8, seq: u16, unix: u32) -> Self {
        Self { kind: Kind::Ping, from, to, seq, unix, home_rssi: None, home_count: 0 }
    }

    pub fn encode(&self) -> [u8; LEN] {
        let mut b = [0; LEN];
        b[..2].copy_from_slice(&MAGIC);
        b[2] = VERSION << 4 | self.kind as u8;
        b[3] = self.from;
        b[4] = self.to;
        b[5..7].copy_from_slice(&self.seq.to_be_bytes());
        b[7..11].copy_from_slice(&self.unix.to_be_bytes());
        b[11] = self.home_rssi.map_or(0, e220::rssi_byte);
        b[12..14].copy_from_slice(&self.home_count.to_be_bytes());
        let crc = crc16(&b[..14]);
        b[14..].copy_from_slice(&crc.to_be_bytes());
        b
    }

    /// The packet at the start of `b`, if there is a valid one.
    pub fn decode(b: &[u8]) -> Option<Self> {
        let b = b.get(..LEN)?;
        if b[..2] != MAGIC || crc16(&b[..14]) != u16::from_be_bytes([b[14], b[15]]) {
            return None;
        }
        let kind = match (b[2] >> 4, b[2] & 15) {
            (VERSION, 1) => Kind::Ping,
            (VERSION, 2) => Kind::Pong,
            (VERSION, 4) => Kind::Ack,
            _ => return None,
        };
        Some(Self {
            kind,
            from: b[3],
            to: b[4],
            seq: u16::from_be_bytes([b[5], b[6]]),
            unix: u32::from_be_bytes([b[7], b[8], b[9], b[10]]),
            home_rssi: (b[11] != 0).then(|| e220::dbm(b[11])),
            home_count: u16::from_be_bytes([b[12], b[13]]),
        })
    }
}

/// A text message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text {
    pub from: u8,
    pub to: u8,
    pub seq: u16,
    /// 1 to `TEXT_MAX` bytes.
    pub text: String,
}

impl Text {
    pub fn encode(&self) -> Vec<u8> {
        assert!((1..=TEXT_MAX).contains(&self.text.len()), "text of {} bytes", self.text.len());
        let mut b = MAGIC.to_vec();
        b.extend([TEXT_HEAD, self.from, self.to]);
        b.extend(self.seq.to_be_bytes());
        b.push(self.text.len() as u8);
        b.extend(self.text.as_bytes());
        b.extend(crc16(&b).to_be_bytes());
        b
    }

    /// The message at the start of `b`, if there is a valid one.
    pub fn decode(b: &[u8]) -> Option<Self> {
        if !b.starts_with(&MAGIC) || b.get(2) != Some(&TEXT_HEAD) {
            return None;
        }
        let n = text_len(b)?;
        let (body, crc) = b.get(..n + TEXT_EXTRA)?.split_at(n + TEXT_EXTRA - 2);
        if crc != crc16(body).to_be_bytes() {
            return None;
        }
        let text = std::str::from_utf8(&body[8..]).ok()?.to_string();
        Some(Self { from: b[3], to: b[4], seq: u16::from_be_bytes([b[5], b[6]]), text })
    }
}

/// The text length in a text packet's header, if it is a possible one.
fn text_len(b: &[u8]) -> Option<usize> {
    b.get(7).map(|&n| n as usize).filter(|n| (1..=TEXT_MAX).contains(n))
}

/// Bytes the packet that seems to start at `b` has, as far as can be told;
/// 0 for an impossible text length.
fn expected_len(b: &[u8]) -> usize {
    match (b.get(2), b.get(7)) {
        (Some(&TEXT_HEAD), Some(_)) => text_len(b).map_or(0, |n| n + TEXT_EXTRA),
        _ => LEN,
    }
}

/// CRC-16/CCITT-FALSE: polynomial 0x1021, initial value 0xFFFF, no reflection.
pub fn crc16(data: &[u8]) -> u16 {
    data.iter().fold(0xFFFF, |crc, &b| {
        (0..8).fold(crc ^ (b as u16) << 8, |c, _| if c & 0x8000 != 0 { c << 1 ^ 0x1021 } else { c << 1 })
    })
}

/// Something that came in over the radio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rx {
    /// A valid packet and the RSSI it was received with, if that byte arrived.
    Packet(Packet, Option<i16>),
    Text(Text, Option<i16>),
    /// Anything else, as it came: another program's data, or a damaged
    /// packet. Normally its last byte is the RSSI (see [`split_rssi`]).
    Raw(Vec<u8>),
}

/// Splits received bytes into payload and RSSI, for data without a format.
pub fn split_rssi(raw: &[u8]) -> (&[u8], Option<i16>) {
    match raw {
        [payload @ .., rssi] if !payload.is_empty() => (payload, Some(e220::dbm(*rssi))),
        _ => (raw, None),
    }
}

/// Finds packets in the byte stream.
#[derive(Default)]
pub struct Decoder {
    buf: Vec<u8>,
}

impl Decoder {
    /// Takes the next bytes from the port.
    pub fn feed(&mut self, bytes: &[u8], mut out: impl FnMut(Rx)) {
        self.buf.extend_from_slice(bytes);
        self.scan(false, &mut out);
    }

    /// Call when the port has been quiet for a moment. The module sends a
    /// packet without pauses, so whatever is still incomplete stays that way.
    pub fn idle(&mut self, mut out: impl FnMut(Rx)) {
        self.scan(true, &mut out);
    }

    fn scan(&mut self, idle: bool, out: &mut impl FnMut(Rx)) {
        let mut pos = 0;
        while pos < self.buf.len() {
            let rest = &self.buf[pos..];
            let len = expected_len(rest);
            let (packet, text) = (Packet::decode(rest), Text::decode(rest));
            if packet.is_none() && text.is_none() {
                let started = rest.iter().zip(&MAGIC).all(|(a, b)| a == b);
                if started && rest.len() < len && !idle {
                    break; // may still become a packet
                }
                pos += 1;
                continue;
            }
            let (rssi, used) = match rest.get(len) {
                Some(&b) if b != MAGIC[0] => (Some(e220::dbm(b)), len + 1),
                Some(_) => (None, len), // the next packet already
                None if idle => (None, len),
                None => break,
            };
            if pos > 0 {
                out(Rx::Raw(self.buf[..pos].to_vec()));
            }
            if let Some(p) = packet {
                out(Rx::Packet(p, rssi));
            }
            if let Some(t) = text {
                out(Rx::Text(t, rssi));
            }
            self.buf.drain(..pos + used);
            pos = 0;
        }
        // Unrecognized bytes wait for the pause that ends them, within reason.
        if pos > 0 && (idle || pos >= MAX_RAW) {
            out(Rx::Raw(self.buf.drain(..pos).collect()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ping(seq: u16) -> Packet {
        Packet::ping(3, 1, seq, 0)
    }

    fn pong(seq: u16) -> Packet {
        Packet { kind: Kind::Pong, from: 1, to: 3, seq, unix: 1_798_254_000, home_rssi: Some(-57), home_count: 7 }
    }

    const ACK: Packet =
        Packet { kind: Kind::Ack, from: 1, to: 3, seq: 0xABCD, unix: 1_798_254_000, home_rssi: Some(-57), home_count: 0 };

    fn text(s: &str) -> Text {
        Text { from: 3, to: 1, seq: 0xABCD, text: s.into() }
    }

    /// A packet as the module delivers it.
    fn air(p: Packet, rssi: u8) -> Vec<u8> {
        [&p.encode()[..], &[rssi]].concat()
    }

    /// Feeds each chunk, then a pause.
    fn run(chunks: &[&[u8]]) -> Vec<Rx> {
        let mut d = Decoder::default();
        let mut got = Vec::new();
        for c in chunks {
            d.feed(c, |r| got.push(r));
        }
        d.idle(|r| got.push(r));
        assert!(d.buf.is_empty());
        got
    }

    #[test]
    fn crc_check_value() {
        assert_eq!(crc16(b"123456789"), 0x29B1);
    }

    /// The examples in docs/protocol.md.
    #[test]
    fn documented_bytes() {
        let hex = |p: Packet| p.encode().map(|b| format!("{b:02x}")).join(" ");
        assert_eq!(hex(ping(1)), "4c 52 11 03 01 00 01 00 00 00 00 00 00 00 36 f0");
        assert_eq!(hex(pong(1)), "4c 52 12 01 03 00 01 6b 2f 2d b0 c7 00 07 4e f7");
        assert_eq!(hex(ACK), "4c 52 14 01 03 ab cd 6b 2f 2d b0 c7 00 00 33 3d");
        let text = text("公園").encode();
        assert_eq!(text.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" "), "4c 52 13 03 01 ab cd 06 e5 85 ac e5 9c 92 4e 6a");
    }

    #[test]
    fn round_trip() {
        for p in [ping(0), ping(0xFFFF), pong(0x1234), ACK, Packet { home_rssi: None, ..pong(1) }] {
            assert_eq!(Packet::decode(&p.encode()), Some(p));
        }
    }

    #[test]
    fn any_flipped_bit_is_rejected() {
        let good = pong(300).encode();
        for bit in 0..LEN * 8 {
            let mut b = good;
            b[bit / 8] ^= 1 << (bit % 8);
            assert_eq!(Packet::decode(&b), None, "bit {bit}");
        }
    }

    #[test]
    fn other_versions_and_kinds_are_not_ours() {
        for vk in [0x21, 0x13, 0x15, 0x10] {
            let mut b = ping(1).encode();
            b[2] = vk;
            let crc = crc16(&b[..14]);
            b[14..].copy_from_slice(&crc.to_be_bytes());
            assert_eq!(Packet::decode(&b), None);
        }
    }

    #[test]
    fn one_packet_however_it_is_split() {
        let bytes = air(pong(9), 0xC0);
        let want = [Rx::Packet(pong(9), Some(-64))];
        for i in 0..=bytes.len() {
            assert_eq!(run(&[&bytes[..i], &bytes[i..]]), want, "split at {i}");
        }
        let single: Vec<&[u8]> = bytes.chunks(1).collect();
        assert_eq!(run(&single), want);
    }

    #[test]
    fn a_whole_packet_needs_no_pause() {
        let mut got = Vec::new();
        Decoder::default().feed(&air(ping(1), 0xC0), |r| got.push(r));
        assert_eq!(got, [Rx::Packet(ping(1), Some(-64))]);
    }

    #[test]
    fn joined_packets() {
        let bytes = [air(ping(1), 0xC0), air(pong(2), 0xB0), air(ping(3), 0xA0)].concat();
        let want = [
            Rx::Packet(ping(1), Some(-64)),
            Rx::Packet(pong(2), Some(-80)),
            Rx::Packet(ping(3), Some(-96)),
        ];
        assert_eq!(run(&[&bytes]), want);
    }

    #[test]
    fn next_packet_survives_a_lost_byte_anywhere() {
        for lost in 0..=LEN {
            let mut bytes = air(ping(1), 0xC0);
            bytes.remove(lost);
            bytes.extend(air(pong(2), 0xB0));
            let got = run(&[&bytes]);
            assert_eq!(got.last(), Some(&Rx::Packet(pong(2), Some(-80))), "lost byte {lost}");
            assert_eq!(got.len(), 2, "lost byte {lost}");
            if lost == LEN {
                assert_eq!(got[0], Rx::Packet(ping(1), None));
            }
        }
    }

    #[test]
    fn missing_rssi_at_a_pause() {
        assert_eq!(run(&[&ping(1).encode()]), [Rx::Packet(ping(1), None)]);
    }

    #[test]
    fn cut_off_packet_does_not_swallow_the_next() {
        let mut d = Decoder::default();
        let mut got = Vec::new();
        d.feed(&ping(1).encode()[..10], |r| got.push(r));
        assert!(got.is_empty());
        d.idle(|r| got.push(r));
        d.feed(&air(ping(2), 0xC0), |r| got.push(r));
        assert_eq!(got, [Rx::Raw(ping(1).encode()[..10].to_vec()), Rx::Packet(ping(2), Some(-64))]);
    }

    #[test]
    fn other_data_comes_out_whole() {
        // Contains the magic, so part of it looks like a packet for a while.
        let data = b"HELLO LR and more\xC7";
        assert_eq!(run(&[&data[..7], &data[7..]]), [Rx::Raw(data.to_vec())]);
        assert_eq!(split_rssi(data), (&data[..17], Some(-57)));
        assert_eq!(split_rssi(b"x"), (&b"x"[..], None));
    }

    #[test]
    fn endless_noise_is_bounded() {
        let mut d = Decoder::default();
        let mut total = 0;
        for _ in 0..100 {
            d.feed(&[b'L'; 100], |r| match r {
                Rx::Raw(b) => total += b.len(),
                r => panic!("{r:?}"),
            });
            assert!(d.buf.len() < MAX_RAW + 100);
        }
        d.idle(|r| if let Rx::Raw(b) = r { total += b.len() });
        assert_eq!(total, 10_000);
    }

    #[test]
    fn text_round_trip_and_damage() {
        for s in ["a", "公園の入口", &"x".repeat(TEXT_MAX), &"あ".repeat(40)] {
            assert_eq!(Text::decode(&text(s).encode()), Some(text(s)));
        }
        let good = text("abc").encode();
        for bit in 0..good.len() * 8 {
            let mut b = good.clone();
            b[bit / 8] ^= 1 << (bit % 8);
            assert_eq!(Text::decode(&b), None, "bit {bit}");
        }
        for i in 0..good.len() {
            assert_eq!(Text::decode(&good[..i]), None);
        }
    }

    #[test]
    fn impossible_texts_are_rejected() {
        let packet = |n: u8, body: &[u8]| {
            let mut b = [&b"LR\x13\x03\x01\x00\x01"[..], &[n], body].concat();
            b.extend(crc16(&b).to_be_bytes());
            b
        };
        assert!(Text::decode(&packet(1, b"a")).is_some());
        for b in [packet(0, b""), packet(121, &[b'a'; 121]), packet(2, b"\xe5\x85")] {
            assert_eq!(Text::decode(&b), None);
            assert_eq!(run(&[&b]), [Rx::Raw(b)]);
        }
    }

    #[test]
    fn texts_in_the_stream() {
        // The text itself contains the magic.
        let t = [&text("LR LR 公園").encode()[..], &[0xC0]].concat();
        let want = [Rx::Packet(ping(1), Some(-64)), Rx::Text(text("LR LR 公園"), Some(-64)), Rx::Packet(ACK, Some(-80))];
        let bytes = [air(ping(1), 0xC0), t, air(ACK, 0xB0)].concat();
        for i in 0..=bytes.len() {
            assert_eq!(run(&[&bytes[..i], &bytes[i..]]), want, "split at {i}");
        }
        // Cut short, it doesn't take the next packet with it.
        let cut = [&text("hello, hello").encode()[..12], &air(pong(2), 0xB0)[..]].concat();
        assert_eq!(run(&[&cut]).last(), Some(&Rx::Packet(pong(2), Some(-80))));
    }
}
