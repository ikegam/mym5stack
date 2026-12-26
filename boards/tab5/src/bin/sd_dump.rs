//! Prints the text files (CSV) on the microSD card over USB, to read them
//! without taking the card out. Only reads. Each file is framed by
//! `@@BEGIN name size` and `@@END name`, and its lines start with `@@|`.
//! The whole list repeats, so that a reader can start at any time.

#[path = "../sdcard.rs"]
mod sdcard;

use std::io::{BufRead, BufReader};
use std::time::Duration;

use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::sys;

fn main() -> anyhow::Result<()> {
    sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    let p = Peripherals::take()?;
    let _card = sdcard::mount(p.sdmmc0, p.pins)?;
    loop {
        println!("@@START");
        let mut names: Vec<_> = std::fs::read_dir("/sd")?.flatten().map(|e| e.path()).collect();
        names.sort();
        for path in names {
            let is_csv = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("csv"));
            if !is_csv {
                continue;
            }
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            println!("@@BEGIN {name} {}", std::fs::metadata(&path)?.len());
            for (i, line) in BufReader::new(std::fs::File::open(&path)?).lines().enumerate() {
                println!("@@|{}", line.unwrap_or_else(|e| format!("(unreadable: {e})")));
                // The USB port drops output when nobody keeps up.
                if i % 20 == 19 {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            println!("@@END {name}");
        }
        println!("@@DONE");
        std::thread::sleep(Duration::from_secs(5));
    }
}
