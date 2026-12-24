//! RSS feed reader on top of SparseXML. The feed is parsed while it is being
//! downloaded, so the document itself never has to fit in memory.
//!
//! Handles RSS 2.0 and RSS 1.0 (RDF); only what the news app shows is kept.

use std::ops::ControlFlow;

use sparsexml::{Error, Event, Parser};

/// Items beyond this are ignored, to bound memory use.
pub const MAX_ITEMS: usize = 60;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Item {
    pub title: String,
    pub link: String,
    pub description: String,
    /// As written in the feed, e.g. `2026-12-25T00:00:00+09:00`.
    pub date: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Feed {
    pub title: String,
    pub date: String,
    pub items: Vec<Item>,
}

#[derive(Clone, Copy)]
enum Field {
    Title,
    Link,
    Description,
    Date,
}

/// Turns XML events into a [`Feed`].
#[derive(Default)]
struct Builder {
    feed: Feed,
    /// Open elements, outermost first, reduced to what matters here.
    path: Vec<Node>,
    item: Option<Item>,
}

#[derive(Clone, Copy)]
enum Node {
    Channel,
    Item,
    Field(Field),
    Other,
}

impl Builder {
    fn event(&mut self, ev: Event) -> ControlFlow<()> {
        match ev {
            Event::Open(name) => {
                let node = match (name, self.path.last()) {
                    ("channel", _) => Node::Channel,
                    ("item", _) => {
                        self.item = Some(Item::default());
                        Node::Item
                    }
                    // Only direct children: <image> has a <title> as well.
                    (_, Some(Node::Channel | Node::Item)) => match name {
                        "title" => Node::Field(Field::Title),
                        "link" => Node::Field(Field::Link),
                        "description" => Node::Field(Field::Description),
                        "dc:date" | "pubDate" => Node::Field(Field::Date),
                        _ => Node::Other,
                    },
                    _ => Node::Other,
                };
                self.path.push(node);
            }
            Event::Close(_) => {
                if let Some(Node::Item) = self.path.pop() {
                    self.feed.items.extend(self.item.take());
                    if self.feed.items.len() >= MAX_ITEMS {
                        return ControlFlow::Break(());
                    }
                }
            }
            Event::Text { text, truncated } => {
                let Some(Node::Field(field)) = self.path.last() else { return ControlFlow::Continue(()) };
                let dest = match (&mut self.item, field) {
                    (Some(i), Field::Title) => &mut i.title,
                    (Some(i), Field::Link) => &mut i.link,
                    (Some(i), Field::Description) => &mut i.description,
                    (Some(i), Field::Date) => &mut i.date,
                    (None, Field::Title) => &mut self.feed.title,
                    (None, Field::Date) => &mut self.feed.date,
                    (None, _) => return ControlFlow::Continue(()),
                };
                // Text may come in several pieces around CDATA and comments.
                push_collapsed(dest, text);
                if truncated {
                    dest.push('…');
                }
            }
            Event::AttrKey(_) | Event::AttrValue(_) => {}
        }
        ControlFlow::Continue(())
    }
}

/// Append `text` with runs of whitespace reduced to one space.
fn push_collapsed(dest: &mut String, text: &str) {
    for c in text.chars() {
        if !c.is_ascii_whitespace() {
            dest.push(c);
        } else if !dest.is_empty() && !dest.ends_with(' ') {
            dest.push(' ');
        }
    }
}

/// Parse a feed from `read`, which fills a buffer and returns the number of
/// bytes (0 at the end), like [`std::io::Read::read`].
pub fn read_feed<E: From<Error>>(mut read: impl FnMut(&mut [u8]) -> Result<usize, E>) -> Result<Feed, E> {
    let mut builder = Builder::default();
    let mut parser = Parser::new(|ev: Event| builder.event(ev));
    let mut buf = [0u8; 1024];
    loop {
        let n = read(&mut buf)?;
        let result = if n == 0 { parser.finish() } else { parser.feed(&buf[..n]) };
        match result {
            Ok(()) if n > 0 => continue,
            // Stopped: enough items, the rest is not needed.
            Ok(()) | Err(Error::Stopped) => break,
            Err(e) => return Err(e.into()),
        }
    }
    drop(parser);
    let mut feed = builder.feed;
    for i in &mut feed.items {
        for s in [&mut i.title, &mut i.link, &mut i.description, &mut i.date] {
            s.truncate(s.trim_end().len());
            s.shrink_to_fit();
        }
    }
    Ok(feed)
}

/// `12/25 04:11` from an ISO 8601 date (as written, no time zone conversion).
/// Other formats give None.
pub fn short_date(iso: &str) -> Option<String> {
    let b = iso.as_bytes();
    let digits = |r: std::ops::Range<usize>| b.get(r).is_some_and(|d| d.iter().all(u8::is_ascii_digit));
    let ok = digits(0..4) && digits(5..7) && digits(8..10) && digits(11..13) && digits(14..16);
    (ok && b[4] == b'-' && b[7] == b'-' && b[10] == b'T' && b[13] == b':')
        .then(|| format!("{}/{} {}", &iso[5..7], &iso[8..10], &iso[11..16]))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RSS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0" xmlns:dc="http://purl.org/dc/elements/1.1/">
<channel>
<title><![CDATA[見本ニュース]]></title>
<link>https://example.com/</link>
<image><title>ロゴ</title></image>
<dc:date>2026-12-25T04:11:02+09:00</dc:date>
<item>
<title><![CDATA[一つ目 <速報>]]></title>
<link>https://example.com/?a=1&amp;b=2</link>
<description> A &lt;b&gt;
 <![CDATA[本文]]> </description>
<dc:date>2026-12-25T00:00:00+09:00</dc:date>
</item>
<item><title>二つ目</title><description/></item>
</channel>
</rss>"#;

    fn parse(xml: &str, chunk: usize) -> Result<Feed, Error> {
        let mut chunks = xml.as_bytes().chunks(chunk);
        read_feed(|buf| {
            let c = chunks.next().unwrap_or_default();
            buf[..c.len()].copy_from_slice(c);
            Ok(c.len())
        })
    }

    #[test]
    fn reads_rss2() {
        let f = parse(RSS, 1024).unwrap();
        assert_eq!(f.title, "見本ニュース");
        assert_eq!(f.date, "2026-12-25T04:11:02+09:00");
        assert_eq!(f.items.len(), 2);
        assert_eq!(f.items[0].title, "一つ目 <速報>");
        assert_eq!(f.items[0].link, "https://example.com/?a=1&b=2");
        assert_eq!(f.items[0].description, "A <b> 本文");
        assert_eq!(f.items[1], Item { title: "二つ目".into(), ..Default::default() });
        for chunk in [1, 2, 7, 100] {
            assert_eq!(parse(RSS, chunk).unwrap(), f);
        }
    }

    #[test]
    fn reads_rss1_items_outside_the_channel() {
        let f = parse("<rdf:RDF><channel><title>T</title></channel><item><title>A</title></item></rdf:RDF>", 64).unwrap();
        assert_eq!((f.title.as_str(), f.items[0].title.as_str()), ("T", "A"));
    }

    #[test]
    fn rejects_a_cut_off_feed() {
        assert_eq!(parse(&RSS[..RSS.len() - 20], 64), Err(Error::Malformed));
        assert_eq!(parse("", 64), Err(Error::Malformed));
    }

    #[test]
    fn stops_after_max_items() {
        let xml = format!("<rss><channel>{}", "<item><title>x</title></item>".repeat(MAX_ITEMS + 5));
        assert_eq!(parse(&xml, 64).unwrap().items.len(), MAX_ITEMS);
    }

    #[test]
    fn shortens_dates() {
        assert_eq!(short_date("2026-12-25T04:11:02+09:00").as_deref(), Some("12/25 04:11"));
        assert_eq!(short_date("Fri, 25 Dec 2026 04:11:02 +0900"), None);
        assert_eq!(short_date("二〇二六年十二月"), None);
    }
}
