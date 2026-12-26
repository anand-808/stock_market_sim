//! Time the desk had no prices: a token entered late, the feed or a whole server down.
//!
//! Each part that watches open trades leaves a mark in its database whenever it has looked at them on live prices
//! ([`mark`]). When the next look comes and [`LEAST_MINUTES`] or more of trading lie between the two, there was a gap.
//! The part then goes through the minutes it did not see ([`worth`], [`first_crossing`]), closes what should have been
//! closed at the prices of now, and saves what it found ([`save`]). The main desk gathers the reports of every part and
//! tells about them once.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, NaiveDate};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use crate::clock::{localize, market_zone, Dt, Holidays};
use crate::config::Settings;

/// Minutes of trading without prices that count as a gap. Less is a slow minute or a restart.
pub const LEAST_MINUTES: i64 = 5;
/// How old an option's last candle may be to stand for its price.
pub const CARRY_MINUTES: i64 = 5;
/// Silence of the desk longer than this is the desk being off.
const ALIVE_SECONDS: i64 = 180;
/// Reports are kept this long.
const KEEP_DAYS: i64 = 120;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS gap_marks (key TEXT PRIMARY KEY, ts INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS gap_reports (id INTEGER PRIMARY KEY AUTOINCREMENT, part TEXT NOT NULL, from_ts INTEGER NOT NULL,
  to_ts INTEGER NOT NULL, body TEXT NOT NULL);
";

/// What options on this instrument that expired on `day` settled at ([`crate::clock::settled_at`]); None without the end
/// of its day.
pub fn settled(m: &Minutes, day: NaiveDate, cfg: &Settings) -> Option<f64> {
    let close = crate::clock::session_bounds(day, cfg).1.timestamp();
    let zone = market_zone(cfg);
    let at = |ts: &i64| DateTime::from_timestamp(*ts, 0).map(|t| t.with_timezone(&zone).time());
    crate::clock::settled_at(day, m.range(close - 1800..close).filter_map(|(t, c)| Some((at(t)?, c.close))))
}

/// This part has just looked at its trades on live prices.
pub fn mark(conn: &Connection, key: &str, ts: i64) -> rusqlite::Result<()> {
    conn.execute_batch(SCHEMA)?;
    conn.execute("INSERT OR REPLACE INTO gap_marks (key, ts) VALUES (?, ?)", params![key, ts])?;
    Ok(())
}

pub fn marked(conn: &Connection, key: &str) -> rusqlite::Result<Option<i64>> {
    conn.execute_batch(SCHEMA)?;
    conn.query_row("SELECT ts FROM gap_marks WHERE key = ?", [key], |r| r.get(0)).optional()
}

/// A stretch without prices, up to now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Gap {
    pub from: Dt,
    pub to: Dt,
    /// minutes of trading in it
    pub minutes: i64,
}

impl Gap {
    /// The gap since `last` when there was one.
    pub fn since(last: Option<i64>, now: &Dt, cfg: &Settings, holidays: &Holidays) -> Option<Gap> {
        let from = DateTime::from_timestamp(last?, 0)?.with_timezone(&market_zone(cfg));
        let now = localize(*now, cfg);
        let minutes = crate::calendar::session_minutes(&from, &now, cfg, holidays);
        // a look a minute: the minute after the last one is not missing
        (minutes > LEAST_MINUTES).then_some(Gap { from, to: now, minutes: minutes - 1 })
    }

    /// The session days it touches, up to today.
    pub fn days(&self, holidays: &Holidays) -> Vec<NaiveDate> {
        let (mut d, last) = (self.from.date_naive(), self.to.date_naive());
        let mut out = vec![];
        while d <= last {
            if crate::calendar::is_session_day(d, holidays) {
                out.push(d);
            }
            d += Duration::days(1);
        }
        out
    }

    /// "10:02 to 12:01", with the days when they differ.
    pub fn text(&self) -> String {
        span(self.from, self.to)
    }
}

/// "10:02 to 12:01", or "24 Dec 14:10 to 28 Dec 09:16".
pub fn span(from: Dt, to: Dt) -> String {
    if from.date_naive() == to.date_naive() {
        format!("{} to {}", from.format("%H:%M"), to.format("%H:%M"))
    } else {
        format!("{} to {}", from.format("%-d %b %H:%M"), to.format("%-d %b %H:%M"))
    }
}

/// "10:42", or "24 Dec 14:10" on another day than `now`.
pub fn when(ts: i64, now: &Dt) -> String {
    let t = DateTime::from_timestamp(ts, 0).unwrap_or_default().with_timezone(&now.timezone());
    if t.date_naive() == now.date_naive() { t.format("%H:%M").to_string() } else { t.format("%-d %b %H:%M").to_string() }
}

// ---- what a position was worth, minute by minute

/// One minute of a contract: high, low and last price.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Candle {
    pub high: f64,
    pub low: f64,
    pub close: f64,
}

/// A contract's minutes by the epoch second they began.
pub type Minutes = BTreeMap<i64, Candle>;

/// A leg as the replay needs it: quantity (sold below zero), entry price and candles.
pub struct Leg<'a> {
    pub qty: f64,
    pub entry: f64,
    pub minutes: &'a Minutes,
}

/// The P and L of the legs together at the end of each minute from `from` to `to` in which every one of them has a
/// price ([`CARRY_MINUTES`] old at most), as (when that minute ended, rupees).
pub fn worth(legs: &[Leg], from: i64, to: i64) -> Vec<(i64, f64)> {
    let at: BTreeSet<i64> = legs.iter().flat_map(|l| l.minutes.range(from..to).map(|(t, _)| *t)).collect();
    at.into_iter()
        .filter_map(|t| {
            let mut sum = 0.0;
            for l in legs {
                let (_, c) = l.minutes.range(t - CARRY_MINUTES * 60..=t).next_back()?;
                sum += l.qty * (c.close - l.entry);
            }
            Some((t + 60, sum))
        })
        .collect()
}

/// How much of a gap the prices found cover, 0 to 1.
pub fn covered(found: usize, minutes: i64) -> f64 {
    if minutes <= 0 { 1.0 } else { (found as f64 / minutes as f64).min(1.0) }
}

// ---- reports

/// A trade that reached its stop, target or end while nobody looked.
#[derive(Clone, Debug, PartialEq)]
pub struct Late {
    /// "Profile 5", "F&O simulator"
    pub book: String,
    pub trade: String,
    /// "stop" | "target" | "time" | ...
    pub reason: String,
    /// when it was reached (epoch seconds)
    pub at: i64,
    /// what it would have made there, as near as the minute's prices say
    pub then: Option<f64>,
    /// what it made at the price it was closed at
    pub now: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    /// whose trades: "algo" | "simulator" | "stocks" | "stock_algo" | "picks" | "real"
    pub part: String,
    pub gap: Gap,
    /// "prices" (the desk ran without a working token or feed) | "off" (the desk itself was off)
    pub cause: String,
    /// open trades looked through
    pub checked: usize,
    pub late: Vec<Late>,
    /// entries nobody could take: none is opened at an old price
    pub missed: Vec<String>,
    /// decisions of the gap made again now, on fresh prices
    pub again: Vec<String>,
    /// what could not be looked through, and why
    pub unsure: Vec<String>,
    /// real trades: what Groww's own positions say
    pub real: Vec<String>,
}

impl Report {
    pub fn new(part: &str, gap: Gap, off: bool) -> Report {
        Report { part: part.into(), gap, cause: if off { "off" } else { "prices" }.into(), checked: 0, late: vec![], missed: vec![], again: vec![], unsure: vec![], real: vec![] }
    }
}

/// The desk says that it is running, about once a minute. A longer silence is kept as time the desk was off.
pub fn alive(conn: &Connection, now: i64) -> rusqlite::Result<()> {
    if let Some(last) = marked(conn, "alive")?.filter(|l| now - l > ALIVE_SECONDS) {
        mark(conn, "off_from", last)?;
        mark(conn, "off_to", now)?;
    }
    mark(conn, "alive", now)
}

/// Whether the desk itself was off for half of a gap or more (otherwise it ran without prices).
pub fn was_off(conn: &Connection, gap: &Gap) -> bool {
    let at = |k: &str| marked(conn, k).ok().flatten();
    let (Some(a), Some(b)) = (at("off_from"), at("off_to")) else { return false };
    let (from, to) = (gap.from.timestamp(), gap.to.timestamp());
    (b.min(to) - a.max(from)) * 2 >= to - from
}

pub fn save(conn: &Connection, r: &Report) -> rusqlite::Result<i64> {
    conn.execute_batch(SCHEMA)?;
    let late: Vec<Value> = r
        .late
        .iter()
        .map(|l| {
            json!({"book": l.book, "trade": l.trade, "reason": l.reason, "at": l.at, "then": l.then.map(crate::pyjson::fnum), "now": crate::pyjson::fnum(l.now)})
        })
        .collect();
    let body = json!({"minutes": r.gap.minutes, "cause": r.cause, "checked": r.checked, "late": late, "missed": r.missed, "again": r.again, "unsure": r.unsure, "real": r.real});
    let to = r.gap.to.timestamp();
    conn.execute("DELETE FROM gap_reports WHERE to_ts < ?", [to - KEEP_DAYS * 86_400])?;
    conn.execute(
        "INSERT INTO gap_reports (part, from_ts, to_ts, body) VALUES (?, ?, ?, ?)",
        params![r.part, r.gap.from.timestamp(), to, body.to_string()],
    )?;
    Ok(conn.last_insert_rowid())
}

/// The reports of gaps that ended at `since` or later, oldest first: the saved body with `id`, `part`, `from` and `to`.
pub fn recent(conn: &Connection, since: i64) -> rusqlite::Result<Vec<Value>> {
    let there: Option<i64> = conn.query_row("SELECT 1 FROM sqlite_master WHERE name = 'gap_reports'", [], |r| r.get(0)).optional()?;
    if there.is_none() {
        return Ok(vec![]);
    }
    let mut st = conn.prepare("SELECT id, part, from_ts, to_ts, body FROM gap_reports WHERE to_ts >= ? ORDER BY id")?;
    let rows = st.query_map([since], |r| {
        let mut v: Value = serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or(json!({}));
        v["id"] = json!(r.get::<_, i64>(0)?);
        v["part"] = json!(r.get::<_, String>(1)?);
        v["from"] = json!(r.get::<_, i64>(2)?);
        v["to"] = json!(r.get::<_, i64>(3)?);
        Ok(v)
    })?;
    rows.collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::{combine, parse_dt};
    use chrono::NaiveTime;

    fn t(s: &str) -> Dt {
        parse_dt(s, &Settings::default()).unwrap()
    }

    #[test]
    fn a_gap_is_trading_time_only() {
        let (cfg, none) = (Settings::default(), Holidays::new());
        let gap = |a: &str, b: &str| Gap::since(Some(t(a).timestamp()), &t(b), &cfg, &none).map(|g| g.minutes);
        assert_eq!(Gap::since(None, &t("2026-12-24T12:00:00"), &cfg, &none), None, "a new desk has missed nothing");
        assert_eq!(gap("2026-12-24T10:00:00", "2026-12-24T10:03:00"), None);
        assert_eq!(gap("2026-12-24T10:00:00", "2026-12-24T12:01:00"), Some(120));
        // the evening, the night and the weekend are no gap
        assert_eq!(gap("2026-12-18T15:30:00", "2026-12-21T09:16:00"), None);
        assert_eq!(gap("2026-12-18T15:30:00", "2026-12-21T12:00:00"), Some(164));
        let two = Gap::since(Some(t("2026-12-18T15:00:00").timestamp()), &t("2026-12-21T09:30:00"), &cfg, &none).unwrap();
        assert_eq!((two.days(&none).len(), two.text().as_str()), (2, "18 Dec 15:00 to 21 Dec 09:30"));
    }

    #[test]
    fn worth_needs_a_price_for_every_leg() {
        let day = t("2026-12-24T00:00:00").date_naive();
        let at = |h, m| combine(day, NaiveTime::from_hms_opt(h, m, 0).unwrap(), &Settings::default()).timestamp();
        let mk = |v: &[(i64, f64)]| -> Minutes { v.iter().map(|(t, c)| (*t, Candle { high: *c, low: *c, close: *c })).collect() };
        let a = mk(&[(at(10, 0), 100.0), (at(10, 1), 90.0), (at(10, 2), 80.0), (at(10, 9), 70.0)]);
        let b = mk(&[(at(10, 1), 50.0), (at(10, 2), 45.0)]);
        let legs = [Leg { qty: 10.0, entry: 100.0, minutes: &a }, Leg { qty: -10.0, entry: 50.0, minutes: &b }];
        // 10:00 has no price of the second leg, and at 10:09 its last one is too old
        assert_eq!(worth(&legs, at(10, 0), at(10, 30)), vec![(at(10, 2), -100.0), (at(10, 3), -150.0)]);
    }

    #[test]
    fn reports_come_back_as_saved() {
        let c = Connection::open_in_memory().unwrap();
        assert!(recent(&c, 0).unwrap().is_empty());
        let gap = Gap { from: t("2026-12-24T10:00:00"), to: t("2026-12-24T12:00:00"), minutes: 120 };
        // it ran all along without a token, or it was off from 10:05 to 11:58
        let from = gap.from.timestamp();
        for k in 0..6 {
            alive(&c, from + k * 60).unwrap();
        }
        assert!(!was_off(&c, &gap));
        alive(&c, from + 118 * 60).unwrap();
        assert!(was_off(&c, &gap));
        let mut r = Report::new("algo", gap, false);
        r.late.push(Late { book: "Profile 5".into(), trade: "Iron condor".into(), reason: "stop".into(), at: 5, then: Some(-1000.0), now: -400.0 });
        save(&c, &r).unwrap();
        let got = recent(&c, gap.to.timestamp()).unwrap();
        assert_eq!((got.len(), got[0]["part"].as_str(), got[0]["late"][0]["now"].as_f64()), (1, Some("algo"), Some(-400.0)));
        assert!(recent(&c, gap.to.timestamp() + 1).unwrap().is_empty());
    }
}
