//! Safe Rust wrapper for [SparseXML](https://github.com/ikegam/sparsexml),
//! a small streaming (SAX-style) XML parser in C.
//!
//! ```
//! use std::ops::ControlFlow;
//! use sparsexml::{Event, Parser};
//!
//! let mut text = String::new();
//! let mut p = Parser::new(|ev: Event| {
//!     if let Event::Text { text: t, .. } = ev {
//!         text.push_str(t);
//!     }
//!     ControlFlow::Continue(())
//! });
//! p.feed(b"<a>Hello &am").unwrap(); // chunks may be split anywhere
//! p.feed(b"p; World</a>").unwrap();
//! p.finish().unwrap();
//! drop(p);
//! assert_eq!(text, "Hello & World");
//! ```

mod ffi;

use std::ffi::{c_char, c_uchar, CStr};
use std::fmt;
use std::ops::ControlFlow;
use std::ptr::NonNull;

/// What the parser found. Strings are only valid during the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event<'a> {
    Open(&'a str),
    /// Also reported for `<empty/>` elements.
    Close(&'a str),
    /// Text or a CDATA section, including whitespace between elements.
    /// `truncated` if it was longer than the parser's buffer (1023 bytes).
    Text { text: &'a str, truncated: bool },
    AttrKey(&'a str),
    AttrValue(&'a str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The handler returned `ControlFlow::Break`.
    Stopped,
    InvalidEntity,
    /// The input has a NUL byte, or the document is incomplete.
    Malformed,
    /// Any other SparseXML result code.
    Other(u8),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Stopped => f.write_str("stopped by the handler"),
            Error::InvalidEntity => f.write_str("invalid XML entity"),
            Error::Malformed => f.write_str("malformed or incomplete XML"),
            Error::Other(code) => write!(f, "SparseXML error {code}"),
        }
    }
}

impl std::error::Error for Error {}

/// A streaming parser that passes each [`Event`] to `H`. An error is final:
/// every later call returns it again.
pub struct Parser<H: FnMut(Event) -> ControlFlow<()>> {
    ex: NonNull<ffi::SXMLExplorer>,
    handler: H,
    /// NUL-terminated copy of the current piece of input.
    chunk: Vec<u8>,
    failed: Option<Error>,
}

// SAFETY: the explorer is a plain heap block without thread affinity, owned
// by this Parser alone; the handler is what decides.
unsafe impl<H: FnMut(Event) -> ControlFlow<()> + Send> Send for Parser<H> {}

impl<H: FnMut(Event) -> ControlFlow<()>> Parser<H> {
    pub fn new(handler: H) -> Self {
        // SAFETY: the explorer is checked for NULL, and the callbacks match H.
        let ex = unsafe {
            let ex = NonNull::new(ffi::sxml_make_explorer()).expect("out of memory");
            ffi::sxml_register_func(
                ex.as_ptr(),
                Some(on_tag::<H>),
                Some(on_text::<H>),
                Some(on_key::<H>),
                Some(on_value::<H>),
            );
            ffi::sxml_enable_entity_processing(ex.as_ptr(), 1);
            ffi::sxml_enable_numeric_entities(ex.as_ptr(), 1);
            ffi::sxml_enable_extended_entities(ex.as_ptr(), 1);
            ex
        };
        Self { ex, handler, chunk: Vec::new(), failed: None }
    }

    /// Parse the next piece of the document.
    pub fn feed(&mut self, xml: &[u8]) -> Result<(), Error> {
        if let Some(e) = self.failed {
            return Err(e);
        }
        // The C API takes strings, so a NUL would silently end the chunk.
        if xml.contains(&0) {
            return self.check(ffi::ERROR_MALFORMED_XML);
        }
        self.chunk.clear();
        self.chunk.extend_from_slice(xml);
        self.chunk.push(0);
        // SAFETY: `chunk` is NUL-terminated. The handler pointer is only used
        // by callbacks during this call, while `self` is borrowed mutably.
        let result = unsafe {
            ffi::sxml_set_user_data(self.ex.as_ptr(), (&raw mut self.handler).cast());
            ffi::sxml_run_explorer(self.ex.as_ptr(), self.chunk.as_ptr().cast())
        };
        self.check(result)
    }

    /// Call after the last piece: fails if the document was cut off.
    pub fn finish(&mut self) -> Result<(), Error> {
        if let Some(e) = self.failed {
            return Err(e);
        }
        // SAFETY: `ex` is a live explorer.
        let result = unsafe { ffi::sxml_finish(self.ex.as_ptr()) };
        self.check(result)
    }

    fn check(&mut self, result: c_uchar) -> Result<(), Error> {
        let e = match result {
            ffi::COMPLETE => return Ok(()),
            ffi::INTERRUPTED => Error::Stopped,
            ffi::ERROR_INVALID_ENTITY => Error::InvalidEntity,
            ffi::ERROR_MALFORMED_XML => Error::Malformed,
            code => Error::Other(code),
        };
        self.failed = Some(e);
        Err(e)
    }
}

impl<H: FnMut(Event) -> ControlFlow<()>> Drop for Parser<H> {
    fn drop(&mut self) {
        // SAFETY: made by sxml_make_explorer and not used afterwards.
        unsafe { ffi::sxml_destroy_explorer(self.ex.as_ptr()) }
    }
}

/// Hand one callback's text to the Rust handler.
///
/// SAFETY: `ex` must be an explorer whose user data points to a live `H`, and
/// `text` a NUL-terminated string.
unsafe fn emit<H: FnMut(Event) -> ControlFlow<()>>(
    ex: *mut ffi::SXMLExplorer,
    text: *mut c_char,
    event: impl for<'a> FnOnce(&'a str) -> Event<'a>,
) -> c_uchar {
    let handler = &mut *ffi::sxml_get_user_data(ex).cast::<H>();
    match handler(event(&CStr::from_ptr(text).to_string_lossy())) {
        ControlFlow::Continue(()) => ffi::CONTINUE,
        ControlFlow::Break(()) => ffi::STOP,
    }
}

unsafe extern "C" fn on_tag<H: FnMut(Event) -> ControlFlow<()>>(ex: *mut ffi::SXMLExplorer, s: *mut c_char) -> c_uchar {
    emit::<H>(ex, s, |s| s.strip_prefix('/').map_or(Event::Open(s), Event::Close))
}

unsafe extern "C" fn on_text<H: FnMut(Event) -> ControlFlow<()>>(ex: *mut ffi::SXMLExplorer, s: *mut c_char) -> c_uchar {
    let truncated = ffi::sxml_is_truncated(ex) != 0;
    emit::<H>(ex, s, |text| Event::Text { text, truncated })
}

unsafe extern "C" fn on_key<H: FnMut(Event) -> ControlFlow<()>>(ex: *mut ffi::SXMLExplorer, s: *mut c_char) -> c_uchar {
    emit::<H>(ex, s, |s| Event::AttrKey(s))
}

unsafe extern "C" fn on_value<H: FnMut(Event) -> ControlFlow<()>>(ex: *mut ffi::SXMLExplorer, s: *mut c_char) -> c_uchar {
    emit::<H>(ex, s, |s| Event::AttrValue(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(chunks: &[&[u8]]) -> (Vec<String>, Result<(), Error>) {
        let mut out = Vec::new();
        let mut p = Parser::new(|ev: Event| {
            out.push(format!("{ev:?}"));
            ControlFlow::Continue(())
        });
        let r = chunks.iter().try_for_each(|c| p.feed(c)).and_then(|_| p.finish());
        drop(p);
        (out, r)
    }

    #[test]
    fn same_events_however_the_input_is_split() {
        let xml = "<?xml version=\"1.0\"?><r a='1'><b><![CDATA[日本 <語>]]></b><c/>&#x3042;</r>".as_bytes();
        let (whole, r) = events(&[xml]);
        assert_eq!(r, Ok(()));
        assert_eq!(whole[..3], [r#"Open("r")"#, r#"AttrKey("a")"#, r#"AttrValue("1")"#]);
        assert!(whole.contains(&r#"Text { text: "日本 <語>", truncated: false }"#.into()));
        assert_eq!(whole[whole.len() - 4..whole.len() - 2], [r#"Open("c")"#, r#"Close("c")"#]);
        for i in 0..xml.len() {
            assert_eq!(events(&[&xml[..i], &xml[i..]]), (whole.clone(), Ok(())));
        }
    }

    #[test]
    fn reports_errors() {
        assert_eq!(events(&[b"<a><b>"]).1, Err(Error::Malformed));
        assert_eq!(events(&[b"<a>\0</a>"]).1, Err(Error::Malformed));
        assert_eq!(events(&[b"<a>&nope;</a>"]).1, Err(Error::InvalidEntity));
    }

    #[test]
    fn handler_can_stop() {
        let mut n = 0;
        let mut p = Parser::new(|_: Event| {
            n += 1;
            ControlFlow::Break(())
        });
        assert_eq!(p.feed(b"<a><b/></a>"), Err(Error::Stopped));
        assert_eq!(p.feed(b"<a/>"), Err(Error::Stopped));
        drop(p);
        assert_eq!(n, 1);
    }

    #[test]
    fn long_text_is_truncated_at_a_character() {
        let xml = format!("<a>{}</a>", "あ".repeat(500));
        let mut got = (0, false);
        let mut p = Parser::new(|ev: Event| {
            if let Event::Text { text, truncated } = ev {
                got = (text.chars().count(), truncated);
                assert!(text.chars().all(|c| c == 'あ'));
            }
            ControlFlow::Continue(())
        });
        p.feed(xml.as_bytes()).unwrap();
        drop(p);
        assert_eq!(got, (341, true));
    }
}
