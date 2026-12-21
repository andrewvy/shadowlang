//! Schedules: when an environment runs a function on its own, with no request.
//!
//! A schedule is environment config, like a route. It lives in the same
//! route -> name map under a key `SCHEDULE <name> <when>`, so promote resolves it,
//! checks its effects against the grants, asks a human on strict environments, and
//! rollback restores it, exactly as for routes. No HTTP request can reach it:
//! `SCHEDULE` is never matched as a method.
//!
//! `<when>` is written in plain words:
//!
//!   every minute | every 5 minutes | every hour | every 2 hours
//!   daily at 03:00 America/New_York
//!   daily at 09:00, 17:30 Europe/Berlin
//!   weekdays at 09:30 UTC | weekends at 10:00 UTC
//!   weekly on monday, thursday at 08:00 Asia/Tokyo
//!   monthly on day 1 at 00:00 UTC
//!   cron 0 3 * * 1-5 America/New_York        (minute hour day month weekday)
//!
//! Every calendar schedule names its time zone, so a daylight saving change is
//! never a surprise. A time that does not exist on a spring-forward day runs at the
//! next minute that does; a time that happens twice runs once, the first time.
//! Intervals count from midnight UTC, 1 January 1970, so every server agrees.

use chrono::{Datelike, Duration, LocalResult, NaiveDate, NaiveTime, TimeZone, Timelike};
use chrono_tz::Tz;

/// The prefix of a schedule's key in an environment's routes and entries.
pub const PREFIX: &str = "SCHEDULE ";
/// The shortest interval a schedule may have.
pub const MIN_INTERVAL_MS: i64 = 60_000;

pub fn is_schedule_key(k: &str) -> bool {
    k.starts_with(PREFIX)
}

/// `SCHEDULE nightly daily at 03:00 UTC` -> ("nightly", "daily at 03:00 UTC").
pub fn split_key(k: &str) -> Option<(&str, &str)> {
    let rest = k.strip_prefix(PREFIX)?;
    let (name, when) = rest.split_once(' ')?;
    Some((name, when))
}

pub fn key_of(name: &str, when: &Schedule) -> String {
    format!("{PREFIX}{name} {}", when.text)
}

/// A schedule's name: what its ticks are recorded under. Letters, digits, `-`, `_` and `.`.
pub fn name_ok(n: &str) -> bool {
    !n.is_empty() && n.len() <= 64 && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

#[derive(Clone, Debug, PartialEq)]
pub enum When {
    /// Every `ms` milliseconds, counted from the Unix epoch.
    Every {
        ms: i64,
    },
    Calendar(Calendar),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Calendar {
    /// Times of day, as minutes after midnight, sorted.
    pub times: Vec<u32>,
    /// Weekdays allowed, Monday = bit 0. All bits: any day.
    pub weekdays: u8,
    /// Days of the month allowed, bit d for day d (1..31). 0 = any.
    pub monthdays: u32,
    /// Months allowed, bit m for month m (1..12). 0 = any.
    pub months: u16,
    /// Cron's rule: when both day fields are restricted, a day matching either runs.
    pub either_day: bool,
    pub zone: Tz,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Schedule {
    pub when: When,
    /// The schedule as written, normalized (single spaces, lower-case words).
    pub text: String,
}

const ALL_WEEKDAYS: u8 = 0b111_1111;
const DAYS: [&str; 7] = ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"];

fn zone(s: &str) -> Result<Tz, String> {
    Tz::from_str_insensitive(s).map_err(|_| format!("unknown time zone '{s}': use a zone name such as UTC, America/New_York or Europe/Berlin"))
}

fn clock(s: &str) -> Result<u32, String> {
    let bad = || format!("'{s}' is not a time of day: write it as HH:MM, from 00:00 to 23:59");
    let (h, m) = s.split_once(':').ok_or_else(bad)?;
    if h.is_empty() || h.len() > 2 || m.len() != 2 {
        return Err(bad());
    }
    let h: u32 = h.parse().map_err(|_| bad())?;
    let m: u32 = m.parse().map_err(|_| bad())?;
    if h > 23 || m > 59 {
        return Err(bad());
    }
    Ok(h * 60 + m)
}

fn day(s: &str) -> Option<u8> {
    let s = s.trim_end_matches('s');
    DAYS.iter().position(|d| *d == s || d[..3] == *s).map(|i| 1 << i)
}

/// `at 09:00, 17:30 Europe/Berlin` (the words after `at`) -> times and zone.
fn times_and_zone(words: &[&str]) -> Result<(Vec<u32>, Tz), String> {
    if words.is_empty() {
        return Err("say when: `at HH:MM <time zone>`".into());
    }
    let (zone_word, times) = words.split_last().unwrap();
    if zone_word.contains(':') && !zone_word.contains('/') {
        return Err("add a time zone after the time, such as `at 03:00 UTC` or `at 03:00 America/New_York`".into());
    }
    let tz = zone(zone_word)?;
    let mut out = vec![];
    for t in times.iter().flat_map(|w| w.split(',')).filter(|w| !w.is_empty() && *w != "and") {
        out.push(clock(t)?);
    }
    if out.is_empty() {
        return Err("say when: `at HH:MM <time zone>`".into());
    }
    out.sort();
    out.dedup();
    Ok((out, tz))
}

fn cal(times: Vec<u32>, zone: Tz) -> Calendar {
    Calendar { times, weekdays: ALL_WEEKDAYS, monthdays: 0, months: 0, either_day: false, zone }
}

/// One cron field: `*`, `5`, `1-5`, `*/15`, `0,30`, `1-10/2`. Bits for the values allowed.
fn cron_field(s: &str, lo: u32, hi: u32, what: &str) -> Result<u64, String> {
    let bad = || format!("cron {what} field '{s}' is not valid: use *, a number from {lo} to {hi}, a range a-b, a list a,b or a step */n");
    let mut bits = 0u64;
    for part in s.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, st)) => (r, st.parse::<u32>().map_err(|_| bad())?),
            None => (part, 1),
        };
        if step == 0 {
            return Err(bad());
        }
        let (a, b) = if range == "*" {
            (lo, hi)
        } else if let Some((a, b)) = range.split_once('-') {
            (a.parse().map_err(|_| bad())?, b.parse().map_err(|_| bad())?)
        } else {
            let v: u32 = range.parse().map_err(|_| bad())?;
            (v, if part.contains('/') { hi } else { v })
        };
        if a < lo || b > hi || a > b {
            return Err(bad());
        }
        let mut v = a;
        while v <= b {
            bits |= 1 << v;
            v += step;
        }
    }
    Ok(bits)
}

/// Read a schedule written in plain words (or `cron ...`).
pub fn parse(text: &str) -> Result<Schedule, String> {
    // Words are lower-cased, except a time zone at the end, which is written as the zone database names it.
    let raw: Vec<&str> = text.split_whitespace().collect();
    let last = raw.len().saturating_sub(1);
    let norm: Vec<String> = raw
        .iter()
        .enumerate()
        .map(|(i, w)| match Tz::from_str_insensitive(w) {
            Ok(z) if i == last && i > 0 => z.name().to_string(),
            _ => w.to_lowercase(),
        })
        .collect();
    let words: Vec<&str> = norm.iter().map(|s| s.as_str()).collect();
    let text = norm.join(" ");
    let when = match words.as_slice() {
        [] => return Err("the schedule is empty: say when, such as `every 5 minutes` or `daily at 03:00 UTC`".into()),
        ["every", unit] => every(1, unit)?,
        ["every", n, unit] => {
            let n: i64 = n.parse().map_err(|_| format!("'{n}' is not a whole number"))?;
            every(n, unit)?
        }
        ["daily", "at", rest @ ..] => {
            let (t, z) = times_and_zone(rest)?;
            When::Calendar(cal(t, z))
        }
        [w @ ("weekdays" | "weekends"), "at", rest @ ..] => {
            let (t, z) = times_and_zone(rest)?;
            let mut c = cal(t, z);
            c.weekdays = if *w == "weekdays" { 0b001_1111 } else { 0b110_0000 };
            When::Calendar(c)
        }
        ["weekly", "on", rest @ ..] => {
            let at = rest.iter().position(|w| *w == "at").ok_or("say when: `weekly on monday at 09:00 <time zone>`")?;
            let mut mask = 0u8;
            for d in rest[..at].iter().flat_map(|w| w.split(',')).filter(|w| !w.is_empty() && *w != "and") {
                mask |= day(d).ok_or_else(|| format!("'{d}' is not a day of the week"))?;
            }
            if mask == 0 {
                return Err("name the days: `weekly on monday, thursday at 09:00 <time zone>`".into());
            }
            let (t, z) = times_and_zone(&rest[at + 1..])?;
            let mut c = cal(t, z);
            c.weekdays = mask;
            When::Calendar(c)
        }
        ["monthly", "on", "day", d, "at", rest @ ..] => {
            let d: u32 = d.parse().ok().filter(|d| (1..=31).contains(d)).ok_or_else(|| format!("'{d}' is not a day of the month (1 to 31)"))?;
            let (t, z) = times_and_zone(rest)?;
            let mut c = cal(t, z);
            c.monthdays = 1 << d;
            When::Calendar(c)
        }
        ["cron", m, h, dom, mon, dow, z] => {
            let mins = cron_field(m, 0, 59, "minute")?;
            let hours = cron_field(h, 0, 23, "hour")?;
            let doms = cron_field(dom, 1, 31, "day of month")?;
            let months = cron_field(mon, 1, 12, "month")?;
            // Cron counts Sunday as 0 (and 7); here Monday is bit 0.
            let dows = cron_field(dow, 0, 7, "weekday")?;
            let mut wd = 0u8;
            for i in 0..=7u32 {
                if dows & (1 << i) != 0 {
                    wd |= 1 << ((i + 6) % 7);
                }
            }
            let mut times = vec![];
            for hh in 0..24u32 {
                for mm in 0..60u32 {
                    if hours & (1 << hh) != 0 && mins & (1 << mm) != 0 {
                        times.push(hh * 60 + mm);
                    }
                }
            }
            let dom_any = *dom == "*";
            let dow_any = *dow == "*";
            When::Calendar(Calendar {
                times,
                weekdays: if dow_any { ALL_WEEKDAYS } else { wd },
                monthdays: if dom_any { 0 } else { doms as u32 },
                months: if *mon == "*" { 0 } else { months as u16 },
                either_day: !dom_any && !dow_any,
                zone: zone(z)?,
            })
        }
        ["cron", ..] => return Err("a cron schedule has five fields and a time zone: `cron 0 3 * * 1-5 America/New_York`".into()),
        _ => {
            return Err(format!(
                "'{text}' is not a schedule. Write `every 5 minutes`, `every hour`, `daily at 03:00 <time zone>`, `weekdays at 09:30 <time zone>`, `weekly on monday at 08:00 <time zone>`, `monthly on day 1 at 00:00 <time zone>`, or `cron <minute> <hour> <day> <month> <weekday> <time zone>`"
            ));
        }
    };
    Ok(Schedule { when, text })
}

fn every(n: i64, unit: &str) -> Result<When, String> {
    let ms = match unit.trim_end_matches('s') {
        "minute" => 60_000,
        "hour" => 3_600_000,
        "day" => return Err("for a daily schedule, say the time and zone: `daily at 03:00 UTC`".into()),
        "second" => return Err("schedules run at most once a minute: use `every minute`".into()),
        other => return Err(format!("'{other}' is not a unit: use minutes or hours")),
    };
    if n < 1 || n.saturating_mul(ms) > 7 * 24 * 3_600_000 {
        return Err("the interval must be between 1 minute and 7 days; for longer, use `weekly on ...` or `monthly on day ...`".into());
    }
    Ok(When::Every { ms: n * ms })
}

impl Calendar {
    fn day_ok(&self, d: NaiveDate) -> bool {
        if self.months != 0 && self.months & (1 << d.month()) == 0 {
            return false;
        }
        let wd = self.weekdays & (1 << d.weekday().num_days_from_monday()) != 0;
        let md = self.monthdays == 0 || self.monthdays & (1 << d.day()) != 0;
        if self.either_day { wd || md } else { wd && md }
    }

    /// The instant a local time of day happens on `d`: the next minute that exists in a
    /// spring-forward gap, the first of two in a fall-back overlap.
    fn instant(&self, d: NaiveDate, minute: u32) -> Option<i64> {
        let mut t = d.and_time(NaiveTime::from_hms_opt(minute / 60, minute % 60, 0)?);
        for _ in 0..240 {
            match self.zone.from_local_datetime(&t) {
                LocalResult::Single(x) => return Some(x.timestamp_millis()),
                LocalResult::Ambiguous(a, _) => return Some(a.timestamp_millis()),
                LocalResult::None => t += Duration::minutes(1),
            }
        }
        None
    }
}

impl Schedule {
    /// The first planned run strictly after `after_ms`.
    pub fn next_after(&self, after_ms: i64) -> Option<i64> {
        match &self.when {
            When::Every { ms } => Some((after_ms.div_euclid(*ms) + 1) * ms),
            When::Calendar(c) => {
                let start = c.zone.timestamp_millis_opt(after_ms).single()?.date_naive().pred_opt()?;
                let mut d = start;
                // Long enough for 31 February-style days to be skipped and leap days found.
                for _ in 0..(366 * 8) {
                    if c.day_ok(d) {
                        for &m in &c.times {
                            if let Some(t) = c.instant(d, m)
                                && t > after_ms
                            {
                                return Some(t);
                            }
                        }
                    }
                    d = d.succ_opt()?;
                }
                None
            }
        }
    }

    /// The latest planned run at or before `now_ms` and strictly after `since_ms`, if any.
    /// Walks forward from `since_ms`; `cap` bounds the walk (missed runs of a frequent schedule).
    pub fn latest_due(&self, since_ms: i64, now_ms: i64) -> Option<i64> {
        if let When::Every { ms } = &self.when {
            let t = now_ms.div_euclid(*ms) * ms;
            return (t > since_ms).then_some(t);
        }
        let mut last = None;
        let mut t = since_ms;
        for _ in 0..100_000 {
            match self.next_after(t) {
                Some(n) if n <= now_ms => {
                    last = Some(n);
                    t = n;
                }
                _ => break,
            }
        }
        last
    }

    /// The next `n` planned runs after `after_ms`.
    pub fn upcoming(&self, after_ms: i64, n: usize) -> Vec<i64> {
        let mut out = vec![];
        let mut t = after_ms;
        while out.len() < n {
            match self.next_after(t) {
                Some(x) => {
                    out.push(x);
                    t = x;
                }
                None => break,
            }
        }
        out
    }

    /// A planned time in the schedule's own zone (UTC for intervals): `2026-12-20 03:00 America/New_York`.
    pub fn local(&self, ms: i64) -> String {
        let tz = match &self.when {
            When::Calendar(c) => c.zone,
            When::Every { .. } => chrono_tz::UTC,
        };
        match tz.timestamp_millis_opt(ms).single() {
            Some(t) => format!("{:04}-{:02}-{:02} {:02}:{:02} {}", t.year(), t.month(), t.day(), t.hour(), t.minute(), tz.name()),
            None => ms.to_string(),
        }
    }
}

/// What a schedule's function may take: nothing, or the planned time of the run (Int, ms since 1970).
pub fn signature_problem(key: &str, params: &[String]) -> Option<String> {
    let ok = params.is_empty() || (params.len() == 1 && params[0] == "Int");
    (!ok).then(|| {
        let name = split_key(key).map(|(n, _)| n).unwrap_or(key);
        let takes = params.join(", ");
        format!("schedule {name} needs a function that takes nothing, or one Int (the planned time of the run, in ms since 1970); this one takes {takes}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(tz: Tz, y: i32, mo: u32, d: u32, h: u32, mi: u32) -> i64 {
        tz.with_ymd_and_hms(y, mo, d, h, mi, 0).earliest().unwrap().timestamp_millis()
    }

    #[test]
    fn intervals_count_from_the_epoch() {
        let s = parse("every 5 Minutes").unwrap();
        assert_eq!(s.text, "every 5 minutes");
        assert_eq!(s.next_after(0), Some(300_000));
        assert_eq!(s.next_after(299_999), Some(300_000));
        assert_eq!(s.next_after(300_000), Some(600_000));
        assert_eq!(parse("every hour").unwrap().next_after(1), Some(3_600_000));
        assert!(parse("every 30 seconds").is_err());
        assert!(parse("every 0 minutes").is_err());
    }

    #[test]
    fn daily_in_a_zone_across_daylight_saving() {
        let ny: Tz = "America/New_York".parse().unwrap();
        let s = parse("daily at 03:00 America/New_York").unwrap();
        let a = s.next_after(ms(ny, 2026, 3, 7, 12, 0)).unwrap();
        assert_eq!(a, ms(ny, 2026, 3, 8, 3, 0));
        // 02:30 does not exist on 8 March 2026 in New York: it runs at 03:00, the next minute that does.
        let gap = parse("daily at 02:30 America/New_York").unwrap();
        assert_eq!(gap.next_after(ms(ny, 2026, 3, 7, 12, 0)), Some(ms(ny, 2026, 3, 8, 3, 0)));
        // 01:30 happens twice on 1 November 2026: it runs once, the first time.
        let twice = parse("daily at 01:30 America/New_York").unwrap();
        let first = twice.next_after(ms(ny, 2026, 10, 31, 12, 0)).unwrap();
        let next = twice.next_after(first).unwrap();
        assert_eq!(next - first, 25 * 3_600_000);
        assert!(parse("daily at 03:00").is_err());
        assert!(parse("daily at 3pm UTC").is_err());
        assert!(parse("daily at 03:00 Mars/Olympus").is_err());
    }

    #[test]
    fn weekdays_weekly_monthly_and_cron() {
        let utc = chrono_tz::UTC;
        // 19 December 2026 is a Saturday.
        let sat = ms(utc, 2026, 12, 19, 12, 0);
        assert_eq!(parse("weekdays at 09:30 UTC").unwrap().next_after(sat), Some(ms(utc, 2026, 12, 21, 9, 30)));
        assert_eq!(parse("weekends at 09:30 UTC").unwrap().next_after(sat), Some(ms(utc, 2026, 12, 20, 9, 30)));
        let w = parse("weekly on monday, Thursday at 08:00 Asia/Tokyo").unwrap();
        assert_eq!(w.text, "weekly on monday, thursday at 08:00 Asia/Tokyo");
        assert_eq!(w.upcoming(sat, 2).len(), 2);
        let m = parse("monthly on day 31 at 00:00 UTC").unwrap();
        // February has no 31st: the next run after 31 January is 31 March.
        assert_eq!(m.next_after(ms(utc, 2027, 1, 31, 0, 0)), Some(ms(utc, 2027, 3, 31, 0, 0)));
        let c = parse("cron */15 9-10 * * 1-5 UTC").unwrap();
        assert_eq!(c.next_after(sat), Some(ms(utc, 2026, 12, 21, 9, 0)));
        assert_eq!(c.next_after(ms(utc, 2026, 12, 21, 9, 0)), Some(ms(utc, 2026, 12, 21, 9, 15)));
        let two = parse("daily at 17:30, 09:00 Europe/Berlin").unwrap();
        assert_eq!(two.upcoming(sat, 2).len(), 2);
        assert!(parse("cron 0 3 * * UTC").is_err());
        assert!(parse("cron 61 3 * * * UTC").is_err());
    }

    #[test]
    fn latest_due_runs_only_the_last_missed() {
        let s = parse("every 5 minutes").unwrap();
        assert_eq!(s.latest_due(0, 1_000_000), Some(900_000));
        assert_eq!(s.latest_due(900_000, 1_000_000), None);
        let d = parse("daily at 03:00 UTC").unwrap();
        let utc = chrono_tz::UTC;
        assert_eq!(d.latest_due(ms(utc, 2026, 12, 1, 0, 0), ms(utc, 2026, 12, 19, 12, 0)), Some(ms(utc, 2026, 12, 19, 3, 0)));
    }

    #[test]
    fn keys() {
        let s = parse("daily at 03:00 UTC").unwrap();
        let k = key_of("nightly", &s);
        assert_eq!(k, "SCHEDULE nightly daily at 03:00 UTC");
        assert!(is_schedule_key(&k));
        assert_eq!(split_key(&k), Some(("nightly", "daily at 03:00 UTC")));
        assert!(signature_problem(&k, &[]).is_none());
        assert!(signature_problem(&k, &["Int".into()]).is_none());
        assert!(signature_problem(&k, &["Text".into()]).is_some());
    }
}
