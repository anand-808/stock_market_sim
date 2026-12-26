//! Market session clock: local time, trading days, time to expiry, capture grid (clock.py).
//!
//! Times are `Dt` = `DateTime<FixedOffset>`. Python code that accepts naive datetimes maps to
//! [`localize_naive`]; aware ones to [`localize`].

use crate::config::Settings;
use chrono::{DateTime, Datelike, Duration, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Timelike, Utc};
use std::collections::BTreeSet;

pub type Dt = DateTime<FixedOffset>;
pub type Holidays = BTreeSet<NaiveDate>;

pub fn market_zone(cfg: &Settings) -> FixedOffset {
    FixedOffset::east_opt(cfg.utc_shift_minutes * 60).expect("valid offset")
}

pub fn now_local(cfg: &Settings) -> Dt {
    Utc::now().with_timezone(&market_zone(cfg))
}

/// Attach the market zone to a naive datetime.
pub fn localize_naive(dt: NaiveDateTime, cfg: &Settings) -> Dt {
    market_zone(cfg).from_local_datetime(&dt).single().expect("fixed offset")
}

/// Convert an aware datetime to the market zone.
pub fn localize(dt: Dt, cfg: &Settings) -> Dt {
    dt.with_timezone(&market_zone(cfg))
}

/// `datetime.combine(day, t, zone)`.
pub fn combine(day: NaiveDate, t: NaiveTime, cfg: &Settings) -> Dt {
    localize_naive(day.and_time(t), cfg)
}

/// The day's hours: a special session's own (`calendar`), else the settings'.
pub fn session_bounds(day: NaiveDate, cfg: &Settings) -> (Dt, Dt) {
    let (open, close) = crate::calendar::hours(day).unwrap_or((cfg.market_open, cfg.market_close));
    (combine(day, open, cfg), combine(day, close, cfg))
}

/// Since this day index and stock options trade a quarter of an hour past the 15:30 close of the desk's orders (SEBI's
/// circular of 15 Oct 2026; the index options that expire that day still stop at 15:30).
pub const LATE_PRICES_FROM: NaiveDate = NaiveDate::from_ymd_opt(2026, 12, 7).expect("a day");
const LATE_PRICES_TO: NaiveTime = NaiveTime::from_hms_opt(15, 45, 0).expect("a time");

/// When the option prices of a day stop moving. Orders, the algos and the simulator's stops and targets end at the close
/// ([`session_bounds`]), which is the user's choice of 27 Dec 2026: only prices go on after it.
pub fn prices_end(day: NaiveDate, cfg: &Settings) -> Dt {
    let close = session_bounds(day, cfg).1;
    if day < LATE_PRICES_FROM || crate::calendar::short_session(day) || close.time() >= LATE_PRICES_TO {
        return close;
    }
    combine(day, LATE_PRICES_TO, cfg)
}

/// Whether option prices move now: the session, and the quarter of an hour after its close.
pub fn prices_moving(dt: &Dt, cfg: &Settings, holidays: &Holidays) -> bool {
    in_session(dt, cfg, holidays) || after_orders(dt, cfg, holidays)
}

/// The quarter of an hour in which prices still move and nothing is opened or closed any more.
pub fn after_orders(dt: &Dt, cfg: &Settings, holidays: &Holidays) -> bool {
    let dt = localize(*dt, cfg);
    let day = dt.date_naive();
    crate::calendar::is_session_day(day, holidays) && session_bounds(day, cfg).1 < dt && dt <= prices_end(day, cfg)
}

/// Whether the desk's orders have ended while prices went on after them, until the next session opens. A stop crossed in
/// that quarter of an hour must not close a trade on the frozen price of 15:45 either: it is looked at again at the open.
pub fn orders_ended(dt: &Dt, cfg: &Settings, holidays: &Holidays) -> bool {
    let dt = localize(*dt, cfg);
    if in_session(&dt, cfg, holidays) {
        return false;
    }
    let mut day = dt.date_naive();
    if !crate::calendar::is_session_day(day, holidays) || dt < session_bounds(day, cfg).0 {
        day = previous_operating_day(day, holidays);
    }
    prices_end(day, cfg) > session_bounds(day, cfg).1
}

/// What an option that expired on `day` settled at: since 7 Dec 2026 the average of the last half hour (15:00 to 15:30),
/// before that the close. `closes` are the underlying's one-minute closes of that day with the minute each began, oldest
/// first. The exchange weighs its average by volume and an index has none, so this can be a few points off.
pub fn settled_at(day: NaiveDate, closes: impl IntoIterator<Item = (NaiveTime, f64)>) -> Option<f64> {
    let (from, to) = (NaiveTime::from_hms_opt(15, 0, 0)?, NaiveTime::from_hms_opt(15, 30, 0)?);
    let (mut last, mut sum, mut n) = (None, 0.0, 0);
    for (t, c) in closes.into_iter().filter(|x| x.1.is_finite()) {
        last = Some(c);
        if t >= from && t < to {
            sum += c;
            n += 1;
        }
    }
    if day >= LATE_PRICES_FROM && n > 0 { Some(sum / n as f64) } else { last }
}

pub fn day_bounds(day: NaiveDate, cfg: &Settings) -> (Dt, Dt) {
    let start = combine(day, NaiveTime::MIN, cfg);
    (start, start + Duration::days(1))
}

/// Python's `date.weekday()` (Monday 0).
pub fn weekday(day: NaiveDate) -> u32 {
    day.weekday().num_days_from_monday()
}

/// An ordinary trading day. The market calendar decides where it knows the day (`calendar`: a listed holiday, a full
/// special session on a weekend, and false for a short one such as Muhurat); else weekdays that are not in `holidays`.
pub fn is_operating_day(day: NaiveDate, holidays: &Holidays) -> bool {
    crate::calendar::operating(day).unwrap_or_else(|| weekday(day) < 5 && !holidays.contains(&day))
}

pub fn next_operating_day(day: NaiveDate, holidays: &Holidays) -> NaiveDate {
    let mut nxt = day + Duration::days(1);
    while !is_operating_day(nxt, holidays) {
        nxt += Duration::days(1);
    }
    nxt
}

pub fn previous_operating_day(day: NaiveDate, holidays: &Holidays) -> NaiveDate {
    let mut prev = day - Duration::days(1);
    while !is_operating_day(prev, holidays) {
        prev -= Duration::days(1);
    }
    prev
}

/// 1 on the entry session's day, 2 on the next operating day, and so on.
pub fn session_index(start: &Dt, now: &Dt, holidays: &Holidays) -> i64 {
    if now.date_naive() <= start.date_naive() {
        return 1;
    }
    1 + trading_days(start.date_naive() + Duration::days(1), now.date_naive(), holidays).len() as i64
}

pub fn trading_days(start: NaiveDate, end: NaiveDate, holidays: &Holidays) -> Vec<NaiveDate> {
    let mut out = vec![];
    let mut day = start;
    while day <= end {
        if is_operating_day(day, holidays) {
            out.push(day);
        }
        day += Duration::days(1);
    }
    out
}

/// The `count` trading days ending at `end` (inclusive), oldest first.
pub fn previous_trading_days(end: NaiveDate, count: usize, holidays: &Holidays) -> Vec<NaiveDate> {
    let mut out = vec![];
    let mut day = end;
    while out.len() < count {
        if is_operating_day(day, holidays) {
            out.push(day);
        }
        day -= Duration::days(1);
    }
    out.reverse();
    out
}

pub fn in_session(dt: &Dt, cfg: &Settings, holidays: &Holidays) -> bool {
    let dt = localize(*dt, cfg);
    if !crate::calendar::is_session_day(dt.date_naive(), holidays) {
        return false;
    }
    let (o, c) = session_bounds(dt.date_naive(), cfg);
    o <= dt && dt <= c
}

/// Seconds between two datetimes as a float (Python's `timedelta.total_seconds()`).
pub fn seconds_between(later: &Dt, earlier: &Dt) -> f64 {
    let d = *later - *earlier;
    d.num_seconds() as f64 + (d.subsec_nanos() as f64) / 1e9
}

/// Python `timedelta.total_seconds()` for a chrono Duration.
pub fn total_seconds(d: Duration) -> f64 {
    let micros = d.num_microseconds().unwrap_or(i64::MAX);
    micros as f64 / 1e6
}

/// Year fraction from `now` to the market close on the expiry date (zero once passed).
pub fn tau_years(now: &Dt, expiry: NaiveDate, cfg: &Settings) -> f64 {
    let close = session_bounds(expiry, cfg).1;
    let seconds = total_seconds(close - localize(*now, cfg));
    seconds.max(0.0) / (cfg.year_days * 86400.0)
}

/// Scheduled intraday snapshot times for one session.
pub fn capture_grid(day: NaiveDate, cfg: &Settings) -> Vec<Dt> {
    let (o, c) = session_bounds(day, cfg);
    let step = Duration::minutes(cfg.capture_interval_minutes);
    let mut out = vec![];
    let mut slot = o;
    while slot <= c {
        out.push(slot);
        slot += step;
    }
    out
}

/// Start of the capture slot that contains `now`.
pub fn slot_start(now: &Dt, open_dt: &Dt, interval_minutes: i64) -> Dt {
    let width = (interval_minutes * 60) as f64;
    let elapsed = total_seconds(*now - *open_dt).max(0.0);
    *open_dt + Duration::seconds(((elapsed / width).floor() * width) as i64)
}

// --------------------------------------------------------------------------------------------
// Python-compatible text forms of dates and times
// --------------------------------------------------------------------------------------------

/// `date.isoformat()`.
pub fn date_iso(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

fn offset_text(off: &FixedOffset) -> String {
    let secs = off.local_minus_utc();
    let sign = if secs < 0 { '-' } else { '+' };
    let a = secs.abs();
    let (h, m, s) = (a / 3600, (a % 3600) / 60, a % 60);
    if s != 0 {
        format!("{sign}{h:02}:{m:02}:{s:02}")
    } else {
        format!("{sign}{h:02}:{m:02}")
    }
}

/// `datetime.isoformat()` for an aware datetime: `2026-12-12T09:15:00+05:30`, microseconds when not zero.
pub fn dt_iso(dt: &Dt) -> String {
    format!("{}{}", naive_iso(&dt.naive_local()), offset_text(dt.offset()))
}

/// `datetime.isoformat()` for a naive datetime.
pub fn naive_iso(dt: &NaiveDateTime) -> String {
    let micros = dt.nanosecond() / 1000;
    if micros != 0 {
        format!("{}.{:06}", dt.format("%Y-%m-%dT%H:%M:%S"), micros)
    } else {
        dt.format("%Y-%m-%dT%H:%M:%S").to_string()
    }
}

/// `datetime.isoformat(timespec="seconds")`.
pub fn dt_iso_seconds(dt: &Dt) -> String {
    format!("{}{}", dt.naive_local().format("%Y-%m-%dT%H:%M:%S"), offset_text(dt.offset()))
}

/// `time.isoformat()` (`09:15:00`).
pub fn time_iso(t: NaiveTime) -> String {
    let micros = t.nanosecond() / 1000;
    if micros != 0 {
        format!("{}.{:06}", t.format("%H:%M:%S"), micros)
    } else {
        t.format("%H:%M:%S").to_string()
    }
}

/// `strftime("%H:%M")`.
pub fn hhmm(dt: &Dt) -> String {
    dt.format("%H:%M").to_string()
}

/// `date.fromisoformat(text[:10])`.
pub fn parse_date(text: &str) -> Option<NaiveDate> {
    let t = text.trim();
    let t = if t.len() >= 10 { &t[..10] } else { t };
    NaiveDate::parse_from_str(t, "%Y-%m-%d").ok()
}

/// `datetime.fromisoformat(text)`; naive results are attached to the market zone.
pub fn parse_dt(text: &str, cfg: &Settings) -> Option<Dt> {
    let t = text.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(t) {
        return Some(dt);
    }
    for fmt in ["%Y-%m-%dT%H:%M:%S%.f%:z", "%Y-%m-%d %H:%M:%S%.f%:z", "%Y-%m-%dT%H:%M%:z", "%Y-%m-%d %H:%M%:z"] {
        if let Ok(dt) = DateTime::parse_from_str(t, fmt) {
            return Some(dt);
        }
    }
    parse_naive(t).map(|n| localize_naive(n, cfg))
}

/// `datetime.fromisoformat(text)` for a naive datetime (or a bare date at midnight).
pub fn parse_naive(text: &str) -> Option<NaiveDateTime> {
    let t = text.trim();
    for fmt in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M"] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(t, fmt) {
            return Some(dt);
        }
    }
    NaiveDate::parse_from_str(t, "%Y-%m-%d").ok().map(|d| d.and_time(NaiveTime::MIN))
}

/// `time.fromisoformat` / "HH:MM".
pub fn parse_time(text: &str) -> Option<NaiveTime> {
    let t = text.trim();
    for fmt in ["%H:%M:%S%.f", "%H:%M:%S", "%H:%M"] {
        if let Ok(x) = NaiveTime::parse_from_str(t, fmt) {
            return Some(x);
        }
    }
    None
}

/// `datetime.timestamp()`.
pub fn timestamp(dt: &Dt) -> f64 {
    dt.timestamp() as f64 + dt.timestamp_subsec_micros() as f64 / 1e6
}

/// `datetime.fromtimestamp(ts, zone)`.
pub fn from_timestamp(ts: f64, cfg: &Settings) -> Dt {
    let secs = ts.floor();
    let micros = ((ts - secs) * 1e6).round() as i64;
    let utc = DateTime::<Utc>::from_timestamp(secs as i64, 0).unwrap() + Duration::microseconds(micros);
    utc.with_timezone(&market_zone(cfg))
}

/// Unix wall clock in seconds (`time.time()`).
pub fn wall_time() -> f64 {
    let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    d.as_secs_f64()
}

/// A monotonic clock in seconds (`time.monotonic()`).
pub fn monotonic() -> f64 {
    use once_cell::sync::Lazy;
    static START: Lazy<std::time::Instant> = Lazy::new(std::time::Instant::now);
    START.elapsed().as_secs_f64() + 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_forms() {
        let cfg = Settings::default();
        let dt = combine(NaiveDate::from_ymd_opt(2026, 12, 11).unwrap(), cfg.market_open, &cfg);
        assert_eq!(dt_iso(&dt), "2026-12-11T09:15:00+05:30");
        assert_eq!(parse_dt("2026-12-11T09:15:00+05:30", &cfg), Some(dt));
        assert_eq!(parse_dt("2026-12-11T09:15:00", &cfg), Some(dt));
        let t = tau_years(&dt, NaiveDate::from_ymd_opt(2026, 12, 15).unwrap(), &cfg);
        let py = (4.0 * 86400.0 + 6.25 * 3600.0) / (365.0 * 86400.0);
        assert!((t - py).abs() < 1e-15);
    }

    #[test]
    fn orders_end_at_1530_and_prices_at_1545() {
        let (cfg, h) = (Settings::default(), Holidays::new());
        let at = |d: u32, hh: u32, mm: u32| combine(NaiveDate::from_ymd_opt(2026, 12, d).unwrap(), NaiveTime::from_hms_opt(hh, mm, 0).unwrap(), &cfg);
        // (moment, orders, prices, the quarter of an hour after the orders, stops wait)
        for (t, orders, prices, after, wait) in [
            (at(28, 9, 14), false, false, false, true),
            (at(28, 9, 15), true, true, false, false),
            (at(28, 15, 30), true, true, false, false),
            (at(28, 15, 31), false, true, true, true),
            (at(28, 15, 45), false, true, true, true),
            (at(28, 15, 46), false, false, false, true),
            (at(27, 11, 0), false, false, false, true),   // a Sunday: Friday's prices went on to 15:45
            (at(4, 15, 40), false, false, false, false),  // before 7 Dec both ended at 15:30
            (at(5, 11, 0), false, false, false, false),
            (at(7, 15, 40), false, true, true, true),
        ] {
            let got = (in_session(&t, &cfg, &h), prices_moving(&t, &cfg, &h), after_orders(&t, &cfg, &h), orders_ended(&t, &cfg, &h));
            assert_eq!(got, (orders, prices, after, wait), "{t}");
        }
    }

    #[test]
    fn an_expired_option_settles_at_the_last_half_hours_average() {
        let t = |h: u32, m: u32| NaiveTime::from_hms_opt(h, m, 0).unwrap();
        let day = |d: u32| NaiveDate::from_ymd_opt(2026, 12, d).unwrap();
        let bars = || (0..375).map(|k| (t(9, 15) + Duration::minutes(k), if k < 345 { 100.0 } else { 200.0 + k as f64 - 345.0 }));
        assert_eq!(settled_at(day(29), bars()), Some(214.5)); // 200 .. 229
        assert_eq!(settled_at(day(1), bars()), Some(229.0)); // the close, as it was
        assert_eq!(settled_at(day(29), [(t(14, 0), 90.0)]), Some(90.0)); // nothing in the last half hour: the last price
        assert_eq!(settled_at(day(29), []), None);
    }
}
