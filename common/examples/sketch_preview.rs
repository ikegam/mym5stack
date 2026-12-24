//! Render the shared-sketch screens of both boards with a sample drawing:
//!
//!   sketch_preview tab5.ppm paper.pgm [--no-link]
use std::convert::Infallible;

use embedded_graphics::pixelcolor::{Rgb565, Rgb888};
use embedded_graphics::prelude::*;
use m5_common::fb::Framebuffer;
use m5_common::sketch::{self, Board, Key, Mark, Pen, Stroke, TextCursor, Tools, PAPER_TOOLBAR, PAPER_VIEW, TAB5_TOOLBAR, TAB5_VIEW};

const W: i32 = 1280;
const H: i32 = 720;

struct Fb(Vec<Rgb565>);

impl OriginDimensions for Fb {
    fn size(&self) -> Size {
        Size::new(W as u32, H as u32)
    }
}

impl DrawTarget for Fb {
    type Color = Rgb565;
    type Error = Infallible;

    fn draw_iter<I: IntoIterator<Item = Pixel<Rgb565>>>(&mut self, pixels: I) -> Result<(), Infallible> {
        for Pixel(p, c) in pixels {
            if p.x >= 0 && p.y >= 0 && p.x < W && p.y < H {
                self.0[(p.y * W + p.x) as usize] = c;
            }
        }
        Ok(())
    }
}

/// A wobbly spiral and a few strokes in each color, as touch samples.
fn sample() -> Vec<Mark> {
    let mut lines = Vec::new();
    let mut stroke = Stroke::default();
    for (i, (color, width)) in [(0, sketch::THICK), (1, sketch::THIN), (2, sketch::THICK), (3, sketch::THIN), (4, sketch::THICK)]
        .into_iter()
        .enumerate()
    {
        let pen = Pen { color, width };
        for t in 0..60 {
            let a = t as f32 / 60.0 * std::f32::consts::TAU;
            let r = 200.0 + 120.0 * i as f32;
            let x = 1920.0 + r * a.cos() * (1.0 + 0.1 * (3.0 * a).sin());
            let y = 960.0 + r * a.sin() * 0.9;
            lines.extend(stroke.update(Some((x as u16, y as u16)), pen).map(Mark::Line));
        }
        stroke.end();
    }
    let eraser = Tools { eraser: true, ..Default::default() }.pen();
    for t in 0..20 {
        lines.extend(stroke.update(Some((1300 + t * 70, 1700 - t * 40)), eraser).map(Mark::Line));
    }
    // Typed text: small, then large and red, with a backspace.
    let mut cursor = TextCursor::default();
    let small = Tools::default().text_pen();
    for k in Key::parse(b"Hello, Paper!\rTyped on the Tab5 keyboard.x\x08") {
        lines.extend(cursor.key(k, small).map(Mark::Glyph));
    }
    cursor.place((2500, 1450));
    let big = Tools { color: 1, thick: true, eraser: false }.text_pen();
    for k in Key::parse(b"BIG TEXT") {
        lines.extend(cursor.key(k, big).map(Mark::Glyph));
    }
    lines
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let tab5_out = args.first().map_or("sketch_tab5.ppm", String::as_str);
    let paper_out = args.get(1).map_or("sketch_paper.pgm", String::as_str);
    let link = !args.iter().any(|a| a == "--no-link");
    let lines = sample();
    let tools = Tools { color: 2, thick: true, eraser: false };

    let mut fb = Fb(vec![Rgb565::WHITE; (W * H) as usize]);
    for l in &lines {
        TAB5_VIEW.draw_mark(&mut fb, l, |c| Rgb565::from(sketch::PALETTE[c as usize]));
    }
    TAB5_TOOLBAR.draw(&mut fb, &tools, link.then_some(Board::Paper), Rgb565::from);
    let mut ppm = format!("P6\n{W} {H}\n255\n").into_bytes();
    for c in &fb.0 {
        let c = Rgb888::from(*c);
        ppm.extend([c.r(), c.g(), c.b()]);
    }
    std::fs::write(tab5_out, ppm).unwrap();

    let mut paper = Framebuffer::new(960, 540);
    for l in &lines {
        PAPER_VIEW.draw_mark(&mut paper, l, sketch::paper_ink);
    }
    PAPER_TOOLBAR.draw(&mut paper, &Tools::default(), link.then_some(Board::Tab5), sketch::gray);
    std::fs::write(paper_out, paper.to_pgm()).unwrap();
}
