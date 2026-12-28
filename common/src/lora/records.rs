//! Gives the CSV files on the card to a computer on the USB console, while the
//! app goes on. The computer (`tools/lora_records.rb`) sends lines, and answers
//! are lines that start with `@`, among those of the log:
//!
//! | asked        | answered                                                        |
//! |--------------|-----------------------------------------------------------------|
//! | `ls`         | `@ls <name> <size>` for each file, then `@ls-end <files>`        |
//! | `get <name>` | `@get <name> <size>`, `@d <hex>`..., `@get-end <name> <CRC-16>`, |
//! |              | or `@error <what>`                                               |
//! | `beacon on`, `beacon off` | done by the app: `@beacon on`, `@beacon off`       |

use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use super::frame::crc16;

/// Bytes of a file in one line, and lines at once. The port's reader must keep
/// up, and the radio must not wait.
const LINE: usize = 48;
const LINES: usize = 20;
const MAX_COMMAND: usize = 64;

/// What the app is to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Beacons(bool),
}

struct Sending {
    name: String,
    file: File,
    left: u64,
    /// All of it so far, for the checksum.
    data: Vec<u8>,
}

pub struct Records {
    dir: PathBuf,
    typed: Vec<u8>,
    sending: Option<Sending>,
}

/// The CSV files in `dir` with their sizes, the newest boot first.
pub fn list(dir: &Path) -> io::Result<Vec<(String, u64)>> {
    let mut files: Vec<(String, u64)> = fs::read_dir(dir)?
        .flatten()
        .filter_map(|e| Some((e.file_name().into_string().ok()?, e.metadata().ok()?.len())))
        .filter(|(name, _)| is_record(name))
        .collect();
    let number = |name: &str| name.bytes().filter(u8::is_ascii_digit).fold(0u64, |n, d| n.wrapping_mul(10) + (d - b'0') as u64);
    files.sort_by(|(a, _), (b, _)| number(b).cmp(&number(a)).then(a.cmp(b)));
    Ok(files)
}

fn is_record(name: &str) -> bool {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_.~".contains(c);
    name.chars().all(plain) && name.to_ascii_lowercase().ends_with(".csv")
}

impl Records {
    pub fn new(dir: &Path) -> Self {
        Self { dir: dir.into(), typed: Vec::new(), sending: None }
    }

    /// Takes what the computer sent.
    pub fn input(&mut self, bytes: &[u8], out: &mut impl FnMut(&str)) -> Option<Command> {
        let mut command = None;
        for &b in bytes {
            if b != b'\n' && b != b'\r' {
                self.typed.truncate(MAX_COMMAND);
                self.typed.push(b);
                continue;
            }
            let line = String::from_utf8_lossy(&std::mem::take(&mut self.typed)).trim().to_string();
            match line.split_once(' ').unwrap_or((&line, "")) {
                ("", _) => {}
                ("ls", "") => match list(&self.dir) {
                    Ok(files) => {
                        files.iter().for_each(|(name, size)| out(&format!("@ls {name} {size}")));
                        out(&format!("@ls-end {}", files.len()));
                    }
                    Err(e) => out(&format!("@error {e}")),
                },
                ("get", name) => match self.open(name) {
                    Ok(s) => {
                        out(&format!("@get {name} {}", s.left));
                        self.sending = Some(s);
                    }
                    Err(e) => out(&format!("@error {e}")),
                },
                ("beacon", "on") => command = Some(Command::Beacons(true)),
                ("beacon", "off") => command = Some(Command::Beacons(false)),
                _ => out("@error unknown command"),
            }
        }
        command
    }

    fn open(&self, name: &str) -> io::Result<Sending> {
        if !is_record(name) {
            return Err(io::Error::other("no such record"));
        }
        let file = File::open(self.dir.join(name))?;
        // The file may grow meanwhile.
        let left = file.metadata()?.len();
        Ok(Sending { name: name.into(), file, left, data: Vec::new() })
    }

    pub fn sending(&self) -> bool {
        self.sending.is_some()
    }

    /// Sends the next lines. Call all the time.
    pub fn poll(&mut self, out: &mut impl FnMut(&str)) {
        for _ in 0..LINES {
            let Some(s) = &mut self.sending else { return };
            let mut chunk = [0; LINE];
            let n = s.left.min(LINE as u64) as usize;
            if let Err(e) = s.file.read_exact(&mut chunk[..n]) {
                out(&format!("@error {e}"));
                self.sending = None;
                return;
            }
            if n == 0 {
                out(&format!("@get-end {} {:04x}", s.name, crc16(&s.data)));
                self.sending = None;
                return;
            }
            s.left -= n as u64;
            s.data.extend(&chunk[..n]);
            let mut line = String::from("@d ");
            chunk[..n].iter().for_each(|b| write!(line, "{b:02x}").unwrap_or_default());
            out(&line);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(r: &mut Records, line: &str) -> (Vec<String>, Option<Command>) {
        let mut lines = Vec::new();
        let command = r.input(line.as_bytes(), &mut |l| lines.push(l.into()));
        while r.sending() {
            r.poll(&mut |l| lines.push(l.into()));
        }
        (lines, command)
    }

    #[test]
    fn gives_its_records_only() {
        let dir = std::env::temp_dir().join(format!("m5-records-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let long = "1,beacon\n".repeat(1000);
        for (name, text) in [("lora-0009.csv", "a\n"), ("beacon-0010.csv", &long), ("lora-0010.csv", ""), ("outbox.txt", "private")] {
            fs::write(dir.join(name), text).unwrap();
        }
        let mut r = Records::new(&dir);
        assert_eq!(ask(&mut r, "l").0, [""; 0]);
        assert_eq!(ask(&mut r, "s\r\n").0, ["@ls beacon-0010.csv 9000", "@ls lora-0010.csv 0", "@ls lora-0009.csv 2", "@ls-end 3"]);
        let (lines, _) = ask(&mut r, "get beacon-0010.csv\n");
        let hex: String = lines.iter().filter_map(|l| l.strip_prefix("@d ")).collect();
        let bytes: Vec<u8> = (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap()).collect();
        assert_eq!(bytes, long.as_bytes());
        assert_eq!(lines[0], "@get beacon-0010.csv 9000");
        assert_eq!(*lines.last().unwrap(), format!("@get-end beacon-0010.csv {:04x}", crc16(long.as_bytes())));
        assert_eq!(ask(&mut r, "get lora-0010.csv\n").0, ["@get lora-0010.csv 0", "@get-end lora-0010.csv ffff"]);
        for bad in ["get outbox.txt\n", "get ../x.csv\n", "get gone.csv\n", "rm x\n"] {
            let lines = ask(&mut r, bad).0;
            assert!(lines.len() == 1 && lines[0].starts_with("@error "), "{lines:?}");
        }
        assert_eq!(ask(&mut r, &"x".repeat(5000)).0, [""; 0]);
        assert_eq!(ask(&mut r, "\nbeacon on\n").1, Some(Command::Beacons(true)));
        fs::remove_dir_all(&dir).unwrap();
    }
}
