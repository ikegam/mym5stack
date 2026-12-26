//! The run's CSV logs: one row per ping, and one per text message in a file
//! of their own. The formats are in the parent project's `docs/log-format.md`.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub const HEADER: &str = "unix_ms,time_synced,seq,result,rssi_tab5_dbm,rssi_home_dbm,rtt_ms,home_count";
pub const NOTES_HEADER: &str = "unix_ms,time_synced,direction,text";
/// Rows kept for later while the card can't be written: about 80 minutes.
const MAX_UNWRITTEN: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reply {
    pub rssi_tab5: Option<i16>,
    pub rssi_home: Option<i16>,
    pub rtt_ms: u32,
    pub home_count: u16,
}

/// What became of one ping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    /// When the ping was sent.
    pub unix_ms: u64,
    pub synced: bool,
    pub seq: u16,
    /// `None` = lost, or never sent.
    pub reply: Option<Reply>,
    /// The dongle didn't send it, because the channel was busy.
    pub busy: bool,
}

impl Row {
    pub fn csv(&self) -> String {
        let start = format!("{},{},{}", self.unix_ms, self.synced as u8, self.seq);
        let dbm = |v: Option<i16>| v.map_or(String::new(), |v| v.to_string());
        match self.reply {
            Some(r) => format!("{start},ok,{},{},{},{}", dbm(r.rssi_tab5), dbm(r.rssi_home), r.rtt_ms, r.home_count),
            None => format!("{start},{},,,,", if self.busy { "busy" } else { "lost" }),
        }
    }
}

/// A text message, typed here (`sent`) or received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub unix_ms: u64,
    pub synced: bool,
    pub sent: bool,
    pub text: String,
}

impl Note {
    /// The text is always quoted, as it may contain commas and quotes.
    pub fn csv(&self) -> String {
        let text: String = self.text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        let direction = if self.sent { "sent" } else { "received" };
        format!("{},{},{direction},\"{}\"", self.unix_ms, self.synced as u8, text.replace('"', "\"\""))
    }
}

/// A log file, on the card after every row.
pub struct CsvLog {
    path: PathBuf,
    header: &'static str,
    /// `None` before the first note and after an error: open it before the
    /// next row.
    file: Option<File>,
    unwritten: Vec<String>,
    pub rows: u32,
}

impl CsvLog {
    /// Starts the next unused `lora-NNNN.csv` in `dir`.
    pub fn create(dir: &Path) -> io::Result<Self> {
        let number = |name: &str| name.to_ascii_lowercase().strip_prefix("lora-")?.strip_suffix(".csv")?.parse::<u32>().ok();
        let used = fs::read_dir(dir)?.flatten().filter_map(|e| number(e.file_name().to_str()?)).max();
        let path = dir.join(format!("lora-{:04}.csv", used.unwrap_or(0) + 1));
        let mut file = OpenOptions::new().write(true).create_new(true).open(&path)?;
        write_line(&mut file, HEADER)?;
        Ok(Self { path, header: HEADER, file: Some(file), unwritten: Vec::new(), rows: 0 })
    }

    /// The log of text messages that goes with this one, `notes-NNNN.csv`.
    /// The file appears with the first message.
    pub fn notes(&self) -> Self {
        let name = self.path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let path = self.path.with_file_name(name.replacen("lora", "notes", 1));
        Self { path, header: NOTES_HEADER, file: None, unwritten: Vec::new(), rows: 0 }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Writes a row, and any that failed before. After an error the row is
    /// kept and tried again with the next one.
    pub fn push(&mut self, row: String) -> io::Result<()> {
        if self.unwritten.len() == MAX_UNWRITTEN {
            self.unwritten.remove(0);
        }
        self.unwritten.push(row);
        self.flush()
    }

    /// Writes the rows that failed before, if any.
    pub fn flush(&mut self) -> io::Result<()> {
        if self.unwritten.is_empty() {
            return Ok(());
        }
        let result = self.write_all();
        if result.is_err() {
            self.file = None;
        }
        result
    }

    fn write_all(&mut self) -> io::Result<()> {
        if self.file.is_none() {
            let mut f = OpenOptions::new().append(true).create(true).open(&self.path)?;
            // Ends a row that was cut off; readers skip the empty line.
            let start = if f.metadata()?.len() == 0 { self.header } else { "" };
            write_line(&mut f, start)?;
            self.file = Some(f);
        }
        let Some(file) = &mut self.file else { return Ok(()) };
        while let Some(line) = self.unwritten.first() {
            write_line(file, line)?;
            self.unwritten.remove(0);
            self.rows += 1;
        }
        Ok(())
    }
}

fn write_line(f: &mut File, line: &str) -> io::Result<()> {
    f.write_all(format!("{line}\n").as_bytes())?;
    f.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    const OK: Row = Row {
        unix_ms: 1_767_225_600_000,
        synced: true,
        seq: 41,
        reply: Some(Reply { rssi_tab5: Some(-92), rssi_home: Some(-95), rtt_ms: 812, home_count: 40 }),
        busy: false,
    };
    const LOST: Row = Row { unix_ms: 1_767_225_605_000, synced: true, seq: 42, reply: None, busy: false };

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("m5-lora-{}-{name}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// The example in docs/log-format.md.
    #[test]
    fn documented_rows() {
        assert_eq!(OK.csv(), "1767225600000,1,41,ok,-92,-95,812,40");
        assert_eq!(LOST.csv(), "1767225605000,1,42,lost,,,,");
        let no_rssi = Reply { rssi_tab5: None, rssi_home: None, rtt_ms: 5, home_count: 0 };
        assert_eq!(Row { synced: false, reply: Some(no_rssi), ..OK }.csv(), "1767225600000,0,41,ok,,,5,0");
        let busy = Row { busy: true, ..LOST };
        assert_eq!(busy.csv(), "1767225605000,1,42,busy,,,,");
        for r in [OK, LOST, busy] {
            assert_eq!(r.csv().split(',').count(), HEADER.split(',').count());
        }
    }

    #[test]
    fn a_new_file_each_time_and_every_row_at_once() {
        let dir = temp_dir("new");
        fs::write(dir.join("LORA-0007.CSV"), "old").unwrap();
        fs::write(dir.join("notes.txt"), "").unwrap();
        let mut log = CsvLog::create(&dir).unwrap();
        assert!(log.path().ends_with("lora-0008.csv"));
        log.push(OK.csv()).unwrap();
        // Read back while still open.
        assert_eq!(fs::read_to_string(log.path()).unwrap(), format!("{HEADER}\n{}\n", OK.csv()));
        assert!(CsvLog::create(&dir).unwrap().path().ends_with("lora-0009.csv"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rows_survive_a_write_error() {
        let dir = temp_dir("error");
        let mut log = CsvLog::create(&dir).unwrap();
        log.push(OK.csv()).unwrap();
        // The card stops accepting writes, in the middle of a row.
        let path = log.path().to_path_buf();
        OpenOptions::new().append(true).open(&path).unwrap().write_all(b"176722").unwrap();
        log.file = Some(File::open(&path).unwrap()); // read-only
        assert!(log.push(LOST.csv()).is_err());
        assert_eq!(log.rows, 1);
        log.push(OK.csv()).unwrap();
        assert_eq!(log.rows, 3);
        let want = format!("{HEADER}\n{}\n176722\n{}\n{}\n", OK.csv(), LOST.csv(), OK.csv());
        assert_eq!(fs::read_to_string(&path).unwrap(), want);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn notes_have_their_own_file() {
        let dir = temp_dir("notes");
        let log = CsvLog::create(&dir).unwrap();
        let mut notes = log.notes();
        assert!(notes.path().ends_with("notes-0001.csv") && !notes.path().exists());
        let note = Note { unix_ms: 1_767_225_600_000, synced: true, sent: true, text: "公園, \"北\"\n入口".into() };
        notes.push(note.csv()).unwrap();
        notes.push(Note { sent: false, synced: false, text: "OK".into(), ..note }.csv()).unwrap();
        let want = "1767225600000,1,sent,\"公園, \"\"北\"\" 入口\"\n1767225600000,0,received,\"OK\"\n";
        assert_eq!(fs::read_to_string(notes.path()).unwrap(), format!("{NOTES_HEADER}\n{want}"));
        assert_eq!(fs::read_to_string(log.path()).unwrap(), format!("{HEADER}\n"));
        fs::remove_dir_all(dir).unwrap();
    }

    /// Runs the parent project's reader, when checked out as its submodule.
    #[test]
    fn the_map_tool_reads_it() {
        let reader = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../lib/range_log.rb");
        if !reader.exists() || std::process::Command::new("ruby").arg("-v").output().is_err() {
            eprintln!("skipped: no {} or no ruby", reader.display());
            return;
        }
        let dir = temp_dir("ruby");
        let mut log = CsvLog::create(&dir).unwrap();
        log.push(OK.csv()).unwrap();
        log.push(LOST.csv()).unwrap();
        log.push(Row { synced: false, seq: 43, ..LOST }.csv()).unwrap();
        OpenOptions::new().append(true).open(log.path()).unwrap().write_all(b"17672256").unwrap();
        // Read as map.rb does, walking past both pings.
        let script = "rows = RangeLog.read_csv(ARGV[0], %w[unix_ms time_synced seq result rssi_tab5_dbm rssi_home_dbm])\n\
             fixes = [0, 10_000].map { |d| RangeLog::Fix.new(1_767_225_600_000 + d, 35.0, 139.0) }\n\
             points, skipped = RangeLog.join(fixes, rows)\n\
             print points.map { |p| [p.seq, p.status, p.rssi_tab5.inspect, p.rssi_home.inspect].join(' ') }.push(skipped[:unsynced]).join('|')";
        let out = std::process::Command::new("ruby").arg("-r").arg(&reader).args(["-e", script]).arg(log.path()).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout), "41 ok -92 -95|42 lost nil nil|1");
        fs::remove_dir_all(dir).unwrap();
    }
}
