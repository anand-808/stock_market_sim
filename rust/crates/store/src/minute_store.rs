//! The minute store: intraday candles of Nifty 50 and India VIX on disk (minute_store.py).
//!
//! One file per series under the store folder (default `data/minute`, or the OPTIONSELLING_MINUTE_STORE
//! environment variable): `nifty_1m.bars`, `vix_5m.bars` and so on. A bar is labelled by its start minute, as
//! brokers do: the 09:15 bar covers 09:15:00 to 09:15:59. Times are IST wall clock (naive).
//!
//! Deliberate deviation: Python keeps Parquet files read with DuckDB/pyarrow. There is no Parquet reader in
//! this workspace, so the Rust store keeps its own flat binary file per series: an 8-byte magic, then one
//! 48-byte little-endian record per bar (i64 seconds since 1970-01-01 naive IST, then open, high, low, close,
//! volume as f64), sorted by time with no repeats. `load` binary-searches the file and reads only the bars
//! asked for. `MinuteBars::from_csv` / `to_csv` move data from and to the Python store (pandas `to_csv`).

use crate::util::{fmt_thousands, Result, StoreError};
use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use dcore::clock::Dt;
use dcore::num::np_median;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub const SESSION_OPEN: (u32, u32) = (9, 15);
pub const SESSION_CLOSE: (u32, u32) = (15, 30);
/// 09:15 to 15:29, one bar a minute.
pub const FULL_DAY_BARS: i64 = 375;
pub const COLUMNS: [&str; 5] = ["open", "high", "low", "close", "volume"];
/// Price levels that tell the series apart (medians of a file's closes).
pub const LEVELS: [(&str, f64, f64); 2] = [("nifty", 3_000.0, 100_000.0), ("vix", 5.0, 150.0)];

const MAGIC: &[u8; 8] = b"OSMBARS1";
const RECORD: u64 = 48;
const IST_OFFSET_SECONDS: i32 = 5 * 3600 + 30 * 60;

/// The default store folder: OPTIONSELLING_MINUTE_STORE, else `data/minute` (relative to the working directory,
/// which is the repository root when the desk runs).
pub fn default_store() -> PathBuf {
    match std::env::var("OPTIONSELLING_MINUTE_STORE") {
        Ok(d) if !d.is_empty() => PathBuf::from(d),
        _ => PathBuf::from("data").join("minute"),
    }
}

/// Bars in columns (a DataFrame with ts, open, high, low, close and volume).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MinuteBars {
    pub ts: Vec<NaiveDateTime>,
    pub open: Vec<f64>,
    pub high: Vec<f64>,
    pub low: Vec<f64>,
    pub close: Vec<f64>,
    pub volume: Vec<f64>,
}

fn epoch() -> NaiveDateTime {
    NaiveDate::from_ymd_opt(1970, 1, 1).unwrap().and_time(NaiveTime::MIN)
}

fn to_secs(ts: NaiveDateTime) -> i64 {
    (ts - epoch()).num_seconds()
}

fn from_secs(s: i64) -> NaiveDateTime {
    epoch() + Duration::seconds(s)
}

impl MinuteBars {
    pub fn len(&self) -> usize {
        self.ts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ts.is_empty()
    }

    pub fn push(&mut self, ts: NaiveDateTime, open: f64, high: f64, low: f64, close: f64, volume: f64) {
        self.ts.push(ts);
        self.open.push(open);
        self.high.push(high);
        self.low.push(low);
        self.close.push(close);
        self.volume.push(volume);
    }

    fn row(&self, i: usize) -> (NaiveDateTime, [f64; 5]) {
        (self.ts[i], [self.open[i], self.high[i], self.low[i], self.close[i], self.volume[i]])
    }

    /// Bars `[from, to)` by position.
    pub fn slice(&self, from: usize, to: usize) -> MinuteBars {
        MinuteBars {
            ts: self.ts[from..to].to_vec(),
            open: self.open[from..to].to_vec(),
            high: self.high[from..to].to_vec(),
            low: self.low[from..to].to_vec(),
            close: self.close[from..to].to_vec(),
            volume: self.volume[from..to].to_vec(),
        }
    }

    /// Append another frame's bars (`pd.concat`).
    pub fn extend(&mut self, other: &MinuteBars) {
        for i in 0..other.len() {
            let (ts, v) = other.row(i);
            self.push(ts, v[0], v[1], v[2], v[3], v[4]);
        }
    }

    /// Bars from CSV text with a header naming ts (or date/datetime), open, high, low, close and optionally
    /// volume; the format pandas' `to_csv(index=False)` writes. Times with an offset are moved to IST and
    /// made naive; missing or unreadable prices become NaN (`pd.to_numeric(errors="coerce")`).
    pub fn from_csv(text: &str) -> Result<MinuteBars> {
        let (fields, rows) = crate::util::dict_reader(crate::util::strip_bom(text));
        let ts_col = ["ts", "date", "datetime", "timestamp"]
            .iter()
            .find(|c| fields.iter().any(|f| f == *c))
            .ok_or_else(|| StoreError::Key("'ts'".into()))?;
        let mut out = MinuteBars::default();
        for r in rows {
            let text = r.get(*ts_col).cloned().flatten().unwrap_or_default();
            let ts = parse_ts(&text).ok_or_else(|| StoreError::Value(format!("could not read time {text:?}")))?;
            let col = |c: &str| {
                r.get(c).cloned().flatten().and_then(|v| crate::util::py_float(v.trim())).unwrap_or(if c == "volume" && !r.contains_key(c) { 0.0 } else { f64::NAN })
            };
            out.push(ts, col("open"), col("high"), col("low"), col("close"), col("volume"));
        }
        Ok(out)
    }

    /// CSV text with ts, open, high, low, close, volume (floats as Python's repr).
    pub fn to_csv(&self) -> String {
        let mut s = String::from("ts,open,high,low,close,volume\n");
        for i in 0..self.len() {
            let (ts, v) = self.row(i);
            let cells: Vec<String> = v.iter().map(|x| if x.is_nan() { String::new() } else { dcore::pyjson::py_float_repr(*x) }).collect();
            s.push_str(&format!("{},{}\n", ts.format("%Y-%m-%d %H:%M:%S"), cells.join(",")));
        }
        s
    }
}

/// A time as pandas reads it: ISO with T or space, optional seconds and fraction, optional offset (moved to
/// IST and dropped).
fn parse_ts(text: &str) -> Option<NaiveDateTime> {
    let t = text.trim();
    for fmt in ["%Y-%m-%dT%H:%M:%S%.f%:z", "%Y-%m-%d %H:%M:%S%.f%:z", "%Y-%m-%dT%H:%M%:z", "%Y-%m-%d %H:%M%:z"] {
        if let Ok(dt) = chrono::DateTime::parse_from_str(t, fmt) {
            return Some(dt.with_timezone(&ist()).naive_local());
        }
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(t) {
        return Some(dt.with_timezone(&ist()).naive_local());
    }
    dcore::clock::parse_naive(t)
}

fn ist() -> chrono::FixedOffset {
    chrono::FixedOffset::east_opt(IST_OFFSET_SECONDS).unwrap()
}

/// 'nifty_1m', 'vix_5m' and so on from a frame's price level and bar spacing; None when unclear.
pub fn classify_series(bars: &MinuteBars) -> Option<String> {
    if bars.is_empty() {
        return None;
    }
    let finite: Vec<f64> = bars.close.iter().copied().filter(|x| !x.is_nan()).collect();
    if finite.is_empty() {
        return None;
    }
    let level = np_median(&finite);
    let name = LEVELS.iter().find(|(_, lo, hi)| *lo <= level && level <= *hi).map(|(n, _, _)| *n)?;
    let mut ts: Vec<i64> = bars.ts.iter().map(|t| to_secs(*t)).collect();
    ts.sort_unstable();
    let steps: Vec<i64> = ts.windows(2).map(|w| w[1] - w[0]).filter(|s| *s < 3600).collect();
    if steps.is_empty() {
        return None;
    }
    let mut counts: BTreeMap<i64, usize> = BTreeMap::new();
    for s in steps {
        *counts.entry(s).or_insert(0) += 1;
    }
    let best = counts.values().copied().max().unwrap_or(0);
    let mode = counts.iter().find(|(_, c)| **c == best).map(|(s, _)| *s)?;
    let minutes = dcore::num::py_round_int(mode as f64 / 60.0);
    if [1, 3, 5, 10, 15, 30, 60].contains(&minutes) {
        Some(format!("{name}_{minutes}m"))
    } else {
        None
    }
}

/// A start or end for `MinuteStore::load` (`_bound`): a bare date is a whole day; a time ending at midnight
/// as the end also means the whole day; an aware time is moved to IST.
#[derive(Clone, Debug, PartialEq)]
pub enum Bound {
    Day(NaiveDate),
    At(NaiveDateTime),
    Aware(Dt),
    /// pandas `Timestamp(text)`.
    Text(String),
}

fn bound(value: &Bound, low: bool) -> Result<NaiveDateTime> {
    let ts = match value {
        Bound::Day(d) => {
            let ts = d.and_time(NaiveTime::MIN);
            return Ok(if low { ts } else { ts + Duration::days(1) });
        }
        Bound::At(t) => *t,
        Bound::Aware(dt) => dt.with_timezone(&ist()).naive_local(),
        Bound::Text(t) => parse_ts(t).ok_or_else(|| StoreError::Value(format!("could not read time {t:?}")))?,
    };
    if !low && ts.time() == NaiveTime::MIN {
        return Ok(ts + Duration::days(1)); // a bare date as the end means the whole day
    }
    Ok(ts)
}

/// One day of `coverage`.
#[derive(Clone, Debug, PartialEq)]
pub struct DayCoverage {
    pub day: NaiveDate,
    pub bars: usize,
    pub first: NaiveTime,
    pub last: NaiveTime,
    pub full: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MinuteStore {
    pub root: PathBuf,
}

impl Default for MinuteStore {
    fn default() -> Self {
        MinuteStore { root: default_store() }
    }
}

fn clean(bars: &MinuteBars) -> MinuteBars {
    let mut out = MinuteBars::default();
    for i in 0..bars.len() {
        let (ts, v) = bars.row(i);
        if v[..4].iter().all(|x| *x > 0.0) {
            out.push(ts, v[0], v[1], v[2], v[3], v[4]);
        }
    }
    out
}

fn read_record(buf: &[u8]) -> (NaiveDateTime, [f64; 5]) {
    let ts = i64::from_le_bytes(buf[0..8].try_into().unwrap());
    let mut v = [0.0; 5];
    for (k, x) in v.iter_mut().enumerate() {
        *x = f64::from_le_bytes(buf[8 + 8 * k..16 + 8 * k].try_into().unwrap());
    }
    (from_secs(ts), v)
}

impl MinuteStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        MinuteStore { root: root.into() }
    }

    pub fn path(&self, series: &str) -> PathBuf {
        self.root.join(format!("{series}.bars"))
    }

    pub fn series(&self) -> Vec<String> {
        let mut out = vec![];
        if let Ok(dir) = std::fs::read_dir(&self.root) {
            for e in dir.flatten() {
                let p = e.path();
                if p.extension().and_then(|x| x.to_str()) == Some("bars") {
                    if let Some(stem) = p.file_stem().and_then(|x| x.to_str()) {
                        out.push(stem.to_string());
                    }
                }
            }
        }
        out.sort();
        out
    }

    // ---- writing ----------------------------------------------------------------------------

    /// Add bars to a series (a bar already stored is replaced by the new one). Returns a short report.
    pub fn merge(&self, series: &str, new: &MinuteBars) -> Result<String> {
        let new = clean(new);
        let path = self.path(series);
        let old = if path.exists() { Some(read_all(&path)?) } else { None };
        let before = old.as_ref().map(|o| o.len()).unwrap_or(0);
        // drop_duplicates("ts", keep="last") then sort: the last bar given for a time wins.
        let mut by_ts: BTreeMap<i64, [f64; 5]> = BTreeMap::new();
        for frame in old.iter().map(clean).chain(std::iter::once(new)) {
            for i in 0..frame.len() {
                let (ts, v) = frame.row(i);
                by_ts.insert(to_secs(ts), v);
            }
        }
        if by_ts.is_empty() {
            return Err(StoreError::Value("single positional indexer is out-of-bounds".into()));
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("tmp");
        {
            let mut w = BufWriter::new(File::create(&tmp)?);
            w.write_all(MAGIC)?;
            for (ts, v) in &by_ts {
                w.write_all(&ts.to_le_bytes())?;
                for x in v {
                    w.write_all(&x.to_le_bytes())?;
                }
            }
            w.flush()?;
        }
        std::fs::rename(&tmp, &path)?;
        let days: BTreeSet<i64> = by_ts.keys().map(|t| t.div_euclid(86_400)).collect();
        let n = by_ts.len() as i64;
        let first = from_secs(*by_ts.keys().next().unwrap());
        let last = from_secs(*by_ts.keys().next_back().unwrap());
        Ok(format!(
            "{} bars ({}), {} days, {} to {} -> {}",
            fmt_thousands(n, false),
            fmt_thousands(n - before as i64, true),
            fmt_thousands(days.len() as i64, false),
            first.format("%Y-%m-%d"),
            last.format("%Y-%m-%d"),
            path.display()
        ))
    }

    // ---- reading ----------------------------------------------------------------------------

    /// Bars of a series between start and end (dates are inclusive), sorted by time.
    pub fn load(&self, series: &str, start: Option<&Bound>, end: Option<&Bound>) -> Result<MinuteBars> {
        let path = self.path(series);
        if !path.exists() {
            return Err(StoreError::Io(format!(
                "no minute data for {series} at {}; run tools/merge_minute_history.py",
                path.display()
            )));
        }
        let lo = start.map(|b| bound(b, true)).transpose()?.map(to_secs);
        let hi = end.map(|b| bound(b, false)).transpose()?.map(to_secs);
        let mut f = File::open(&path)?;
        let n = check_header(&mut f, &path)?;
        let first = match lo {
            Some(lo) => lower_bound(&mut f, n, lo)?,
            None => 0,
        };
        let last = match hi {
            Some(hi) => lower_bound(&mut f, n, hi)?,
            None => n,
        };
        let mut out = MinuteBars::default();
        if last <= first {
            return Ok(out);
        }
        f.seek(SeekFrom::Start(MAGIC.len() as u64 + first * RECORD))?;
        let mut r = BufReader::with_capacity(1 << 16, f);
        let mut buf = [0u8; RECORD as usize];
        for _ in first..last {
            r.read_exact(&mut buf)?;
            let (ts, v) = read_record(&buf);
            out.push(ts, v[0], v[1], v[2], v[3], v[4]);
        }
        Ok(out)
    }

    /// Bars per day, first and last bar time, and whether the day is a full session.
    pub fn coverage(&self, series: &str) -> Result<Vec<DayCoverage>> {
        let df = self.load(series, None, None)?;
        let suffix = series.rsplit('_').next().unwrap_or(series).trim_end_matches('m');
        let step: i64 = if suffix.is_empty() {
            1
        } else {
            suffix
                .parse()
                .map_err(|_| StoreError::Value(format!("invalid literal for int() with base 10: '{suffix}'")))?
        };
        let need = FULL_DAY_BARS.div_euclid(step) as f64 * 0.97;
        let mut out: Vec<DayCoverage> = vec![];
        for t in &df.ts {
            let day = t.date();
            match out.last_mut() {
                Some(c) if c.day == day => {
                    c.bars += 1;
                    c.first = c.first.min(t.time());
                    c.last = c.last.max(t.time());
                }
                _ => out.push(DayCoverage { day, bars: 1, first: t.time(), last: t.time(), full: false }),
            }
        }
        for c in &mut out {
            c.full = c.bars as f64 >= need;
        }
        Ok(out)
    }
}

fn check_header(f: &mut File, path: &Path) -> Result<u64> {
    let len = f.metadata()?.len();
    let mut magic = [0u8; 8];
    if len < MAGIC.len() as u64 || f.read_exact(&mut magic).is_err() || &magic != MAGIC || (len - 8) % RECORD != 0 {
        return Err(StoreError::Value(format!("{} is not a minute-bar file", path.display())));
    }
    Ok((len - 8) / RECORD)
}

fn ts_at(f: &mut File, i: u64) -> Result<i64> {
    f.seek(SeekFrom::Start(MAGIC.len() as u64 + i * RECORD))?;
    let mut b = [0u8; 8];
    f.read_exact(&mut b)?;
    Ok(i64::from_le_bytes(b))
}

/// The first record whose time is >= `target`.
fn lower_bound(f: &mut File, n: u64, target: i64) -> Result<u64> {
    let (mut lo, mut hi) = (0u64, n);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if ts_at(f, mid)? < target {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    Ok(lo)
}

fn read_all(path: &Path) -> Result<MinuteBars> {
    let mut f = File::open(path)?;
    let n = check_header(&mut f, path)?;
    let mut r = BufReader::new(f);
    let mut out = MinuteBars::default();
    let mut buf = [0u8; RECORD as usize];
    for _ in 0..n {
        r.read_exact(&mut buf)?;
        let (ts, v) = read_record(&buf);
        out.push(ts, v[0], v[1], v[2], v[3], v[4]);
    }
    Ok(out)
}

// ---- timeframes -----------------------------------------------------------------------------

#[derive(Default)]
struct Agg {
    open: Option<f64>,
    high: Option<f64>,
    low: Option<f64>,
    close: Option<f64>,
    volume: f64,
}

impl Agg {
    fn add(&mut self, v: &[f64; 5]) {
        // pandas' first/last/max/min/sum skip NaN
        if !v[0].is_nan() && self.open.is_none() {
            self.open = Some(v[0]);
        }
        if !v[1].is_nan() {
            self.high = Some(self.high.map_or(v[1], |h| h.max(v[1])));
        }
        if !v[2].is_nan() {
            self.low = Some(self.low.map_or(v[2], |l| l.min(v[2])));
        }
        if !v[3].is_nan() {
            self.close = Some(v[3]);
        }
        if !v[4].is_nan() {
            self.volume += v[4];
        }
    }
}

fn grouped(bars: &MinuteBars, label: impl Fn(NaiveDateTime) -> NaiveDateTime) -> MinuteBars {
    let mut groups: BTreeMap<NaiveDateTime, Agg> = BTreeMap::new();
    for i in 0..bars.len() {
        let (ts, v) = bars.row(i);
        groups.entry(label(ts)).or_default().add(&v);
    }
    let mut out = MinuteBars::default();
    for (ts, a) in groups {
        let nan = f64::NAN;
        out.push(ts, a.open.unwrap_or(nan), a.high.unwrap_or(nan), a.low.unwrap_or(nan), a.close.unwrap_or(nan), a.volume);
    }
    out
}

/// Bars of `minutes` anchored at the 09:15 open of each day (09:15, 09:20, ... for 5 minutes), labelled by
/// their start; only the minutes the source holds go into a bar.
pub fn resample(bars: &MinuteBars, minutes: i64) -> MinuteBars {
    if minutes <= 1 {
        return bars.clone();
    }
    grouped(bars, |ts| {
        let day = ts.date().and_time(NaiveTime::MIN);
        let anchor = day + Duration::hours(SESSION_OPEN.0 as i64) + Duration::minutes(SESSION_OPEN.1 as i64);
        let since_open = (ts - anchor).num_seconds().div_euclid(60);
        anchor + Duration::minutes(since_open.div_euclid(minutes) * minutes)
    })
}

/// Day bars from intraday bars, labelled by the day (midnight).
pub fn daily(bars: &MinuteBars) -> MinuteBars {
    grouped(bars, |ts| ts.date().and_time(NaiveTime::MIN))
}

pub fn full_days(store: &MinuteStore, series: &str) -> Result<BTreeSet<NaiveDate>> {
    Ok(store.coverage(series)?.into_iter().filter(|c| c.full).map(|c| c.day).collect())
}

/// Regular trading days: weekday sessions that opened by 10:00, short ones included. Muhurat sessions and
/// Saturday drills do not count.
pub fn session_days(store: &MinuteStore, series: &str) -> Result<BTreeSet<NaiveDate>> {
    let ten = NaiveTime::from_hms_opt(10, 0, 0).unwrap();
    Ok(store
        .coverage(series)?
        .into_iter()
        .filter(|c| c.day.weekday().num_days_from_monday() < 5 && c.first <= ten)
        .map(|c| c.day)
        .collect())
}

/// Minutes since 09:15 of a bar time (used by callers that bucket bars themselves).
pub fn minute_of_session(ts: NaiveDateTime) -> i64 {
    (ts.hour() as i64 * 60 + ts.minute() as i64) - (SESSION_OPEN.0 as i64 * 60 + SESSION_OPEN.1 as i64)
}
