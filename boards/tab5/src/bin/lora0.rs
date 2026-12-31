//! The Tab5 on the IP network over LoRa or IEEE 802.15.4, with the same code as the computers:
//! pipeattach's library below, ESP-IDF's own IP stack (lwIP) above, and sockets
//! for the programs. An E220 dongle, or an ESP32-C6 with
//! pipeattach's firmware/ieee802154, is on the USB-A port. No WiFi.
//!
//! With LoRa it is 10.220.0.N and fd0a:dc00:e220::ff:fe00:N, N being LORA_SELF,
//! with 802.15.4 10.222.0.N and fd0a:dc00:e154::ff:fe00:N. It starts again when
//! the other kind is plugged in. It answers
//! pings, takes a TCP connection on port 5000 and says how much came, and counts
//! the beacons on UDP port 5009. Built with LORA_BEACON=0..15 it also sends that
//! value there, to everyone, and nothing else by itself. A large dongle and a computer
//! can't be plugged in together, so the log is also on the screen; a tap lights it.

#[allow(dead_code)]
#[path = "../display.rs"]
mod display;
#[allow(dead_code)]
#[path = "../lora_serial.rs"]
mod lora_serial;
#[path = "../lwip.rs"]
mod lwip;
#[allow(dead_code)]
#[path = "../touch.rs"]
mod touch;

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::time::{Duration, Instant};

use esp_idf_svc::sys;
use m5_common::lora::clock::from_rtc;
use m5_common::lora::e220::Transport;
use m5_common::lora::status::{self, Dongle, Heard, Status};
use pipeattach::{kiss, wanted, Event, Interface, Link};

use display::{Lcd, Offscreen, HEIGHT};
use lora_serial::{LoraSerial, State, ESPRESSIF};
use lwip::Tun;
use touch::Touch;

extern "C" {
    fn tab5_rtc_read(time: *mut u8) -> sys::esp_err_t;
}

const SELF: u8 = match option_env!("LORA_SELF") {
    Some(s) if s.len() == 1 && s.as_bytes()[0].is_ascii_digit() => s.as_bytes()[0] - b'0',
    _ => 3,
};
const BAUD: u32 = 115_200;
const TCP: u16 = 5000;
const BEACON: u16 = 5009;
/// The value to send, if any, and how often.
const VALUE: Option<&str> = option_env!("LORA_BEACON");
const BEACON_EVERY: Duration = Duration::from_secs(4);
/// The screen goes dark this long after the start or a tap.
const LIGHT_MS: u64 = 120_000;

/// What depends on the kind of modem.
struct Radio {
    modem: &'static str,
    net: u8,
    prefix: u16,
    /// Like the route on the computers.
    mtu: u16,
    /// The loop's pace while nothing arrives; packets from the IP stack wait so long.
    loop_ms: u64,
}
/// The MTU is the largest that goes out in 3 pieces.
const LORA: Radio = Radio { modem: "e220", net: 220, prefix: 0xe220, mtu: 570, loop_ms: 20 };
const WPAN: Radio = Radio { modem: "ieee802154", net: 222, prefix: 0xe154, mtu: 1280, loop_ms: 2 };
/// How long to look for a modem at the start. Without one it is LoRa.
const LOOK_MS: u64 = 4000;

const QUEUE: usize = 50;
const LINES: usize = 50;
/// Beacons are sent only while the dongle is there.
static CONNECTED: AtomicBool = AtomicBool::new(false);

/// From the threads, for the screen.
enum Say {
    Line(String),
    Sent(String),
    Heard(u8, String),
}

fn main() -> anyhow::Result<()> {
    sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    let boot = Instant::now();
    let now = move || boot.elapsed().as_millis() as u64;
    let mut lcd = Lcd::new()?;
    let mut canvas = Offscreen::new(0..HEIGHT as i32);

    let mut port = LoraSerial::start(BAUD, now)?;
    while port.state() != State::Connected && now() < LOOK_MS {
        std::thread::sleep(Duration::from_millis(50));
    }
    let is_wpan = |port: &LoraSerial| port.device() == ESPRESSIF;
    let wpan = is_wpan(&port);
    let radio = if wpan { WPAN } else { LORA };
    log::info!("modem: {}", radio.modem);
    let address = Ipv4Addr::new(10, radio.net, 0, SELF);
    let address6 = Ipv6Addr::new(0xfd0a, 0xdc00, radio.prefix, 0, 0, 0xff, 0xfe00, SELF as u16);
    let tun = Tun::new(address, address6, radio.mtu, QUEUE)?;
    let (say, said) = channel();
    serve(say.clone())?;
    count_beacons(say.clone())?;
    let unix = unix_at_boot(now());
    let value = VALUE.filter(|v| !v.is_empty());
    if let Some(value) = value {
        send_beacons(value, radio.net, unix, say)?;
    }

    let mut link = Link::new(radio.modem, unsafe { sys::esp_random() } as u16).expect("a known modem");
    link.interface(Interface { address: address.octets(), ipv6: true, ports: None });
    let mut decoder = kiss::Decoder::default();
    let mut status = Status {
        address: address.to_string(),
        beacon: value.map(|v| (v.into(), BEACON_EVERY.as_secs())),
        log: vec![address6.to_string()],
        ..Default::default()
    };
    let (mut connected, mut shown) = (false, None);
    let touch = Touch::start().inspect_err(|e| log::warn!("touch: {e}")).ok();
    let (mut lit, mut light_until) = (false, LIGHT_MS);
    loop {
        if touch.as_ref().and_then(Touch::take_tap).is_some() {
            light_until = now() + LIGHT_MS;
        }
        if lit != (now() < light_until) {
            lit = !lit;
            lcd.brightness(if lit { 60 } else { 0 })?;
        }
        if connected != (port.state() == State::Connected) {
            connected = !connected;
            if connected && is_wpan(&port) != wpan {
                unsafe { sys::esp_restart() };
            }
            CONNECTED.store(connected, Ordering::Relaxed);
            status.dongle = if connected { Dongle::Silent } else { Dongle::Absent };
            status.log.push(format!("dongle: {}", if connected { "connected" } else { "gone" }));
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
            match event {
                Event::Ready(_) | Event::Attached if connected => status.dongle = Dongle::Ready,
                Event::NoAnswer if connected => {
                    status.dongle = Dongle::Silent;
                    // It may be in its boot loader. pipeattach goes on asking.
                    if wpan {
                        port.lines(false, true).ok();
                        std::thread::sleep(Duration::from_millis(100));
                        port.lines(false, false).ok();
                    }
                }
                _ => {}
            }
            status.log.push(event.to_string());
        }
        while let Ok(what) = said.try_recv() {
            let line = match what {
                Say::Line(line) => line,
                Say::Sent(text) => {
                    status.sent += 1;
                    format!("sent: {text}")
                }
                Say::Heard(from, text) => {
                    let line = format!("beacon from {from}: {text}");
                    match status.heard.iter_mut().find(|h| h.from == from) {
                        Some(h) => (h.count, h.text) = (h.count + 1, text),
                        None => status.heard.push(Heard { from, text, count: 1 }),
                    }
                    line
                }
            };
            log::info!("{line}");
            status.log.push(line);
        }
        while link.idle() {
            let Some(frame) = tun.read() else { break };
            if wanted(&frame, true) {
                link.send(now(), &frame, kiss::encode(&frame));
            }
        }
        // Drawing takes longer than the pause within a packet, but the time of
        // arrival is noted by the thread that reads.
        status.log.drain(..status.log.len().saturating_sub(LINES));
        status.clock = (unix > 0).then(|| {
            let minutes = (unix + now() / 1000) / 60 + 9 * 60; // Japan
            format!("{:02}:{:02}", minutes / 60 % 24, minutes % 60)
        });
        if lit && shown.as_ref() != Some(&status) {
            status::draw(&mut canvas, &status);
            lcd.blit(&canvas);
            shown = Some(status.clone());
        }
        let wait = link.wake().map_or(radio.loop_ms, |w| w.saturating_sub(now()).min(radio.loop_ms));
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

/// Says how many bytes came, once the other side has sent all.
fn serve(say: Sender<Say>) -> anyhow::Result<()> {
    let listener = TcpListener::bind((Ipv6Addr::UNSPECIFIED, TCP))?;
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
            say.send(Say::Line(take(stream).unwrap_or_else(|e| format!("tcp: {e}")))).ok();
        }
    })?;
    Ok(())
}

fn count_beacons(say: Sender<Say>) -> anyhow::Result<()> {
    let socket = UdpSocket::bind(("0.0.0.0", BEACON))?;
    std::thread::Builder::new().name("beacon".into()).stack_size(8192).spawn(move || {
        let mut buffer = [0; 100];
        while let Ok((n, from)) = socket.recv_from(&mut buffer) {
            let IpAddr::V4(ip) = from.ip() else { continue };
            let text = String::from_utf8_lossy(&buffer[..n]).trim().into();
            say.send(Say::Heard(ip.octets()[3], text)).ok();
        }
    })?;
    Ok(())
}

/// Unix time when the Tab5 started, by its clock chip; 0 if that isn't set.
fn unix_at_boot(now: u64) -> u64 {
    let mut time = [0; 7];
    match unsafe { tab5_rtc_read(time.as_mut_ptr()) } {
        sys::ESP_OK => from_rtc(time).map_or(0, |t| (t as u64).saturating_sub(now / 1000)),
        e => {
            log::warn!("rtc: no usable time ({e:#x})");
            0
        }
    }
}

/// "VALUE UNIXTIME", as exp/19's ip-beacon.service sends it.
fn send_beacons(value: &'static str, net: u8, unix: u64, say: Sender<Say>) -> anyhow::Result<()> {
    let socket = UdpSocket::bind(("0.0.0.0", 0))?;
    socket.set_broadcast(true)?;
    let to = (Ipv4Addr::new(10, net, 0, 255), BEACON);
    std::thread::Builder::new().name("send".into()).stack_size(8192).spawn(move || {
        loop {
            if CONNECTED.load(Ordering::Relaxed) {
                let time = unix + unsafe { sys::esp_timer_get_time() } as u64 / 1_000_000;
                let text = format!("{value} {time}");
                let result = socket.send_to(format!("{text}\n").as_bytes(), to);
                say.send(result.map_or_else(|e| Say::Line(format!("beacon: {e}")), |_| Say::Sent(text))).ok();
            }
            std::thread::sleep(BEACON_EVERY);
        }
    })?;
    Ok(())
}
