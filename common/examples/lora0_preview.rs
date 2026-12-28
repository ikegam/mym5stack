//! Render the screen of the Tab5 lora0 app to a PPM: lora0_preview out.ppm [empty]
use std::convert::Infallible;

use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use m5_common::lora::status::{draw, Dongle, Heard, Status};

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
                self.0[(p.y as u32 * self.1.width + p.x as u32) as usize] = c;
            }
        }
        Ok(())
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut s = Status { address: "10.220.0.4".into(), beacon: Some(("9".into(), 4)), ..Default::default() };
    if !args.iter().any(|a| a == "empty") {
        s.dongle = Dongle::Ready;
        s.clock = Some("06:52".into());
        s.sent = 12345;
        s.heard = vec![Heard { from: 3, text: "5 1798493757".into(), count: 12 }];
        s.log = (0..60).map(|i| format!("sent {i}: 9 1798493757")).collect();
    }
    let size = Size::new(720, 1280);
    let mut fb = Fb(vec![Rgb565::BLACK; 720 * 1280], size);
    draw(&mut fb, &s);
    let mut ppm = b"P6 720 1280 255\n".to_vec();
    ppm.extend(fb.0.iter().flat_map(|c| [c.r() << 3, c.g() << 2, c.b() << 3]));
    std::fs::write(&args[0], ppm).unwrap();
}
