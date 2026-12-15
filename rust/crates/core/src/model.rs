//! Core records: option chain rows and frames, and calendar events (model.py).

use crate::clock::{date_iso, dt_iso, parse_date, parse_dt, parse_time, time_iso, Dt};
use crate::config::Settings;
use crate::num::py_round;
use chrono::{NaiveDate, NaiveTime};
use serde_json::{json, Map, Value};
use std::collections::HashMap;

/// Call (`U`, upper) or put (`L`, lower).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Upper,
    Lower,
}

impl Kind {
    pub fn value(self) -> &'static str {
        match self {
            Kind::Upper => "U",
            Kind::Lower => "L",
        }
    }

    pub fn parse(text: &str) -> Result<Kind, String> {
        match text.trim().to_lowercase().as_str() {
            "u" | "upper" => Ok(Kind::Upper),
            "l" | "lower" => Ok(Kind::Lower),
            _ => Err(format!("unknown kind: {text:?}")),
        }
    }

    pub fn from_value(v: &Value) -> Result<Kind, String> {
        match v {
            Value::String(s) => Kind::parse(s),
            other => Kind::parse(&other.to_string()),
        }
    }

    /// Python's `Kind.value` sort key ("L" < "U").
    pub fn sort_key(self) -> u8 {
        match self {
            Kind::Lower => 0,
            Kind::Upper => 1,
        }
    }
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.value())
    }
}

/// `as_float`: None, blanks and junk become NaN.
pub fn as_float(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                return f64::NAN;
            }
            match t.to_lowercase().as_str() {
                "nan" => f64::NAN,
                "inf" | "infinity" | "+inf" => f64::INFINITY,
                "-inf" | "-infinity" => f64::NEG_INFINITY,
                _ => t.parse().unwrap_or(f64::NAN),
            }
        }
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        _ => f64::NAN,
    }
}

/// `as_float` for an optional f64.
pub fn opt_float(v: Option<f64>) -> f64 {
    v.unwrap_or(f64::NAN)
}

/// `finite(value)`: a real, finite number.
pub fn finite(x: f64) -> bool {
    x.is_finite()
}

/// `finite(value)` for a JSON value (bools are not numbers here).
pub fn finite_value(v: &Value) -> bool {
    matches!(v, Value::Number(n) if n.as_f64().map(f64::is_finite).unwrap_or(false))
}

/// Strike key for hash maps: strikes are multiples of 0.05 at most, so this is exact enough.
pub fn strike_key(strike: f64) -> i64 {
    (strike * 1000.0).round() as i64
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChainRow {
    pub expiry: NaiveDate,
    pub strike: f64,
    pub kind: Kind,
    pub ltp: f64,
    pub bid: f64,
    pub ask: f64,
    pub bid_qty: f64,
    pub ask_qty: f64,
    pub volume: f64,
    pub oi: f64,
    pub iv: f64,
}

impl ChainRow {
    pub fn new(expiry: NaiveDate, strike: f64, kind: Kind) -> Self {
        ChainRow {
            expiry,
            strike,
            kind,
            ltp: f64::NAN,
            bid: f64::NAN,
            ask: f64::NAN,
            bid_qty: 0.0,
            ask_qty: 0.0,
            volume: 0.0,
            oi: 0.0,
            iv: f64::NAN,
        }
    }

    /// Applies `__post_init__`'s clean-up: quantities NaN -> 0.
    pub fn normalized(mut self) -> Self {
        for q in [&mut self.bid_qty, &mut self.ask_qty, &mut self.volume, &mut self.oi] {
            if q.is_nan() {
                *q = 0.0;
            }
        }
        self
    }

    /// Midpoint of bid and ask when both are valid, else LTP.
    pub fn mid(&self) -> f64 {
        if self.bid > 0.0 && self.ask > 0.0 && self.ask >= self.bid {
            0.5 * (self.bid + self.ask)
        } else {
            self.ltp
        }
    }

    pub fn key(&self) -> (NaiveDate, i64, Kind) {
        (self.expiry, strike_key(self.strike), self.kind)
    }

    pub fn to_record(&self) -> Value {
        json!({
            "expiry": date_iso(self.expiry),
            "strike": self.strike,
            "kind": self.kind.value(),
            "ltp": nan_json(self.ltp),
            "bid": nan_json(self.bid),
            "ask": nan_json(self.ask),
            "bid_qty": self.bid_qty,
            "ask_qty": self.ask_qty,
            "volume": self.volume,
            "oi": self.oi,
            "iv": nan_json(self.iv),
        })
    }

    pub fn from_record(rec: &Value) -> Result<ChainRow, String> {
        let expiry = rec
            .get("expiry")
            .and_then(|v| v.as_str())
            .and_then(parse_date)
            .ok_or("row without expiry")?;
        let strike = as_float(rec.get("strike").unwrap_or(&Value::Null));
        let kind = Kind::from_value(rec.get("kind").unwrap_or(&Value::Null))?;
        let g = |k: &str| as_float(rec.get(k).unwrap_or(&Value::Null));
        Ok(ChainRow {
            expiry,
            strike,
            kind,
            ltp: g("ltp"),
            bid: g("bid"),
            ask: g("ask"),
            bid_qty: g("bid_qty"),
            ask_qty: g("ask_qty"),
            volume: g("volume"),
            oi: g("oi"),
            iv: g("iv"),
        }
        .normalized())
    }
}

/// NaN/inf as JSON null (Python would write NaN; the desk never sends those to the page).
pub fn nan_json(x: f64) -> Value {
    if x.is_finite() {
        json!(x)
    } else {
        Value::Null
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChainFrame {
    pub ts: Dt,
    pub spot: f64,
    pub rows: Vec<ChainRow>,
    pub futures: f64,
    pub vix: f64,
    pub source: String,
}

impl ChainFrame {
    pub fn new(ts: Dt, spot: f64) -> Self {
        ChainFrame { ts, spot, rows: vec![], futures: f64::NAN, vix: f64::NAN, source: "feed".into() }
    }

    pub fn expiries(&self) -> Vec<NaiveDate> {
        let mut v: Vec<NaiveDate> = self.rows.iter().map(|r| r.expiry).collect();
        v.sort();
        v.dedup();
        v
    }

    pub fn nearest_expiry(&self, on_or_after: Option<NaiveDate>) -> Option<NaiveDate> {
        let day = on_or_after.unwrap_or_else(|| self.ts.date_naive());
        self.expiries().into_iter().find(|h| *h >= day)
    }

    /// Rows of one expiry (and kind), sorted by (strike, kind value).
    pub fn rows_for(&self, expiry: NaiveDate, kind: Option<Kind>) -> Vec<&ChainRow> {
        let mut picked: Vec<&ChainRow> =
            self.rows.iter().filter(|r| r.expiry == expiry && kind.map(|k| r.kind == k).unwrap_or(true)).collect();
        picked.sort_by(|a, b| a.strike.total_cmp(&b.strike).then(a.kind.value().cmp(b.kind.value())));
        picked
    }

    pub fn strikes(&self, expiry: NaiveDate) -> Vec<f64> {
        let mut v: Vec<f64> = self.rows.iter().filter(|r| r.expiry == expiry).map(|r| r.strike).collect();
        v.sort_by(|a, b| a.total_cmp(b));
        v.dedup();
        v
    }

    pub fn index(&self) -> HashMap<(NaiveDate, i64, Kind), &ChainRow> {
        self.rows.iter().map(|r| (r.key(), r)).collect()
    }

    pub fn lookup(&self, expiry: NaiveDate, strike: f64, kind: Kind) -> Option<&ChainRow> {
        self.rows.iter().find(|r| r.expiry == expiry && r.strike == strike && r.kind == kind)
    }

    pub fn lookup_mut(&mut self, expiry: NaiveDate, strike: f64, kind: Kind) -> Option<&mut ChainRow> {
        self.rows.iter_mut().find(|r| r.expiry == expiry && r.strike == strike && r.kind == kind)
    }

    /// Most common distance between neighbouring strikes (ties: the one seen first, like Counter).
    pub fn strike_step(&self, expiry: NaiveDate, fallback: f64) -> f64 {
        let strikes = self.strikes(expiry);
        let diffs: Vec<f64> =
            strikes.windows(2).filter(|w| w[1] - w[0] > 0.0).map(|w| py_round(w[1] - w[0], 6)).collect();
        most_common(&diffs).unwrap_or(fallback)
    }

    pub fn to_record(&self) -> Value {
        json!({
            "ts": dt_iso(&self.ts),
            "spot": nan_json(self.spot),
            "futures": nan_json(self.futures),
            "vix": nan_json(self.vix),
            "source": self.source,
            "rows": self.rows.iter().map(|r| r.to_record()).collect::<Vec<_>>(),
        })
    }

    pub fn from_record(rec: &Value, cfg: &Settings) -> Result<ChainFrame, String> {
        let ts = rec.get("ts").and_then(|v| v.as_str()).and_then(|t| parse_dt(t, cfg)).ok_or("frame without ts")?;
        let rows = match rec.get("rows") {
            Some(Value::Array(a)) => a.iter().map(ChainRow::from_record).collect::<Result<Vec<_>, _>>()?,
            _ => vec![],
        };
        let g = |k: &str| as_float(rec.get(k).unwrap_or(&Value::Null));
        Ok(ChainFrame {
            ts,
            spot: g("spot"),
            rows,
            futures: g("futures"),
            vix: g("vix"),
            source: rec.get("source").and_then(|v| v.as_str()).unwrap_or("feed").to_string(),
        })
    }
}

/// `Counter(values).most_common(1)[0][0]`: the most frequent value, the first one seen on a tie.
pub fn most_common(values: &[f64]) -> Option<f64> {
    let mut order: Vec<f64> = vec![];
    let mut counts: Vec<usize> = vec![];
    for &v in values {
        if let Some(i) = order.iter().position(|&x| x == v) {
            counts[i] += 1;
        } else {
            order.push(v);
            counts.push(1);
        }
    }
    let mut best: Option<(usize, f64)> = None;
    for (i, &c) in counts.iter().enumerate() {
        if best.map(|(bc, _)| c > bc).unwrap_or(true) {
            best = Some((c, order[i]));
        }
    }
    best.map(|(_, v)| v)
}

pub const EVENT_CATEGORIES: [&str; 8] = ["expiry", "rbi", "fed", "budget", "results", "global", "holiday", "other"];

#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub day: NaiveDate,
    pub category: String,
    pub title: String,
    pub importance: i64,
    pub at: Option<NaiveTime>,
    pub source: String,
}

impl Event {
    pub fn new(
        day: NaiveDate,
        category: &str,
        title: &str,
        importance: i64,
        at: Option<NaiveTime>,
        source: &str,
    ) -> Result<Event, String> {
        if !EVENT_CATEGORIES.contains(&category) {
            return Err(format!("category must be one of {EVENT_CATEGORIES:?}"));
        }
        if !(1..=3).contains(&importance) {
            return Err("importance must be 1, 2 or 3".into());
        }
        Ok(Event { day, category: category.into(), title: title.into(), importance, at, source: source.into() })
    }

    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("day".into(), json!(date_iso(self.day)));
        m.insert("category".into(), json!(self.category));
        m.insert("title".into(), json!(self.title));
        m.insert("importance".into(), json!(self.importance));
        m.insert("at".into(), self.at.map(|t| json!(time_iso(t))).unwrap_or(Value::Null));
        m.insert("source".into(), json!(self.source));
        Value::Object(m)
    }

    pub fn from_json(v: &Value) -> Result<Event, String> {
        let day = v.get("day").and_then(|d| d.as_str()).and_then(parse_date).ok_or("event without day")?;
        let at = v.get("at").and_then(|a| a.as_str()).and_then(parse_time);
        Event::new(
            day,
            v.get("category").and_then(|c| c.as_str()).unwrap_or("other"),
            v.get("title").and_then(|c| c.as_str()).unwrap_or(""),
            v.get("importance").and_then(|c| c.as_i64()).unwrap_or(1),
            at,
            v.get("source").and_then(|c| c.as_str()).unwrap_or("manual"),
        )
    }
}
