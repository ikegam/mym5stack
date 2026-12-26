//! Render the Tab5 LoRa range test screen to a PPM:
//!
//!   lora_preview out.ppm [empty|other|data|pong]
use std::convert::Infallible;

use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use m5_common::lora::frame::{Kind, Packet, Rx};
use m5_common::lora::range::Range;
use m5_common::lora::screen::{Usb, View, HEIGHT, WIDTH};

struct Fb(Vec<Rgb565>);

impl OriginDimensions for Fb {
    fn size(&self) -> Size {
        Size::new(WIDTH as u32, HEIGHT as u32)
    }
}

impl DrawTarget for Fb {
    type Color = Rgb565;
    type Error = Infallible;

    fn draw_iter<I: IntoIterator<Item = Pixel<Rgb565>>>(&mut self, pixels: I) -> Result<(), Infallible> {
        for Pixel(p, c) in pixels {
            if p.x >= 0 && p.y >= 0 && p.x < WIDTH && p.y < HEIGHT {
                self.0[(p.y * WIDTH + p.x) as usize] = c;
            }
        }
        Ok(())
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let out = args.first().map_or("lora_preview.ppm", String::as_str);
    let mut range = Range::new(3, 1);
    let usb = match args.get(1).map_or("pong", String::as_str) {
        "empty" => Usb::Empty,
        "other" => Usb::Other { vid: 0x0403, pid: 0x6001 },
        "data" => {
            range.receive(Rx::Raw(b"HELLO from home\xC7".to_vec()), 0);
            Usb::Connected
        }
        _ => {
            range.sent = 13;
            let p = Packet { kind: Kind::Pong, from: 1, to: 3, seq: 12, unix: 1_798_254_000, home_rssi: Some(-93), home_count: 11 };
            for _ in 0..11 {
                range.receive(Rx::Packet(p, Some(-101)), 0);
            }
            Usb::Connected
        }
    };
    let mut fb = Fb(vec![Rgb565::BLACK; (WIDTH * HEIGHT) as usize]);
    View::new(usb, &range, 3000).draw(&mut fb);

    let mut ppm = format!("P6\n{WIDTH} {HEIGHT}\n255\n").into_bytes();
    for c in &fb.0 {
        ppm.extend([c.r() << 3 | c.r() >> 2, c.g() << 2 | c.g() >> 4, c.b() << 3 | c.b() >> 2]);
    }
    std::fs::write(out, ppm).unwrap();
    println!("wrote {out}");
}
