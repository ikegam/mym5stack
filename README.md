# mym5stack — Rust + ESP32 app patterns, ready for AI agents

Working Rust + ESP32 code plus notes on everything that broke along the way.
Starting a Rust + ESP32 project with an AI agent? Just show it this repo.

Rust + ESP32 でアプリを作るときのつまずきどころと動くコードの集まりです。AI エージェントにこの repo を見せてください。

## Boards

Rust (std, ESP-IDF v5.5 via `esp-idf-svc`) firmware for two boards:

| BOARD   | Device        | MCU                  | Rust target                | Toolchain          |
|---------|---------------|----------------------|----------------------------|--------------------|
| `tab5`  | M5Stack Tab5  | ESP32-P4 (RISC-V)    | `riscv32imafc-esp-espidf`  | `esp` (from espup) |
| `paper` | M5Paper       | ESP32 (Xtensa)       | `xtensa-esp32-espidf`      | `esp` (from espup) |

## Layout

```
Makefile            build / flash entry point
partitions.csv      shared 16MB partition table (6MB app + 9.9MB spiffs)
common/             board-independent logic (host-testable, no ESP-IDF deps)
sparsexml/          Rust wrapper for the SparseXML C parser
boards/tab5/        Tab5 binary crate   (.cargo/config.toml, sdkconfig.defaults)
boards/paper/       M5Paper binary crate
```

Each board is its own cargo project because the two targets need different
toolchains. Shared code goes in `common/`.

## Setup (once)

```sh
make setup
```

Installs `espup`, `espflash`, `ldproxy`, the Xtensa `esp` toolchain and
`nightly` + `rust-src`. The first `make build` per board also downloads
ESP-IDF into `~/.espressif` (several minutes, shared by both boards).

Serial access: `sudo usermod -aG uucp $USER` (Arch) and log in again.

## Flash

```sh
make fwup BOARD=tab5                      # build + flash + monitor
make fwup BOARD=paper PORT=/dev/ttyUSB0
make fwup-tab5                            # shorthand
make fwup BOARD=tab5 MONITOR=0            # don't open monitor
make monitor BOARD=paper
make image BOARD=tab5                     # merged .bin for esptool / web flasher
make help
```

`PORT` is optional; espflash auto-detects / asks when several are attached.

- **Tab5**: USB-C goes to the P4's USB Serial/JTAG (`/dev/ttyACM*`). If it
  doesn't enter download mode, hold BOOT while pressing RESET.
- **M5Paper**: CH9102 USB-UART (`/dev/ttyUSB*` or `/dev/ttyACM*`). On battery,
  the board stays on only while firmware holds GPIO2 high (done in `main`).

## Tab5: TinyStories LLM

The Tab5 firmware runs Karpathy's [llama2.c](https://github.com/karpathy/llama2.c)
`stories15M` model (15M params, trained on the TinyStories dataset) with int8
weights in PSRAM, and shows a short story built from today's weather on the
screen with a small animated scene. Japanese stories use
[opsbr/stories15M-ja](https://huggingface.co/opsbr/stories15M-ja) when its
files are on the card.

```sh
make llm-model          # -> llm/stories15M{,-ja}.q8 + llm/tokenizer{,-ja}.bin
```

Copy the files to the root of a FAT32 microSD card, insert it and
`make fwup BOARD=tab5`. Try the model on the host first with
`cd common && cargo run --release --example llm -- run ../llm/stories15M.q8 ../llm/tokenizer.bin "Once upon a time"`.

Stories open with today's JMA forecast. Tap the region in the top-right
corner to pick another one on a map of Japan; the choice is saved to
`region.txt` on the card. The map (`common/src/japan_map.bin`) is built from
[dataofjapan/land](https://github.com/dataofjapan/land) `japan.geojson`
(source: 地球地図日本, GSI) with
`cargo run --release --example japan_map_gen -- japan.geojson src/japan_map.bin`.

## Shared sketch (Tab5 ↔ M5Paper over Port A)

A second app for both boards: join the red Port A sockets with a Grove cable
and whatever is drawn on one screen appears on the other.

```sh
make fwup BOARD=tab5  APP=sketch
make fwup BOARD=paper APP=sketch
```

- The two signal wires are used as a 115200-baud UART, not I2C:
  Tab5 TX G53 / RX G54, M5Paper TX G32 / RX G25 (the cable is straight
  through, so SDA meets SDA and each TX lands on the other RX).
- Tab5: five colors, eraser, thin/thick pen, CLEAR, and a link indicator
  showing the peer board. The M5Paper (held upright) draws in black;
  colors from the Tab5 show as black there. Its side-wheel push toggles
  the eraser.
- With the Tab5 Keyboard attached, typing puts text at the blinking caret on
  both screens (touch the canvas to move it; Enter / Backspace work). The
  thick pen types large letters, in the current color.
- Each board keeps its stroke history and replays it when the peer reboots
  or the cable is plugged back in, so the two canvases catch up.
- Protocol, sync and toolbar live in `common/src/sketch.rs` (host-tested);
  preview both screens with
  `cd common && cargo run --example sketch_preview -- tab5.ppm paper.pgm`.

## LoRa network and range test (Tab5, USB-A dongle)

Plug an E220-900T22S USB dongle (CH340, `1a86:7523`) into the Tab5's USB-A
port. The Tab5 is then 10.220.0.3 and fd0a:dc00:e220::ff:fe00:3 (6LoWPAN) on
the IP network over LoRa. No WiFi. It is a test instrument: it starts with the
tests and sends nothing unasked beside them. Four pages, chosen at the bottom:

- **局の一覧**: every station, whether it is there (オンライン), away (不在) or
  not heard yet (未確認), its RSSI and round trip, and what happened lately. A
  station that is away is nothing unusual and shown in grey; red is only for
  this device's own faults. While this page or the next is open, it pings each
  station every 30 s (60 s while away),
  or when ping is tapped. Unknown stations are added when they are heard.
- **文字**: with the station chosen at the top, typed on the Tab5 Keyboard or
  picked from four phrases. They go by CoAP and wait on the card
  (`outbox.txt`, `outbox-N.txt` for others than home, up to 32 each) until that
  station has them, also over a restart. A computer needs `e220 home` to take them.
- **記録**: the files on the card, newest first.
- **測定**, the first one. **往復**: only while switched on, pings home every 5 s and logs each. Home
  needs `e220 home`. Shows a huge OK or 返事なし (no answer in 2 s), the RSSI at
  both ends, the deliveries out of the last 20 pings and misses in a row.
  **速度**: see below. **ビーコン**: only listens for the beacon of the one-way test
  and sends nothing, for a Tab5 in a bag. The screen goes dark after a minute, a
  tap lights it, and two taps within 4 s stop it. It goes on after a restart
  while there is a card, and writes `beacon-NNNN.csv`.

Others reach it by `ping`, `coap://10.220.0.3` with `/msg` (POST text) and
`/status`, and text to UDP port 5000.

```sh
make fwup BOARD=tab5 APP=lora_range LORA_SELF=3 LORA_HOME=1
```

`APP=lora0` is a smaller app for IP only: the same `pipeattach` code as on the
computers, with ESP-IDF's lwIP above it. With `LORA_BEACON=9` it also sends that value
every 4 s. These beacons have been received by a PC and a phone; ping and TCP haven't been tried on the Tab5 yet.
It also takes an ESP32-C6 with pipeattach's IEEE 802.15.4 firmware on the USB-A
port, and finds out by itself which dongle it is. `APP=bridge` lets the computer
flash such a C6 through the Tab5, without moving it.

- `make records OUT=dir` copies the card's CSV files over USB-C while the app
  runs, also during a test (needs Ruby; about 1 s a file). `ruby
  tools/lora_records.rb ls`, `beacon on` and `beacon off` work too.
  `make fwup APP=sd_dump` still prints them all if the app doesn't run.
- The modem driver is the `e220` crate from
  [lora-e220](https://github.com/ikegam/lora-e220), which also runs on Linux.
  To build with a local copy, run this and don't commit what it changes:
  `cd common && cargo add e220 --path path/to/lora-e220/e220 --no-default-features`
- `LORA_SELF` is the address of the dongle in the Tab5, `LORA_HOME` the one at
  home (0 to 255; also read from `.env`; default 3 and 1).
- `LORA_HOSTS` names the stations (default `1=lager,2=session,3=tab5`).
- The dongle must already be set to 115200 8N1, SF9/125 kHz, fixed addressing
  and RSSI byte on, channel 0, Strict Mode (registers 0x00 to 0x05 =
  `00 <address> F0 21 00 C3`, 0x09 = `6C`, 0x0A = `60`), with both DIP switches ON (normal mode).
- Plug it straight in; a hub won't work. USB-C stays free for flashing and logs.
- "混雑" means the dongle didn't send the ping, because the channel was busy.
  It has the result `busy` in the CSV and doesn't count as lost.
- Insert a FAT32 microSD card before power-on. Each boot starts a new
  `lora-NNNN.csv`, one row per ping, written out at once. Without a card the
  test still runs, with a "SDなし" line. A ping that never reached the
  dongle, or was out when it was unplugged, gets no row.
- The clock comes from the pongs. Until the first one, rows have
  `time_synced` = 0 and the RTC's time (or, if that was never set, the time
  since power-on). Do one ping near home before setting off.
- The picture follows the accelerometer (not confirmed on hardware yet) and
  stays as it is while the Tab5 lies flat. In the Tab5 Keyboard it is always
  the keyboard's landscape.
- Packets from other programs are shown at the bottom, with their RSSI. The
  packet formats are described in the crate's `src/protocol.rs`.
- Text messages: with the Tab5 Keyboard attached,
  just type. Enter sends the line to the chosen station, Backspace edits, Esc cancels, Tab
  switches between ASCII and romaji-to-hiragana. Up to 120 bytes (40 kana),
  待ち, 送信中, then 届いた or 失敗. Messages from others appear with or without the keyboard. Every message is
  also a row in `notes-NNNN.csv` on the card, delivered or not.
- Throughput test (not run on hardware yet): tap 速度, or press Enter on that page. Six 197-byte packets go home and back, about 20 s,
  while pings and messages wait. The result is the payload rate each way and in
  both together, the echoes that came, their RSSI and the round trip, and a row
  in `bench-NNNN.csv`. Tap again to cancel. Needs a `home.rb` that knows it.
- Preview the screen with `cd common && cargo run --example lora_preview --
  out.ppm [empty|many] [portrait] [chat [lager]] [input] [range [stopped|lost] [running|result]] [range beacons] [records]`.

## News reader (M5Paper) — SparseXML from Rust

Shows the headlines of an RSS feed
([日経ビジネス電子版](https://business.nikkei.com/rss/sns/nb.rdf)) on the
e-paper. It is also a sample for
[SparseXML](https://github.com/ikegam/sparsexml), a streaming XML parser in C,
called from Rust.

```sh
make fwup BOARD=paper APP=news
```

- Hold the board upright, turned 90° to the right from the LAN monitor.
- List: roll the side wheel to change pages, tap a headline to read its
  summary, push the wheel to reload. Article: roll for the previous/next one,
  push for a QR code of its address, tap to go back. The feed is reloaded
  every hour.
- For battery life the radio is only on while fetching, and after 30 s without
  input the e-paper controller is powered off and the ESP32 light-sleeps. A
  touch or the wheel wakes it.
- `sparsexml/` is the wrapper crate: the unmodified C sources in `csrc/`
  (built by `build.rs`), and a safe `Parser` that hands each `Event` to a
  closure.
- `common/src/rss.rs` builds the feed from those events while it downloads, so
  the XML never has to fit in memory; `common/src/news.rs` draws the screens.
- Change `FEED_URL` in `boards/paper/src/bin/news.rs` for another RSS 1.0/2.0
  feed (UTF-8). Preview a saved one on the host with
  `cd common && cargo run --features news --example news_preview -- feed.xml list.pgm article.pgm qr.pgm`.

## Notes

- Tab5 uses pre-v3 ESP32-P4 silicon, so `CONFIG_ESP32P4_SELECTS_REV_LESS_V3=y`
  is set and the IDF-built bootloader (not espflash's bundled one) is flashed.
- Change ESP-IDF version in `boards/*/.cargo/config.toml` (`ESP_IDF_VERSION`).
- After editing `sdkconfig.defaults`, run `make clean BOARD=...` so it is reapplied.

## License

BSD 4-clause, see [LICENSE](LICENSE). Files derived from Espressif's BSP stay
under Apache-2.0, `sparsexml/csrc/` has its own BSD 4-clause
[LICENSE](sparsexml/csrc/LICENSE), and the Japan map data comes from 地球地図日本 (GSI).
