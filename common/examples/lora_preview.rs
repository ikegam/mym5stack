//! Render the Tab5 LoRa range test screen to a PPM:
//!
//!   lora_preview out.ppm [empty|data|ok|lost] [portrait] [chat] [input] [running|result]
use std::convert::Infallible;

use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use m5_common::lora::bench::{Bench, ROUNDS};
use m5_common::lora::frame::{Kind, Packet, Rx, Text};
use m5_common::lora::input::{Input, Key};
use m5_common::lora::link::Link;
use m5_common::lora::screen::{draw_input, Sd, Usb, View};

struct Fb(Vec<Rgb565>, Size);

impl OriginDimensions for Fb {
    fn size(&self) -> Size {
        self.1
    }
}

impl DrawTarget for Fb {
    type Color = Rgb565;
    type Error = Infallible;

    fn draw_iter<I: IntoIterator<Item = Pixel<Rgb565>>>(&mut self, pixels: I) -> Result<(), Infallible> {
        for Pixel(p, c) in pixels {
            if self.bounding_box().contains(p) {
                self.0[p.y as usize * self.1.width as usize + p.x as usize] = c;
            }
        }
        Ok(())
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let out = args.first().map_or("lora_preview.ppm", String::as_str);
    let state = args.get(1).map_or("ok", String::as_str);
    let mut link = Link::new(3, 1, 0);
    let range = &mut link.range;
    let (mut usb, mut sd) = (Usb::Connected, Sd::Logging { rows: 20 });
    match state {
        "empty" => (usb, sd) = (Usb::Empty, Sd::Missing),
        "data" => {
            range.receive(Rx::Raw(b"HELLO from home\xC7".to_vec()), 0);
        }
        _ => {
            range.ping(0, true);
            for i in 0..20u64 {
                let now = 1000 + i * 5000;
                let seq = range.ping(now, true).unwrap().seq;
                if i == 4 || (state == "lost" && i > 16) {
                    range.timeout(now + 2000);
                    range.settle(false);
                    continue;
                }
                let unix = 1_798_254_000 + i as u32 * 5;
                let p = Packet { kind: Kind::Pong, from: 1, to: 3, seq, unix, home_rssi: Some(-93), home_count: seq };
                range.receive(Rx::Packet(p, Some(-101)), now + 480);
            }
        }
    }
    if args.iter().any(|a| a == "chat") {
        let answer = |kind, seq| Packet { kind, from: 1, to: 3, seq, unix: 0, home_rssi: None, home_count: 0 };
        let mut now = 200_000;
        link.next(now, true);
        for (i, s) in ["こうえんのいりぐち", "bridge, north side", "まだ"].into_iter().enumerate() {
            link.say(s.into(), now);
            for _ in 0..40 {
                now += 1000;
                link.timeout(now);
                link.next(now, true);
                if link.wants_status() {
                    link.status(Some(false), now);
                }
                if i == 0 {
                    link.receive(Rx::Packet(answer(Kind::Ack, 0), None), now);
                }
            }
            if i == 0 {
                let text = "気をつけて。暗くなる前に帰ってきてね。夕ごはんは6時ごろにします。".into();
                link.receive(Rx::Text(Text { from: 1, to: 3, seq: 1, text }, Some(-90)), now);
            }
        }
        link.say("つぎのメッセージ".into(), now);
    }
    let mut bench = Bench::new(3, 0);
    let rounds = if args.iter().any(|a| a == "result") { ROUNDS } else { 3 };
    if rounds == ROUNDS || args.iter().any(|a| a == "running") {
        let mut idle = Link::new(3, 1, 0);
        bench.toggle(0, &idle);
        bench.update(0, true, &mut idle);
        for i in 0..rounds as u64 {
            let mut packet = bench.packet().unwrap().to_vec();
            bench.sent(i * 3024);
            packet.push(164);
            bench.receive(&packet, (i + 1) * 3024);
            bench.update((i + 1) * 3024, true, &mut idle);
        }
    }
    let mut input = Input::default();
    if args.iter().any(|a| a == "input") {
        input.key(Key::Tab);
        "ekinonishiguchi. koohi-nominagarayasundeirutokorodesuky".chars().for_each(|c| {
            input.key(Key::Char(c));
        });
    }
    let portrait = args.iter().any(|a| a == "portrait");
    let (w, h) = if portrait { (720, 1280) } else { (1280, 720) };
    let mut fb = Fb(vec![Rgb565::BLACK; (w * h) as usize], Size::new(w, h));
    View::new(usb, sd, &link, &bench, &input, 100_000).draw(&mut fb);
    if input.is_open() {
        draw_input(&mut fb, &input);
    }

    let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
    for c in &fb.0 {
        ppm.extend([c.r() << 3 | c.r() >> 2, c.g() << 2 | c.g() >> 4, c.b() << 3 | c.b() >> 2]);
    }
    std::fs::write(out, ppm).unwrap();
    println!("wrote {out}");
}
