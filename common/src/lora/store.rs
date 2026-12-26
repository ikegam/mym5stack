//! A small file that is always whole: written to a second name first. What it
//! contains must show by itself whether it is complete, as [`e220::coap`]'s do.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub struct Store {
    path: PathBuf,
    new: PathBuf,
    /// Contents that couldn't be written, and when to try again.
    unwritten: Option<(String, u64)>,
}

/// After an error of the card.
const RETRY_MS: u64 = 5000;

impl Store {
    pub fn new(dir: &Path, name: &str) -> Self {
        Self { path: dir.join(format!("{name}.txt")), new: dir.join(format!("{name}.new")), unwritten: None }
    }

    /// What was saved last, as far as `decode` accepts it.
    pub fn load<T>(&self, decode: impl Fn(&str) -> Option<T>) -> Option<T> {
        // The new one is only there alone if power failed between the steps of
        // `write`. Beside the old one it may be cut off.
        [&self.path, &self.new].into_iter().find_map(|p| decode(&fs::read_to_string(p).ok()?))
    }

    /// Writes it now, or keeps it for `retry`.
    pub fn save(&mut self, contents: String, now: u64) -> io::Result<()> {
        self.unwritten = Some((contents, now));
        self.retry(now)
    }

    pub fn retry(&mut self, now: u64) -> io::Result<()> {
        let Some((contents, _)) = self.unwritten.take_if(|u| now >= u.1) else { return Ok(()) };
        self.write(&contents).inspect_err(|_| self.unwritten = Some((contents, now + RETRY_MS)))
    }

    fn write(&self, contents: &str) -> io::Result<()> {
        let mut f = File::create(&self.new)?;
        f.write_all(contents.as_bytes())?;
        f.sync_all()?;
        drop(f);
        // FAT can't rename onto an existing file.
        match fs::remove_file(&self.path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => fs::rename(&self.new, &self.path),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn whole(s: &str) -> Option<String> {
        s.strip_suffix('.').map(String::from)
    }

    #[test]
    fn the_last_whole_one_is_loaded() {
        let dir = std::env::temp_dir().join(format!("lora-store-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut s = Store::new(&dir, "outbox");
        assert_eq!(s.load(whole), None);
        s.save("a.".into(), 0).unwrap();
        s.save("b.".into(), 0).unwrap();
        assert_eq!(s.load(whole).unwrap(), "b");
        // Power fails while the new one is written, or before it is renamed.
        fs::write(dir.join("outbox.new"), "c").unwrap();
        assert_eq!(s.load(whole).unwrap(), "b");
        fs::write(dir.join("outbox.new"), "c.").unwrap();
        fs::remove_file(dir.join("outbox.txt")).unwrap();
        assert_eq!(s.load(whole).unwrap(), "c");
        // No card for a while.
        fs::remove_dir_all(&dir).unwrap();
        assert!(s.save("d.".into(), 100).is_err());
        assert!(s.retry(200).is_ok());
        fs::create_dir_all(&dir).unwrap();
        s.retry(100 + RETRY_MS).unwrap();
        assert_eq!(s.load(whole).unwrap(), "d");
        fs::remove_dir_all(&dir).unwrap();
    }
}
