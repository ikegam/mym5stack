//! Render the M5Paper news app from a saved feed:
//!
//!   news_preview feed.xml list.pgm article.pgm qr.pgm [ROW]
use std::io::Read;

use m5_common::fb::Framebuffer;
use m5_common::news::{Input, News};
use m5_common::rss;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [feed, list, article, qr, rest @ ..] = &args[..] else {
        return Err("usage: news_preview feed.xml list.pgm article.pgm qr.pgm [ROW]".into());
    };
    let row: i32 = rest.first().map_or(Ok(0), |r| r.parse())?;
    let mut file = std::fs::File::open(feed)?;
    let feed = rss::read_feed(|buf| file.read(buf).map_err(Box::<dyn std::error::Error>::from))?;
    println!("{}: {} items", feed.title, feed.items.len());

    let mut news = News::default();
    news.set_feed(feed);
    let mut fb = Framebuffer::new(540, 960);
    news.draw(&mut fb, Some(80))?;
    std::fs::write(list, fb.to_pgm())?;
    news.input(Input::Tap(100, 80 + row * 147));
    news.draw(&mut fb, Some(80))?;
    std::fs::write(article, fb.to_pgm())?;
    news.input(Input::WheelPush);
    news.draw(&mut fb, Some(80))?;
    std::fs::write(qr, fb.to_pgm())?;
    Ok(())
}
