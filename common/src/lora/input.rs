//! The line being typed on the Tab5 Keyboard.

use super::frame::TEXT_MAX;
use super::romaji;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Backspace,
    Esc,
    Tab,
}

impl Key {
    /// Keys in one character-mode event of the keyboard. Anything that isn't
    /// ASCII is dropped, and so are escape sequences.
    pub fn parse(event: &[u8]) -> Vec<Key> {
        if let [0x1b, _, ..] = event {
            return Vec::new();
        }
        // The keyboard spells out its special keys: Enter arrives as "enter".
        if event.len() > 1 && event.iter().all(u8::is_ascii_alphabetic) {
            let key = match event.to_ascii_lowercase().as_slice() {
                b"enter" | b"return" => Some(Key::Enter),
                b"backspace" | b"back" | b"delete" | b"del" => Some(Key::Backspace),
                b"esc" | b"escape" => Some(Key::Esc),
                b"tab" => Some(Key::Tab),
                b"space" => Some(Key::Char(' ')),
                _ => None,
            };
            return key.into_iter().collect();
        }
        let key = |&b: &u8| match b {
            b'\r' | b'\n' => Some(Key::Enter),
            0x08 | 0x7f => Some(Key::Backspace),
            0x1b => Some(Key::Esc),
            b'\t' => Some(Key::Tab),
            0x20..=0x7e => Some(Key::Char(b as char)),
            _ => None,
        };
        event.iter().filter_map(key).collect()
    }
}

/// Typing opens the line, Enter hands it over, Esc drops it. Tab switches
/// between ASCII and hiragana.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Input {
    open: bool,
    kana: bool,
    text: String,
    /// Romaji that isn't a whole syllable yet.
    pending: String,
}

impl Input {
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn is_kana(&self) -> bool {
        self.kana
    }

    /// The line as shown.
    pub fn shown(&self) -> String {
        format!("{}{}", self.text, self.pending)
    }

    /// Takes a key; returns the message to send, if it ends one.
    pub fn key(&mut self, key: Key) -> Option<String> {
        match key {
            Key::Char(c) => self.insert(c),
            Key::Tab => {
                romaji::finish(&mut self.pending, &mut self.text);
                self.kana = !self.kana;
                self.open = true;
            }
            Key::Backspace => {
                if self.pending.pop().is_none() {
                    self.text.pop();
                }
            }
            Key::Esc => self.close(),
            Key::Enter => {
                let text = self.finished().trim().to_string();
                self.close();
                return Some(text).filter(|t| !t.is_empty());
            }
        }
        None
    }

    fn insert(&mut self, c: char) {
        self.open = true;
        let before = self.clone();
        self.pending.push(c);
        if self.kana {
            romaji::convert(&mut self.pending, &mut self.text);
        } else {
            romaji::finish(&mut self.pending, &mut self.text);
        }
        if self.finished().len() > TEXT_MAX {
            *self = before;
        }
    }

    fn finished(&self) -> String {
        let (mut pending, mut text) = (self.pending.clone(), self.text.clone());
        romaji::finish(&mut pending, &mut text);
        text
    }

    /// Keeps the choice of ASCII or hiragana.
    fn close(&mut self) {
        *self = Self { kana: self.kana, ..Self::default() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn type_in(i: &mut Input, s: &str) {
        for c in s.chars() {
            assert_eq!(i.key(Key::Char(c)), None);
        }
    }

    #[test]
    fn keys_of_an_event() {
        assert_eq!(Key::parse(b"a"), [Key::Char('a')]);
        assert_eq!(Key::parse(b"\r\x08\x7f\t"), [Key::Enter, Key::Backspace, Key::Backspace, Key::Tab]);
        assert_eq!(Key::parse(b"enter"), [Key::Enter]);
        assert_eq!(Key::parse(b"Backspace"), [Key::Backspace]);
        assert_eq!(Key::parse(b"up"), []);
        assert_eq!(Key::parse(b"e"), [Key::Char('e')]);
        assert_eq!(Key::parse(b"\x1b"), [Key::Esc]);
        assert!(Key::parse(b"\x1b[A").is_empty());
        assert!(Key::parse("←".as_bytes()).is_empty());
    }

    #[test]
    fn edit_and_send() {
        let mut i = Input::default();
        assert!(!i.is_open());
        assert_eq!(i.key(Key::Enter), None);
        type_in(&mut i, "parl");
        i.key(Key::Backspace);
        type_in(&mut i, "k ");
        assert!(i.is_open());
        assert_eq!(i.key(Key::Enter), Some("park".into()));
        assert_eq!(i, Input::default());
        type_in(&mut i, "oops");
        assert_eq!(i.key(Key::Esc), None);
        assert_eq!(i, Input::default());
        type_in(&mut i, "  ");
        assert_eq!(i.key(Key::Enter), None);
    }

    #[test]
    fn hiragana() {
        let mut i = Input::default();
        i.key(Key::Tab);
        assert!(i.is_open() && i.is_kana());
        type_in(&mut i, "kouennk");
        assert_eq!(i.shown(), "こうえんk");
        i.key(Key::Backspace);
        i.key(Key::Backspace);
        type_in(&mut i, "n");
        i.key(Key::Tab);
        type_in(&mut i, " A2");
        assert_eq!(i.key(Key::Enter), Some("こうえん A2".into()));
        assert!(!i.is_kana());
    }

    #[test]
    fn never_longer_than_a_packet() {
        let mut i = Input::default();
        type_in(&mut i, &"x".repeat(500));
        assert_eq!(i.key(Key::Enter).unwrap().len(), TEXT_MAX);
        i.key(Key::Tab);
        type_in(&mut i, &"kan".repeat(100));
        assert!(i.key(Key::Enter).unwrap().len() <= TEXT_MAX);
    }
}
