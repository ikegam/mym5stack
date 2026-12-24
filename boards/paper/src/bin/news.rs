//! News reader for the M5Paper, and a sample of using the SparseXML C parser
//! from Rust: an RSS feed is parsed while it downloads (`m5_common::rss` on
//! top of the `sparsexml` crate) and shown as headlines.
//!
//! Held upright, turned 90° to the right from the LAN monitor's landscape.
//! List: wheel = page, tap = open the article, wheel push = reload.
//! Article: wheel = previous/next, tap = back to the list, wheel push = QR
//! code of its address.
//!
//! Made to run on the battery: the radio is only on while fetching, and after
//! `AWAKE` without input the e-paper controller is powered off and the chip
//! goes to light sleep until a touch, the wheel or the next fetch.

#[allow(dead_code)]
#[path = "../epd.rs"]
mod epd;
#[allow(dead_code)]
#[path = "../net.rs"]
mod net;
#[allow(dead_code)]
#[path = "../touch.rs"]
mod touch;

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{ensure, Result};
use embedded_graphics::prelude::Point;
use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::adc::attenuation::DB_12;
use esp_idf_svc::hal::adc::oneshot::config::{AdcChannelConfig, Calibration};
use esp_idf_svc::hal::adc::oneshot::{AdcChannelDriver, AdcDriver};
use esp_idf_svc::hal::delay::FreeRtos;
use esp_idf_svc::hal::gpio::{AnyIOPin, Input as InputPin, PinDriver, Pull};
use esp_idf_svc::hal::i2c::{I2cConfig, I2cDriver};
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::hal::spi::{self, Dma, SpiDeviceDriver, SpiDriver, SpiDriverConfig};
use esp_idf_svc::hal::units::FromValueType;
use esp_idf_svc::http::client::{Configuration as HttpConfig, EspHttpConnection};
use esp_idf_svc::http::Method;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::sys;
use esp_idf_svc::wifi::{BlockingWifi, EspWifi};
use m5_common::fb::{Framebuffer, Portrait};
use m5_common::news::{Action, Input, News};
use m5_common::rss::{self, Feed};

use epd::{It8951, Mode};

const FEED_URL: &str = "https://business.nikkei.com/rss/sns/nb.rdf";
const WIFI_SSID: Option<&str> = option_env!("WIFI_SSID");
const WIFI_PASS: &str = match option_env!("WIFI_PASS") {
    Some(p) => p,
    None => "",
};
const RELOAD_EVERY: Duration = Duration::from_secs(60 * 60);
/// Try again sooner when a fetch failed, but only once: without WiFi in
/// reach, retries would drain the battery.
const RETRY_AFTER: Duration = Duration::from_secs(2 * 60);
/// Stay awake this long after an input, for quick page turns.
const AWAKE: Duration = Duration::from_secs(30);
/// Stay awake this long after anything else (time for the panel to finish,
/// or for the input that ended the sleep to be read).
const AWAKE_SHORT: Duration = Duration::from_secs(3);
/// Pulled low by an input: touch INT, wheel up, push, down.
const WAKE_PINS: [i32; 4] = [36, 37, 38, 39];
/// Every Nth redraw uses the flashing GC16 mode to clear ghosting.
const FULL_REFRESH_EVERY: u32 = 8;

enum Event {
    Input(Input),
    Fetched(Result<Feed>),
}

fn main() -> Result<()> {
    sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    log::info!("news: {FEED_URL}");

    let p = Peripherals::take()?;
    // GPIO2 keeps the board powered on battery; GPIO23 powers the e-paper.
    let mut main_pwr = PinDriver::output(p.pins.gpio2)?;
    main_pwr.set_high()?;
    let mut epd_pwr = PinDriver::output(p.pins.gpio23)?;
    epd_pwr.set_high()?;
    FreeRtos::delay_ms(100);

    // Battery voltage through a 1:2 divider on GPIO35 (ADC1 ch7).
    let mut bat_adc = AdcChannelDriver::new(
        AdcDriver::new(p.adc1)?,
        p.pins.gpio35,
        &AdcChannelConfig { attenuation: DB_12, calibration: Calibration::Line, ..Default::default() },
    )?;
    let mut battery = move || -> Option<u8> {
        const SAMPLES: u32 = 16;
        let mut sum = 0;
        for _ in 0..SAMPLES {
            sum += bat_adc.read().ok()? as u32;
        }
        Some(m5_common::battery::percent(sum / SAMPLES * 2))
    };

    let spi_bus = SpiDriver::new(
        p.spi2,
        p.pins.gpio14,
        p.pins.gpio12,
        Some(p.pins.gpio13),
        &SpiDriverConfig::new().dma(Dma::Auto(4096)),
    )?;
    let spi_dev = |mhz: u32| {
        SpiDeviceDriver::new(&spi_bus, Option::<AnyIOPin>::None, &spi::config::Config::new().baudrate(mhz.MHz().into()))
    };
    let mut epd = It8951::new(
        spi_dev(10)?,
        spi_dev(2)?,
        PinDriver::output(p.pins.gpio15)?,
        PinDriver::input(p.pins.gpio27, Pull::Floating)?,
    )?;
    let mut fb = Framebuffer::new(epd.width, epd.height);

    let mut news = News::default();
    let ssid = WIFI_SSID.filter(|s| !s.is_empty());
    if ssid.is_none() {
        news.set_notice("WIFI_SSID が未設定です");
    }
    news.draw(&mut Portrait(&mut fb), battery())?;
    epd.update_full(&fb, Mode::Gc16)?;
    let Some(ssid) = ssid else {
        loop {
            FreeRtos::delay_ms(60_000);
        }
    };

    let wifi = net::create(p.modem, EspSystemEventLoop::take()?, EspDefaultNvsPartition::take()?, ssid, WIFI_PASS)?;
    let (tx, rx) = mpsc::channel();
    let (reload, reload_rx) = mpsc::channel();
    let fetch_tx = tx.clone();
    std::thread::Builder::new()
        .name("fetch".into())
        .stack_size(12 * 1024)
        .spawn(move || fetch_loop(wifi, reload_rx, fetch_tx))?;

    let i2c = I2cDriver::new(p.i2c0, p.pins.gpio21, p.pins.gpio22, &I2cConfig::new().baudrate(400.kHz().into()))?;
    // Touch interrupt, only used to end the sleep. As an unconfigured pin it
    // would always read low.
    let _touch_int = PinDriver::input(p.pins.gpio36, Pull::Floating)?;
    // Side wheel: external pull-ups, active low.
    let buttons = [
        (PinDriver::input(p.pins.gpio37, Pull::Floating)?, Input::Wheel(-1)),
        (PinDriver::input(p.pins.gpio38, Pull::Floating)?, Input::WheelPush),
        (PinDriver::input(p.pins.gpio39, Pull::Floating)?, Input::Wheel(1)),
    ];
    // Held while the input thread uses the I2C bus, and during sleep.
    let bus = Arc::new(Mutex::new(()));
    let input_bus = bus.clone();
    std::thread::Builder::new()
        .name("input".into())
        .stack_size(6144)
        .spawn(move || input_loop(i2c, buttons, input_bus, tx))?;

    let mut redraws: u32 = 0;
    let mut epd_on = true;
    let mut failures: u32 = 0;
    let mut next_fetch = Instant::now();
    let mut fetching = false;
    let mut awake_until = Instant::now() + AWAKE;
    loop {
        if !fetching && Instant::now() >= next_fetch {
            reload.send(())?;
            fetching = true;
        }
        // While fetching only its result matters; it always arrives.
        let until = if fetching { Instant::now() + AWAKE } else { awake_until.min(next_fetch) };
        let first = match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(ev) => ev,
            Err(RecvTimeoutError::Disconnected) => anyhow::bail!("event channel closed"),
            Err(RecvTimeoutError::Timeout) => {
                if !fetching && Instant::now() >= awake_until && Instant::now() < next_fetch {
                    if epd_on {
                        epd.prepare_power_off()?;
                        epd_pwr.set_low()?;
                        epd_on = false;
                    }
                    let _bus = bus.lock().unwrap();
                    light_sleep(next_fetch.saturating_duration_since(Instant::now()))?;
                    awake_until = Instant::now() + AWAKE_SHORT;
                }
                continue;
            }
        };
        let mut redraw = false;
        // Take everything that is waiting before touching the slow panel.
        for ev in std::iter::once(first).chain(std::iter::from_fn(|| rx.try_recv().ok())) {
            redraw |= match ev {
                Event::Input(i) => {
                    awake_until = Instant::now() + AWAKE;
                    match news.input(i) {
                        Action::None => false,
                        Action::Redraw => true,
                        Action::Reload => {
                            next_fetch = Instant::now();
                            news.set_notice("更新中です")
                        }
                    }
                }
                Event::Fetched(result) => {
                    fetching = false;
                    failures = if result.is_ok() { 0 } else { failures + 1 };
                    next_fetch = Instant::now() + if failures == 1 { RETRY_AFTER } else { RELOAD_EVERY };
                    match result {
                        Ok(feed) => news.set_feed(feed),
                        Err(e) => {
                            log::warn!("fetch: {e:?}");
                            news.set_notice("取得できませんでした")
                        }
                    }
                }
            };
        }
        if redraw {
            news.draw(&mut Portrait(&mut fb), battery())?;
            redraws += 1;
            // After a power cycle the controller doesn't know what the panel
            // shows, so only the full waveform is clean.
            let full = !epd_on || redraws % FULL_REFRESH_EVERY == 0;
            if !epd_on {
                epd_pwr.set_high()?;
                FreeRtos::delay_ms(100);
                epd.init()?;
                epd_on = true;
            }
            epd.update_full(&fb, if full { Mode::Gc16 } else { Mode::Gl16 })?;
        }
        awake_until = awake_until.max(Instant::now() + AWAKE_SHORT);
    }
}

/// Sleep for `time` or until an input. RAM and all threads are kept; the
/// radio must be off.
fn light_sleep(time: Duration) -> Result<()> {
    unsafe {
        let mut armed = 0;
        for pin in WAKE_PINS {
            // A pin that is low already (button held) would end the sleep at once.
            if sys::gpio_get_level(pin) != 0 {
                sys::esp!(sys::gpio_wakeup_enable(pin, sys::gpio_int_type_t_GPIO_INTR_LOW_LEVEL))?;
                armed += 1;
            } else {
                sys::esp!(sys::gpio_wakeup_disable(pin))?;
            }
        }
        sys::esp!(sys::esp_sleep_enable_gpio_wakeup())?;
        sys::esp!(sys::esp_sleep_enable_timer_wakeup(time.as_micros() as u64))?;
        log::info!("sleep for up to {}s, {armed} wake pins", time.as_secs());
        sys::uart_wait_tx_idle_polling(0);
        // GPIO2 is the power latch: losing it on battery turns the board off.
        sys::esp!(sys::gpio_hold_en(2))?;
        let start = Instant::now();
        let result = sys::esp!(sys::esp_light_sleep_start());
        sys::esp!(sys::gpio_hold_dis(2))?;
        // Refused if an input arrived just now: carry on as if woken by it.
        log::info!("woke after {}s, cause {}, {result:?}", start.elapsed().as_secs(), sys::esp_sleep_get_wakeup_cause());
    }
    Ok(())
}

/// Fetches the feed whenever asked to, with the radio on only for that.
fn fetch_loop(mut wifi: BlockingWifi<EspWifi<'static>>, requests: Receiver<()>, tx: Sender<Event>) {
    for () in requests {
        let result = fetch(&mut wifi);
        if let Err(e) = wifi.stop() {
            log::warn!("wifi stop: {e}");
        }
        if tx.send(Event::Fetched(result)).is_err() {
            return;
        }
    }
}

fn fetch(wifi: &mut BlockingWifi<EspWifi<'static>>) -> Result<Feed> {
    wifi.start()?;
    wifi.connect()?;
    wifi.wait_netif_up()?;
    let mut conn = EspHttpConnection::new(&HttpConfig {
        crt_bundle_attach: Some(sys::esp_crt_bundle_attach),
        timeout: Some(Duration::from_secs(15)),
        ..Default::default()
    })?;
    conn.initiate_request(Method::Get, FEED_URL, &[])?;
    conn.initiate_response()?;
    ensure!(conn.status() == 200, "HTTP {}", conn.status());
    // Parsed chunk by chunk as it arrives; the XML is never held in memory.
    let feed = rss::read_feed(|buf| conn.read(buf).map_err(anyhow::Error::from))?;
    let (free, low, stack) = unsafe {
        (
            sys::heap_caps_get_free_size(sys::MALLOC_CAP_INTERNAL),
            sys::heap_caps_get_minimum_free_size(sys::MALLOC_CAP_INTERNAL),
            sys::uxTaskGetStackHighWaterMark(std::ptr::null_mut()),
        )
    };
    log::info!("{} items, internal heap {free} free / {low} lowest, stack {stack} left", feed.items.len());
    Ok(feed)
}

fn input_loop(i2c: I2cDriver<'static>, mut buttons: [(PinDriver<'static, InputPin>, Input); 3], bus: Arc<Mutex<()>>, tx: Sender<Event>) {
    let mut touch = touch::Gt911::new(i2c)
        .map_err(|e| log::warn!("touch disabled: {e}"))
        .ok();
    let mut was_down = [false; 3];
    loop {
        let guard = bus.lock().unwrap();
        if let Some(t) = touch.as_mut() {
            match t.poll_tap() {
                Ok(Some((x, y))) => {
                    let p = Portrait::from_landscape(Point::new(x, y), m5_common::ui::HEIGHT);
                    let _ = tx.send(Event::Input(Input::Tap(p.x, p.y)));
                }
                Ok(None) => {}
                Err(e) => log::warn!("touch: {e}"),
            }
        }
        for ((pin, input), was) in buttons.iter_mut().zip(was_down.iter_mut()) {
            let down = pin.is_low();
            if down && !*was {
                let _ = tx.send(Event::Input(*input));
            }
            *was = down;
        }
        drop(guard);
        FreeRtos::delay_ms(30);
    }
}
