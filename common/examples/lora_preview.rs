//! Render the screen of the Tab5 LoRa app to a PPM:
//!
//!   lora_preview out.ppm [empty|many] [portrait] [chat [lager]] [input]
//!     [range [stopped|lost] [running|result]] [range beacons] [records]
use std::convert::Infallible;

use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use m5_common::lora::beacons::Beacons;
use m5_common::lora::bench::{Bench, ROUNDS};
use m5_common::lora::frame::{Kind, Packet, Rx};
use m5_common::lora::hosts::Hosts;
use m5_common::lora::input::{Input, Key};
use m5_common::lora::link::{Link, Tx};
use m5_common::lora::net::Got;
use m5_common::lora::screen::{draw_input, Page, Sd, Ui, Usb, View};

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
    let has = |s: &str| args.iter().any(|a| a == s);
    let (now, unix) = (700_000u64, 1_798_254_000u32);
    let mut link = Link::new(3, 1, 0);
    link.range.clock.set_from_rtc(unix, 0);
    let (usb, sd) = if has("empty") { (Usb::Empty, Sd::Missing) } else { (Usb::Connected, Sd::Logging { rows: 20 }) };

    let mut hosts = Hosts::new(3, "1=lager,2=session,3=tab5");
    if !has("empty") {
        hosts.heard(1, Some(-94), 60_000);
        (0..3).for_each(|_| {
            hosts.sent(1, 100_000);
            hosts.update(110_000, true);
        });
        hosts.heard(2, Some(-29), now - 60_000);
        for i in 0..4 {
            hosts.note("sessionからping".into(), now - 50_000 + i);
        }
        hosts.ask(1);
        hosts.sent(1, now - 20_000);
        hosts.update(now - 10_000, true);
        hosts.ask(2);
        hosts.sent(2, now - 2000);
        hosts.answered(2, 5, Some(-29), now - 270);
        hosts.heard(2, Some(-29), now - 270);
    }
    if has("many") {
        (0..5).for_each(|i| hosts.heard(100 + i, Some(-120), now));
    }

    if has("range") && !has("stopped") {
        let range = &mut link.range;
        range.ping(0, true);
        for i in 0..20u64 {
            let now = 1000 + i * 5000;
            let seq = range.ping(now, true).unwrap().seq;
            if i == 4 || (has("lost") && i > 16) {
                range.timeout(now + 2000);
                range.settle(false);
                continue;
            }
            let p = Packet { kind: Kind::Pong, from: 1, to: 3, seq, unix, home_rssi: Some(-93), home_count: seq };
            range.receive(Rx::Packet(p, Some(-101)), now + 480);
        }
    } else {
        link.range.run(false);
    }

    let peer = if has("lager") { 1 } else { 2 };
    if has("chat") {
        link.chat(2).show("気をつけて。暗くなる前に帰ってきてね。夕ごはんは6時ごろにします。".into());
        for s in ["こうえんのいりぐち", "bridge, north side"] {
            link.say(2, s.into(), now);
            link.heard_from(2, now);
            if let Some(Tx::Coap(_, mid, _)) = (now..now + 9000).find_map(|t| {
                if link.wants_status() {
                    link.status(Some(false), t);
                }
                link.next(t, true)
            }) {
                link.ip_done(Some(Got::Answer(2, [[0x60, 0x44], mid.to_be_bytes()].concat())), now);
            }
        }
        link.say(1, "駅に着きました".into(), now);
        link.chat(1).show("了解".into());
    }
    let mut bench = Bench::new(3, 0);
    let rounds = if has("result") { ROUNDS } else { 3 };
    if rounds == ROUNDS || has("running") {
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
    if has("input") {
        input.key(Key::Tab);
        "ekinonishiguchi. koohi-nominagarayasundeirutokorodesuky".chars().for_each(|c| {
            input.key(Key::Char(c));
        });
    }
    let records: Vec<_> = ["beacon", "lora", "notes"].iter().flat_map(|k| (30..37).rev().map(move |n| (format!("{k}-{n:04}.csv"), 900 * n))).collect();
    let page = if has("records") {
        Page::Records
    } else if has("chat") {
        Page::Messages
    } else if has("range") {
        Page::Range
    } else {
        Page::Network
    };
    let mut beacons = Beacons::default();
    if has("beacons") {
        beacons.start(&link.range.clock, 10_000);
        for i in 0..if has("empty") { 0 } else { 12 } {
            let packet = m5_common::lora::e220::beacon::Beacon { value: 9, seq: i }.encode();
            beacons.receive(&link.range.clock, &packet, Some(-138), 60_000 + i as u64 * 2000);
        }
    }
    let (w, h) = if has("portrait") { (720, 1280) } else { (1280, 720) };
    let mut fb = Fb(vec![Rgb565::BLACK; (w * h) as usize], Size::new(w, h));
    View::new(Ui { page, peer }, 3, usb, sd, &hosts, &link, &bench, &beacons, &records, &input, now).draw(&mut fb);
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
