//! Wall clock for a run, set from the Unix time in pongs. Times are
//! milliseconds; "boot" times count from power-on.

/// Errors up to this are smoothed out, larger ones corrected at once.
const STEP_MS: i64 = 2000;
/// How much the clock is set back per pong. Far less than the time between
/// pongs, so the time never runs backwards.
const BACK_MS: i64 = 10;
const SAVE_EVERY_MS: u64 = 10 * 60 * 1000;
/// 2025-01-01: anything earlier is a clock that was never set.
const EARLIEST: u32 = 1_735_689_600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sync {
    /// Not a usable time.
    Ignored,
    First,
    Stepped(i64),
    Kept,
}

#[derive(Default)]
pub struct Clock {
    /// Unix time minus boot time.
    offset: Option<i64>,
    synced: bool,
    saved: Option<u64>,
}

impl Clock {
    /// Whether a pong has set the clock since power-on.
    pub fn synced(&self) -> bool {
        self.synced
    }

    /// Whether there is any time at all, if only from the RTC.
    pub fn is_set(&self) -> bool {
        self.offset.is_some()
    }

    /// Unix time in ms at a boot time; the boot time itself while unset.
    pub fn unix_ms(&self, boot: u64) -> u64 {
        (boot as i64 + self.offset.unwrap_or(0)).max(0) as u64
    }

    /// A first guess from the RTC, which counts whole seconds.
    pub fn set_from_rtc(&mut self, unix: u32, now: u64) {
        if unix >= EARLIEST && !self.synced {
            self.offset = Some(unix as i64 * 1000 + 500 - now as i64);
        }
    }

    /// Takes the time from a pong. Home sent it about halfway between the
    /// ping and its arrival, at some point within the second `unix`.
    pub fn sync(&mut self, unix: u32, ping_sent: u64, pong_received: u64) -> Sync {
        if unix < EARLIEST {
            return Sync::Ignored;
        }
        let halfway = (ping_sent + pong_received) as i64 / 2;
        let earliest = unix as i64 * 1000 - halfway;
        let latest = earliest + 999;
        let middle = earliest + 500;
        let (Some(offset), true) = (self.offset, self.synced) else {
            self.offset = Some(middle);
            self.synced = true;
            self.saved = None;
            return Sync::First;
        };
        let new = offset.clamp(earliest, latest);
        if (new - offset).abs() > STEP_MS {
            self.offset = Some(middle);
            self.saved = None;
            return Sync::Stepped(middle - offset);
        }
        self.offset = Some(new.max(offset - BACK_MS));
        Sync::Kept
    }

    /// Unix time to store in the RTC, when that is due.
    pub fn save_due(&mut self, now: u64) -> Option<u32> {
        if !self.synced || self.saved.is_some_and(|t| now < t + SAVE_EVERY_MS) {
            return None;
        }
        self.saved = Some(now);
        Some(((self.unix_ms(now) + 500) / 1000) as u32)
    }
}

/// `unix` as the RX8130's registers 0x10..0x17: second, minute, hour,
/// weekday bit, day, month, year, in BCD (UTC).
pub fn to_rtc(unix: u32) -> [u8; 7] {
    let (days, s) = (unix / 86400, unix % 86400);
    let (y, m, d) = civil(days);
    let bcd = |n: u32| (n / 10 << 4 | n % 10) as u8;
    // 1970-01-01 was a Thursday; bit 0 is Sunday.
    [bcd(s % 60), bcd(s / 60 % 60), bcd(s / 3600), 1 << ((days + 4) % 7), bcd(d), bcd(m), bcd(y % 100)]
}

/// The reverse of [`to_rtc`]; `None` if the registers hold no valid time.
pub fn from_rtc(r: [u8; 7]) -> Option<u32> {
    let num = |b: u8| (b >> 4 < 10 && b & 15 < 10).then_some((b >> 4) as u32 * 10 + (b & 15) as u32);
    let (s, min, h) = (num(r[0] & 0x7F)?, num(r[1] & 0x7F)?, num(r[2] & 0x3F)?);
    let (d, m, y) = (num(r[4] & 0x3F)?, num(r[5] & 0x1F)?, 2000 + num(r[6])?);
    if s > 59 || min > 59 || h > 23 {
        return None;
    }
    // Look the date up instead of inverting the formula: also rejects Feb 30.
    let guess = (y - 1970) * 365 + (y - 1969) / 4 + m.checked_sub(1)? * 28;
    let days = (guess..guess + 62).find(|&n| civil(n) == (y, m, d))?;
    Some(days * 86400 + h * 3600 + min * 60 + s)
}

/// Year, month and day of a day number since 1970-01-01.
fn civil(days: u32) -> (u32, u32, u32) {
    let z = days + 719_468; // since 0000-03-01
    let (era, doe) = (z / 146_097, z % 146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + (m <= 2) as u32, m, doy - (153 * mp + 2) / 5 + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: u32 = 1_798_254_000; // 2026-12-26 03:00:00 UTC

    #[test]
    fn first_pong_sets_the_time_halfway() {
        let mut c = Clock::default();
        assert_eq!((c.synced(), c.is_set(), c.unix_ms(1234)), (false, false, 1234));
        assert_eq!(c.sync(T, 10_000, 10_800), Sync::First);
        assert!(c.synced());
        // Home's clock read T (somewhere in that second) at boot time 10400.
        assert_eq!(c.unix_ms(10_400), T as u64 * 1000 + 500);
        assert_eq!(c.unix_ms(10_000), T as u64 * 1000 + 100);
    }

    #[test]
    fn rtc_is_only_a_guess() {
        let mut c = Clock::default();
        c.set_from_rtc(1000, 0);
        assert!(!c.is_set());
        c.set_from_rtc(T, 2000);
        assert_eq!((c.synced(), c.unix_ms(2000)), (false, T as u64 * 1000 + 500));
        assert_eq!(c.sync(T - 3600, 5000, 5000), Sync::First);
        assert_eq!(c.unix_ms(5000), (T as u64 - 3600) * 1000 + 500);
        c.set_from_rtc(T, 2000);
        assert_eq!(c.unix_ms(5000), (T as u64 - 3600) * 1000 + 500);
    }

    #[test]
    fn small_errors_never_turn_time_back() {
        let mut c = Clock::default();
        c.sync(T, 0, 0);
        let mut last = c.unix_ms(0);
        // Home's clock is 1.5 s behind from now on.
        for i in 1..=400u64 {
            let now = i * 5000;
            let home = T as i64 * 1000 + 500 + now as i64 - 1500;
            assert_eq!(c.sync((home / 1000) as u32, now, now), Sync::Kept);
            assert!(c.unix_ms(now) > last);
            last = c.unix_ms(now);
        }
        let home = T as i64 * 1000 + 500 + 400 * 5000 - 1500;
        assert!((last as i64 - home).abs() < 1000);
    }

    #[test]
    fn large_errors_are_corrected_at_once() {
        let mut c = Clock::default();
        c.sync(T, 0, 0);
        assert_eq!(c.sync(T - 60, 5000, 5000), Sync::Stepped(-65_000));
        assert_eq!(c.unix_ms(5000), (T as u64 - 60) * 1000 + 500);
        assert_eq!(c.sync(0, 6000, 6000), Sync::Ignored);
    }

    #[test]
    fn saves_on_first_sync_then_now_and_then() {
        let mut c = Clock::default();
        c.set_from_rtc(T, 0);
        assert_eq!(c.save_due(0), None);
        c.sync(T, 0, 0);
        assert_eq!(c.save_due(100), Some(T + 1)); // T + 0.6 s
        assert_eq!(c.save_due(5000), None);
        assert_eq!(c.save_due(100 + SAVE_EVERY_MS), Some(T + 601));
        c.sync(T + 7200, 700_000, 700_000);
        assert!(c.save_due(700_000).is_some());
    }

    #[test]
    fn rtc_registers() {
        // Saturday
        assert_eq!(to_rtc(T), [0x00, 0x00, 0x03, 1 << 6, 0x26, 0x12, 0x26]);
        // Every day to 2099, at varying times
        for day in (EARLIEST / 86400)..47_482 {
            let t = day * 86400 + day * 7919 % 86400;
            assert_eq!(from_rtc(to_rtc(t)), Some(t));
        }
        assert_eq!(from_rtc([0; 7]), None);
        assert_eq!(from_rtc([0xFF; 7]), None);
        assert_eq!(from_rtc([0, 0, 0, 1, 0x30, 0x02, 0x26]), None);
    }
}
