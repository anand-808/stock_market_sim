//! Footprint candles (footprint.py): the volume traded at each price inside a candle, split into sellers
//! hitting the bid and buyers lifting the ask.
//!
//! Each tick's new volume (cumulative now minus cumulative before) is put at the last traded price and
//! classified by the quote that stood before the tick (Lee-Ready): at or above the ask is a buy, at or below
//! the bid a sell, in between by the side of the mid, and at the mid (or with no quote) by the tick rule.
//! Base bars are one minute; any timeframe and row size are built from them when asked. Bars are held in
//! memory and, once a recording folder is set, each closed one-minute bar is also appended to that day's
//! file (see [`FootprintBook::record_to`]), so a restart keeps the day and the history can train a model.

use chrono::{Duration, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Timelike};
use dcore::num::{py_floordiv, py_max, py_min, py_round, py_round0, py_sum};
use dcore::pyrand::PyRandom;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, Write as _};
use std::path::{Path, PathBuf};

/// NSE price step for options and futures.
pub const TICK: f64 = 0.05;
/// Candles are counted from the open, so 30-minute bars start 9:15.
pub const SESSION_ANCHOR: (u32, u32) = (9, 15);
/// About four sessions of one-minute bars per instrument.
pub const MAX_BASE_BARS: usize = 1500;
pub const NICE_ROWS: [f64; 16] = [0.05, 0.1, 0.2, 0.25, 0.5, 1.0, 2.0, 2.5, 5.0, 10.0, 20.0, 25.0, 50.0, 100.0, 250.0, 500.0];
pub const TIMEFRAMES: [i64; 6] = [1, 3, 5, 15, 30, 60];
pub const DEMO_CODE: &str = "DEMO";

fn anchor_time() -> NaiveTime {
    NaiveTime::from_hms_opt(SESSION_ANCHOR.0, SESSION_ANCHOR.1, 0).unwrap()
}

fn finite(v: Option<f64>) -> Option<f64> {
    v.filter(|x| x.is_finite())
}

/// A Python datetime, naive or aware (fixed offset), to microseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub wall: NaiveDateTime,
    pub offset: Option<FixedOffset>,
}

impl Stamp {
    pub fn naive(wall: NaiveDateTime) -> Self {
        Stamp { wall, offset: None }
    }

    pub fn aware(dt: &dcore::Dt) -> Self {
        Stamp { wall: dt.naive_local(), offset: Some(*dt.offset()) }
    }

    /// `datetime.combine(day, t, tzinfo=tz)`.
    pub fn combine(day: NaiveDate, t: NaiveTime, tz: Option<FixedOffset>) -> Self {
        Stamp { wall: day.and_time(t), offset: tz }
    }

    /// `datetime.fromisoformat(text)`.
    pub fn parse(text: &str) -> Option<Self> {
        crate::util::parse_iso_wall(text).map(|(wall, offset)| Stamp { wall, offset })
    }

    /// The point in time (UTC wall) for an aware stamp, the wall time for a naive one.
    fn instant(&self) -> NaiveDateTime {
        match self.offset {
            Some(o) => self.wall - Duration::seconds(o.local_minus_utc() as i64),
            None => self.wall,
        }
    }

    /// `isoformat()`.
    pub fn iso(&self) -> String {
        match self.offset {
            Some(o) => dcore::clock::dt_iso(&o.from_local_datetime(&self.wall).single().unwrap()),
            None => dcore::clock::naive_iso(&self.wall),
        }
    }

    pub fn date(&self) -> NaiveDate {
        self.wall.date()
    }

    pub fn add_micros(&self, us: i64) -> Self {
        Stamp { wall: self.wall + Duration::microseconds(us), offset: self.offset }
    }

    /// `(self - other)` in microseconds.
    pub fn micros_since(&self, other: &Stamp) -> i64 {
        let d = self.instant() - other.instant();
        d.num_microseconds().unwrap_or(i64::MAX)
    }
}

impl PartialOrd for Stamp {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.instant().cmp(&other.instant()))
    }
}

/// `timedelta(seconds=x)` in microseconds, rounded the way CPython does (half to even).
pub fn timedelta_seconds_us(x: f64) -> i64 {
    let intpart = x.trunc();
    let frac = x - intpart;
    let mut sum = (intpart as i64) * 1_000_000;
    if frac == 0.0 {
        return sum;
    }
    let dnum = 1_000_000.0 * frac;
    let ip = dnum.trunc();
    let leftover = dnum - ip;
    sum += ip as i64;
    if leftover != 0.0 {
        let mut whole = leftover.round();
        if (whole - leftover).abs() == 0.5 {
            let odd = (sum & 1) as f64;
            whole = 2.0 * ((leftover + odd) * 0.5).round() - odd;
        }
        sum += whole as i64;
    }
    sum
}

/// Price as a whole number of ticks, so float noise never splits one level in two.
fn key(price: f64) -> i64 {
    py_round0(price / TICK) as i64
}

/// +1 buy (lifted the ask), -1 sell (hit the bid), 0 unknown. See the module note.
pub fn classify(ltp: f64, bid: Option<f64>, ask: Option<f64>, prev_ltp: Option<f64>, prev_side: i32) -> i32 {
    if let (Some(bid), Some(ask)) = (finite(bid), finite(ask)) {
        if 0.0 < bid && bid < ask {
            if ltp >= ask {
                return 1;
            }
            if ltp <= bid {
                return -1;
            }
            let mid = (bid + ask) / 2.0;
            if ltp > mid + 1e-9 {
                return 1;
            }
            if ltp < mid - 1e-9 {
                return -1;
            }
        }
    }
    if let Some(prev) = finite(prev_ltp) {
        if ltp > prev + 1e-9 {
            return 1;
        }
        if ltp < prev - 1e-9 {
            return -1;
        }
    }
    prev_side
}

/// Insertion-ordered tick key -> [sell volume, buy volume].
#[derive(Clone, Debug, Default)]
struct Levels(Vec<(i64, [f64; 2])>);

impl Levels {
    fn cell(&mut self, k: i64) -> &mut [f64; 2] {
        let pos = match self.0.iter().position(|(x, _)| *x == k) {
            Some(p) => p,
            None => {
                self.0.push((k, [0.0, 0.0]));
                self.0.len() - 1
            }
        };
        &mut self.0[pos].1
    }

    fn get(&self, k: i64) -> [f64; 2] {
        self.0.iter().find(|(x, _)| *x == k).map(|(_, c)| *c).unwrap_or([0.0, 0.0])
    }
}

#[derive(Clone, Debug)]
struct Bar {
    start: Stamp,
    o: f64,
    h: f64,
    low: f64,
    c: f64,
    levels: Levels,
}

impl Bar {
    fn new(start: Stamp, o: f64, h: f64, low: f64, c: f64) -> Self {
        Bar { start, o, h, low, c, levels: Levels::default() }
    }

    fn add_price(&mut self, price: f64) {
        self.h = py_max(self.h, price);
        self.low = py_min(self.low, price);
        self.c = price;
    }

    fn add_volume(&mut self, price: f64, qty: f64, side: i32) {
        let cell = self.levels.cell(key(price));
        if side > 0 {
            cell[1] += qty;
        } else if side < 0 {
            cell[0] += qty;
        } else {
            // nothing to go by: half each
            cell[0] += qty / 2.0;
            cell[1] += qty / 2.0;
        }
    }
}

#[derive(Clone, Debug)]
struct Instrument {
    code: String,
    symbol: String,
    bars: std::collections::VecDeque<Bar>,
    last_cum: Option<f64>,
    last_ltp: Option<f64>,
    last_bid: Option<f64>,
    last_ask: Option<f64>,
    last_side: i32,
    ticks: i64,
    last_ts: Option<Stamp>,
    /// start of the newest bar already written to the recording (bars up to it are on disk)
    written: Option<NaiveDateTime>,
    /// the day the cumulative delta counts from, and its value after the last written bar
    cum_day: Option<NaiveDate>,
    cum_delta: f64,
}

/// The recording file of one day.
pub fn day_file(dir: &Path, day: NaiveDate) -> PathBuf {
    dir.join(format!("footprint-{}.jsonl", dcore::clock::date_iso(day)))
}

/// A volume as a whole number when it is one (keeps the files small).
fn qty_json(x: f64) -> Value {
    if x.fract() == 0.0 && x.abs() < 1e15 {
        json!(x as i64)
    } else {
        json!(py_round(x, 2))
    }
}

/// The record of a closed one-minute bar: OHLC, volume, buy and sell volume, delta, the day's cumulative
/// delta, POC, value area, the diagonal imbalances (3 to 1) and stacks of 3 or more as the tab draws them,
/// whether the high and low are unfinished auctions, and every traded price as [price, sell, buy].
fn bar_record(code: &str, symbol: &str, bar: &Bar, cum_delta: f64) -> Value {
    let c = candle(bar, TICK, 3.0, 3);
    let mut levels: Vec<(f64, f64, f64)> =
        bar.levels.0.iter().filter(|(_, v)| v[0] > 0.0 || v[1] > 0.0).map(|(k, v)| (py_round(*k as f64 * TICK, 2), v[0], v[1])).collect();
    levels.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let buy: f64 = levels.iter().map(|l| l.2).sum();
    let sell: f64 = levels.iter().map(|l| l.1).sum();
    json!({
        "code": code, "symbol": symbol, "t": bar.start.iso(),
        "o": bar.o, "h": bar.h, "l": bar.low, "c": bar.c,
        "vol": qty_json(buy + sell), "buy": qty_json(buy), "sell": qty_json(sell), "delta": qty_json(buy - sell),
        "cum_delta": qty_json(cum_delta), "poc": c.poc, "va_high": c.va_high, "va_low": c.va_low,
        "imb_buy": c.levels.iter().filter(|l| l.bi).count(), "imb_sell": c.levels.iter().filter(|l| l.si).count(),
        "stacks": c.stacks.iter().map(|s| json!([s.side, s.high, s.low])).collect::<Vec<_>>(),
        "unfinished_high": c.unfinished_high, "unfinished_low": c.unfinished_low,
        "levels": levels.iter().map(|(p, s, b)| json!([p, qty_json(*s), qty_json(*b)])).collect::<Vec<_>>(),
    })
}

/// The record of the instrument's newest bar if it is not written yet (and marks it written).
fn record_last(inst: &mut Instrument) -> Option<(NaiveDate, String)> {
    let bar = inst.bars.back()?;
    let start = bar.start.instant();
    if inst.written.is_some_and(|w| w >= start) {
        return None;
    }
    let day = bar.start.date();
    if inst.cum_day != Some(day) {
        inst.cum_day = Some(day);
        inst.cum_delta = 0.0;
    }
    let delta: f64 = bar.levels.0.iter().map(|(_, v)| v[1] - v[0]).sum();
    inst.cum_delta += delta;
    inst.written = Some(start);
    let line = serde_json::to_string(&bar_record(&inst.code, &inst.symbol, bar, inst.cum_delta)).ok()?;
    Some((day, line))
}

/// Append records to their days' files, one line each.
fn append_lines(dir: &Path, lines: Vec<(NaiveDate, String)>) {
    let mut by_day: Vec<(NaiveDate, String)> = vec![];
    for (day, line) in lines {
        match by_day.iter_mut().find(|(d, _)| *d == day) {
            Some((_, text)) => {
                text.push_str(&line);
                text.push('\n');
            }
            None => by_day.push((day, line + "\n")),
        }
    }
    for (day, text) in by_day {
        let path = day_file(dir, day);
        let res = std::fs::OpenOptions::new().create(true).append(true).open(&path).and_then(|mut f| f.write_all(text.as_bytes()));
        if let Err(e) = res {
            log::error!("footprint recording: cannot write {}: {e}", path.display());
        }
    }
}

/// Gzip the recordings of days before `today` (`footprint-DAY.jsonl` -> `footprint-DAY.jsonl.gz`); a day's
/// text shrinks about tenfold. Python reads either with `gzip.open` or `pandas.read_json(lines=True)`.
pub fn compact_old_days(dir: &Path, today: NaiveDate) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let today_name = day_file(dir, today);
    for e in entries.flatten() {
        let path = e.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !(name.starts_with("footprint-") && name.ends_with(".jsonl")) || path == today_name {
            continue;
        }
        let gz = path.with_extension("jsonl.gz");
        let res = (|| -> std::io::Result<()> {
            let data = std::fs::read(&path)?;
            // a day recorded in two goes appends a second gzip member: gzip readers read them as one file
            let f = std::fs::OpenOptions::new().create(true).append(true).open(&gz)?;
            let mut enc = flate2::write::GzEncoder::new(f, flate2::Compression::new(6));
            enc.write_all(&data)?;
            enc.finish()?.sync_all()?;
            std::fs::remove_file(&path)?;
            Ok(())
        })();
        if let Err(err) = res {
            log::error!("footprint recording: cannot gzip {}: {err}", path.display());
        }
    }
}

fn minute(ts: &Stamp) -> Stamp {
    Stamp { wall: ts.wall.with_second(0).unwrap().with_nanosecond(0).unwrap(), offset: ts.offset }
}

/// Start of the `tf`-minute candle holding `ts`, counted from 9:15 that day.
fn bucket(ts: &Stamp, tf: i64) -> Stamp {
    let anchor = Stamp::combine(ts.date(), anchor_time(), ts.offset);
    let secs = ts.micros_since(&anchor) as f64 / 1e6;
    let mins = (secs / 60.0).floor() as i64;
    anchor.add_micros(mins.div_euclid(tf) * tf * 60_000_000)
}

/// Smallest round row size that gives a typical candle at most `per_candle` rows and keeps the whole window
/// within `max_rows`.
pub fn auto_row(lows: &[f64], highs: &[f64], per_candle: f64, max_rows: f64) -> f64 {
    if lows.is_empty() {
        return TICK;
    }
    let max_h = highs[1..].iter().fold(highs[0], |acc, &x| if x > acc { x } else { acc });
    let min_l = lows[1..].iter().fold(lows[0], |acc, &x| if x < acc { x } else { acc });
    let span = max_h - min_l;
    let mut ranges: Vec<f64> = highs.iter().zip(lows).map(|(h, l)| h - l).collect();
    ranges.sort_by(|a, b| a.total_cmp(b));
    let typical = ranges[ranges.len() / 2];
    for step in NICE_ROWS {
        if typical / step <= per_candle && span / step <= max_rows {
            return step;
        }
    }
    NICE_ROWS[NICE_ROWS.len() - 1]
}

/// One price row of a footprint candle.
#[derive(Clone, Debug, PartialEq)]
pub struct Level {
    pub p: f64,
    pub sell: f64,
    pub buy: f64,
    /// buy imbalance (diagonal)
    pub bi: bool,
    /// sell imbalance (diagonal)
    pub si: bool,
}

/// A run of `stack` or more imbalances on one side.
#[derive(Clone, Debug, PartialEq)]
pub struct Stack {
    pub side: &'static str,
    pub high: f64,
    pub low: f64,
}

/// One plain-language note: tone "buy", "sell" or "info".
#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    pub tone: &'static str,
    pub text: String,
}

/// One footprint candle as the page gets it.
#[derive(Clone, Debug, PartialEq)]
pub struct Candle {
    pub t: String,
    pub o: f64,
    pub h: f64,
    pub l: f64,
    pub c: f64,
    pub levels: Vec<Level>,
    pub volume: f64,
    pub delta: f64,
    pub delta_pct: f64,
    pub poc: Option<f64>,
    pub va_high: Option<f64>,
    pub va_low: Option<f64>,
    pub stacks: Vec<Stack>,
    pub unfinished_high: bool,
    pub unfinished_low: bool,
    pub cum_delta: f64,
    pub notes: Vec<Note>,
}

impl Candle {
    pub fn to_value(&self) -> Value {
        json!({
            "t": self.t, "o": self.o, "h": self.h, "l": self.l, "c": self.c,
            "levels": self.levels.iter().map(|lv| json!({"p": lv.p, "sell": lv.sell, "buy": lv.buy, "bi": lv.bi, "si": lv.si})).collect::<Vec<_>>(),
            "volume": self.volume,
            "delta": self.delta,
            "delta_pct": self.delta_pct,
            "poc": self.poc,
            "va_high": self.va_high, "va_low": self.va_low,
            "stacks": self.stacks.iter().map(|s| json!({"side": s.side, "high": s.high, "low": s.low})).collect::<Vec<_>>(),
            "unfinished_high": self.unfinished_high,
            "unfinished_low": self.unfinished_low,
            "cum_delta": self.cum_delta,
            "notes": self.notes.iter().map(|n| json!({"tone": n.tone, "text": n.text})).collect::<Vec<_>>(),
        })
    }
}

/// The answer of [`FootprintBook::view`].
#[derive(Clone, Debug, PartialEq)]
pub struct FootprintView {
    pub code: String,
    pub symbol: String,
    pub tf: i64,
    pub row: f64,
    pub row_auto: bool,
    /// None for an instrument with no ticks (the key is then left out)
    pub ratio: Option<f64>,
    pub stack: Option<i64>,
    pub candles: Vec<Candle>,
}

impl FootprintView {
    pub fn to_value(&self) -> Value {
        let candles: Vec<Value> = self.candles.iter().map(Candle::to_value).collect();
        match (self.ratio, self.stack) {
            (Some(ratio), Some(stack)) => json!({
                "code": self.code, "symbol": self.symbol, "tf": self.tf, "row": self.row, "row_auto": self.row_auto,
                "ratio": ratio, "stack": stack, "candles": candles,
            }),
            _ => json!({"code": self.code, "symbol": self.symbol, "candles": candles, "tf": self.tf, "row": self.row,
                        "row_auto": self.row_auto}),
        }
    }
}

/// One instrument in [`FootprintBook::instruments`].
#[derive(Clone, Debug, PartialEq)]
pub struct InstrumentInfo {
    pub code: String,
    pub symbol: String,
    pub bars: usize,
    pub ticks: i64,
    pub last: Option<f64>,
    pub last_ts: Option<String>,
}

impl InstrumentInfo {
    pub fn to_value(&self) -> Value {
        json!({"code": self.code, "symbol": self.symbol, "bars": self.bars, "ticks": self.ticks, "last": self.last,
               "last_ts": self.last_ts})
    }
}

#[derive(Default)]
struct BookState {
    inst: Vec<Instrument>,
    index: HashMap<String, usize>,
    /// where closed one-minute bars are recorded, one file a day
    record_dir: Option<PathBuf>,
}

/// Collects ticks into one-minute footprint bars and serves footprint candles.
#[derive(Default)]
pub struct FootprintBook {
    state: Mutex<BookState>,
}

impl FootprintBook {
    pub fn new() -> Self {
        Self::default()
    }

    // ---- input ------------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn add_tick(&self, code: &str, ts: Stamp, ltp: Option<f64>, bid: Option<f64>, ask: Option<f64>, cum_volume: Option<f64>, symbol: &str) {
        let Some(ltp) = finite(ltp) else { return };
        if code.is_empty() || ltp <= 0.0 {
            return;
        }
        let mut lines: Vec<(NaiveDate, String)> = vec![];
        let mut guard = self.state.lock();
        let st = &mut *guard;
        let record_dir = st.record_dir.clone();
        let i = match st.index.get(code) {
            Some(&i) => {
                if !symbol.is_empty() {
                    st.inst[i].symbol = symbol.to_string();
                }
                i
            }
            None => {
                st.inst.push(Instrument {
                    code: code.to_string(),
                    symbol: if symbol.is_empty() { code } else { symbol }.to_string(),
                    bars: Default::default(),
                    last_cum: None,
                    last_ltp: None,
                    last_bid: None,
                    last_ask: None,
                    last_side: 0,
                    ticks: 0,
                    last_ts: None,
                    written: None,
                    cum_day: None,
                    cum_delta: 0.0,
                });
                st.index.insert(code.to_string(), st.inst.len() - 1);
                st.inst.len() - 1
            }
        };
        let inst = &mut st.inst[i];
        let mut ts = ts;
        if let Some(last) = inst.last_ts {
            if ts < last {
                ts = last; // a late tick goes in the current bar, never back in time
            }
        }
        let mut qty = 0.0;
        if let Some(cum) = finite(cum_volume) {
            if let Some(last) = inst.last_cum {
                if cum > last {
                    qty = cum - last;
                }
            }
            // Smaller than before means a new session's count: take it as the new baseline.
            inst.last_cum = Some(cum);
        }
        if qty > 0.0 || !inst.bars.is_empty() {
            let start = minute(&ts);
            let same = inst.bars.back().is_some_and(|b| b.start.instant() == start.instant());
            if same {
                inst.bars.back_mut().unwrap().add_price(ltp);
            } else {
                if record_dir.is_some() {
                    if let Some(line) = record_last(inst) {
                        lines.push(line);
                    }
                }
                inst.bars.push_back(Bar::new(start, ltp, ltp, ltp, ltp));
                while inst.bars.len() > MAX_BASE_BARS {
                    inst.bars.pop_front();
                }
            }
            if qty > 0.0 {
                let side = classify(ltp, inst.last_bid, inst.last_ask, inst.last_ltp, inst.last_side);
                inst.bars.back_mut().unwrap().add_volume(ltp, qty, side);
                if side != 0 {
                    inst.last_side = side;
                }
            }
        }
        inst.last_ltp = Some(ltp);
        if let (Some(b), Some(a)) = (finite(bid), finite(ask)) {
            if 0.0 < b && b < a {
                inst.last_bid = Some(b);
                inst.last_ask = Some(a);
            }
        }
        inst.ticks += 1;
        inst.last_ts = Some(ts);
        drop(guard);
        if let Some(dir) = record_dir {
            append_lines(&dir, lines);
        }
    }

    // ---- recording ----------------------------------------------------------------------------

    /// Record every closed one-minute bar to `dir`, one JSON-lines file a day (`footprint-YYYY-MM-DD.jsonl`),
    /// and load today's bars back from it, so a restart loses at most the minute in progress. Earlier days'
    /// files are gzipped. Returns the number of bars loaded.
    pub fn record_to(&self, dir: &Path, today: NaiveDate) -> usize {
        if let Err(e) = std::fs::create_dir_all(dir) {
            log::error!("footprint recording off: cannot make {}: {e}", dir.display());
            return 0;
        }
        compact_old_days(dir, today);
        let loaded = self.load_day(dir, today);
        self.state.lock().record_dir = Some(dir.to_path_buf());
        loaded
    }

    /// Write the newest bar of each instrument once its minute is over (`grace_s` seconds after it ended), so
    /// a quiet instrument's last bar is saved without waiting for its next tick. The server's beat calls this.
    pub fn flush_closed(&self, now: &Stamp, grace_s: i64) -> usize {
        let mut lines = vec![];
        let dir = {
            let mut st = self.state.lock();
            let Some(dir) = st.record_dir.clone() else { return 0 };
            for inst in st.inst.iter_mut() {
                let Some(bar) = inst.bars.back() else { continue };
                if now.micros_since(&bar.start) >= (60 + grace_s) * 1_000_000 {
                    if let Some(line) = record_last(inst) {
                        lines.push(line);
                    }
                }
            }
            dir
        };
        let n = lines.len();
        append_lines(&dir, lines);
        n
    }

    /// Put the bars of `day`'s recording back in the book (instruments it does not hold yet, or bars older
    /// than the ones it holds). Their volume baseline is left unset, so the first tick after a restart only
    /// sets it and is not counted twice.
    pub fn load_day(&self, dir: &Path, day: NaiveDate) -> usize {
        let path = day_file(dir, day);
        let Ok(f) = std::fs::File::open(&path) else { return 0 };
        let mut n = 0;
        let mut guard = self.state.lock();
        let st = &mut *guard;
        for line in std::io::BufReader::new(f).lines() {
            let Ok(line) = line else { break };
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue }; // a half-written last line
            let (Some(code), Some(t)) = (v["code"].as_str(), v["t"].as_str().and_then(Stamp::parse)) else { continue };
            let num = |k: &str| v[k].as_f64();
            let (Some(o), Some(h), Some(low), Some(c)) = (num("o"), num("h"), num("l"), num("c")) else { continue };
            let i = match st.index.get(code) {
                Some(&i) => i,
                None => {
                    st.inst.push(Instrument {
                        code: code.to_string(),
                        symbol: v["symbol"].as_str().unwrap_or(code).to_string(),
                        bars: Default::default(),
                        last_cum: None,
                        last_ltp: None,
                        last_bid: None,
                        last_ask: None,
                        last_side: 0,
                        ticks: 0,
                        last_ts: None,
                        written: None,
                        cum_day: None,
                        cum_delta: 0.0,
                    });
                    st.index.insert(code.to_string(), st.inst.len() - 1);
                    st.inst.len() - 1
                }
            };
            let inst = &mut st.inst[i];
            if inst.bars.back().is_some_and(|b| b.start.instant() >= t.instant()) {
                continue; // already held (a line written twice, or the book has newer bars)
            }
            let mut bar = Bar::new(t, o, h, low, c);
            for lv in v["levels"].as_array().into_iter().flatten() {
                let (Some(p), Some(sell), Some(buy)) = (lv[0].as_f64(), lv[1].as_f64(), lv[2].as_f64()) else { continue };
                let cell = bar.levels.cell(key(p));
                cell[0] += sell;
                cell[1] += buy;
            }
            inst.bars.push_back(bar);
            while inst.bars.len() > MAX_BASE_BARS {
                inst.bars.pop_front();
            }
            inst.written = Some(t.instant());
            inst.cum_day = Some(t.date());
            inst.cum_delta = v["cum_delta"].as_f64().unwrap_or(inst.cum_delta);
            inst.last_ltp = Some(c);
            if inst.last_ts.is_none_or(|x| x < t) {
                inst.last_ts = Some(t);
            }
            n += 1;
        }
        n
    }

    // ---- output -----------------------------------------------------------------------------

    pub fn last_price(&self, code: &str) -> Option<f64> {
        let st = self.state.lock();
        st.index.get(code).and_then(|&i| st.inst[i].last_ltp)
    }

    /// Instruments with bars, newest tick first.
    pub fn instruments(&self) -> Vec<InstrumentInfo> {
        let mut out: Vec<InstrumentInfo> = {
            let st = self.state.lock();
            st.inst
                .iter()
                .filter(|i| !i.bars.is_empty())
                .map(|i| InstrumentInfo {
                    code: i.code.clone(),
                    symbol: i.symbol.clone(),
                    bars: i.bars.len(),
                    ticks: i.ticks,
                    last: i.last_ltp,
                    last_ts: i.last_ts.map(|t| t.iso()),
                })
                .collect()
        };
        out.sort_by(|a, b| b.last_ts.as_deref().unwrap_or("").cmp(a.last_ts.as_deref().unwrap_or("")));
        out
    }

    /// Footprint candles for `code`: the last `count` candles of `tf` minutes, prices grouped into rows of
    /// `row` (None picks one that fits). Python defaults: tf 5, count 12, ratio 3.0, stack 3.
    pub fn view(&self, code: &str, tf: i64, row: Option<f64>, count: i64, ratio: f64, stack: i64) -> FootprintView {
        let tf = if TIMEFRAMES.contains(&tf) { tf } else { 5 };
        let count = count.clamp(1, 60) as usize;
        let ratio = py_max(1.5, ratio);
        let (symbol, merged) = {
            let st = self.state.lock();
            let Some(&i) = st.index.get(code) else {
                let shown = match row {
                    Some(r) if r != 0.0 => r,
                    _ => TICK,
                };
                return FootprintView {
                    code: code.into(),
                    symbol: code.into(),
                    tf,
                    row: shown,
                    row_auto: row.is_none(),
                    ratio: None,
                    stack: None,
                    candles: vec![],
                };
            };
            let inst = &st.inst[i];
            let mut merged: Vec<Bar> = vec![];
            for bar in &inst.bars {
                let start = bucket(&bar.start, tf);
                let same = merged.last().is_some_and(|m| m.start.instant() == start.instant());
                if !same {
                    merged.push(Bar::new(start, bar.o, bar.h, bar.low, bar.c));
                } else {
                    let m = merged.last_mut().unwrap();
                    m.h = py_max(m.h, bar.h);
                    m.low = py_min(m.low, bar.low);
                    m.c = bar.c;
                }
                let m = merged.last_mut().unwrap();
                for (k, [s, b]) in &bar.levels.0 {
                    let cell = m.levels.cell(*k);
                    cell[0] += s;
                    cell[1] += b;
                }
            }
            (inst.symbol.clone(), merged)
        };
        let bars = &merged[merged.len().saturating_sub(count)..];
        let row_auto = !matches!(row, Some(r) if r.is_finite() && r > 0.0);
        let mut row = row.unwrap_or(0.0);
        if row_auto {
            let lows: Vec<f64> = bars.iter().map(|b| b.low).collect();
            let highs: Vec<f64> = bars.iter().map(|b| b.h).collect();
            row = auto_row(&lows, &highs, 12.0, 100.0);
        }
        let row = py_max(TICK, py_round0(row / TICK) * TICK);
        let mut candles: Vec<Candle> = bars.iter().map(|b| candle(b, row, ratio, stack)).collect();
        let mut cum = 0.0;
        for c in candles.iter_mut() {
            cum += c.delta;
            c.cum_delta = cum;
        }
        for i in 0..candles.len() {
            let notes = read_candle(&candles[i], if i > 0 { Some(&candles[i - 1]) } else { None }, row);
            candles[i].notes = notes;
        }
        FootprintView { code: code.into(), symbol, tf, row, row_auto, ratio: Some(ratio), stack: Some(stack), candles }
    }
}

fn row_of(price: f64, row: f64) -> f64 {
    py_round((price / row + 1e-9).floor() * row, 2)
}

fn candle(bar: &Bar, row: f64, ratio: f64, stack: i64) -> Candle {
    let mut rows: Vec<(f64, [f64; 2])> = vec![];
    for (k, [s, b]) in &bar.levels.0 {
        let p = row_of(*k as f64 * TICK, row);
        let pos = match rows.iter().position(|(x, _)| *x == p) {
            Some(i) => i,
            None => {
                rows.push((p, [0.0, 0.0]));
                rows.len() - 1
            }
        };
        rows[pos].1[0] += s;
        rows[pos].1[1] += b;
    }
    let (top, bottom) = (row_of(bar.h, row), row_of(bar.low, row));
    let n = (py_round0((top - bottom) / row) as i64 + 1).max(0) as usize;
    let prices: Vec<f64> = (0..n).map(|i| py_round(top - i as f64 * row, 2)).collect(); // high to low
    let cell_at = |p: f64| rows.iter().find(|(x, _)| *x == p).map(|(_, c)| *c).unwrap_or([0.0, 0.0]);
    let sell: Vec<f64> = prices.iter().map(|&p| cell_at(p)[0]).collect();
    let buy: Vec<f64> = prices.iter().map(|&p| cell_at(p)[1]).collect();
    let mut levels = Vec::with_capacity(n);
    for i in 0..n {
        // Diagonal comparison: buyers at a price against sellers one row lower, and sellers against buyers
        // one row higher, because the ask at a price faces the bid one step below it.
        let bi = i + 1 < n && buy[i] > 0.0 && buy[i] >= ratio * py_max(sell[i + 1], 1.0);
        let si = i > 0 && sell[i] > 0.0 && sell[i] >= ratio * py_max(buy[i - 1], 1.0);
        levels.push(Level { p: prices[i], sell: sell[i], buy: buy[i], bi, si });
    }
    let (sum_sell, sum_buy) = (py_sum(sell.iter().copied()), py_sum(buy.iter().copied()));
    let vol = sum_sell + sum_buy;
    let delta = sum_buy - sum_sell;
    let totals: Vec<f64> = sell.iter().zip(&buy).map(|(s, b)| s + b).collect();
    let poc_i = if vol > 0.0 && n > 0 {
        let half = n as f64 / 2.0;
        let keyf = |i: usize| (totals[i], -(i as f64 - half).abs());
        let mut best = 0;
        for i in 1..n {
            let (a, b) = (keyf(i), keyf(best));
            if a.0 > b.0 || (a.0 == b.0 && a.1 > b.1) {
                best = i;
            }
        }
        Some(best)
    } else {
        None
    };
    let (mut va_hi, mut va_lo) = (None, None);
    if let Some(poc) = poc_i {
        // value area: rows around the POC holding 70% of the volume
        let (mut lo_i, mut hi_i) = (poc, poc);
        let mut acc = totals[poc];
        while acc < 0.7 * vol && (hi_i > 0 || lo_i < n - 1) {
            let up = if hi_i > 0 { totals[hi_i - 1] } else { -1.0 };
            let dn = if lo_i < n - 1 { totals[lo_i + 1] } else { -1.0 };
            if up >= dn {
                hi_i -= 1;
                acc += up;
            } else {
                lo_i += 1;
                acc += dn;
            }
        }
        va_hi = Some(prices[hi_i]);
        va_lo = Some(prices[lo_i]);
    }
    let mut stacks = vec![];
    for side in ["buy", "sell"] {
        let mut run: usize = 0;
        for i in 0..=n {
            let flag = i < n && if side == "buy" { levels[i].bi } else { levels[i].si };
            if flag {
                run += 1;
                continue;
            }
            if run > 0 && run as i64 >= stack {
                stacks.push(Stack { side, high: prices[i - run], low: prices[i - 1] });
            }
            run = 0;
        }
    }
    let hi_cell = bar.levels.get(key(bar.h));
    let lo_cell = bar.levels.get(key(bar.low));
    Candle {
        t: bar.start.iso(),
        o: bar.o,
        h: bar.h,
        l: bar.low,
        c: bar.c,
        levels,
        volume: vol,
        delta,
        delta_pct: if vol != 0.0 { delta / vol * 100.0 } else { 0.0 },
        poc: poc_i.map(|i| prices[i]),
        va_high: va_hi,
        va_low: va_lo,
        stacks,
        // Unfinished auction: both sides still trading at the exact extreme price, so it often returns.
        unfinished_high: bar.h > bar.low && hi_cell[0] > 0.0 && hi_cell[1] > 0.0,
        unfinished_low: bar.h > bar.low && lo_cell[0] > 0.0 && lo_cell[1] > 0.0,
        cum_delta: 0.0,
        notes: vec![],
    }
}

/// `f"{v:,.2f}"` without trailing zeros.
fn fmt(v: f64) -> String {
    let s = crate::util::format_fixed(v, ",.2f");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn note(tone: &'static str, text: impl Into<String>) -> Note {
    Note { tone, text: text.into() }
}

/// Plain-language reading of one footprint candle: what the order flow inside it says.
pub fn read_candle(c: &Candle, prev: Option<&Candle>, row: f64) -> Vec<Note> {
    use crate::util::format_fixed;
    let mut notes = vec![];
    let vol = c.volume;
    if vol <= 0.0 {
        return vec![note("info", "No volume traded in this candle yet.")];
    }
    let up = c.c > c.o;
    let down = c.c < c.o;
    let dp = c.delta_pct;
    let side = if c.delta > 0.0 { "buy" } else { "sell" };
    let who = if c.delta > 0.0 { "Buyers" } else { "Sellers" };
    let delta_txt = format_fixed(c.delta, "+,.0f");
    let dp_txt = format_fixed(dp, "+.0f");
    if dp.abs() >= 15.0 {
        notes.push(note(side, format!("{who} in control: delta {delta_txt} ({dp_txt}% of volume).")));
    } else {
        notes.push(note("info", format!("Two-sided trade: delta {delta_txt} ({dp_txt}% of volume).")));
    }
    // Divergence: the candle's colour disagrees with who was aggressive.
    if up && c.delta < 0.0 && dp.abs() >= 10.0 {
        notes.push(note("sell", "Price closed up on negative delta: sellers were hitting bids into the rise but passive buyers held it (absorption). Watch for the rise to stall."));
    } else if down && c.delta > 0.0 && dp.abs() >= 10.0 {
        notes.push(note("buy", "Price closed down on positive delta: buyers lifted offers but passive sellers absorbed them. Watch for the fall to stall."));
    }
    let span = c.h - c.l;
    if let Some(poc) = c.poc {
        if span >= 2.0 * row {
            let at = if span != 0.0 { (poc + row / 2.0 - c.l) / span } else { 0.5 };
            if at >= 0.67 {
                notes.push(note(
                    if down { "buy" } else { "info" },
                    format!(
                        "Most volume (POC {}) sits in the upper part: trade was accepted high{}",
                        fmt(poc),
                        if down { ", the fall came on little volume." } else { "." }
                    ),
                ));
            } else if at <= 0.33 {
                notes.push(note(
                    if up { "sell" } else { "info" },
                    format!(
                        "Most volume (POC {}) sits in the lower part: trade was accepted low{}",
                        fmt(poc),
                        if up { ", the rise came on little volume." } else { "." }
                    ),
                ));
            }
        }
    }
    for s in &c.stacks {
        let rng = format!("{}–{}", fmt(s.low), fmt(s.high + row - TICK));
        if s.side == "buy" {
            notes.push(note("buy", format!("Stacked buy imbalances at {rng}: aggressive buyers stepped up level after level. That zone often acts as support on a retest.")));
        } else {
            notes.push(note("sell", format!("Stacked sell imbalances at {rng}: aggressive sellers pressed level after level. That zone often acts as resistance on a retest.")));
        }
    }
    if c.unfinished_high {
        notes.push(note("info", format!("Unfinished auction at the high ({}): both sides still trading there, price often comes back to it.", fmt(c.h))));
    }
    if c.unfinished_low {
        notes.push(note("info", format!("Unfinished auction at the low ({}): both sides still trading there, price often comes back to it.", fmt(c.l))));
    }
    if let Some(prev) = prev {
        if prev.volume > 0.0 {
            if c.h > prev.h && c.delta < 0.0 && prev.delta > 0.0 {
                notes.push(note("sell", "New high without buyer delta: the push up is not backed by aggressive buying."));
            } else if c.l < prev.l && c.delta > 0.0 && prev.delta < 0.0 {
                notes.push(note("buy", "New low without seller delta: the push down is not backed by aggressive selling."));
            }
        }
    }
    notes
}

// ---- demo ---------------------------------------------------------------------------------------

/// A practice session of Nifty-futures-like ticks, reproducible from the seed (draws in the Python order).
/// Python defaults: seed 7, minutes 118, start_price 24000.0.
pub fn demo_book(day: NaiveDate, tz: Option<FixedOffset>, seed: i64, minutes: i64, start_price: f64) -> FootprintBook {
    const PHASES: [&str; 5] = ["up", "down", "balance", "absorb_up", "absorb_down"];
    const SPREADS: [i64; 6] = [1, 2, 2, 3, 4, 6];
    const SIZES: [i64; 10] = [1, 1, 1, 2, 2, 3, 5, 8, 13, 20];
    let mut rng = PyRandom::new(seed);
    let book = FootprintBook::new();
    let anchor = Stamp::combine(day, anchor_time(), tz);
    let mut ts = anchor;
    let (mut price, mut cum) = (start_price, 0.0f64);
    let mut phases: Vec<&str> = vec![];
    while (phases.len() as i64) * 15 < minutes {
        phases.push(PHASES[rng.choice_index(PHASES.len())]);
    }
    book.add_tick(DEMO_CODE, ts, Some(price), Some(price - 0.5), Some(price + 0.5), Some(cum), "Demo: Nifty futures (practice)");
    let end = ts.add_micros(minutes * 60_000_000);
    while ts < end {
        let secs = ts.micros_since(&anchor) as f64 / 1e6;
        let phase = phases[py_floordiv(secs, 900.0) as usize];
        ts = ts.add_micros(timedelta_seconds_us(rng.uniform(0.5, 3.0)));
        let (bias, drift) = match phase {
            "up" => (0.62, 0.35),
            "down" => (0.38, -0.35),
            "balance" => (0.5, 0.0),
            "absorb_up" => (0.38, 0.2),
            _ => (0.62, -0.2),
        };
        let aggressor_buy = rng.random() < bias;
        price = py_max(1.0, py_round0((price + rng.gauss(drift * 0.15, 0.8)) / TICK) * TICK);
        let spread = TICK * SPREADS[rng.choice_index(SPREADS.len())] as f64;
        let bid = py_round(py_round0((price - spread / 2.0) / TICK) * TICK, 2);
        let ask = py_round(bid + spread, 2);
        let trade = if aggressor_buy { ask } else { bid };
        cum += (75 * SIZES[rng.choice_index(SIZES.len())]) as f64;
        // The quote that classifies a trade is the one standing before it: post it first.
        let last = book.last_price(DEMO_CODE).filter(|&x| x != 0.0).unwrap_or(trade);
        book.add_tick(DEMO_CODE, ts, Some(last), Some(bid), Some(ask), None, "");
        book.add_tick(DEMO_CODE, ts, Some(trade), Some(bid), Some(ask), Some(cum), "");
    }
    book
}
