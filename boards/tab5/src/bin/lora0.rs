//! The Tab5 on the IP network over LoRa, with the same code as the computers:
//! pipeattach's library below, ESP-IDF's own IP stack (lwIP) above, and sockets
//! for the programs. An E220 dongle is on the USB-A port. No WiFi.
//!
//! It is 10.220.0.N and fd0a:dc00:e220::ff:fe00:N, N being LORA_SELF. It answers
//! pings, takes a TCP connection on port 5000 and says how much came, and counts
//! the beacons on UDP port 5009. By itself it sends nothing. The dongle and a
//! computer can't be plugged in together, so the log is also on the screen.

#[allow(dead_code)]
#[path = "../display.rs"]
mod display;
#[allow(dead_code)]
#[path = "../lora_serial.rs"]
mod lora_serial;
#[path = "../lwip.rs"]
mod lwip;

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener, TcpStream, UdpSocket};
use std::sync::mpsc::{channel, Sender};
use std::time::{Duration, Instant};

use embedded_graphics::mono_font::{ascii::FONT_10X20, MonoTextStyle};
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use embedded_graphics::text::Text;
use esp_idf_svc::sys;
use m5_common::lora::e220::Transport;
use pipeattach::{kiss, wanted, Interface, Link};

use display::{Lcd, HEIGHT, WIDTH};
use lora_serial::{LoraSerial, State};
use lwip::Tun;

const SELF: u8 = match option_env!("LORA_SELF") {
    Some(s) if s.len() == 1 && s.as_bytes()[0].is_ascii_digit() => s.as_bytes()[0] - b'0',
    _ => 3,
};
const BAUD: u32 = 115_200;
const TCP: u16 = 5000;
const BEACON: u16 = 5009;
/// Like the route on the computers: the largest that goes out in 3 pieces.
const MTU: u16 = 570;
const QUEUE: usize = 50;
/// The loop's pace while nothing arrives; packets from the IP stack wait so long.
const LOOP_MS: u64 = 20;
const LINE: i32 = 24;
const LINES: usize = 50;
const COLUMNS: usize = 70;

fn main() -> anyhow::Result<()> {
    sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    let boot = Instant::now();
    let now = move || boot.elapsed().as_millis() as u64;
    let mut lcd = Lcd::new()?;

    let address = Ipv4Addr::new(10, 220, 0, SELF);
    let address6 = Ipv6Addr::new(0xfd0a, 0xdc00, 0xe220, 0, 0, 0xff, 0xfe00, SELF as u16);
    let tun = Tun::new(address, address6, MTU, QUEUE)?;
    let (say, said) = channel();
    serve(say.clone())?;
    count_beacons(say)?;

    let mut link = Link::new("e220", unsafe { sys::esp_random() } as u16).expect("a known modem");
    link.interface(Interface { address: address.octets(), ipv6: true, ports: None });
    let mut decoder = kiss::Decoder::default();
    let mut port = LoraSerial::start(BAUD, now)?;
    let mut lines = VecDeque::from([format!("lora0: {address}, {address6}")]);
    let (mut connected, mut changed) = (false, true);
    lcd.brightness(60)?;
    loop {
        if connected != (port.state() == State::Connected) {
            connected = !connected;
            lines.push_back(format!("dongle: {}", if connected { "connected" } else { "gone" }));
            changed = true;
        }
        if connected {
            if let Some(bytes) = link.next(now()) {
                if let Err(e) = port.write(&bytes) {
                    log::warn!("usb: {e}");
                }
                link.sent(now());
            }
        }
        while let Some(frame) = link.take() {
            tun.write(&frame);
        }
        while let Some(event) = link.log() {
            log::info!("{event}");
            lines.push_back(event.to_string());
            changed = true;
        }
        while let Ok(line) = said.try_recv() {
            log::info!("{line}");
            lines.push_back(line);
            changed = true;
        }
        while link.idle() {
            let Some(frame) = tun.read() else { break };
            if wanted(&frame, true) {
                link.send(now(), &frame, kiss::encode(&frame));
            }
        }
        // Drawing takes longer than the pause within a packet, but the time of
        // arrival is noted by the thread that reads.
        if changed {
            draw(&mut lcd, &mut lines);
            changed = false;
        }
        let wait = link.wake().map_or(LOOP_MS, |w| w.saturating_sub(now()).min(LOOP_MS));
        port.wait(wait.max(1) as u32);
        let mut buffer = [0; 512];
        loop {
            let n = port.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            let at = port.received_at().unwrap_or_else(now);
            link.receive(at, &buffer[..n], &mut |b| decoder.feed(b, &mut |frame| tun.write(frame)));
        }
    }
}

fn draw(lcd: &mut Lcd, lines: &mut VecDeque<String>) {
    lines.drain(..lines.len().saturating_sub(LINES));
    lcd.clear(Rgb565::BLACK).ok();
    let style = MonoTextStyle::new(&FONT_10X20, Rgb565::WHITE);
    for (i, line) in lines.iter().enumerate() {
        let line: String = line.chars().take(COLUMNS).collect();
        Text::new(&line, Point::new(10, (i as i32 + 1) * LINE), style).draw(lcd).ok();
    }
    debug_assert!(LINES as i32 * LINE < HEIGHT as i32 && COLUMNS as u32 * 10 < WIDTH);
    lcd.flush();
}

/// Says how many bytes came, once the other side has sent all.
fn serve(say: Sender<String>) -> anyhow::Result<()> {
    let listener = TcpListener::bind(("0.0.0.0", TCP))?;
    let take = move |mut stream: TcpStream| -> std::io::Result<String> {
        stream.set_read_timeout(Some(Duration::from_secs(60)))?;
        let (mut buffer, mut total, begin) = ([0; 600], 0, Instant::now());
        loop {
            match stream.read(&mut buffer)? {
                0 => break,
                n => total += n,
            }
        }
        writeln!(stream, "{total} bytes")?;
        Ok(format!("tcp: {total} bytes in {:.1} s", begin.elapsed().as_secs_f32()))
    };
    std::thread::Builder::new().name("tcp".into()).stack_size(8192).spawn(move || {
        for stream in listener.incoming().flatten() {
            say.send(take(stream).unwrap_or_else(|e| format!("tcp: {e}"))).ok();
        }
    })?;
    Ok(())
}

fn count_beacons(say: Sender<String>) -> anyhow::Result<()> {
    let socket = UdpSocket::bind(("0.0.0.0", BEACON))?;
    std::thread::Builder::new().name("beacon".into()).stack_size(8192).spawn(move || {
        let (mut buffer, mut count) = ([0; 100], 0);
        while let Ok((n, from)) = socket.recv_from(&mut buffer) {
            count += 1;
            let text = String::from_utf8_lossy(&buffer[..n]);
            say.send(format!("beacon {count} from {}: {}", from.ip(), text.trim())).ok();
        }
    })?;
    Ok(())
}
