# AGENTS.md — notes for AI coding agents (and humans)

Rust `std` firmware on ESP-IDF for M5Stack Tab5 (ESP32-P4) and M5Paper
(ESP32). Everything below was learned the hard way on real hardware; read it
before changing build config, drivers or performance code. It is meant to
save you (and your user's tokens) from re-discovering it.

## Workflow

- `make test` — host unit tests for `common/` (no ESP-IDF). Put logic there.
- `make build BOARD=tab5` — incremental build is ~1 min; a clean build ~4–5 min.
  Avoid `make clean` unless sdkconfig changes are not being picked up.
- `make fwup BOARD=tab5 MONITOR=0` — flash without the interactive monitor
  (the monitor fails with "Failed to initialize input reader" when not on a TTY).
  Read logs with `espflash monitor --non-interactive --chip esp32p4`
  (it resets the board).
- Serial permissions: user must be in `uucp` (Arch). Without re-login,
  run commands through `newgrp uucp`.
- Check UI changes on the host first: `cd common && cargo run --example
  tab5_preview -- out.ppm` renders the Tab5 screen (`--map <region>` for the
  region picker). Convert with ImageMagick and look at it before flashing.
- After changing panel timing or anything visual, ask the user to confirm
  the screen; the log says nothing about a black panel.
- Secrets: WiFi credentials come from `.env` (git-ignored) via `option_env!`.
  Never print or commit them.

## Build system gotchas

- Use the `esp` toolchain (espup) for **both** boards. Upstream nightly's
  `std` for `*-espidf` failed to build (libc `stat` field mismatch).
- esp-idf-sys does not watch files in `extra_components` dirs. The Makefile
  touches `sdkconfig.defaults` when C components are newer, which triggers an
  incremental ESP-IDF rebuild. Without it, C changes are silently ignored.
- Kconfig options marked experimental (e.g. `CONFIG_SPIRAM_SPEED_200M`) are
  **silently dropped** unless `CONFIG_IDF_EXPERIMENTAL_FEATURES=y`. PSRAM fell
  back to 20 MHz with no error. Always confirm speeds in the boot log.
- Tab5 boards ship pre-v3 P4 silicon: `CONFIG_ESP32P4_SELECTS_REV_LESS_V3=y`
  and flash the IDF-built bootloader (the Makefile does this).
- Managed components: pin versions in `[package.metadata.esp-idf-sys]`.
  `esp_wifi_remote 1.1.6` + `esp_hosted 2.0.17` work with IDF v5.5.1;
  older pairs (0.8.x / 1.4.x) fail to compile against it.
- C code in Rust crates (`cc` crate, e.g. `sparsexml/`): for the M5Paper, `cc`
  picks a generic big-endian Xtensa gcc ("compiled for a big endian system" at
  link time). `CC_xtensa_esp32_espidf` in `boards/paper/.cargo/config.toml`
  fixes that; Tab5 does not build any such crate yet.
- `common`'s `news` feature pulls in `sparsexml`; plain `cargo test` in
  `common/` skips it, `make test` does not.
- `opt-level = "s"` for the firmware but `opt-level = 3` for `m5-common`
  (hot loops live there) via `[profile.release.package.m5-common]`.

## Runtime gotchas (ESP-IDF + Rust std)

- `std::thread::spawn` stacks come from internal RAM. Spawning a thread per
  operation ran out of memory quickly; use a persistent worker
  (`common/src/llm/helper.rs`). Pin threads with `esp_pthread_set_cfg`
  (`pin_to_core`) before spawning, then restore the default config.
- Long compute loops on the main task trip the task watchdog; yield with
  `FreeRtos::delay_ms(1)` periodically.
- RISC-V32 (P4) has no `AtomicU64`; use `AtomicU32`/`AtomicI32`.
- HTTPS: `crt_bundle_attach: Some(esp_crt_bundle_attach)` in the HTTP client
  config is enough for public sites.

## ESP32-P4 performance

- rustc's LLVM does not accept the PIE SIMD mnemonics (`xespv` features did
  not match). Compile the instruction with IDF's GCC
  (`-march=..._xesppie`), `objdump` it, and emit `.word` encodings with
  fixed registers in `asm!`. See `simd` in `common/src/llm/model.rs`
  (`esp.vld.128.ip` needs 16-byte aligned data — use an `align(16)` type).
- PSRAM at 200 MHz + 256 KB L2 cache with 128-byte lines: ~140–160 MB/s
  reads; int8 matmul ~100 M MAC/s from PSRAM, ~270 M MAC/s from internal RAM.
  Memory bandwidth, not compute, bounds LLM token rate.
- GDMA prefetch into internal RAM reached 148 MB/s but made inference
  *slower*; it was removed. Splitting rows across both cores helps.

## Tab5 hardware

- Display: MIPI-DSI, bring-up in C (`boards/tab5/components/tab5_display`,
  trimmed from Espressif's BSP). Panel variant is detected from the touch
  controller (ILI9881C+GT911, ST7123, or ST7121+ST712x). DPI clock must stay
  at **70 MHz** for ST712x — 40 MHz gave a black screen.
- Draw animations into an off-screen buffer and blit (`display.rs`
  `Offscreen`); drawing straight into the live frame buffer flickers. Cache
  static backgrounds and restore them per frame.
- WiFi goes through the ESP32-C6 over SDIO (esp_hosted):
  - Power the C6 via IO expander 0x44 pin P0, and clear its high-Z register
    (0x07) or the pin never drives.
  - `CONFIG_ESP_HOSTED_SDIO_RESET_ACTIVE_HIGH=y` — hosted 2.x ends its reset
    sequence at the "active" level, so ACTIVE_LOW leaves the C6 held in reset
    (symptom: `send_op_cond` 0x107 and boot loops).
  - SDIO pin options in 2.x are `CONFIG_ESP_HOSTED_PRIV_SDIO_PIN_*_SLOT_1`.
  - Bring WiFi up **before** mounting the microSD card; both use the SDMMC host.
- Turned screens (sketch, lora_range) draw through `m5_common::turn`;
  `KEYBOARD` there is the one place that sets the direction in the keyboard,
  for drawing and touch.
- Accelerometer: BMI270 at 0x68 on the internal bus (`tab5_imu.c`). It needs a
  configuration upload after power-on; Bosch's 328-byte one is enough. Axes
  from M5Stack's drawing and demo (x to the panel's left, y to its top, z out
  of the back) are **not confirmed on hardware**; signs are `X_LEFT` and
  `Y_UP` in `turn.rs`.
- microSD: enable LDO channel 4 at 3.3 V first; SDMMC0 4-bit
  (CMD 44, CLK 43, D0–D3 39–42).
- Internal I2C bus: port 1, SDA 31 / SCL 32 (touch, IO expanders).
- Tab5 Keyboard (A164): I2C 0x6D on Ext.Port1 (SDA G0, SCL G1, INT G50);
  reg 0x10 = 2 selects character mode, then 0x40 gives the event length
  (modifier byte + UTF-8 chars, no +1) and 0x50.. the event. Driver in C
  (`tab5_keyboard.c`, new i2c_master driver on port 0) — esp-idf-hal's
  `I2cDriver` is the legacy driver, and IDF aborts if both are used. It
  answered without EXT5V_EN; the driver turns that on once as a fallback.
  Reference: m5stack/M5Unit-KEYBOARD `unit_Tab5Keyboard.hpp`.

## M5Paper hardware

- Hold GPIO2 high in `main` or the board powers off on battery.
- IT8951 e-paper: manual CS around each SPI exchange, wait for HRDY between
  words; reads need a second, slower SPI device (MISO samples as 0 at 10 MHz).
- Light sleep (news app): GPIO 36 (touch INT) and 37–39 (wheel) wake it on low
  level. Configure GPIO36 as an input first, or it always reads low. Stop WiFi
  before sleeping, hold GPIO2, and keep other threads off the I2C bus.
- The GT911 keeps running with the e-paper power (GPIO23) off. After turning
  it back on, run `It8951::init` and refresh with GC16.
- Built firmware (and flash dumps) contain the WiFi credentials in plain text;
  don't publish them.

## Board-to-board link (sketch app)

- Extra apps are `boards/<board>/src/bin/<name>.rs`, built with
  `make ... APP=<name>`; they pull shared drivers in with `#[path]` modules.
- Port A pins: Tab5 SDA G53 / SCL G54, M5Paper SDA G25 / SCL G32 (from
  M5Unified's pin tables; docs.m5stack.com was unreachable). Used as a UART.
- With only the Tab5 running the link firmware, it logged "bad frames" at the
  heartbeat rate — probably the undriven RX wire picking up its own TX.
  Own Hellos are ignored in case one echoes back intact.
- `UartRxDriver::read` waits for the whole buffer or the timeout; read one
  byte with `BLOCK`, then the rest with `NON_BLOCK`, for low latency.

## USB-A host and LoRa dongle (lora_range app)

Confirmed on hardware: USB-A power, the dongle, ping/pong (12 of 12 answered,
323 ms round trip) and the clock sync. The rest is from the schematic notes
and driver sources.

- USB-A is the P4's high-speed OTG controller, the default of
  `usb_host_install`. USB-C is the separate USB Serial/JTAG, so logs should
  keep working, but another developer reported that an open monitor sometimes
  stopped USB-A from detecting devices. If nothing is detected, try without it.
- USB-A 5 V is IO expander 0x44 pin P3 (`tab5_usb5v_power`, changes only that
  bit). The first `tab5_wifi_power` call resets the chip and drops the 5 V:
  bring WiFi up before `lora_serial_start`.
- CH340: `espressif/usb_host_ch34x_vcp` 2.2.1 on `usb_host_cdc_acm` 2.5.0, C
  API, with IDF's built-in `usb`. Don't add `espressif/usb` 1.5+: it needs IDF
  5.5.3.
- `usb_host_cdc_acm` does not restart its receive transfer after an error; the
  port just goes silent. `tab5_lora_serial.c` closes and reopens on
  `CDC_ACM_HOST_ERROR` as well as on unplugging.
- The driver wraps some calls during open in `ESP_ERROR_CHECK`, so unplugging
  at exactly that moment may reboot the board.
- The E220 outputs payload + RSSI with no framing. A 50 ms pause ends a packet;
  within one, the `e220` crate's `protocol::Decoder` searches for magic + CRC.
- A thread receives and notes the time, so drawing and SD writes in the main
  loop don't lengthen the measured round trip.
- `e220::Modem` (its own crate, in the lora-e220 repository) is the only thing
  that writes to the dongle. It refuses a packet while the one before is still
  going out, by an estimate for the settings in `lora_range.rs`.
- `lora::bench::Bench` (throughput test) takes over from `Link` while
  `busy`: no pings, no messages, and no status questions. An echo of its own
  must never be sent back.
- Otherwise `lora::link::Link` decides everything that is sent: one packet at a time,
  none while an answer may come. Don't write to the dongle around it.
- `lora::hosts::Hosts` decides when to ping by IP (ICMP); such a ping goes out
  only while `Link::idle`. `Link` has one `Chat` per station, home's first.
  The range test's own pings are off until started, but for one that asks home
  for the time.
- `screen::View::buttons` is the one list of what can be tapped, for drawing
  and for `tapped`.
- Typing redraws only the input line (`draw_input`, `Lcd::blit_area`); a full
  redraw per key would copy the whole frame buffer.
- Keyboard keys in the LoRa app: Esc, Tab and Backspace are assumed to arrive
  as 0x1b, 0x09 and 0x08 or 0x7f; the log shows every event's bytes.
- RTC: RX8130 at 0x32 on the internal bus (`tab5_rtc.c`). It holds UTC and a
  mark in the chip's RAM, because M5Stack's demo writes the month as 0 to 11.
  Backup charging is off until bits 4 and 5 of register 0x1F are set.
- The app mounts the microSD card without WiFi ever starting; the main app
  has only done it after.
- Adding a managed component makes the resolver bump unrelated ones in
  `components_esp32p4.lock` (it moved `eppp_link`). Diff the file and put the
  old version and hash back; the next build keeps them.
- Integer overflow in a `const fn` wraps silently in release builds; it is not
  a compile error. Check ranges with `assert!`.

## IP over LoRa with sockets (lora0 app)

Over the air from the Tab5: beacons, ping (4 of 6) and 600 bytes of TCP (4 of 5,
19-37 s) worked with the revision before; **the present one is only built**.

- `pipeattach` (its own repository, `rev` in `boards/tab5/Cargo.toml`) decides
  what goes to the dongle and when; `src/lwip.rs` is the interface of lwIP above
  it. Programs use `std::net`.
- An lwIP interface may only be changed by lwIP's own thread: `tcpip_callback`.
  That and `tcpip_input` are missing in the generated bindings.
- `LORA_BEACON=0..15` at build time makes it send that value every 4 s while the
  dongle is connected. Set `LORA_SELF` too: the default 3 may be taken.
- The screen is `common/src/lora/status.rs`; draw it on a computer with
  `cd common && cargo run --example lora0_preview -- out.ppm`.
- pipeattach compiles tncattach's KISS.c; the Makefile passes the compiler and
  the float ABI. A plain `cargo build` needs the same two variables.
- It has nothing of lora_range's own packets (range test, old beacon).

## Japanese text and the LLM

- Japanese text: `u8g2-fonts` `u8g2_font_b16_t_japanese3` scaled 2x.
  With `VerticalPosition::Top`, kanji and brackets rise up to 3 px above the
  given y, so leave room when drawing into a small buffer. It lacks
  some symbols (e.g. ℃ — write 度); `common/examples/ja_glyphs.rs` lists gaps.
- LLM: llama2.c-format models quantized to a custom Q8_0 `.q8`
  (`common/examples/llm.rs quantize`), loaded from microSD into PSRAM.
  `stories15M` runs at ~4–5 tok/s on the P4 with the UI running.
