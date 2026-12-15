//! Real 1-minute prices of expired Nifty options from INDstocks, one gzip CSV per trading day (option_fetch.py).
//!
//! For each trading day: every strike from the day's low - PAD to its high + PAD, calls and puts, of the day's
//! EXPIRIES nearest expiries. A day is fetched only once all of those expiries have expired, so a written day
//! is complete; index.json records how many expiries each file holds, and a file written with fewer is fetched
//! again once it can be completed.

use crate::history_days::{BrokerGet, Contracts, HistorySource, IndstocksHistory};
use crate::telemetry::TelemetryStore;
use crate::util::{csv_cell, csv_line, csv_rows, py_str, Result, StoreError};
use chrono::{Duration, NaiveDate, NaiveTime};
use dcore::clock::{date_iso, dt_iso_seconds, localize, now_local, Dt};
use dcore::Settings;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use indexmap::IndexMap;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// INDstocks' expired-contract candles start about here.
pub fn first_day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2025, 3, 24).unwrap()
}
/// Nifty points beyond the day's range.
pub const PAD: f64 = 750.0;
/// The nearest expiries on or after the day.
pub const EXPIRIES: usize = 2;
/// Seconds between requests.
pub const PAUSE: f64 = 0.3;
/// A run stays short; the next day's run continues.
pub const DAYS_PER_RUN: usize = 25;
pub fn run_after() -> NaiveTime {
    NaiveTime::from_hms_opt(16, 5, 0).unwrap()
}
pub const HEADER: [&str; 9] = ["expiry", "strike", "kind", "ts", "open", "high", "low", "close", "volume"];

/// How to wait (`time.sleep`); tests pass a no-op.
pub type Sleep<'a> = &'a dyn Fn(f64);

/// `time.sleep`.
pub fn real_sleep(seconds: f64) {
    if seconds > 0.0 {
        std::thread::sleep(std::time::Duration::from_secs_f64(seconds));
    }
}

fn retry<T>(mut f: impl FnMut() -> std::result::Result<T, String>, pause: f64, sleep: Sleep) -> std::result::Result<T, String> {
    let mut attempt = 0;
    loop {
        match f() {
            Ok(out) => {
                sleep(pause);
                return Ok(out);
            }
            // network, 429, 5xx: back off and try again
            Err(err) => {
                if attempt == 4 {
                    return Err(err);
                }
                sleep(3.0 * (attempt + 1) as f64 + if err.contains("429") { 20.0 } else { 0.0 });
            }
        }
        attempt += 1;
    }
}

fn iso_prefix(v: &Value) -> std::result::Result<NaiveDate, String> {
    let t: String = py_str(v).chars().take(10).collect();
    dcore::clock::parse_date(&t).filter(|_| t.len() == 10).ok_or_else(|| format!("Invalid isoformat string: '{t}'"))
}

/// Every Nifty expiry INDstocks lists as expired, before `today`.
pub fn expired_expiries(hist: &dyn HistorySource, today: NaiveDate, sleep: Sleep) -> std::result::Result<Vec<NaiveDate>, String> {
    let mut out: BTreeSet<NaiveDate> = BTreeSet::new();
    for year in chrono::Datelike::year(&first_day())..=chrono::Datelike::year(&today) {
        let to = NaiveDate::from_ymd_opt(year, 12, 31).unwrap().min(today);
        let params = [
            ("underlying", "NIFTY".to_string()),
            ("segment", "DERIVATIVE".to_string()),
            ("expiry_from", format!("{year}-01-01")),
            ("expiry_to", date_iso(to)),
        ];
        let got = retry(|| hist.json("/market/instruments/expired/expiries", &params), PAUSE, sleep)?;
        if let Some(Value::Array(items)) = got.get("data") {
            for x in items {
                out.insert(iso_prefix(x)?);
            }
        }
    }
    Ok(out.into_iter().filter(|e| *e < today).collect())
}

/// A day to fetch: (day, low, high, the expiries to fetch).
pub type DayTodo = (NaiveDate, f64, f64, Vec<NaiveDate>);

/// Days to fetch now: not stored with all their expiries, and every one of those expiries has expired.
pub fn complete_days(ranges: &[(NaiveDate, f64, f64)], expired: &[NaiveDate], have: &BTreeMap<NaiveDate, i64>, expiries: usize) -> Vec<DayTodo> {
    let mut out = vec![];
    for &(day, lo, hi) in ranges {
        if have.get(&day).copied().unwrap_or(0) >= expiries as i64 {
            continue;
        }
        let picks: Vec<NaiveDate> = expired.iter().copied().filter(|e| *e >= day).take(expiries).collect();
        if picks.len() < expiries {
            continue; // the nearest expiries are still trading: later
        }
        out.push((day, lo, hi, picks));
    }
    out
}

/// One CSV line of a day file: expiry, strike, kind, then the candle's ts, o, h, l, c, v as sent.
#[derive(Clone, Debug, PartialEq)]
pub struct OptionLine {
    pub expiry: String,
    pub strike: f64,
    pub kind: String,
    pub values: [Value; 6],
}

impl OptionLine {
    pub fn cells(&self) -> Vec<Option<String>> {
        let mut out = vec![Some(self.expiry.clone()), Some(dcore::pyjson::py_float_repr(self.strike)), Some(self.kind.clone())];
        out.extend(self.values.iter().map(csv_cell));
        out
    }
}

#[allow(clippy::too_many_arguments)]
pub fn fetch_day(
    hist: &dyn HistorySource,
    day: NaiveDate,
    lo: f64,
    hi: f64,
    picks: &[NaiveDate],
    cache: &mut BTreeMap<NaiveDate, Contracts>,
    today: NaiveDate,
    pad: f64,
    sleep: Sleep,
) -> std::result::Result<Vec<OptionLine>, String> {
    let mut lines = vec![];
    for &exp in picks {
        if !cache.contains_key(&exp) {
            let got = retry(|| hist.contracts(exp, today), PAUSE, sleep)?;
            cache.insert(exp, got);
        }
        let mut want: IndexMap<String, (f64, String)> = IndexMap::new();
        for ((_, kind), (k, sym)) in &cache[&exp] {
            if lo - pad <= *k && *k <= hi + pad {
                want.insert(sym.clone(), (*k, kind.value().to_string()));
            }
        }
        if want.is_empty() {
            continue;
        }
        let symbols: Vec<String> = want.keys().cloned().collect();
        let got = retry(|| hist.expired_candles(&symbols, day, 1), PAUSE, sleep)?;
        for (sym, candles) in &got {
            let Some((k, kind)) = want.get(sym) else { continue };
            for c in candles {
                let g = |key: &str| c.get(key).cloned().unwrap_or(Value::Null);
                lines.push(OptionLine {
                    expiry: date_iso(exp),
                    strike: *k,
                    kind: kind.clone(),
                    values: [g("ts"), g("o"), g("h"), g("l"), g("c"), g("v")],
                });
            }
        }
    }
    Ok(lines)
}

pub fn write_day(path: &Path, lines: &[OptionLine]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    {
        let mut gz = GzEncoder::new(std::fs::File::create(&tmp)?, Compression::default());
        let header: Vec<Option<String>> = HEADER.iter().map(|h| Some(h.to_string())).collect();
        gz.write_all(csv_line(&header).as_bytes())?;
        for ln in lines {
            gz.write_all(csv_line(&ln.cells()).as_bytes())?;
        }
        gz.finish()?.flush()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn expiries_in(path: &Path) -> Result<i64> {
    let mut text = String::new();
    GzDecoder::new(std::fs::File::open(path)?).read_to_string(&mut text)?;
    let rows = csv_rows(&text);
    let set: BTreeSet<&String> = rows.iter().skip(1).filter(|r| !r.is_empty()).map(|r| &r[0]).collect();
    Ok(set.len() as i64)
}

/// Day -> expiries in its file; files from before the index are read once and added.
pub fn day_index(folder: &Path) -> Result<BTreeMap<NaiveDate, i64>> {
    let raw = std::fs::read_to_string(folder.join("index.json"))
        .ok()
        .and_then(|t| crate::util::py_loads(&t).ok())
        .unwrap_or(Value::Object(Map::new()));
    let mut idx = BTreeMap::new();
    if let Value::Object(m) = &raw {
        for (k, v) in m {
            let d = dcore::clock::parse_date(k)
                .filter(|_| k.len() == 10)
                .ok_or_else(|| StoreError::Value(format!("Invalid isoformat string: '{k}'")))?;
            let n = crate::chart_data::py_int(v).ok_or_else(|| StoreError::Value(format!("invalid count {v}")))?;
            idx.insert(d, n);
        }
    }
    let mut changed = false;
    if let Ok(dir) = std::fs::read_dir(folder) {
        for e in dir.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".csv.gz") {
                continue;
            }
            let head: String = name.chars().take(10).collect();
            let d = dcore::clock::parse_date(&head)
                .filter(|_| head.len() == 10)
                .ok_or_else(|| StoreError::Value(format!("Invalid isoformat string: '{head}'")))?;
            if let std::collections::btree_map::Entry::Vacant(slot) = idx.entry(d) {
                slot.insert(expiries_in(&e.path())?);
                changed = true;
            }
        }
    }
    if changed {
        save_index(folder, &idx)?;
    }
    Ok(idx)
}

pub fn save_index(folder: &Path, idx: &BTreeMap<NaiveDate, i64>) -> Result<()> {
    let tmp = folder.join("index.tmp");
    let m: Map<String, Value> = idx.iter().map(|(d, n)| (date_iso(*d), json!(n))).collect();
    std::fs::write(&tmp, dcore::pyjson::py_dumps(&Value::Object(m), Some(0)))?;
    std::fs::rename(&tmp, folder.join("index.json"))?;
    Ok(())
}

/// `fetch_missing`'s counts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchCounts {
    pub days: usize,
    pub candles: usize,
    pub waiting: usize,
    pub stored: usize,
}

impl FetchCounts {
    pub fn to_json(&self) -> Value {
        json!({"days": self.days, "candles": self.candles, "waiting": self.waiting, "stored": self.stored})
    }
}

/// Fetch the days that can be completed now (oldest first, at most `limit`; None or 0 for all).
pub fn fetch_missing(
    hist: &dyn HistorySource,
    ranges: &[(NaiveDate, f64, f64)],
    folder: &Path,
    today: NaiveDate,
    limit: Option<usize>,
    sleep: Sleep,
) -> Result<FetchCounts> {
    std::fs::create_dir_all(folder)?;
    let mut idx = day_index(folder)?;
    let expired = expired_expiries(hist, today, sleep).map_err(StoreError::Value)?;
    let todo = complete_days(ranges, &expired, &idx, EXPIRIES);
    let mut cache = BTreeMap::new();
    let (mut done, mut rows) = (0, 0);
    let n = match limit {
        Some(l) if l > 0 => l.min(todo.len()),
        _ => todo.len(),
    };
    for (day, lo, hi, picks) in &todo[..n] {
        let lines = fetch_day(hist, *day, *lo, *hi, picks, &mut cache, today, PAD, sleep).map_err(StoreError::Value)?;
        write_day(&folder.join(format!("{}.csv.gz", date_iso(*day))), &lines)?;
        let count = if lines.is_empty() {
            picks.len()
        } else {
            lines.iter().map(|l| &l.expiry).collect::<BTreeSet<_>>().len()
        };
        idx.insert(*day, count as i64);
        save_index(folder, &idx)?;
        done += 1;
        rows += lines.len();
    }
    Ok(FetchCounts { days: done, candles: rows, waiting: todo.len() - done, stored: idx.len() })
}

/// After the close, in the desk server's background beat: fetch the option days that can be completed.
pub struct OptionMinutesAuto {
    pub cfg: Settings,
    clock: Box<dyn Fn() -> Dt + Send + Sync>,
    pub status: Mutex<Value>,
    done: Mutex<Option<NaiveDate>>,
    busy: Mutex<()>,
}

impl OptionMinutesAuto {
    pub fn new(cfg: &Settings, clock: Option<Box<dyn Fn() -> Dt + Send + Sync>>) -> Self {
        let c = cfg.clone();
        OptionMinutesAuto {
            cfg: cfg.clone(),
            clock: clock.unwrap_or_else(|| Box::new(move || now_local(&c))),
            status: Mutex::new(json!({})),
            done: Mutex::new(None),
            busy: Mutex::new(()),
        }
    }

    /// `<folder of the desk database>/expired_1m/days`.
    pub fn folder(db_path: &str) -> PathBuf {
        let p = Path::new(db_path);
        let abs = if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(p) };
        abs.parent().map(Path::to_path_buf).unwrap_or_default().join("expired_1m").join("days")
    }

    /// The background beat. `ready` is "the desk has a simulator and runs in the background"; `feed_getter` is
    /// the desk's INDstocks feed with a valid token, if any. Starts the run in a thread; returns whether it did.
    pub fn tick(
        self: &Arc<Self>,
        ready: bool,
        db_path: &str,
        store: Arc<TelemetryStore>,
        feed_getter: impl FnOnce() -> Option<Arc<dyn BrokerGet + Send + Sync>>,
    ) -> bool {
        if !ready || self.busy.is_locked() {
            return false;
        }
        let now = localize((self.clock)(), &self.cfg);
        if now.time() < run_after() || *self.done.lock() == Some(now.date_naive()) {
            return false;
        }
        let Some(feed) = feed_getter() else { return false }; // no valid INDstocks token now: a later beat
        *self.done.lock() = Some(now.date_naive());
        let me = Arc::clone(self);
        let db_path = db_path.to_string();
        std::thread::Builder::new()
            .name("option-minutes".into())
            .spawn(move || {
                me.run(&store, feed.as_ref(), &db_path, &now, &real_sleep);
            })
            .is_ok()
    }

    pub fn run(&self, store: &TelemetryStore, feed: &dyn BrokerGet, db_path: &str, now: &Dt, sleep: Sleep) -> Value {
        let _busy = self.busy.lock();
        let at = dt_iso_seconds(now);
        let result = (|| -> Result<FetchCounts> {
            let rows = store.daily_bars(Some(first_day()), Some(now.date_naive() - Duration::days(1)))?;
            let mut ranges = vec![];
            for r in rows {
                let day = dcore::clock::parse_date(&r.day).ok_or_else(|| StoreError::Value(format!("Invalid isoformat string: '{}'", r.day)))?;
                let (Some(lo), Some(hi)) = (r.low, r.high) else {
                    return Err(StoreError::Value("float() argument must be a string or a real number, not 'NoneType'".into()));
                };
                ranges.push((day, lo, hi));
            }
            let hist = IndstocksHistory::new(feed, &self.cfg);
            fetch_missing(&hist, &ranges, &Self::folder(db_path), now.date_naive(), Some(DAYS_PER_RUN), sleep)
        })();
        let status = match result {
            Ok(res) => {
                log::info!(
                    "option minutes: {} days, {} candles fetched, {} waiting, {} stored",
                    res.days,
                    res.candles,
                    res.waiting,
                    res.stored
                );
                let mut m = res.to_json();
                m["at"] = json!(at);
                m
            }
            Err(err) => {
                let text: String = err.to_string().chars().take(200).collect();
                log::warn!("option minutes not fetched: {err}");
                json!({"error": text, "at": at})
            }
        };
        *self.status.lock() = status.clone();
        status
    }
}
