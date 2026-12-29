//! Nifty 1-minute bars for the Charts page, kept in the desk database (chart_data.py).
//!
//! The bars come from INDstocks' 1-minute candles while its daily token is valid; a finished day is stored in
//! the table `chart_bars` and never fetched again (and kept in memory), today is fetched again at most every 20
//! seconds, and a past day the download left short only every 30 minutes. Without a
//! token the page still gets whatever is stored, and for days with nothing stored, 1-minute bars built from the
//! desk's own recorded spot ticks. Algo trades are sent with the bars as markers, the open trades' stops and
//! targets as levels, and on request one rule's backtest trades (trained/algo_backtest_trades.json).
//!
//! The desk's lock is the connection's own mutex here: it is held only around database work, never during a
//! download.

use crate::history_days::{BrokerGet, IndstocksHistory};
use crate::util::{py_str, sql_to_json, Result};
use chrono::NaiveDate;
use dcore::clock::{market_zone, monotonic, now_local, previous_trading_days, session_bounds, Dt, Holidays};
use dcore::pyjson::{onum, truthy};
use dcore::Settings;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use rusqlite::{params, Connection};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS chart_bars (
    symbol TEXT NOT NULL,
    ts INTEGER NOT NULL,
    o REAL, h REAL, l REAL, c REAL,
    PRIMARY KEY (symbol, ts)
);
";
pub const NIFTY_CODE: &str = "NIDX_40000001";
pub const VIX_CODE: &str = "NIDX_40000107";
/// A stored day with at least this many 1-minute bars counts as complete.
pub const FULL_DAY: i64 = 370;
pub const TODAY_REFRESH_SECONDS: f64 = 20.0;
/// A past day the download left short is asked for again after this long, not every minute.
pub const PAST_RETRY_SECONDS: f64 = 1800.0;
pub const LINKS: [(&str, &str); 3] = [
    ("groww", "https://groww.in/charts/indices/nifty"),
    ("groww_options", "https://groww.in/options/nifty"),
    ("tradingview", "https://www.tradingview.com/chart/?symbol=NSE%3ANIFTY"),
];

/// The chart links of the process's index (Nifty: [`LINKS`]; the others from the index's Groww page and
/// TradingView symbol).
pub fn links() -> [(&'static str, String); 3] {
    let u = dcore::underlyings::active();
    if u.is_nifty() {
        return LINKS.map(|(k, v)| (k, v.to_string()));
    }
    [
        ("groww", format!("https://groww.in/charts/indices/{}", u.groww_slug)),
        ("groww_options", format!("https://groww.in/options/{}", u.groww_slug)),
        ("tradingview", format!("https://www.tradingview.com/chart/?symbol={}", u.tradingview.replace(':', "%3A"))),
    ]
}

/// trained/algo_backtest_trades.json of the process's index (None when its model folder cannot be found;
/// Bank Nifty has none: no rule passed its gate).
pub fn backtest_trades_path() -> Option<PathBuf> {
    dcore::trained::models_dir().map(|d| d.join("algo_backtest_trades.json"))
}

/// One bar: epoch seconds of its start, then open, high, low, close.
#[derive(Clone, Debug, PartialEq)]
pub struct Bar {
    pub ts: i64,
    pub o: Option<f64>,
    pub h: Option<f64>,
    pub l: Option<f64>,
    pub c: Option<f64>,
}

impl Bar {
    pub fn to_json(&self) -> Value {
        json!([self.ts, onum(self.o), onum(self.h), onum(self.l), onum(self.c)])
    }
}

pub type FeedGetter = Box<dyn Fn() -> Option<Arc<dyn BrokerGet + Send + Sync>> + Send + Sync>;

/// Bars of one series (Nifty 1-minute by default; India VIX 5-minute for the algo), stored by symbol.
pub struct ChartBars {
    pub conn: Arc<Mutex<Connection>>,
    pub feed_getter: FeedGetter,
    pub cfg: Settings,
    pub holidays: Holidays,
    pub symbol: String,
    pub code: String,
    pub interval: i64,
    pub full_day: i64,
    today_fetched: Mutex<f64>,
    /// past day -> when its download last came back short
    past_tried: Mutex<HashMap<NaiveDate, f64>>,
    /// complete past days, kept in memory (they no longer change)
    complete: Mutex<HashMap<NaiveDate, Vec<Bar>>>,
    /// `time.monotonic` (tests put a fake clock here)
    clock: Box<dyn Fn() -> f64 + Send + Sync>,
}

/// `int(value)` of a JSON value (None when Python would raise).
pub fn py_int(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f.trunc() as i64)),
        Value::Bool(b) => Some(*b as i64),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

impl ChartBars {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        conn: Arc<Mutex<Connection>>,
        feed_getter: FeedGetter,
        cfg: &Settings,
        holidays: Holidays,
        symbol: &str,
        code: &str,
        interval: i64,
    ) -> Result<ChartBars> {
        conn.lock().execute_batch(SCHEMA)?;
        Ok(ChartBars {
            conn,
            feed_getter,
            cfg: cfg.clone(),
            holidays,
            symbol: symbol.into(),
            code: code.into(),
            interval,
            full_day: FULL_DAY.div_euclid(interval),
            today_fetched: Mutex::new(0.0),
            past_tried: Mutex::new(HashMap::new()),
            complete: Mutex::new(HashMap::new()),
            clock: Box::new(monotonic),
        })
    }

    /// The same bars with another monotonic clock (seconds), for tests.
    pub fn with_clock(mut self, clock: impl Fn() -> f64 + Send + Sync + 'static) -> Self {
        self.clock = Box::new(clock);
        self
    }

    /// The past days kept in memory as complete (sorted).
    pub fn complete_days(&self) -> Vec<NaiveDate> {
        let mut d: Vec<NaiveDate> = self.complete.lock().keys().copied().collect();
        d.sort();
        d
    }

    /// The index's 1-minute bars (the defaults of the Python constructor): Nifty's, or Bank Nifty's when the
    /// desk runs on Bank Nifty (stored under their own symbol, so the two never mix).
    pub fn nifty(conn: Arc<Mutex<Connection>>, feed_getter: FeedGetter, cfg: &Settings, holidays: Holidays) -> Result<ChartBars> {
        let u = dcore::underlyings::active();
        if u.is_nifty() {
            Self::new(conn, feed_getter, cfg, holidays, "NIFTY", NIFTY_CODE, 1)
        } else {
            Self::new(conn, feed_getter, cfg, holidays, u.fo_symbol, &u.index_code(), 1)
        }
    }

    fn window(&self, day: NaiveDate) -> (i64, i64) {
        let (open_dt, close_dt) = session_bounds(day, &self.cfg);
        (open_dt.timestamp(), close_dt.timestamp())
    }

    pub fn stored(&self, day: NaiveDate) -> Result<Vec<Bar>> {
        let (lo, hi) = self.window(day);
        let conn = self.conn.lock();
        let mut st = conn.prepare_cached("SELECT ts, o, h, l, c FROM chart_bars WHERE symbol = ? AND ts >= ? AND ts < ? ORDER BY ts")?;
        let rows = st
            .query_map(params![self.symbol, lo, hi], |r| {
                Ok(Bar {
                    ts: crate::util::get_i(r, 0)?.unwrap_or(0),
                    o: crate::util::get_f(r, 1)?,
                    h: crate::util::get_f(r, 2)?,
                    l: crate::util::get_f(r, 3)?,
                    c: crate::util::get_f(r, 4)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    fn fetch(&self, day: NaiveDate) -> Result<usize> {
        let Some(feed) = (self.feed_getter)() else { return Ok(0) };
        if self.code.ends_with('_') {
            return Ok(0); // an index whose broker code is not fixed (found in the instrument master): its own recording only
        }
        let got = match IndstocksHistory::new(feed.as_ref(), &self.cfg).candles(std::slice::from_ref(&self.code), day, self.interval) {
            Ok(mut g) => g.swap_remove(&self.code).unwrap_or_default(),
            Err(err) => {
                log::info!("{} bars for {} not fetched: {}", self.symbol, day, err);
                return Ok(0);
            }
        };
        let (lo, hi) = self.window(day);
        let rows: Vec<(i64, &Value)> = got
            .iter()
            .filter(|c| c.get("ts").map(|v| !v.is_null()).unwrap_or(false) && c.get("c").map(truthy).unwrap_or(false))
            .filter_map(|c| c.get("ts").and_then(py_int).map(|ts| (ts, c)))
            .filter(|(ts, _)| lo <= *ts && *ts < hi)
            .collect();
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        {
            let mut st = tx.prepare_cached("INSERT OR REPLACE INTO chart_bars (symbol, ts, o, h, l, c) VALUES (?, ?, ?, ?, ?, ?)")?;
            for (ts, c) in &rows {
                st.execute(params![
                    self.symbol,
                    ts,
                    crate::util::json_to_sql(c.get("o")),
                    crate::util::json_to_sql(c.get("h")),
                    crate::util::json_to_sql(c.get("l")),
                    crate::util::json_to_sql(c.get("c")),
                ])?;
            }
        }
        tx.commit()?;
        Ok(rows.len())
    }

    fn from_ticks(&self, day: NaiveDate) -> Vec<Bar> {
        // the stored ticks are the spot of the desk's own index
        if self.symbol != dcore::underlyings::active().fo_symbol || self.interval != 1 {
            return vec![];
        }
        let (lo, hi) = self.window(day);
        let ticks: Vec<(f64, f64)> = {
            let conn = self.conn.lock();
            let got = conn
                .prepare_cached("SELECT ts, spot FROM market_ticks WHERE ts >= ? AND ts < ? AND spot > 0 ORDER BY ts")
                .and_then(|mut st| {
                    st.query_map(params![lo, hi], |r| {
                        Ok((crate::util::get_f(r, 0)?.unwrap_or(0.0), crate::util::get_f(r, 1)?.unwrap_or(f64::NAN)))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()
                });
            match got {
                Ok(t) => t,
                Err(_) => return vec![],
            }
        };
        let mut bars: BTreeMap<i64, [f64; 4]> = BTreeMap::new();
        for (ts, spot) in ticks {
            let m = (ts.trunc() as i64).div_euclid(60) * 60;
            match bars.get_mut(&m) {
                None => {
                    bars.insert(m, [spot; 4]);
                }
                Some(b) => {
                    b[1] = dcore::num::py_max(b[1], spot);
                    b[2] = dcore::num::py_min(b[2], spot);
                    b[3] = spot;
                }
            }
        }
        bars.into_iter().map(|(m, v)| Bar { ts: m, o: Some(v[0]), h: Some(v[1]), l: Some(v[2]), c: Some(v[3]) }).collect()
    }

    pub fn days(&self, count: usize, now: &Dt) -> Vec<NaiveDate> {
        let today = now.date_naive();
        let past = previous_trading_days(today, count, &self.holidays);
        let mut days: Vec<NaiveDate> = past.into_iter().filter(|d| *d < today).collect();
        days.sort();
        if dcore::clock::is_operating_day(today, &self.holidays) && *now >= session_bounds(today, &self.cfg).0 {
            days.push(today);
        }
        let n = days.len();
        days.split_off(n.saturating_sub(count))
    }

    /// (bars of the last `count` sessions, the sources they came from).
    pub fn series(&self, count: usize, now: Option<&Dt>) -> Result<(Vec<Bar>, BTreeSet<String>)> {
        let now = now.copied().unwrap_or_else(|| now_local(&self.cfg));
        let mut out = vec![];
        let mut sources = BTreeSet::new();
        let wanted = self.days(count, &now);
        self.complete.lock().retain(|d, _| wanted.contains(d));
        for day in wanted {
            let is_today = day == now.date_naive();
            if !is_today {
                if let Some(have) = self.complete.lock().get(&day) {
                    sources.insert("indstocks".to_string());
                    out.extend(have.iter().cloned());
                    continue;
                }
            }
            let mut have = self.stored(day)?;
            let clock = (self.clock)();
            let stale = is_today && clock - *self.today_fetched.lock() > TODAY_REFRESH_SECONDS;
            let retry = !is_today
                && clock - self.past_tried.lock().get(&day).copied().unwrap_or(-PAST_RETRY_SECONDS) >= PAST_RETRY_SECONDS;
            // a past day is complete a few bars short of the session; today every minute up to the close is wanted
            // (stopping at FULL_DAY froze the live bars at 15:24)
            let wanted_bars = if is_today {
                let (lo, hi) = self.window(day);
                (hi - lo).div_euclid(60 * self.interval)
            } else {
                self.full_day
            };
            if dcore::guest::on() {
                // a guest's page may bring today's newest bars; it never says a day was looked for in vain
                if stale && (have.len() as i64) < wanted_bars && self.fetch(day)? > 0 {
                    *self.today_fetched.lock() = clock;
                    have = self.stored(day)?;
                }
            } else if (have.len() as i64) < wanted_bars && (stale || retry) {
                if is_today {
                    *self.today_fetched.lock() = clock;
                }
                if self.fetch(day)? > 0 {
                    have = self.stored(day)?;
                }
                if !is_today && (have.len() as i64) < self.full_day {
                    self.past_tried.lock().insert(day, clock);
                }
            }
            if !is_today && (have.len() as i64) >= self.full_day {
                self.complete.lock().insert(day, have.clone());
                self.past_tried.lock().remove(&day);
            }
            if !have.is_empty() {
                sources.insert("indstocks".to_string());
            } else {
                have = self.from_ticks(day);
                if !have.is_empty() {
                    sources.insert("desk ticks".to_string());
                }
            }
            out.extend(have);
        }
        Ok((out, sources))
    }

    /// The Charts page's payload.
    pub fn bars(&self, count: i64, now: Option<&Dt>, rule: Option<&str>) -> Result<Value> {
        let count = count.clamp(1, 30) as usize;
        let (out, sources) = self.series(count, now)?;
        let since = out.first().map(|b| b.ts);
        let markers = self.markers(since);
        let (names, built, tested) = shipped_backtest_trades(since, rule);
        let links: Map<String, Value> = links().iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
        let source = if sources.is_empty() { "none".to_string() } else { sources.iter().cloned().collect::<Vec<_>>().join(", ") };
        Ok(json!({
            "symbol": dcore::underlyings::active().name,
            "bars": out.iter().map(Bar::to_json).collect::<Vec<_>>(),
            "source": source,
            "tz_offset_seconds": market_zone(&self.cfg).local_minus_utc(),
            "markers": markers,
            "levels": self.levels(),
            "links": links,
            "backtest_rules": names,
            "backtest_built": built,
            "backtest": tested,
            "note": if sources.contains("indstocks") { "" } else {
                "Bars come from INDstocks while its token is valid; set it in Settings to fill missing days." },
        }))
    }

    /// Entries and exits of the algo's paper trades (book and shadow) since `since` (epoch seconds).
    pub fn markers(&self, since: Option<i64>) -> Vec<Value> {
        let Some(since) = since else { return vec![] };
        let rows: Vec<Vec<Value>> = {
            let conn = self.conn.lock();
            let got = conn
                .prepare_cached(
                    "SELECT entry_ts, exit_ts, side, source, net, shadow, reason, trade, strike, kind FROM algo_trades \
                     WHERE entry_ts >= ? ORDER BY entry_ts",
                )
                .and_then(|mut st| {
                    st.query_map([since], |r| (0..10).map(|i| Ok(sql_to_json(r.get_ref(i)?))).collect())?
                        .collect::<rusqlite::Result<Vec<_>>>()
                });
            match got {
                Ok(r) => r,
                Err(_) => return vec![],
            }
        };
        let mut out = vec![];
        for r in rows {
            let (entry_ts, exit_ts, side, rule, net, shadow, reason, trade, strike, kind) =
                (&r[0], &r[1], &r[2], &r[3], &r[4], &r[5], &r[6], &r[7], &r[8], &r[9]);
            let strike_i = if truthy(strike) { py_int(strike).unwrap_or(0) } else { 0 };
            let what = format!("{} {} {}", py_str(trade), strike_i, py_str(kind));
            let side_i = py_int(side).unwrap_or(0);
            out.push(json!({"time": py_int(entry_ts).unwrap_or(0), "kind": "entry", "side": side_i,
                            "shadow": truthy(shadow), "text": format!("{} {}", py_str(rule), what)}));
            if truthy(exit_ts) {
                let net_f = if truthy(net) { net.as_f64().unwrap_or(0.0) } else { 0.0 };
                let reason_s = if truthy(reason) { py_str(reason) } else { String::new() };
                out.push(json!({"time": py_int(exit_ts).unwrap_or(0), "kind": "exit", "side": side_i,
                                "shadow": truthy(shadow),
                                "text": format!("{} {} {}{}", py_str(rule), reason_s, if net_f >= 0.0 { "+" } else { "" },
                                                dcore::num::py_round_int(net_f))}));
            }
        }
        out
    }

    /// Nifty stop and target of each open algo trade (the stop moves when it trails).
    pub fn levels(&self) -> Vec<Value> {
        let conn = self.conn.lock();
        let got = conn
            .prepare_cached("SELECT source, shadow, side, stop, target, moved FROM algo_trades WHERE status = 'open' ORDER BY id")
            .and_then(|mut st| {
                st.query_map([], |r| {
                    let v: Vec<Value> = (0..6).map(|i| r.get_ref(i).map(sql_to_json)).collect::<rusqlite::Result<_>>()?;
                    Ok(json!({"source": v[0], "shadow": truthy(&v[1]), "side": py_int(&v[2]).unwrap_or(0), "stop": v[3],
                              "target": v[4], "trailing": truthy(&v[5])}))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
            });
        got.unwrap_or_default()
    }
}

struct BtCache {
    mtime: Option<std::time::SystemTime>,
    path: String,
    data: Value,
}

static BT_CACHE: Lazy<Mutex<BtCache>> = Lazy::new(|| Mutex::new(BtCache { mtime: None, path: String::new(), data: Value::Null }));

/// (rules with backtest trades, when the file was built, `rule`'s trades entered at or after `since`).
pub fn backtest_trades(since: Option<i64>, rule: Option<&str>, path: &Path) -> (Vec<String>, Value, Vec<Value>) {
    let Ok(mtime) = std::fs::metadata(path).and_then(|m| m.modified()) else {
        return (vec![], Value::Null, vec![]);
    };
    let mut cache = BT_CACHE.lock();
    let key = path.display().to_string();
    if cache.mtime != Some(mtime) || cache.path != key {
        let Ok(data) = std::fs::read_to_string(path).map_err(|e| e.to_string()).and_then(|t| crate::util::py_loads(&t)) else {
            return (vec![], Value::Null, vec![]);
        };
        *cache = BtCache { mtime: Some(mtime), path: key, data };
    }
    backtest_from(&cache.data, since, rule)
}

/// The built-in copy of trained/algo_backtest_trades.json, for when the trained folder cannot be found (the
/// Python desk always has the file in its package).
static BT_EMBEDDED: Lazy<Value> = Lazy::new(|| {
    dcore::trained::read_file("algo_backtest_trades.json")
        .and_then(|t| crate::util::py_loads(&t).ok())
        .unwrap_or(Value::Null)
});

/// [`backtest_trades`] on the trained file, or on its built-in copy when the folder cannot be found.
pub fn shipped_backtest_trades(since: Option<i64>, rule: Option<&str>) -> (Vec<String>, Value, Vec<Value>) {
    match backtest_trades_path().filter(|p| p.exists()) {
        Some(p) => backtest_trades(since, rule, &p),
        None if BT_EMBEDDED.is_object() => backtest_from(&BT_EMBEDDED, since, rule),
        None => (vec![], Value::Null, vec![]),
    }
}

fn backtest_from(data: &Value, since: Option<i64>, rule: Option<&str>) -> (Vec<String>, Value, Vec<Value>) {
    let empty = Map::new();
    let trades = data.get("trades").and_then(Value::as_object).unwrap_or(&empty);
    let mut names: Vec<String> = trades.keys().cloned().collect();
    names.sort();
    let built = data.get("built").cloned().unwrap_or(Value::Null);
    let (Some(rule), Some(since)) = (rule.filter(|r| !r.is_empty()), since) else { return (names, built, vec![]) };
    let Some(rows) = trades.get(rule) else { return (names, built, vec![]) };
    let cols: Vec<String> = data
        .get("columns")
        .and_then(Value::as_array)
        .map(|c| c.iter().map(py_str).collect())
        .unwrap_or_default();
    let mut out = vec![];
    for t in rows.as_array().into_iter().flatten() {
        let mut m = Map::new();
        for (c, v) in cols.iter().zip(t.as_array().into_iter().flatten()) {
            m.insert(c.clone(), v.clone());
        }
        let entry = m.get("entry").and_then(py_int).unwrap_or(0);
        if entry >= since {
            out.push(Value::Object(m));
        }
    }
    (names, built, out)
}
