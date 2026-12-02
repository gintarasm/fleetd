//! `cron = "…"` timers (ADR 0185): five numeric fields, matched against
//! the node's local time. The manifest checked the text (ADR 0181); this
//! finds the next minute it names.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A parsed cron schedule: which minutes, hours, days, months and
/// weekdays (0 = Sunday) it names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cron {
    minutes: u64,
    hours: u32,
    /// Bit `d` for day `d` (1–31).
    days: u32,
    /// Bit `m` for month `m` (1–12).
    months: u16,
    /// Bit `w` for weekday `w` (0–6; 7 is read as 0).
    weekdays: u8,
    /// Day of month and day of week were both restricted: a day matches
    /// when either does (the classic cron rule).
    either_day: bool,
}

/// A local wall-clock minute.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Civil {
    pub year: i32,
    /// 1–12.
    pub month: u32,
    /// 1–31.
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
}

fn field(text: &str, lo: u32, hi: u32) -> Result<(u64, bool), String> {
    let bad = || format!("bad cron field {text:?}");
    let num = |s: &str| {
        s.parse::<u32>()
            .ok()
            .filter(|n| (lo..=hi).contains(n))
            .ok_or_else(bad)
    };
    let mut bits = 0u64;
    let mut restricted = false;
    for item in text.split(',') {
        let (range, step) = match item.split_once('/') {
            Some((r, s)) => (r, s.parse::<u32>().ok().filter(|s| *s > 0).ok_or_else(bad)?),
            None => (item, 1),
        };
        let (a, b) = if range == "*" {
            (lo, hi)
        } else {
            restricted = true;
            match range.split_once('-') {
                Some((a, b)) => (num(a)?, num(b)?),
                None => {
                    let n = num(range)?;
                    // `n/step` runs from n to the field's end.
                    (n, if step > 1 { hi } else { n })
                }
            }
        };
        if a > b {
            return Err(bad());
        }
        let mut n = a;
        while n <= b {
            bits |= 1 << n;
            n += step;
        }
    }
    Ok((bits, restricted))
}

impl Cron {
    pub fn parse(text: &str) -> Result<Cron, String> {
        let f: Vec<&str> = text.split_whitespace().collect();
        let [mi, h, d, mo, w] = f.as_slice() else {
            return Err(format!("cron {text:?} has {} fields, not 5", f.len()));
        };
        let (minutes, _) = field(mi, 0, 59)?;
        let (hours, _) = field(h, 0, 23)?;
        let (days, days_restricted) = field(d, 1, 31)?;
        let (months, _) = field(mo, 1, 12)?;
        let (mut weekdays, weekdays_restricted) = field(w, 0, 7)?;
        if weekdays & (1 << 7) != 0 {
            weekdays |= 1;
        }
        Ok(Cron {
            minutes,
            hours: hours as u32,
            days: days as u32,
            months: months as u16,
            weekdays: (weekdays & 0x7f) as u8,
            either_day: days_restricted && weekdays_restricted,
        })
    }

    fn day_matches(&self, year: i32, month: u32, day: u32) -> bool {
        let by_day = self.days & (1 << day) != 0;
        let by_weekday = self.weekdays & (1 << weekday(year, month, day)) != 0;
        if self.either_day {
            by_day || by_weekday
        } else {
            by_day && by_weekday
        }
    }

    /// The first minute strictly after `after` that the schedule names,
    /// within the next 5 years (`None`: never, like `0 0 31 2 *`).
    pub fn next_after(&self, after: Civil) -> Option<Civil> {
        let mut t = after;
        // The next minute.
        t.minute += 1;
        if t.minute == 60 {
            t.minute = 0;
            t.hour += 1;
        }
        if t.hour == 24 {
            t.hour = 0;
            next_day(&mut t);
        }
        let end = after.year + 5;
        while t.year <= end {
            if self.months & (1 << t.month) == 0 {
                t.month += 1;
                t.day = 1;
                t.hour = 0;
                t.minute = 0;
                if t.month == 13 {
                    t.month = 1;
                    t.year += 1;
                }
                continue;
            }
            if !self.day_matches(t.year, t.month, t.day) {
                t.hour = 0;
                t.minute = 0;
                next_day(&mut t);
                continue;
            }
            match (t.hour..24).find(|h| self.hours & (1 << h) != 0) {
                Some(h) if h == t.hour => {}
                Some(h) => {
                    t.hour = h;
                    t.minute = 0;
                }
                None => {
                    t.hour = 0;
                    t.minute = 0;
                    next_day(&mut t);
                    continue;
                }
            }
            match (t.minute..60).find(|m| self.minutes & (1 << m) != 0) {
                Some(m) => {
                    t.minute = m;
                    return Some(t);
                }
                None => {
                    t.minute = 0;
                    t.hour += 1;
                    if t.hour == 24 {
                        t.hour = 0;
                        next_day(&mut t);
                    }
                }
            }
        }
        None
    }

    /// The wall-clock time of the next minute the schedule names after
    /// `now`, in the node's local time zone (`None`: never).
    pub fn next_time(&self, now: SystemTime) -> Option<SystemTime> {
        let secs = now.duration_since(UNIX_EPOCH).ok()?.as_secs() as i64;
        let next = self.next_after(local(secs)?)?;
        let at = unlocal(next)?;
        Some(UNIX_EPOCH + Duration::from_secs(u64::try_from(at).ok()?))
    }
}

fn leap(y: i32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in(y: i32, m: u32) -> u32 {
    match m {
        2 if leap(y) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

fn next_day(t: &mut Civil) {
    t.day += 1;
    if t.day > days_in(t.year, t.month) {
        t.day = 1;
        t.month += 1;
        if t.month == 13 {
            t.month = 1;
            t.year += 1;
        }
    }
}

/// 0 = Sunday (Sakamoto's method).
fn weekday(y: i32, m: u32, d: u32) -> u32 {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if m < 3 { y - 1 } else { y };
    ((y + y / 4 - y / 100 + y / 400 + T[m as usize - 1] + d as i32).rem_euclid(7)) as u32
}

/// `secs` since the epoch as a local minute.
fn local(secs: i64) -> Option<Civil> {
    let t: libc::time_t = secs;
    // SAFETY: localtime_r writes only `tm`, which outlives the call.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return None;
    }
    Some(Civil {
        year: tm.tm_year + 1900,
        month: (tm.tm_mon + 1) as u32,
        day: tm.tm_mday as u32,
        hour: tm.tm_hour as u32,
        minute: tm.tm_min as u32,
    })
}

/// A local minute as seconds since the epoch (a minute skipped by a DST
/// change is moved past it, as `mktime` does).
fn unlocal(c: Civil) -> Option<i64> {
    // SAFETY: mktime reads and normalizes only `tm`.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = c.year - 1900;
    tm.tm_mon = c.month as i32 - 1;
    tm.tm_mday = c.day as i32;
    tm.tm_hour = c.hour as i32;
    tm.tm_min = c.minute as i32;
    tm.tm_isdst = -1;
    let t = unsafe { libc::mktime(&mut tm) };
    (t != -1).then_some(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> Civil {
        Civil {
            year,
            month,
            day,
            hour,
            minute,
        }
    }

    fn next(cron: &str, after: Civil) -> Option<Civil> {
        Cron::parse(cron).unwrap().next_after(after)
    }

    #[test]
    fn every_minute_is_the_next_minute() {
        assert_eq!(
            next("* * * * *", at(2026, 12, 31, 23, 59)),
            Some(at(2027, 1, 1, 0, 0))
        );
    }

    #[test]
    fn weekdays_at_nine() {
        // 2026-12-04 is a Friday.
        let fri = at(2026, 12, 4, 9, 0);
        assert_eq!(
            next("0 9 * * 1-5", fri),
            Some(at(2026, 12, 7, 9, 0)),
            "skips the weekend"
        );
        assert_eq!(next("0 9 * * 1-5", at(2026, 12, 4, 8, 30)), Some(fri));
    }

    #[test]
    fn steps_and_lists() {
        assert_eq!(
            next("*/15 * * * *", at(2026, 1, 1, 10, 7)),
            Some(at(2026, 1, 1, 10, 15))
        );
        assert_eq!(
            next("5,50 10 * * *", at(2026, 1, 1, 10, 6)),
            Some(at(2026, 1, 1, 10, 50))
        );
        assert_eq!(
            next("10/20 * * * *", at(2026, 1, 1, 10, 31)),
            Some(at(2026, 1, 1, 10, 50))
        );
    }

    #[test]
    fn day_of_month_or_weekday_when_both_are_set() {
        // The 1st, or any Sunday: 2026-02-01 is a Sunday, the next is the 8th.
        assert_eq!(
            next("0 0 1 * 0", at(2026, 2, 1, 0, 0)),
            Some(at(2026, 2, 8, 0, 0))
        );
        assert_eq!(
            next("0 0 1 * 7", at(2026, 2, 22, 0, 0)),
            Some(at(2026, 3, 1, 0, 0)),
            "7 is Sunday too; the 1st of March is a Sunday"
        );
    }

    #[test]
    fn leap_days_and_impossible_dates() {
        assert_eq!(
            next("0 0 29 2 *", at(2026, 3, 1, 0, 0)),
            Some(at(2028, 2, 29, 0, 0))
        );
        assert_eq!(next("0 0 31 2 *", at(2026, 1, 1, 0, 0)), None);
    }

    #[test]
    fn every_minute_is_within_a_minute_of_now() {
        let now = SystemTime::now();
        let at = Cron::parse("* * * * *").unwrap().next_time(now).unwrap();
        let wait = at.duration_since(now).unwrap();
        assert!(wait <= Duration::from_secs(60), "{wait:?}");
    }
}
