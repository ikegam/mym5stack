//! Render the Tab5 LoRa range test screen to a PPM:
//!
//!   lora_preview out.ppm [empty|data|ok|lost] [portrait]
use std::convert::Infallible;

use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use m5_common::lora::frame::{Kind, Packet, Rx};
use m5_common::lora::range::Range;
use m5_common::lora::screen::{Sd, Usb, View};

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
    let mut range = Range::new(3, 1);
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
                    continue;
                }
                let unix = 1_798_254_000 + i as u32 * 5;
                let p = Packet { kind: Kind::Pong, from: 1, to: 3, seq, unix, home_rssi: Some(-93), home_count: seq };
                range.receive(Rx::Packet(p, Some(-101)), now + 480);
            }
        }
    }
    let portrait = args.iter().any(|a| a == "portrait");
    let (w, h) = if portrait { (720, 1280) } else { (1280, 720) };
    let mut fb = Fb(vec![Rgb565::BLACK; (w * h) as usize], Size::new(w, h));
    View::new(usb, sd, &range, 100_000).draw(&mut fb);

    let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
    for c in &fb.0 {
        ppm.extend([c.r() << 3 | c.r() >> 2, c.g() << 2 | c.g() >> 4, c.b() << 3 | c.b() >> 2]);
    }
    std::fs::write(out, ppm).unwrap();
    println!("wrote {out}");
}
