//! The algo's paper trader on the desk server (algo_auto.py). Nothing is ever sent to a broker.
//!
//! Once a minute during the session (`AlgoAuto::tick`, called from the desk's background beat) it reads Nifty's
//! 1-minute bars, India VIX's 5-minute bars and the stored daily bars; computes the indicator panel
//! (`npcore`); manages open paper trades with the backtests' exits (stop, target and trailing stop on Nifty in
//! ATRs, the stop on the premium, the time exit); asks every playbook source for a signal on the bar that just
//! closed (`nprules`) and opens a 1-lot shadow trade for each signal plus at most one trade in the paper book
//! (only from sources that passed the gate, sized and limited by `algo_risk`); after the close it sends the
//! day's report.
//!
//! Rust shape: trades stay in the same SQLite tables; rows are JSON maps of the table's columns (the Python
//! dicts). The desk is the trait `AlgoDesk`; quotes and option candles are closures.

use crate::catch_up::Pending;
use crate::option_estimator::{expiry_calendar, OptionEstimator, StrikePicker, TauClock, TradingClock};
use crate::util::{fmt, json_sql, row_map, PyErr, PyResult};
use chrono::{Duration, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use dcore::charges::{Charges, Slippage, DEFAULT_CHARGES, DEFAULT_SLIPPAGE};
use dcore::clock::{date_iso, dt_iso_seconds, is_operating_day, localize, localize_naive, now_local, Dt, Holidays};
use dcore::gaps::Gap;
use dcore::model::{ChainFrame, Kind};
use dcore::num::{np_cumsum, np_mean, np_sum, py_max, py_min, py_round, py_round0, py_round_int, py_sum};
use dcore::pyjson::{py_dumps, truthy};
use dcore::Settings;
use misc::algo_risk::{choose, AlgoRiskBook, ClosedTrade, EventTime, RiskLimits, TradePlan};
use misc::npcore::{day_bars, from_minutes, shared_feature_panel, to_days, to_minutes, Bars, Panel, Resampled, OPEN_MIN};
use misc::util::{format_g, py_float, py_repr_str, py_str};
use parking_lot::Mutex;
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use store::chart_data::{ChartBars, FeedGetter, VIX_CODE};
use store::history_days::{BrokerGet, IndstocksHistory};
use store::telemetry::TelemetryStore;
use store::util::fmt_thousands;

/// `LOT_SIZE`: the underlying's lot (Nifty 65, Bank Nifty 30).
pub fn lot_size() -> i64 {
    dcore::underlyings::active().lot
}

/// `STRIKE_STEP`: the underlying's strike step (Nifty 50, Bank Nifty 100).
pub fn strike_step() -> f64 {
    dcore::underlyings::active().strike_step
}
/// seconds east of UTC
pub const IST: i64 = 19_800;
/// 1-minute sessions read for the intraday indicators
pub const HISTORY_SESSIONS: usize = 30;
/// calendar days of daily bars (the 200-day averages need ~290)
pub const DAILY_DAYS: i64 = 420;
pub const STEP_AFTER_SECONDS: u32 = 4;
/// the live simulators' exit check halfway through each minute
pub const HALF_MINUTE_AT: u32 = 30;
/// no fresh Nifty bar for this long in the session: alert once a day
pub const STALE_MINUTES: i64 = 5;
/// bytes
pub const MIN_FREE_DISK: u64 = 1 << 30;
pub const MIN_FREE_MEMORY_MB: f64 = 120.0;
/// a sold Nifty option ties up about 8% of its notional (SPAN + exposure)
pub const SELL_MARGIN_SHARE: f64 = 0.08;

fn hm(h: u32, m: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(h, m, 0).unwrap()
}

/// `REPORT_AT`
pub fn report_at() -> NaiveTime {
    hm(15, 35)
}
/// `PREOPEN_AT`: checks before the first step (token, bars, playbook, disk and memory)
pub fn preopen_at() -> NaiveTime {
    hm(9, 0)
}

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS algo_trades (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    source TEXT NOT NULL, style TEXT, shadow INTEGER NOT NULL, side INTEGER, trade TEXT,
    expiry TEXT, strike REAL, kind TEXT, lots INTEGER, qty INTEGER, delta REAL,
    signal_ts INTEGER, entry_ts INTEGER, spot_in REAL, prem_in REAL, prem_in_mid REAL, atr REAL,
    stop REAL, target REAL, best REAL, moved INTEGER DEFAULT 0, prem_stop REAL, last_ts INTEGER,
    checked_ts INTEGER, stop_dist REAL, risk REAL,
    exit_ts INTEGER, spot_out REAL, prem_out REAL, reason TEXT, gross REAL, costs REAL, net REAL, r REAL,
    mark REAL, status TEXT NOT NULL DEFAULT 'open'
);
CREATE INDEX IF NOT EXISTS algo_trades_status ON algo_trades (status, shadow);
CREATE TABLE IF NOT EXISTS algo_events (
    ts INTEGER NOT NULL, kind TEXT NOT NULL, source TEXT, text TEXT
);
CREATE TABLE IF NOT EXISTS algo_settings (key TEXT PRIMARY KEY, value TEXT);
";

fn int_of(s: &str) -> PyResult<i64> {
    misc::util::py_int_str(s).ok_or_else(|| PyErr::value(format!("invalid literal for int() with base 10: {}", py_repr_str(s))))
}

/// `_hm`: "09:30" (or "09:30:00") as a time.
pub fn parse_hm(text: &str) -> PyResult<NaiveTime> {
    let parts: Vec<&str> = text.split(':').collect();
    if parts.len() < 2 {
        return Err(PyErr::value(format!("not enough values to unpack (expected 2, got {})", parts.len())));
    }
    let (h, m) = (int_of(parts[0])?, int_of(parts[1])?);
    if !(0..24).contains(&h) {
        return Err(PyErr::value("hour must be in 0..23"));
    }
    if !(0..60).contains(&m) {
        return Err(PyErr::value("minute must be in 0..59"));
    }
    Ok(hm(h as u32, m as u32))
}

/// One playbook entry: a rule with the exits the walk-forward chose for it, and its gate verdict. Numbers keep
/// the JSON they were read from (`stop_atr` may be an integer there), as the Python dataclass keeps them.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub name: String,
    pub style: String,
    pub trade: String,
    pub atr_col: String,
    pub window: (NaiveTime, NaiveTime),
    pub stop_atr: f64,
    pub target_r: Option<f64>,
    pub trail_after_r: Option<f64>,
    pub trail_atr: f64,
    pub premium_stop: Option<f64>,
    pub exit_by: NaiveTime,
    pub hold_days: i64,
    pub last_day_exit: NaiveTime,
    pub delta: f64,
    pub min_days_left: f64,
    pub max_per_day: i64,
    pub passed: bool,
    pub expected_r: f64,
    pub reasons: Vec<String>,
    pub summary: Value,
    pub recorded: Value,
    pub description: String,
}

impl Source {
    /// A source with every setting at its default.
    pub fn named(name: &str) -> Self {
        Source {
            name: name.into(),
            style: "intraday".into(),
            trade: "buy".into(),
            atr_col: "atr14_5m".into(),
            window: (hm(9, 30), hm(14, 30)),
            stop_atr: 1.0,
            target_r: Some(2.0),
            trail_after_r: Some(1.0),
            trail_atr: 1.0,
            premium_stop: Some(0.5),
            exit_by: hm(15, 15),
            hold_days: 0,
            last_day_exit: hm(15, 15),
            delta: 0.5,
            min_days_left: 1.0,
            max_per_day: 2,
            passed: false,
            expected_r: 0.0,
            reasons: vec![],
            summary: json!({}),
            recorded: json!({}),
            description: String::new(),
        }
    }

    pub fn from_json(d: &Value) -> PyResult<Source> {
        let name = d
            .get("name")
            .ok_or_else(|| PyErr::new("TypeError", "Source.__init__() missing 1 required positional argument: 'name'"))?;
        let mut s = Source::named(&py_str(name));
        let f = |k: &str| d.get(k).and_then(py_float);
        let of = |k: &str, dflt: Option<f64>| match d.get(k) {
            None => dflt,
            Some(Value::Null) => None,
            Some(v) => py_float(v),
        };
        let i = |k: &str| d.get(k).and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|x| x as i64)));
        let st = |k: &str| d.get(k).map(py_str);
        if let Some(v) = st("style") {
            s.style = v;
        }
        if let Some(v) = st("trade") {
            s.trade = v;
        }
        if let Some(v) = st("atr_col") {
            s.atr_col = v;
        }
        if let Some(Value::Array(w)) = d.get("window") {
            let ts: Vec<NaiveTime> = w.iter().map(|t| parse_hm(&py_str(t))).collect::<PyResult<_>>()?;
            if ts.len() == 2 {
                s.window = (ts[0], ts[1]);
            }
        }
        if let Some(v) = f("stop_atr") {
            s.stop_atr = v;
        }
        s.target_r = of("target_r", s.target_r);
        s.trail_after_r = of("trail_after_r", s.trail_after_r);
        if let Some(v) = f("trail_atr") {
            s.trail_atr = v;
        }
        s.premium_stop = of("premium_stop", s.premium_stop);
        if let Some(v) = st("exit_by") {
            s.exit_by = parse_hm(&v)?;
        }
        if let Some(v) = i("hold_days") {
            s.hold_days = v;
        }
        if let Some(v) = st("last_day_exit") {
            s.last_day_exit = parse_hm(&v)?;
        }
        if let Some(v) = f("delta") {
            s.delta = v;
        }
        if let Some(v) = f("min_days_left") {
            s.min_days_left = v;
        }
        if let Some(v) = i("max_per_day") {
            s.max_per_day = v;
        }
        if let Some(v) = d.get("passed") {
            s.passed = truthy(v);
        }
        if let Some(v) = f("expected_r") {
            s.expected_r = v;
        }
        if let Some(Value::Array(r)) = d.get("reasons") {
            s.reasons = r.iter().map(py_str).collect();
        }
        if let Some(v) = d.get("summary") {
            s.summary = v.clone();
        }
        if let Some(v) = d.get("recorded") {
            s.recorded = v.clone();
        }
        if let Some(v) = st("description") {
            s.description = v;
        }
        Ok(s)
    }

    pub fn to_json(&self) -> Value {
        let t = |x: NaiveTime| x.format("%H:%M").to_string();
        json!({
            "name": self.name, "style": self.style, "trade": self.trade, "atr_col": self.atr_col,
            "window": [t(self.window.0), t(self.window.1)], "stop_atr": self.stop_atr, "target_r": jopt(self.target_r),
            "trail_after_r": jopt(self.trail_after_r), "trail_atr": self.trail_atr, "premium_stop": jopt(self.premium_stop),
            "exit_by": t(self.exit_by), "hold_days": self.hold_days, "last_day_exit": t(self.last_day_exit),
            "delta": self.delta, "min_days_left": self.min_days_left, "max_per_day": self.max_per_day,
            "passed": self.passed, "expected_r": self.expected_r, "reasons": self.reasons, "summary": self.summary,
            "recorded": self.recorded, "description": self.description,
        })
    }
}

/// `PLAYBOOK`: trained/algo_playbook.json.
pub fn playbook_path() -> Option<PathBuf> {
    dcore::trained::model_path("algo_playbook")
}

/// The sources the loop runs (only those whose signals the server can compute).
pub fn load_playbook_from(path: &Path) -> PyResult<Vec<Source>> {
    if !path.exists() {
        return Ok(vec![]);
    }
    playbook_from_text(&std::fs::read_to_string(path)?)
}

fn playbook_from_text(text: &str) -> PyResult<Vec<Source>> {
    let raw = store::util::py_loads(text).map_err(PyErr::value)?;
    let names: BTreeSet<&str> = misc::nprules::signals().into_iter().map(|(n, _)| n).collect();
    let mut out = vec![];
    if let Some(Value::Array(items)) = raw.get("sources") {
        for d in items {
            if matches!(d.get("name").and_then(|v| v.as_str()), Some(n) if names.contains(n)) {
                out.push(Source::from_json(d)?);
            }
        }
    }
    Ok(out)
}

/// `load_playbook()`: the shipped playbook, from the trained folder on disk when there is one, else the copy built
/// into the binary (Python reads the file next to the package); none when a trained folder lacks it.
pub fn load_playbook() -> PyResult<Vec<Source>> {
    match dcore::trained::read_file("algo_playbook.json") {
        Some(text) => playbook_from_text(&text),
        None => Ok(vec![]),
    }
}

/// A live option price.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quote {
    pub mid: f64,
    pub bid: f64,
    pub ask: f64,
}

impl Quote {
    pub fn mid(mid: f64) -> Quote {
        Quote { mid, bid: f64::NAN, ask: f64::NAN }
    }
}

/// (expiry, strike, is_call) -> the contract's live price.
pub type QuoteFn<'a> = &'a dyn Fn(NaiveDate, f64, bool) -> Option<Quote>;
/// (expiry, strike, is_call) -> today's 1-minute candles of one contract.
pub type OptionBarsFn<'a> = &'a dyn Fn(NaiveDate, f64, bool) -> Option<Bars>;

/// `_utc`: epoch seconds (UTC) of a naive IST minute (minutes since the epoch).
pub fn utc_of_minute(ts: i64) -> i64 {
    ts * 60 - IST
}

/// `_ist64`: the naive IST minute of epoch seconds.
pub fn ist_minute(epoch: i64) -> i64 {
    (epoch + IST).div_euclid(60)
}

fn minute_text(m: i64) -> String {
    from_minutes(m).format("%Y-%m-%dT%H:%M").to_string()
}

fn sub_bars(b: &Bars, idx: &[usize]) -> Bars {
    let pick = |v: &[f64]| idx.iter().map(|&i| v[i]).collect::<Vec<f64>>();
    Bars::new(idx.iter().map(|&i| b.ts[i]).collect(), pick(&b.o), pick(&b.h), pick(&b.l), pick(&b.c))
}

/// A row of algo_trades (the table's columns in order, then any extra keys).
pub type Row = Map<String, Value>;

fn rf(r: &Row, k: &str) -> Option<f64> {
    r.get(k).and_then(|v| v.as_f64())
}
/// `float(r[k] or 0)`
fn rf0(r: &Row, k: &str) -> f64 {
    match r.get(k) {
        Some(v) if truthy(v) => v.as_f64().unwrap_or(0.0),
        _ => 0.0,
    }
}
fn ri(r: &Row, k: &str) -> Option<i64> {
    r.get(k).and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|x| x as i64)))
}
/// `int(r[k] or 0)`
fn ri0(r: &Row, k: &str) -> i64 {
    ri(r, k).unwrap_or(0)
}
fn rs<'a>(r: &'a Row, k: &str) -> &'a str {
    r.get(k).and_then(|v| v.as_str()).unwrap_or("")
}

fn jopt(x: Option<f64>) -> Value {
    match x {
        Some(v) => json!(v),
        None => Value::Null,
    }
}

/// NaN as SQL NULL (as Python's sqlite3 stores it).
fn db(x: f64) -> Option<f64> {
    if x.is_nan() {
        None
    } else {
        Some(x)
    }
}

/// What one step did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StepOut {
    pub opened: Vec<Row>,
    pub closed: Vec<Row>,
    /// the bar decided on, "YYYY-MM-DDTHH:MM"
    pub decision_bar: Option<String>,
    pub skipped: Option<String>,
}

impl StepOut {
    pub fn to_json(&self) -> Value {
        json!({"opened": self.opened, "closed": self.closed, "decision_bar": self.decision_bar, "skipped": self.skipped})
    }
}

/// `info` of `_plan`.
#[derive(Clone, Debug)]
pub struct PlanInfo {
    pub expiry: NaiveDate,
    pub strike: f64,
    pub is_call: bool,
    pub delta: f64,
    pub atr: f64,
    pub spot: f64,
    pub stop_dist: f64,
    pub quote: Quote,
    pub signal_ts: i64,
}

/// Decisions and paper trades, given bars and quotes (no network).
pub struct AlgoEngine {
    pub conn: Arc<Mutex<Connection>>,
    pub cfg: Settings,
    pub sources: Vec<Source>,
    pub limits: RiskLimits,
    pub est: Option<Arc<dyn StrikePicker>>,
    pub clock: Option<Arc<dyn TauClock>>,
    pub holidays: Holidays,
    pub charges: Charges,
    pub slippage: Slippage,
    pub lot_size: i64,
    /// units in one lot by expiry, from the exchange's contract list (`AlgoAuto::know_lots`); `lot_size` for the rest
    pub lots: HashMap<NaiveDate, i64>,
    /// the last bar a decision was made on (minutes since the epoch)
    pub last_decision: Option<i64>,
    /// today's signals and what was done with each
    pub decisions: Vec<Value>,
    /// prices of options the open trades hold on strikes beyond the chain (`AlgoAuto::hold`)
    pub held: HashMap<crate::catch_up::Contract, Quote>,
}

impl AlgoEngine {
    /// `sources` None: the shipped playbook. `limits` None: the defaults.
    pub fn new(
        conn: Arc<Mutex<Connection>>,
        cfg: &Settings,
        sources: Option<Vec<Source>>,
        limits: Option<RiskLimits>,
        est: Option<Arc<dyn StrikePicker>>,
        clock: Option<Arc<dyn TauClock>>,
        holidays: Holidays,
    ) -> PyResult<AlgoEngine> {
        let sources = match sources {
            Some(s) => s,
            None => load_playbook()?,
        };
        conn.lock().execute_batch(SCHEMA)?;
        Ok(AlgoEngine {
            conn,
            cfg: cfg.clone(),
            sources,
            limits: limits.unwrap_or_default(),
            est,
            clock,
            holidays,
            charges: DEFAULT_CHARGES,
            slippage: DEFAULT_SLIPPAGE,
            lot_size: lot_size(),
            lots: HashMap::new(),
            last_decision: None,
            decisions: vec![],
            held: HashMap::new(),
        })
    }

    // ---- book state from the table --------------------------------------------------------------------

    /// The mid price of each open trade's option on prices that go on after the last order; nothing is closed on them.
    pub fn revalue(&self, today: NaiveDate, quote: QuoteFn<'_>) -> PyResult<usize> {
        let mut n = 0;
        for r in self.rows("status = 'open'", &[])? {
            let Some(e) = dcore::clock::parse_date(rs(&r, "expiry")).filter(|e| *e > today) else { continue };
            let Some(mid) = rf(&r, "strike").and_then(|k| self.price(quote, e, k, rs(&r, "kind") == "CE")).map(|q| q.mid).filter(|m| m.is_finite() && *m > 0.0) else { continue };
            self.conn.lock().execute("UPDATE algo_trades SET mark = ? WHERE id = ?", rusqlite::params![mid, ri0(&r, "id")])?;
            n += 1;
        }
        Ok(n)
    }

    /// An open trade's option: from the chain, or from [`AlgoEngine::held`] when its strike is beyond it.
    fn price(&self, quote: QuoteFn<'_>, e: NaiveDate, x: f64, call: bool) -> Option<Quote> {
        quote(e, x, call).filter(|q| q.mid.is_finite()).or_else(|| self.held.get(&crate::catch_up::contract(e, x, call)).copied())
    }

    /// The options of the open trades that have not expired.
    pub fn contracts_open(&self, today: NaiveDate) -> PyResult<Vec<crate::catch_up::Contract>> {
        let rows = self.rows("status = 'open'", &[])?;
        let of = |r: &Row| Some(crate::catch_up::contract(dcore::clock::parse_date(rs(r, "expiry"))?, rf(r, "strike")?, rs(r, "kind") == "CE"));
        Ok(rows.iter().filter_map(of).filter(|c| c.0 >= today).collect())
    }

    /// `SELECT * FROM algo_trades WHERE <where> ORDER BY id`.
    pub fn rows(&self, where_: &str, args: &[Value]) -> PyResult<Vec<Row>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare(&format!("SELECT * FROM algo_trades WHERE {where_} ORDER BY id"))?;
        let names: Vec<String> = st.column_names().iter().map(|s| s.to_string()).collect();
        let params: Vec<rusqlite::types::Value> = args.iter().map(json_sql).collect();
        let rows = st.query_map(rusqlite::params_from_iter(params), |r| row_map(r, &names))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn book(&self, now: &Dt) -> PyResult<AlgoRiskBook> {
        let mut b = AlgoRiskBook::new(self.limits.clone());
        for r in self.rows("shadow = 0", &[])? {
            if rs(&r, "status") == "closed" {
                let exit = ri(&r, "exit_ts").ok_or_else(|| PyErr::new("TypeError", "int() argument must be a number, not 'NoneType'"))?;
                let day = from_minutes(ist_minute(exit)).date();
                b.closed.push(ClosedTrade { day, net: rf0(&r, "net"), style: rs(&r, "style").to_string() });
            } else {
                b.open_styles.push(rs(&r, "style").to_string());
                b.open_margins.push(0.0);
            }
        }
        let today = now.date_naive();
        b.today = Some(today);
        let day_lo = utc_of_minute(to_days(today) * 1440);
        for r in self.rows("shadow = 0 AND entry_ts >= ?", &[json!(day_lo)])? {
            let key = if rs(&r, "style") == "btst" { "overnight" } else { "intraday" };
            *b.opened_today.entry(key.to_string()).or_insert(0) += 1;
        }
        let nets: Vec<f64> = b.closed.iter().map(|t| t.net).collect();
        let mut peak = self.limits.capital;
        for x in np_cumsum(&nets) {
            peak = py_max(peak, x + self.limits.capital);
        }
        b.peak = peak;
        Ok(b)
    }

    pub fn event(&self, now: &Dt, kind: &str, text: &str, source: Option<&str>) -> PyResult<()> {
        self.conn.lock().execute(
            "INSERT INTO algo_events (ts, kind, source, text) VALUES (?, ?, ?, ?)",
            rusqlite::params![localize(*now, &self.cfg).timestamp(), kind, source, text],
        )?;
        Ok(())
    }

    // ---- one step -------------------------------------------------------------------------------------

    /// Manage open trades, then look for entries on the 1-minute bar that just closed. `events`: the calendar's
    /// events at their market times; the book opens nothing around or through one. `entries` false (switched
    /// off): open trades still run to their exits, nothing new opens.
    #[allow(clippy::too_many_arguments)]
    pub fn step(
        &mut self,
        now: &Dt,
        m1: &Bars,
        vix: Option<&Bars>,
        daily: Option<&Resampled>,
        quote: QuoteFn,
        expiries: Option<&[NaiveDate]>,
        option_bars: Option<OptionBarsFn>,
        events: &[EventTime],
        entries: bool,
    ) -> PyResult<StepOut> {
        let now = localize(*now, &self.cfg);
        let wall = now.naive_local();
        let minute_now = to_minutes(&wall);
        let mut out = StepOut::default();
        let last_done = match m1.ts.iter().rposition(|t| *t < minute_now) {
            Some(d) => d,
            None => {
                out.skipped = Some("no complete bar yet".into());
                return Ok(out);
            }
        };
        let cut = last_done + 1;
        let mut spot_now = None; // the minute in progress: only its open is known
        let cut_bars;
        let m1 = if cut < m1.len() {
            if m1.ts[cut] == minute_now && m1.o[cut].is_finite() {
                spot_now = Some(m1.o[cut]);
            }
            cut_bars = sub_bars(m1, &(0..cut).collect::<Vec<_>>());
            &cut_bars
        } else {
            m1
        };
        let vix_kept;
        let vix = match vix {
            Some(v) => {
                let keep: Vec<usize> = (0..v.len()).filter(|&k| v.ts[k] + 4 < minute_now).collect();
                if keep.is_empty() {
                    None
                } else {
                    vix_kept = sub_bars(v, &keep);
                    Some(&vix_kept)
                }
            }
            None => None,
        };
        let p = shared_feature_panel(m1, vix, daily);
        let i = m1.len() - 1;
        out.decision_bar = Some(minute_text(m1.ts[i]));
        for pos in self.rows("status = 'open'", &[])? {
            if let Some(closed) = self.manage(&pos, m1, &p, &now, quote, spot_now, option_bars)? {
                out.closed.push(closed);
            }
        }
        if let Some(last) = self.last_decision {
            if m1.ts[i] <= last {
                return Ok(out);
            }
        }
        self.last_decision = Some(m1.ts[i]);
        if m1.day[i] != to_days(wall.date()) || !entries {
            return Ok(out); // an earlier session's bar, or switched off
        }
        out.opened = self.entries(&now, m1, &p, i, quote, expiries, spot_now, events)?;
        Ok(out)
    }

    // ---- exits ----------------------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn manage(
        &self,
        pos: &Row,
        m1: &Bars,
        p: &Panel,
        now: &Dt,
        quote: QuoteFn,
        spot_now: Option<f64>,
        option_bars: Option<OptionBarsFn>,
    ) -> PyResult<Option<Row>> {
        let side = ri0(pos, "side");
        let sidef = side as f64;
        let buying = rs(pos, "trade") == "buy";
        let mut stop = rf(pos, "stop").unwrap_or(f64::NAN);
        let target = rf(pos, "target");
        let mut best = rf(pos, "best").unwrap_or(f64::NAN);
        let mut moved = ri0(pos, "moved") != 0;
        let stop_dist = rf(pos, "stop_dist").unwrap_or(f64::NAN);
        let src = self.sources.iter().find(|s| s.name == rs(pos, "source"));
        let trail_after = src.and_then(|s| s.trail_after_r);
        let trail_atr = src.map(|s| s.trail_atr).unwrap_or(1.0);
        let atr_col = src.and_then(|s| p.get(&s.atr_col));
        let utc: Vec<i64> = m1.ts.iter().map(|t| utc_of_minute(*t)).collect();
        let checked_ts = ri0(pos, "checked_ts");
        let entry_floor = ri0(pos, "entry_ts").div_euclid(60) * 60;
        let new: Vec<usize> = (0..utc.len()).filter(|&k| utc[k] > checked_ts && utc[k] >= entry_floor).collect();
        let mut reason: Option<&str> = None;
        let mut spot_out = f64::NAN;
        let expiry_text = rs(pos, "expiry");
        let expiry = dcore::clock::parse_date(expiry_text)
            .ok_or_else(|| PyErr::value(format!("Invalid isoformat string: {}", py_repr_str(expiry_text))))?;
        let is_call = rs(pos, "kind") == "CE";
        let strike = rf(pos, "strike").unwrap_or(f64::NAN);
        let prem_stop = rf(pos, "prem_stop");
        let last_ts = ri0(pos, "last_ts");
        let ob = match (option_bars, prem_stop) {
            (Some(f), Some(_)) if !new.is_empty() => f(expiry, strike, is_call),
            _ => None,
        };
        let ob_at: HashMap<i64, usize> = match &ob {
            Some(b) => b.ts.iter().enumerate().map(|(n, t)| (*t, n)).collect(),
            None => HashMap::new(),
        };
        for &k in &new {
            if utc[k] >= last_ts {
                reason = Some("time");
                spot_out = m1.o[k];
                break;
            }
            let hit_stop = if side > 0 { m1.l[k] <= stop } else { m1.h[k] >= stop };
            let hit_target = match target {
                Some(t) => {
                    if side > 0 {
                        m1.h[k] >= t
                    } else {
                        m1.l[k] <= t
                    }
                }
                None => false,
            };
            if hit_stop {
                let gapped = if side > 0 { m1.o[k] <= stop } else { m1.o[k] >= stop };
                reason = Some(if moved { "trail" } else { "stop" });
                spot_out = if gapped { m1.o[k] } else { stop };
                break;
            }
            if let (Some(&n), Some(b), Some(ps)) = (ob_at.get(&m1.ts[k]), ob.as_ref(), prem_stop) {
                if (buying && b.l[n] <= ps) || (!buying && b.h[n] >= ps) {
                    reason = Some("premium_stop");
                    spot_out = m1.c[k];
                    break;
                }
            }
            if let (true, Some(t)) = (hit_target, target) {
                let gapped = if side > 0 { m1.o[k] >= t } else { m1.o[k] <= t };
                reason = Some("target");
                spot_out = if gapped { m1.o[k] } else { t };
                break;
            }
            best = if side > 0 { py_max(best, m1.h[k]) } else { py_min(best, m1.l[k]) };
            if let Some(ta) = trail_after {
                if sidef * (best - rf(pos, "spot_in").unwrap_or(f64::NAN)) >= ta * stop_dist {
                    let a_now = match atr_col {
                        Some(a) if a[k].is_finite() => a[k],
                        _ => rf(pos, "atr").unwrap_or(f64::NAN),
                    };
                    let cand = best - sidef * trail_atr * a_now;
                    if (side > 0 && cand > stop) || (side < 0 && cand < stop) {
                        stop = cand;
                        moved = true;
                    }
                }
            }
        }
        let now_utc = now.timestamp();
        let fallback_spot = spot_now.unwrap_or(m1.c[m1.len() - 1]);
        if reason.is_none() && now_utc >= last_ts {
            reason = Some("time");
            spot_out = fallback_spot;
        }
        let mark = self.price(quote, expiry, strike, is_call).map(|q| q.mid);
        if reason.is_none() && ob.is_none() {
            if let (Some(m), Some(ps)) = (mark, prem_stop) {
                if (buying && m <= ps) || (!buying && m >= ps) {
                    reason = Some("premium_stop");
                    spot_out = fallback_spot;
                }
            }
        }
        let checked = match new.last() {
            Some(&k) => utc[k],
            None => checked_ts,
        };
        let id = json_sql(pos.get("id").unwrap_or(&Value::Null));
        let reason = match reason {
            None => {
                self.conn.lock().execute(
                    "UPDATE algo_trades SET stop = ?, best = ?, moved = ?, checked_ts = ?, mark = ? WHERE id = ?",
                    rusqlite::params![db(stop), db(best), moved as i64, checked, mark.and_then(db), id],
                )?;
                return Ok(None);
            }
            Some(r) => r,
        };
        let mark = match mark {
            Some(m) => m,
            None => {
                if now.date_naive() > expiry {
                    py_max(0.0, if is_call { spot_out - strike } else { strike - spot_out })
                } else {
                    let src_name = rs(pos, "source");
                    self.event(now, "wait", &format!("{src_name}: {reason} but no quote for the option yet"), Some(src_name))?;
                    return Ok(None);
                }
            }
        };
        let stop_fill = matches!(reason, "stop" | "trail" | "premium_stop");
        let p_in = rf(pos, "prem_in").unwrap_or(f64::NAN);
        let qf = ri0(pos, "qty") as f64;
        let p_out = self.slippage.fill(py_max(mark, 0.05), !buying, stop_fill);
        let gross = if buying { (p_out - p_in) * qf } else { (p_in - p_out) * qf };
        let costs = self.charges.round_trip(p_in, p_out, qf, buying);
        let net = gross - costs;
        let risk = rf0(pos, "risk");
        let r = if risk > 0.0 { Some(net / risk) } else { None };
        self.conn.lock().execute(
            "UPDATE algo_trades SET status = 'closed', exit_ts = ?, spot_out = ?, prem_out = ?, reason = ?, gross = ?, \
             costs = ?, net = ?, r = ?, stop = ?, best = ?, moved = ?, checked_ts = ?, mark = ? WHERE id = ?",
            rusqlite::params![
                now_utc,
                db(spot_out),
                db(p_out),
                reason,
                db(gross),
                db(costs),
                db(net),
                r.and_then(db),
                db(stop),
                db(best),
                moved as i64,
                checked,
                db(mark),
                id
            ],
        )?;
        let mut outrow = pos.clone();
        outrow.insert("status".into(), json!("closed"));
        outrow.insert("exit_ts".into(), json!(now_utc));
        outrow.insert("spot_out".into(), json!(spot_out));
        outrow.insert("prem_out".into(), json!(p_out));
        outrow.insert("reason".into(), json!(reason));
        outrow.insert("gross".into(), json!(gross));
        outrow.insert("costs".into(), json!(costs));
        outrow.insert("net".into(), json!(net));
        outrow.insert("r".into(), jopt(r));
        Ok(Some(outrow))
    }

    // ---- entries --------------------------------------------------------------------------------------

    /// `_expiry`: the nearest expiry (of the first six) with enough trading days left, and its tau.
    pub fn expiry_for(&self, now: &Dt, src: &Source, expiries: Option<&[NaiveDate]>) -> Option<(NaiveDate, f64)> {
        let clock = self.clock.as_ref()?;
        let wall = now.naive_local();
        let today = wall.date();
        let mut cands: Vec<NaiveDate> = expiries.unwrap_or(&[]).iter().copied().filter(|e| *e >= today).collect();
        cands.sort();
        if cands.is_empty() {
            let days: Vec<NaiveDate> =
                (0..70).map(|k| today + Duration::days(k)).filter(|d| is_operating_day(*d, &self.holidays)).collect();
            if let Some(last) = days.last() {
                cands = expiry_calendar(&days, Some(today), Some(*last)).into_iter().filter(|e| *e >= today).collect();
            }
        }
        for e in cands.into_iter().take(6) {
            let tau = clock.tau(wall, e);
            if tau * 252.0 >= src.min_days_left {
                return Some((e, tau));
            }
        }
        None
    }

    /// `_last_ts`: the time exit, epoch seconds.
    pub fn last_ts(&self, now: &Dt, src: &Source) -> i64 {
        let mut day = now.naive_local().date();
        let t = if src.hold_days <= 0 {
            src.exit_by
        } else {
            let mut n = 0;
            let mut d = day;
            while n < src.hold_days {
                d += Duration::days(1);
                if is_operating_day(d, &self.holidays) {
                    n += 1;
                }
            }
            day = d;
            src.last_day_exit
        };
        localize_naive(day.and_time(t), &self.cfg).timestamp()
    }

    #[allow(clippy::too_many_arguments)]
    fn entries(
        &mut self,
        now: &Dt,
        m1: &Bars,
        p: &Panel,
        i: usize,
        quote: QuoteFn,
        expiries: Option<&[NaiveDate]>,
        spot_now: Option<f64>,
        events: &[EventTime],
    ) -> PyResult<Vec<Row>> {
        let mut opened = vec![];
        let mut plans: Vec<(TradePlan, usize, PlanInfo)> = vec![];
        let minute = m1.minute[i];
        let open_rows = self.rows("status = 'open'", &[])?;
        let day_lo = utc_of_minute(to_days(now.naive_local().date()) * 1440);
        let today_rows = self.rows("entry_ts >= ?", &[json!(day_lo)])?;
        let time_text = minute_text(m1.ts[i])[11..16].to_string();
        for si in 0..self.sources.len() {
            let src = self.sources[si].clone();
            let (long_, short_) = misc::nprules::signal(&src.name, p, m1).ok_or_else(|| PyErr::key(py_repr_str(&src.name)))?;
            let side: i64 = if long_[i] && !short_[i] {
                1
            } else if short_[i] && !long_[i] {
                -1
            } else {
                0
            };
            if side == 0 {
                continue;
            }
            let lo_m = (src.window.0.hour() * 60 + src.window.0.minute()) as i64 - OPEN_MIN - 1;
            let hi_m = (src.window.1.hour() * 60 + src.window.1.minute()) as i64 - OPEN_MIN - 1;
            if !(lo_m <= minute && minute <= hi_m) {
                continue;
            }
            let mut note = Map::new();
            note.insert("time".into(), json!(time_text));
            note.insert("source".into(), json!(src.name));
            note.insert("side".into(), json!(if side > 0 { "long" } else { "short" }));
            let (plan, info) = match self.plan(now, &src, side, m1, p, i, quote, expiries, spot_now) {
                Err(why) => {
                    note.insert("outcome".into(), json!(why));
                    self.decided(now, note)?;
                    continue;
                }
                Ok(x) => x,
            };
            // shadow: each source on its own, as its backtest runs it
            let busy = open_rows.iter().any(|r| rs(r, "source") == src.name && ri(r, "shadow") == Some(1));
            let used = today_rows.iter().filter(|r| rs(r, "source") == src.name && ri(r, "shadow") == Some(1)).count() as i64;
            let shadow_note = if busy {
                "shadow: already holding one".to_string()
            } else if used >= src.max_per_day {
                format!("shadow: {} today already", src.max_per_day)
            } else {
                opened.push(self.open(now, &src, &plan, &info, 1, true)?);
                "shadow trade opened".to_string()
            };
            if src.passed {
                note.insert("outcome".into(), json!(format!("{shadow_note}; considered for the book")));
                plans.push((plan, si, info));
            } else {
                let why = src.reasons.iter().take(2).cloned().collect::<Vec<_>>().join("; ");
                let why = if why.is_empty() { "has not passed the gate".to_string() } else { why };
                note.insert("outcome".into(), json!(format!("{shadow_note}; not in the book: {why}")));
            }
            self.decided(now, note)?;
        }
        if !plans.is_empty() {
            let mut book = self.book(now)?;
            let list: Vec<TradePlan> = plans.iter().map(|x| x.0.clone()).collect();
            let (best, refused) = choose(&list, &mut book, now.naive_local(), events);
            let best_idx = best.and_then(|b| list.iter().position(|x| std::ptr::eq(x, b)));
            for (name, why) in refused {
                let mut n = Map::new();
                n.insert("time".into(), json!(time_text));
                n.insert("source".into(), json!(name));
                n.insert("outcome".into(), json!(format!("book: {why}")));
                self.decided(now, n)?;
            }
            if let Some(bi) = best_idx {
                let (plan, si, info) = &plans[bi];
                let src = self.sources[*si].clone();
                let lots = book.lots(plan);
                opened.push(self.open(now, &src, plan, info, lots, false)?);
                let mut n = Map::new();
                n.insert("time".into(), json!(time_text));
                n.insert("source".into(), json!(src.name));
                n.insert("outcome".into(), json!(format!("book: opened {lots} lot(s)")));
                self.decided(now, n)?;
            }
        }
        Ok(opened)
    }

    /// `_plan`: the trade a signal would make, or why there is none.
    #[allow(clippy::too_many_arguments)]
    pub fn plan(
        &self,
        now: &Dt,
        src: &Source,
        side: i64,
        m1: &Bars,
        p: &Panel,
        i: usize,
        quote: QuoteFn,
        expiries: Option<&[NaiveDate]>,
        spot_now: Option<f64>,
    ) -> Result<(TradePlan, PlanInfo), String> {
        let atr_v = p.get(&src.atr_col).map(|a| a[i]).unwrap_or(f64::NAN);
        if !atr_v.is_finite() || atr_v <= 0.0 {
            return Err("no ATR yet".into());
        }
        let (expiry, tau) = match self.expiry_for(now, src, expiries) {
            Some(x) => x,
            None => return Err("no expiry with enough days left".into()),
        };
        let buying = src.trade == "buy";
        let is_call = if buying { side > 0 } else { side < 0 };
        let spot = spot_now.unwrap_or(m1.c[i]); // entry at the next bar's open
        let vix = match p.get("vix") {
            Some(v) if v[i].is_finite() => v[i],
            _ => 15.0,
        };
        let (strike, delta) = match &self.est {
            Some(est) => {
                let strike = est.strike_for_delta(spot, tau, vix, is_call, src.delta, strike_step());
                (strike, est.delta(spot, strike, tau, vix, is_call).abs())
            }
            None => (py_round0(spot / strike_step()) * strike_step(), 0.5),
        };
        let q = match quote(expiry, strike, is_call) {
            Some(q) if q.mid.is_finite() && q.mid >= 0.5 => q,
            _ => {
                return Err(format!(
                    "no live price for {} {} {}",
                    strike as i64,
                    if is_call { "CE" } else { "PE" },
                    expiry.format("%d %b")
                ))
            }
        };
        let stop_dist = src.stop_atr * atr_v;
        let mut loss = delta * stop_dist;
        if let Some(ps) = src.premium_stop.filter(|x| *x != 0.0) {
            if buying {
                loss = py_min(loss, ps * q.mid);
            }
        }
        let gain = match src.target_r.filter(|x| *x != 0.0) {
            Some(t) => delta * t * stop_dist,
            None => 0.0,
        };
        let style = match src.hold_days {
            0 => src.style.clone(),
            1 => "btst".to_string(),
            _ => "swing".to_string(),
        };
        let mut plan = TradePlan::new(&src.name, &style, side, buying, q.mid, loss, gain);
        plan.lot_size = self.lots.get(&expiry).copied().unwrap_or(self.lot_size);
        plan.margin_per_lot = if buying { 0.0 } else { SELL_MARGIN_SHARE * spot * plan.lot_size as f64 };
        plan.expected_r = src.expected_r;
        plan.until = chrono::DateTime::from_timestamp(self.last_ts(now, src) + IST, 0).map(|d| d.naive_utc());
        let info = PlanInfo {
            expiry,
            strike,
            is_call,
            delta,
            atr: atr_v,
            spot,
            stop_dist,
            quote: q,
            signal_ts: utc_of_minute(m1.ts[i]),
        };
        Ok((plan, info))
    }

    fn open(&self, now: &Dt, src: &Source, plan: &TradePlan, info: &PlanInfo, lots: i64, shadow: bool) -> PyResult<Row> {
        let buying = plan.buying;
        let side = plan.side as f64;
        let qty = lots * plan.lot_size;
        let mid = info.quote.mid;
        let p_in = self.slippage.fill(mid, buying, false);
        let (u_in, stop_dist) = (info.spot, info.stop_dist);
        let stop = u_in - side * stop_dist;
        let target = src.target_r.filter(|x| *x != 0.0).map(|t| u_in + side * t * stop_dist);
        let prem_stop = src.premium_stop.filter(|x| *x != 0.0).map(|ps| if buying { mid * (1.0 - ps) } else { mid * (1.0 + ps) });
        let risk = info.delta * stop_dist * qty as f64;
        let entry_ts = now.timestamp();
        let last_ts = self.last_ts(now, src);
        let mut row = Map::new();
        let mut put = |k: &str, v: Value| {
            row.insert(k.to_string(), v);
        };
        put("source", json!(src.name));
        put("style", json!(plan.style));
        put("shadow", json!(shadow as i64));
        put("side", json!(plan.side));
        put("trade", json!(src.trade));
        put("expiry", json!(date_iso(info.expiry)));
        put("strike", json!(info.strike));
        put("kind", json!(if info.is_call { "CE" } else { "PE" }));
        put("lots", json!(lots));
        put("qty", json!(qty));
        put("delta", json!(info.delta));
        put("signal_ts", json!(info.signal_ts));
        put("entry_ts", json!(entry_ts));
        put("spot_in", json!(u_in));
        put("prem_in", json!(p_in));
        put("prem_in_mid", json!(mid));
        put("atr", json!(info.atr));
        put("stop", json!(stop));
        put("target", jopt(target));
        put("best", json!(u_in));
        put("moved", json!(0));
        put("prem_stop", jopt(prem_stop));
        put("last_ts", json!(last_ts));
        put("checked_ts", json!(info.signal_ts));
        put("stop_dist", json!(stop_dist));
        put("risk", json!(risk));
        put("mark", json!(mid));
        put("status", json!("open"));
        let cols: Vec<&str> = row.keys().map(String::as_str).collect();
        let sql = format!("INSERT INTO algo_trades ({}) VALUES ({})", cols.join(", "), vec!["?"; cols.len()].join(", "));
        let vals: Vec<rusqlite::types::Value> = row.values().map(json_sql).collect();
        let id = {
            let conn = self.conn.lock();
            conn.execute(&sql, rusqlite::params_from_iter(vals))?;
            conn.last_insert_rowid()
        };
        row.insert("id".into(), json!(id));
        Ok(row)
    }

    fn decided(&mut self, now: &Dt, mut note: Map<String, Value>) -> PyResult<()> {
        let day = date_iso(now.naive_local().date());
        if let Some(first) = self.decisions.first() {
            if first.get("day").and_then(|v| v.as_str()) != Some(day.as_str()) {
                self.decisions.clear();
            }
        }
        let side = note.get("side").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let outcome = note.get("outcome").map(py_str).unwrap_or_default();
        let source = note.get("source").and_then(|v| v.as_str()).map(str::to_string);
        note.insert("day".into(), json!(day));
        self.decisions.push(Value::Object(note));
        if self.decisions.len() > 60 {
            let cut = self.decisions.len() - 60;
            self.decisions.drain(..cut);
        }
        let text = format!("{side} {outcome}");
        self.event(now, "decision", misc::util::py_strip(&text), source.as_deref())
    }

    // ---- reports --------------------------------------------------------------------------------------

    pub fn day_summary(&self, day: NaiveDate) -> PyResult<Value> {
        let lo = utc_of_minute(to_days(day) * 1440);
        let hi = lo + 86400;
        let mut out = Map::new();
        for shadow in [0i64, 1] {
            let rows = self.rows(
                "status = 'closed' AND shadow = ? AND exit_ts >= ? AND exit_ts < ?",
                &[json!(shadow), json!(lo), json!(hi)],
            )?;
            let nets: Vec<f64> = rows.iter().map(|r| rf0(r, "net")).collect();
            out.insert(
                if shadow == 1 { "shadow" } else { "book" }.into(),
                json!({"trades": rows.len(), "net": py_round_int(py_sum(nets.iter().copied())),
                       "wins": nets.iter().filter(|n| **n > 0.0).count(), "by_source": by_source(&rows)}),
            );
        }
        out.insert("open".into(), json!(self.rows("status = 'open' AND shadow = 0", &[])?.len()));
        Ok(Value::Object(out))
    }

    /// Each source: its backtest beside its shadow trades so far (and the book's trades from it).
    pub fn scoreboard(&self) -> PyResult<Vec<Value>> {
        let closed = self.rows("status = 'closed'", &[])?;
        let mut board = vec![];
        for src in &self.sources {
            let mine: Vec<&Row> = closed.iter().filter(|r| rs(r, "source") == src.name).collect();
            let sh: Vec<&Row> = mine.iter().copied().filter(|r| ri(r, "shadow") == Some(1)).collect();
            let bk: Vec<&Row> = mine.iter().copied().filter(|r| ri(r, "shadow") == Some(0)).collect();
            let target = match src.target_r.filter(|x| *x != 0.0) {
                Some(t) => format!("target {}R", format_g(t)),
                None => "no target".into(),
            };
            board.push(json!({
                "source": src.name, "style": src.style, "passed": src.passed, "reasons": src.reasons,
                "description": src.description,
                "variant": format!("{} \u{b7} stop {} ATR \u{b7} {target}", src.trade, format_g(src.stop_atr)),
                "backtest": src.summary, "recorded": src.recorded, "shadow": stats(&sh), "book": stats(&bk),
            }));
        }
        Ok(board)
    }
}

/// `_stats`: a source's trades in a few numbers.
pub fn stats(rows: &[&Row]) -> Value {
    if rows.is_empty() {
        return json!({"trades": 0});
    }
    let nets: Vec<f64> = rows.iter().map(|r| rf0(r, "net")).collect();
    let rs_: Vec<f64> = rows.iter().filter_map(|r| rf(r, "r")).filter(|x| x.is_finite()).collect();
    let pos: Vec<f64> = nets.iter().copied().filter(|n| *n > 0.0).collect();
    let neg: Vec<f64> = nets.iter().copied().filter(|n| *n < 0.0).collect();
    let gains = np_sum(&pos);
    let losses = -np_sum(&neg);
    json!({
        "trades": rows.len(), "net": py_round_int(np_sum(&nets)),
        "win_rate": py_round(pos.len() as f64 / nets.len() as f64, 3),
        "avg_r": if rs_.is_empty() { Value::Null } else { json!(py_round(np_mean(&rs_), 3)) },
        "profit_factor": if losses > 0.0 { json!(py_round(gains / losses, 2)) } else { Value::Null },
    })
}

/// `_by_source`: net by source, rounded as it is summed.
pub fn by_source(rows: &[Row]) -> Value {
    let mut out = Map::new();
    for r in rows {
        let k = rs(r, "source").to_string();
        let cur = out.get(&k).and_then(|v| v.as_f64()).unwrap_or(0.0);
        out.insert(k, json!(py_round_int(cur + rf0(r, "net"))));
    }
    Value::Object(out)
}

// ---------------------------------------------------------------------------------------------- desk side

/// `USER_MAXIMA`: your numbers, 12 Dec 2026.
pub fn user_maxima(key: &str) -> Option<f64> {
    match key {
        "capital" => Some(dcore::underlyings::algo_capital()),
        "max_intraday_trades" => Some(3.0),
        "max_btst_trades" => Some(1.0),
        "max_multiday_open" => Some(1.0),
        _ => None,
    }
}

pub const LIMITS_NOTE: &str = "Your limits: 3 trades a day intraday and multi-day together, one multi-day position at a time, one BTST \
on top, every trade planned at a reward at least twice its risk. Defaults from published retail \
guidance, to be approved or changed by you (not advice): risk at the stop 1% of capital intraday and \
2% for BTST and multi-day trades, stop for the day at a 3% loss, 6% for the week, pause for review \
after a 10% fall from the peak. No new trade \
from 60 minutes before a high-importance event (RBI policy, Fed decision, Budget) to 30 minutes \
after it, nor one that would be held through it.";

/// `RiskLimits(**d)` from the settings' JSON.
pub fn limits_from_dict(d: &Value) -> PyResult<RiskLimits> {
    let mut lim = RiskLimits::default();
    if let Value::Object(m) = d {
        for (k, v) in m {
            let f = || v.as_f64().ok_or_else(|| PyErr::new("TypeError", format!("{k}: not a number")));
            let i = || {
                v.as_i64()
                    .or_else(|| v.as_f64().map(|x| x as i64))
                    .ok_or_else(|| PyErr::new("TypeError", format!("{k}: not a number")))
            };
            match k.as_str() {
                "capital" => lim.capital = f()?,
                "risk_per_trade" => lim.risk_per_trade = f()?,
                "max_daily_loss" => lim.max_daily_loss = f()?,
                "max_weekly_loss" => lim.max_weekly_loss = f()?,
                "pause_drawdown" => lim.pause_drawdown = f()?,
                "max_intraday_trades" => lim.max_intraday_trades = i()?,
                "max_btst_trades" => lim.max_btst_trades = i()?,
                "max_multiday_open" => lim.max_multiday_open = i()?,
                "max_intraday_open" => lim.max_intraday_open = i()?,
                "max_btst_open" => lim.max_btst_open = i()?,
                "min_reward_risk" => lim.min_reward_risk = f()?,
                "risk_per_trade_overnight" => lim.risk_per_trade_overnight = f()?,
                "max_premium_share" => lim.max_premium_share = f()?,
                "max_margin_share" => lim.max_margin_share = f()?,
                "max_total_margin_share" => lim.max_total_margin_share = f()?,
                "max_lots" => lim.max_lots = i()?,
                "event_before_minutes" => lim.event_before_minutes = i()?,
                "event_after_minutes" => lim.event_after_minutes = i()?,
                "event_min_importance" => lim.event_min_importance = i()?,
                other => {
                    return Err(PyErr::new("TypeError", format!("RiskLimits.__init__() got an unexpected keyword argument '{other}'")))
                }
            }
        }
    }
    Ok(lim)
}

/// The settings kept in the desk database: enabled, the limits and whether they were approved.
pub fn settings(conn: &Connection) -> PyResult<Value> {
    conn.execute_batch(SCHEMA)?;
    let row: Option<String> =
        rusqlite::OptionalExtension::optional(conn.query_row("SELECT value FROM algo_settings WHERE key = 'settings'", [], |r| r.get(0)))?;
    let saved = match row {
        Some(t) => store::util::py_loads(&t).map_err(PyErr::value)?,
        None => json!({}),
    };
    let mut limits = match RiskLimits::default().to_dict() {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    if let Some(Value::Object(m)) = saved.get("limits") {
        for (k, v) in m {
            limits.insert(k.clone(), v.clone());
        }
    }
    Ok(json!({"enabled": saved.get("enabled").map(truthy).unwrap_or(true), "limits": limits,
              "limits_approved": saved.get("limits_approved").map(truthy).unwrap_or(false)}))
}

/// `int(v)`
fn as_int(v: &Value) -> PyResult<i64> {
    match v {
        Value::Bool(b) => Ok(*b as i64),
        Value::Number(n) => match n.as_i64() {
            Some(i) => Ok(i),
            None => {
                let x = n.as_f64().unwrap_or(f64::NAN);
                if x.is_nan() {
                    Err(PyErr::value("cannot convert float NaN to integer"))
                } else if x.is_infinite() {
                    Err(PyErr::new("OverflowError", "cannot convert float infinity to integer"))
                } else {
                    Ok(x.trunc() as i64)
                }
            }
        },
        Value::String(s) => int_of(s),
        Value::Null => Err(PyErr::new("TypeError", "int() argument must be a string, a bytes-like object or a real number, not 'NoneType'")),
        _ => Err(PyErr::new("TypeError", "int() argument must be a string, a bytes-like object or a real number")),
    }
}

/// `float(v)`
fn as_float(v: &Value) -> PyResult<f64> {
    match v {
        Value::String(s) => misc::util::py_float_str(s)
            .ok_or_else(|| PyErr::value(format!("could not convert string to float: {}", py_repr_str(s)))),
        Value::Null => Err(PyErr::new("TypeError", "float() argument must be a string or a real number, not 'NoneType'")),
        other => py_float(other).ok_or_else(|| PyErr::new("TypeError", "float() argument must be a string or a real number")),
    }
}

/// Change the settings (each limit checked); a changed limit needs approving again.
pub fn save_settings(conn: &Connection, enabled: Option<bool>, limits: Option<&Map<String, Value>>, approve: Option<bool>) -> PyResult<Value> {
    let mut cur = settings(conn)?;
    if let Some(e) = enabled {
        cur["enabled"] = json!(e);
    }
    if let Some(lims) = limits.filter(|m| !m.is_empty()) {
        let allowed = RiskLimits::default().to_dict();
        for (k, v) in lims {
            let a = allowed.get(k).ok_or_else(|| PyErr::value(format!("unknown limit {k}")))?;
            let is_float = a.is_f64();
            let (val, num): (Value, f64) = if is_float {
                let x = as_float(v)?;
                (json!(x), x)
            } else {
                let x = as_int(v)?;
                (json!(x), x as f64)
            };
            if !num.is_finite() || num < 0.0 {
                return Err(PyErr::value(format!("{k} must be zero or more")));
            }
            if is_float && k != "capital" && k != "min_reward_risk" && num > 1.0 {
                return Err(PyErr::value(format!("{k} is a share of capital: at most 100%")));
            }
            if k == "event_min_importance" && ![1.0, 2.0, 3.0].contains(&num) {
                return Err(PyErr::value("event_min_importance is 1, 2 or 3"));
            }
            if let Some(cap) = user_maxima(k) {
                if num > cap {
                    return Err(PyErr::value(format!("{k} above your stated maximum ({})", format_g(cap))));
                }
            }
            cur["limits"][k] = val;
        }
        cur["limits_approved"] = json!(false);
    }
    if let Some(a) = approve {
        cur["limits_approved"] = json!(a);
    }
    conn.execute("INSERT OR REPLACE INTO algo_settings (key, value) VALUES ('settings', ?)", [py_dumps(&cur, None)])?;
    Ok(cur)
}

/// `_available_memory_mb`: MemAvailable from /proc/meminfo (Linux), or None elsewhere.
pub fn available_memory_mb() -> Option<f64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    for line in text.lines() {
        if line.starts_with("MemAvailable:") {
            return line.split_whitespace().nth(1).and_then(|v| v.parse::<i64>().ok()).map(|kb| kb as f64 / 1024.0);
        }
    }
    None
}

/// Free bytes on the disk holding `dir` (`shutil.disk_usage(dir).free`), None on an OS error.
#[cfg(not(unix))]
pub fn disk_free(_dir: &Path) -> Option<u64> {
    None // Windows (laptop preview only): not measured
}

/// Free bytes on the disk holding `dir` (`shutil.disk_usage(dir).free`), None on an OS error.
#[cfg(unix)]
pub fn disk_free(dir: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: statvfs only writes the struct it is given; `c` is a valid NUL-terminated path.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c.as_ptr(), &mut st) };
    if rc != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    Some(st.f_bavail as u64 * st.f_frsize as u64)
}

/// `_row_view`: what the page shows of a trade.
pub fn row_view(r: &Row) -> Value {
    const KEEP: [&str; 29] = [
        "id", "source", "style", "shadow", "side", "trade", "expiry", "strike", "kind", "lots", "qty", "entry_ts", "spot_in",
        "prem_in", "stop", "target", "prem_stop", "last_ts", "exit_ts", "spot_out", "prem_out", "reason", "gross", "costs",
        "net", "r", "mark", "status", "moved",
    ];
    let mut out = Map::new();
    for k in KEEP {
        out.insert(k.into(), r.get(k).cloned().unwrap_or(Value::Null));
    }
    if rs(r, "status") == "open" && r.get("mark").map(|v| !v.is_null()).unwrap_or(false) {
        let buying = rs(r, "trade") == "buy";
        let (mark, p_in) = (rf(r, "mark").unwrap_or(f64::NAN), rf(r, "prem_in").unwrap_or(f64::NAN));
        let qty = rf(r, "qty").unwrap_or(f64::NAN);
        out.insert("open_pnl".into(), json!(py_round_int((if buying { mark - p_in } else { p_in - mark }) * qty)));
    }
    Value::Object(out)
}

/// `_entry_text`: the Telegram message (HTML) on a book entry: what was bought or sold first, then the stop and
/// target, then where it came from.
pub fn entry_text(r: &Row) -> String {
    use dcore::tgfmt as tg;
    let side = if ri0(r, "side") > 0 { "long" } else { "short" };
    let act = if rs(r, "trade") == "buy" { "Bought" } else { "Sold" };
    let und = dcore::underlyings::active();
    let lots = ri0(r, "lots");
    let head = format!(
        "{} {lots} lot{} {} {} {}",
        act,
        if lots == 1 { "" } else { "s" },
        und.fo_symbol,
        rf(r, "strike").unwrap_or(f64::NAN) as i64,
        rs(r, "kind")
    );
    let mut levels = format!("{} stop {}", und.label, tg::level(rf(r, "stop").unwrap_or(f64::NAN)));
    if let Some(v) = r.get("target").filter(|v| truthy(v)) {
        levels.push_str(&format!(" · target {}", tg::level(v.as_f64().unwrap_or(f64::NAN))));
    }
    tg::Card::new("📥", &format!("{} @ {}", tg::b(&head), tg::price(rf(r, "prem_in").unwrap_or(f64::NAN))))
        .text(&levels)
        .foot(&format!("Algo paper · {} · {side} · expiry {}", rs(r, "source"), rs(r, "expiry")))
        .html()
}

/// `_exit_text`: the Telegram message (HTML) on a book exit: the result first.
pub fn exit_text(r: &Row) -> String {
    use dcore::tgfmt as tg;
    let net = rf(r, "net").unwrap_or(f64::NAN);
    let und = dcore::underlyings::active();
    tg::Card::new(
        tg::dot(net),
        &format!("{} · {} {} {} closed", tg::b(&tg::rs_signed(net)), und.fo_symbol, rf(r, "strike").unwrap_or(f64::NAN) as i64, rs(r, "kind")),
    )
    .text(&format!("{} · exit {}", tg::reason_words(rs(r, "reason")), tg::price(rf(r, "prem_out").unwrap_or(f64::NAN))))
    .foot(&format!("Algo paper · {}", rs(r, "source")))
    .html()
}

/// The Telegram message (HTML) for profile-book entries of one step, one line per profile; None for none.
pub fn profile_entries_text(live: &crate::algo_live::LiveSims, rows: &[Row]) -> Option<String> {
    use dcore::tgfmt as tg;
    if rows.is_empty() {
        return None;
    }
    let (name0, legs0) = crate::algo_live::alert_trade(&rows[0]);
    let same = rows.iter().all(|r| crate::algo_live::alert_trade(r) == (name0.clone(), legs0.clone()));
    let names: Vec<String> = rows.iter().map(|r| live.sim_name(rs(r, "sim"))).collect();
    let who = if names.len() == 1 { names[0].clone() } else { format!("{} profiles", names.len()) };
    let mut c = if same {
        tg::Card::new("📥", &format!("{} · {}", tg::b(&format!("{who} entered")), tg::esc(&name0))).text(&legs0)
    } else {
        tg::Card::new("📥", &tg::b(&format!("{who} entered")))
    };
    for (r, n) in rows.iter().zip(&names) {
        let mut risk = rf(r, "risk").filter(|x| x.is_finite() && *x > 0.0).map(|x| format!(" · risk {}", tg::rs(x))).unwrap_or_default();
        if let Some(n) = live.nth(r).filter(|n| *n > 1) {
            risk.push_str(&format!(" · entry {n} of the same trade"));
        }
        if same {
            if rows.len() > 1 {
                c = c.line(format!("{}{}", tg::esc(n), tg::esc(&risk)));
            } else if !risk.is_empty() {
                c = c.text(risk.trim_start_matches(" · "));
            }
        } else {
            let (nm, legs) = crate::algo_live::alert_trade(r);
            c = c.line(format!("<b>{}</b> · {}: {}{}", tg::esc(n), tg::esc(&nm), tg::esc(&legs), tg::esc(&risk)));
        }
    }
    Some(c.foot("Profile paper").html())
}

/// The Telegram message (HTML) for profile-book exits of one step: the total first, one line per trade; None for
/// none.
pub fn profile_exits_text(live: &crate::algo_live::LiveSims, rows: &[Row]) -> Option<String> {
    use dcore::tgfmt as tg;
    if rows.is_empty() {
        return None;
    }
    let total: f64 = rows.iter().map(|r| rf0(r, "net")).sum();
    let mut c = if rows.len() == 1 {
        let r = &rows[0];
        let (name, legs) = crate::algo_live::alert_trade(r);
        tg::Card::new(tg::dot(total), &format!("{} · {} closed", tg::b(&tg::rs_signed(total)), tg::esc(&live.sim_name(rs(r, "sim")))))
            .text(&format!("{name} · {}", tg::reason_words(rs(r, "reason"))))
            .text(&legs)
    } else {
        tg::Card::new(tg::dot(total), &format!("{} · {} profile trades closed", tg::b(&tg::rs_signed(total)), rows.len()))
    };
    if rows.len() > 1 {
        for r in rows {
            let net = rf0(r, "net");
            c = c.line(format!(
                "{} {} · {} · {}",
                tg::dot(net),
                tg::esc(&live.sim_name(rs(r, "sim"))),
                tg::b(&tg::rs_signed(net)),
                tg::esc(&format!("{} · {}", crate::algo_live::inst_name(rs(r, "name")), tg::reason_words(rs(r, "reason"))))
            ));
        }
    }
    Some(c.foot("Profile paper").html())
}

// ---- the half-hourly paper digest -----------------------------------------------------------------------------

/// One index's paper trades in a window of the digest: (trades opened, trades closed, net of the closed, open
/// positions now, their open P and L).
pub fn digest_counts(view: &Value, lo: i64, hi: i64) -> (i64, i64, f64, i64, f64) {
    let inside = |v: &Value| v.as_i64().is_some_and(|t| t >= lo && t < hi);
    let n = |v: &Value| v.as_f64().unwrap_or(0.0);
    let book = |k: &str| view[k].as_array().cloned().unwrap_or_default().into_iter().filter(|r| r["shadow"].as_i64().unwrap_or(0) == 0);
    let (mut opened, mut closed, mut net, mut open_now, mut open_pnl) = (0i64, 0i64, 0.0, 0i64, 0.0);
    for r in book("open") {
        opened += inside(&r["entry_ts"]) as i64;
        open_now += 1;
        open_pnl += n(&r["open_pnl"]);
    }
    for r in book("closed") {
        opened += inside(&r["entry_ts"]) as i64;
        if inside(&r["exit_ts"]) {
            closed += 1;
            net += n(&r["net"]);
        }
    }
    for s in view["live"]["sims"].as_array().into_iter().flatten() {
        for r in s["positions"].as_array().into_iter().flatten() {
            opened += inside(&r["entry_ts"]) as i64;
            open_now += 1;
            open_pnl += n(&r["mark"]);
        }
        for r in s["closed"].as_array().into_iter().flatten() {
            opened += inside(&r["entry_ts"]) as i64;
            if inside(&r["exit_ts"]) {
                closed += 1;
                net += n(&r["net"]);
            }
        }
    }
    (opened, closed, net, open_now, open_pnl)
}

/// How many of the trades opened in the window were the same trade again, taken while the first was still open.
fn digest_repeats(view: &Value, lo: i64, hi: i64) -> i64 {
    let sims = view["live"]["sims"].as_array().into_iter().flatten();
    let trades = sims.flat_map(|s| ["positions", "closed"].into_iter().filter_map(|k| s[k].as_array())).flatten();
    trades.filter(|r| r["entry_ts"].as_i64().is_some_and(|t| t >= lo && t < hi) && r["nth"].as_i64().unwrap_or(1) > 1).count() as i64
}

/// The half-hourly paper digest (HTML): what the algo book and the profiles opened and closed in the window on
/// every index, the result first; None when nothing opened or closed. In place of one message per trade.
pub fn digest_text(parts: &[(String, Value)], lo: i64, hi: i64, window: &str) -> Option<String> {
    use dcore::tgfmt as tg;
    let rows: Vec<(String, (i64, i64, f64, i64, f64))> = parts.iter().map(|(l, v)| (l.clone(), digest_counts(v, lo, hi))).collect();
    let (opened, closed): (i64, i64) = (rows.iter().map(|r| r.1 .0).sum(), rows.iter().map(|r| r.1 .1).sum());
    if opened == 0 && closed == 0 {
        return None;
    }
    let net: f64 = rows.iter().map(|r| r.1 .2).sum();
    let open_now: i64 = rows.iter().map(|r| r.1 .3).sum();
    let open_pnl: f64 = rows.iter().map(|r| r.1 .4).sum();
    let again: Vec<i64> = parts.iter().map(|(_, v)| digest_repeats(v, lo, hi)).collect();
    let what = |o: i64, c: i64, again: i64| {
        let mut w = vec![];
        if c > 0 {
            w.push(format!("{c} closed"));
        }
        if o > 0 {
            let same = if again > 0 { format!(" ({again} repeat{})", if again == 1 { "" } else { "s" }) } else { String::new() };
            w.push(format!("{o} opened{same}"));
        }
        w.join(", ")
    };
    let mut c = if closed > 0 {
        tg::Card::new(tg::dot(net), &format!("{} · {}", tg::b(&format!("Paper {window}: {}", tg::rs_signed(net))), what(opened, closed, again.iter().sum())))
    } else {
        tg::Card::new("📥", &tg::b(&format!("Paper {window}: {}", what(opened, closed, again.iter().sum()))))
    };
    for ((label, (o, cl, nt, _, _)), again) in rows.iter().zip(&again) {
        if *o == 0 && *cl == 0 {
            continue;
        }
        if *cl > 0 {
            c = c.line(format!("{} {} {} · {}", tg::dot(*nt), tg::esc(label), tg::b(&tg::rs_signed(*nt)), what(*o, *cl, *again)));
        } else {
            c = c.line(format!("📥 {} · {}", tg::esc(label), what(*o, *cl, *again)));
        }
    }
    if open_now > 0 {
        c = c.text(&format!("Open now: {open_now} · open P&L {}", tg::rs_signed(open_pnl)));
    }
    Some(c.foot("Paper digest, every 30 min · details on the Algo page").html())
}

// ---- the day's report -----------------------------------------------------------------------------------------

/// One index's day for the report, read from its Algo page data (`day_summary` and the profile books' view).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IndexDay {
    pub label: String,
    /// why this index's numbers are missing (its desk did not answer)
    pub error: Option<String>,
    pub book_trades: i64,
    pub book_wins: i64,
    pub book_net: f64,
    pub book_open: i64,
    pub shadow_trades: i64,
    pub shadow_net: f64,
    /// (profile name, today's closed net, trades closed today, open positions, open P and L)
    pub profiles: Vec<(String, f64, i64, i64, f64)>,
}

impl IndexDay {
    /// From the Algo page's `today` (day_summary) and `live` (profile books) values; `lo` is the day's start in
    /// epoch seconds, to count today's profile trades.
    pub fn from_view(label: &str, today: &Value, live: &Value, lo: i64) -> IndexDay {
        let n = |v: &Value| v.as_f64().unwrap_or(0.0);
        let mut d = IndexDay {
            label: label.to_string(),
            book_trades: today["book"]["trades"].as_i64().unwrap_or(0),
            book_wins: today["book"]["wins"].as_i64().unwrap_or(0),
            book_net: n(&today["book"]["net"]),
            book_open: today["open"].as_i64().unwrap_or(0),
            shadow_trades: today["shadow"]["trades"].as_i64().unwrap_or(0),
            shadow_net: n(&today["shadow"]["net"]),
            ..Default::default()
        };
        if let Some(e) = live.get("error").and_then(Value::as_str) {
            d.error = Some(format!("profile books not read ({e})"));
        }
        for s in live["sims"].as_array().into_iter().flatten() {
            let closed_today = s["closed"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|r| r["exit_ts"].as_i64().unwrap_or(0) >= lo)
                .count() as i64;
            d.profiles.push((s["name"].as_str().unwrap_or("").to_string(), n(&s["today"]), closed_today, s["open"].as_i64().unwrap_or(0), n(&s["open_pnl"])));
        }
        d
    }

    pub fn missing(label: &str, why: &str) -> IndexDay {
        IndexDay { label: label.to_string(), error: Some(why.to_string()), ..Default::default() }
    }

    /// Everything closed today: the book and every profile book.
    pub fn net(&self) -> f64 {
        self.book_net + self.profiles.iter().map(|p| p.1).sum::<f64>()
    }

    pub fn trades(&self) -> i64 {
        self.book_trades + self.profiles.iter().map(|p| p.2).sum::<i64>()
    }

    pub fn open(&self) -> i64 {
        self.book_open + self.profiles.iter().map(|p| p.3).sum::<i64>()
    }
}

/// The day's report (HTML): the total across every index first, then the book and the profiles, each index, each
/// profile, and the shadow trades (not traded) last.
pub fn day_report_text(days: &[IndexDay], date_label: &str) -> String {
    use dcore::tgfmt as tg;
    let ok: Vec<&IndexDay> = days.iter().filter(|d| d.error.is_none() || d.trades() > 0 || !d.profiles.is_empty()).collect();
    let total: f64 = ok.iter().map(|d| d.net()).sum();
    let trades: i64 = ok.iter().map(|d| d.trades()).sum();
    let book_net: f64 = ok.iter().map(|d| d.book_net).sum();
    let (book_trades, book_wins): (i64, i64) = (ok.iter().map(|d| d.book_trades).sum(), ok.iter().map(|d| d.book_wins).sum());
    let prof_net: f64 = ok.iter().flat_map(|d| d.profiles.iter().map(|p| p.1)).sum();
    let prof_trades: i64 = ok.iter().flat_map(|d| d.profiles.iter().map(|p| p.2)).sum();
    let open: i64 = ok.iter().map(|d| d.open()).sum();
    let open_pnl: f64 = ok.iter().flat_map(|d| d.profiles.iter().map(|p| p.4)).sum();
    let head = if trades == 0 { "No trades closed today".to_string() } else { format!("Today {}", tg::rs_signed(total)) };
    let mut c = tg::Card::new(if trades == 0 { "📊" } else { tg::dot(total) }, &format!("{} · {trades} trade{}", tg::b(&head), if trades == 1 { "" } else { "s" }));
    if trades == 0 {
        c = tg::Card::new("📊", &tg::b("No trades closed today"));
    }
    c = c.text(&format!(
        "Algo book {} · {book_trades} trade{}{}",
        tg::rs_signed(book_net),
        if book_trades == 1 { "" } else { "s" },
        if book_trades > 0 { format!(", {book_wins} won") } else { String::new() }
    ));
    c = c.text(&format!("Profiles {} · {prof_trades} trade{}", tg::rs_signed(prof_net), if prof_trades == 1 { "" } else { "s" }));
    if open > 0 {
        c = c.text(&format!("Held overnight: {open} position{} · open P&L {}", if open == 1 { "" } else { "s" }, tg::rs_signed(open_pnl)));
    }
    if days.len() > 1 {
        c = c.gap().line(tg::b("By index"));
        for d in days {
            let line = match &d.error {
                Some(e) if d.trades() == 0 && d.profiles.is_empty() => format!("⚠️ {}: {}", tg::esc(&d.label), tg::esc(e)),
                _ if d.trades() == 0 => format!("⚪ {}: no trades{}", tg::esc(&d.label), if d.open() > 0 { format!(" · {} open", d.open()) } else { String::new() }),
                _ => format!(
                    "{} {} {} · {} trade{}{}",
                    tg::dot(d.net()),
                    tg::esc(&d.label),
                    tg::b(&tg::rs_signed(d.net())),
                    d.trades(),
                    if d.trades() == 1 { "" } else { "s" },
                    if d.open() > 0 { format!(" · {} open", d.open()) } else { String::new() }
                ),
            };
            c = c.line(line);
        }
    }
    // each profile across the indices, only those that did something
    let mut names: Vec<String> = vec![];
    for d in &ok {
        for p in &d.profiles {
            if !names.contains(&p.0) {
                names.push(p.0.clone());
            }
        }
    }
    let mut plines = vec![];
    for name in &names {
        let (mut net, mut tr, mut op) = (0.0, 0i64, 0i64);
        for d in &ok {
            for p in d.profiles.iter().filter(|p| &p.0 == name) {
                net += p.1;
                tr += p.2;
                op += p.3;
            }
        }
        if tr > 0 || op > 0 {
            let extra = if op > 0 { format!(" · {op} open") } else { String::new() };
            plines.push(format!("{} {} {} · {tr} trade{}{extra}", tg::dot(net), tg::esc(name), tg::b(&tg::rs_signed(net)), if tr == 1 { "" } else { "s" }));
        }
    }
    if !plines.is_empty() {
        c = c.gap().line(tg::b("Profiles"));
        for l in plines {
            c = c.line(l);
        }
    }
    let shadow_trades: i64 = ok.iter().map(|d| d.shadow_trades).sum();
    if shadow_trades > 0 {
        let shadow_net: f64 = ok.iter().map(|d| d.shadow_net).sum();
        c = c.gap().line(tg::i(&format!("Shadow, not traded: {shadow_trades} trade{} · {}", if shadow_trades == 1 { "" } else { "s" }, tg::rs_signed(shadow_net))));
    }
    c.foot(&format!("Day report · {date_label} · all paper")).html()
}

/// One candle row of `_bars_from`: (epoch seconds, open, high, low, close).
pub type CandleRow = (i64, Option<f64>, Option<f64>, Option<f64>, Option<f64>);

/// `_bars_from`: candle rows as bars at naive IST minutes, sorted by time (stable); None without rows.
pub fn bars_from(rows: &[CandleRow]) -> Option<Bars> {
    if rows.is_empty() {
        return None;
    }
    let ts: Vec<i64> = rows.iter().map(|r| (r.0 + IST).div_euclid(60)).collect();
    let mut order: Vec<usize> = (0..rows.len()).collect();
    order.sort_by_key(|&k| ts[k]);
    let col = |g: fn(&CandleRow) -> Option<f64>| order.iter().map(|&k| g(&rows[k]).unwrap_or(f64::NAN)).collect::<Vec<f64>>();
    Some(Bars::new(order.iter().map(|&k| ts[k]).collect(), col(|r| r.1), col(|r| r.2), col(|r| r.3), col(|r| r.4)))
}

/// `_join_today`: stored daily bars plus the sessions of the minute bars that are not stored yet.
pub fn join_today(daily: &Resampled, m1: &Bars) -> Resampled {
    let own = day_bars(m1);
    let have: BTreeSet<i64> = daily.label.iter().map(|l| l.div_euclid(1440)).collect();
    let add: Vec<usize> = (0..own.label.len()).filter(|&k| !have.contains(&own.label[k].div_euclid(1440))).collect();
    if add.is_empty() {
        return daily.clone();
    }
    let label: Vec<i64> = daily.label.iter().copied().chain(add.iter().map(|&k| own.label[k])).collect();
    let mut order: Vec<usize> = (0..label.len()).collect();
    order.sort_by_key(|&k| label[k]);
    let cat = |a: &[f64], b: &[f64]| -> Vec<f64> {
        let joined: Vec<f64> = a.iter().copied().chain(add.iter().map(|&k| b[k])).collect();
        order.iter().map(|&k| joined[k]).collect()
    };
    let lab: Vec<i64> = order.iter().map(|&k| label[k]).collect();
    Resampled {
        o: cat(&daily.o, &own.o),
        h: cat(&daily.h, &own.h),
        l: cat(&daily.l, &own.l),
        c: cat(&daily.c, &own.c),
        shown_from: lab.clone(),
        label: lab,
    }
}

/// The desk server's state as `AlgoAuto` uses it (Python's DeskState, duck-typed).
pub trait AlgoDesk: Send + Sync {
    /// `state.sim.store`, None without a simulator.
    fn store(&self) -> Option<&TelemetryStore>;
    /// `state.background`: the desk server's own beat (paper trading runs only there).
    fn background(&self) -> bool;
    /// `state._history_feed()`: the INDstocks history endpoints with today's token, or None.
    fn history_feed(&self) -> Option<Arc<dyn BrokerGet + Send + Sync>>;
    /// Whether that feed knows its F&O contracts (`feed._fno_contracts` truthy).
    fn has_fno_contracts(&self) -> bool {
        false
    }
    /// `feed._fno_contracts[(expiry, strike, kind)]["rest_code"]`.
    fn fno_code(&self, _expiry: NaiveDate, _strike: f64, _kind: Kind) -> Option<String> {
        None
    }
    /// Units in one lot of the index's options of an expiry, by the exchange's contract list.
    fn lot_of(&self, _expiry: NaiveDate) -> Option<i64> {
        None
    }
    /// `state._ensure_live_frame_for_simlab()`: the live chain, if any.
    fn live_frame(&self) -> PyResult<Option<ChainFrame>>;
    /// Prices of options that open trades hold and [`AlgoDesk::live_frame`] does not have: strikes the index has moved
    /// away from. One without a price is left out.
    fn held_quotes(&self, _wanted: &[crate::catch_up::Contract]) -> HashMap<crate::catch_up::Contract, Quote> {
        HashMap::new()
    }
    /// `state._notify(kind, text, key=key)`.
    fn notify(&self, kind: &str, text: &str, key: &str) -> Result<(), String>;
    /// Whether this desk sends the day's report: an index engine behind the Nifty desk does not (the Nifty desk's
    /// report covers it).
    fn sends_day_report(&self) -> bool {
        true
    }
    /// The other indices' Algo page data, for the day's report: (index label, its `/data/algo` answer or why it
    /// is missing). Empty for a desk with no indices behind it.
    fn other_indices_algo(&self) -> Vec<(String, Result<Value, String>)> {
        vec![]
    }
    /// Whether paper trades go out as one half-hourly digest from this desk (the main desk, when Telegram is set
    /// to the quieter way), in place of a message per trade.
    fn paper_digest(&self) -> bool {
        false
    }
    /// `state.db_path` (None: ".").
    fn db_path(&self) -> Option<String> {
        None
    }
    /// The folder the desks share (day rules, risk snapshots).
    fn shared_dir(&self) -> Option<std::path::PathBuf> {
        self.db_path().map(|p| misc::day_rules::shared_dir(&p))
    }
}

/// How `AlgoAuto` gets the engine's estimator (default: the trained option_estimator.json).
pub type EstimatorLoader = Box<dyn Fn() -> Result<Arc<dyn StrikePicker>, String> + Send + Sync>;
const NO_RULES: &str = "The older rule book has no rules for ";

/// The pre-open check's line when the index has no playbook: what stands still, and what does not.
pub fn no_rules_text(index: &str, profiles_trade: bool) -> String {
    let rest = if profiles_trade { "The profiles trade by their own models and carry on." } else { "The profiles have no trade model for it either." };
    format!("{NO_RULES}{index}, so it opens nothing. {rest}")
}

/// How `AlgoAuto` gets the playbook (default: the shipped one).
pub type PlaybookLoader = Box<dyn Fn() -> PyResult<Vec<Source>> + Send + Sync>;
/// Quotes from the live chain.
pub type BoxedQuoteFn = Box<dyn Fn(NaiveDate, f64, bool) -> Option<Quote> + Send + Sync>;
/// Option candles from INDstocks.
pub type BoxedOptionBarsFn = Box<dyn Fn(NaiveDate, f64, bool) -> Option<Bars> + Send + Sync>;
/// `_bars`: the minutes, the VIX 5-minute bars, the daily bars and where the minutes came from.
pub type LoopBars = (Option<Bars>, Option<Bars>, Option<Resampled>, BTreeSet<String>);

struct AutoState {
    status: Value,
    /// the profiles' live simulators (algo_live): their status on the Algo page
    live_status: Value,
    last_minute: Option<NaiveDateTime>,
    last_half: Option<NaiveDateTime>,
    reported: Option<NaiveDate>,
    /// the end of the last half hour the paper digest covered
    digested: Option<NaiveDateTime>,
    preopen: Option<Value>,
    preopen_day: Option<NaiveDate>,
    stale_since: Option<Dt>,
    stale_told: Option<NaiveDate>,
    /// whether prices have moved today: the day, the first price seen that day, and whether another one, or a candle
    /// of the day, has been seen since
    moved: Option<(NaiveDate, f64, bool)>,
}

/// The loop on the desk server's beat. Network work (candles, the chain) runs on its own thread.
pub struct AlgoAuto {
    pub cfg: Settings,
    pub clock: Box<dyn Fn() -> Dt + Send + Sync>,
    pub estimator: EstimatorLoader,
    pub playbook: PlaybookLoader,
    pub engine: Mutex<Option<AlgoEngine>>,
    st: Mutex<AutoState>,
    busy: Mutex<()>,
    charts: Mutex<Option<(ChartBars, ChartBars)>>,
    /// `_frame`: the live chain the last quotes came from (the live simulators read it)
    frame: Mutex<Option<Arc<ChainFrame>>>,
    /// the profiles' live simulators (algo_live), made on first use (`_live`)
    live: Mutex<Option<crate::algo_live::LiveSims>>,
    /// `_drows`: the day's 520 days of daily rows and the calendar for `_live_step`, read once a day
    drows: Mutex<Option<LiveRows>>,
    /// what the multi-day model reads from the ranker (the desk sets it; without it that model offers nothing)
    kit: Mutex<Option<Arc<dyn crate::algo_live::RankKit>>>,
}

/// The mark the profile books leave when a step has looked at them on live prices (`dcore::gaps`).
pub const GAP_KEY: &str = "algo";

/// The engine's estimator, clock and holidays.
type EngineParts = (Option<Arc<dyn StrikePicker>>, Option<Arc<dyn TauClock>>, Holidays);
/// `_drows`: (day, daily rows, calendar events).
type LiveRows = (NaiveDate, Arc<Vec<dcore::trained::HistoryBar>>, Arc<Vec<dcore::model::Event>>);

impl AlgoAuto {
    pub fn new(cfg: Settings, clock: Option<Box<dyn Fn() -> Dt + Send + Sync>>) -> Self {
        let c = cfg.clone();
        AlgoAuto {
            clock: clock.unwrap_or_else(|| Box::new(move || now_local(&c))),
            cfg,
            estimator: Box::new(|| OptionEstimator::load().map(|e| Arc::new(e) as Arc<dyn StrikePicker>)),
            playbook: Box::new(load_playbook),
            engine: Mutex::new(None),
            st: Mutex::new(AutoState {
                status: json!({"state": "waiting", "message": "runs on trading days from 09:16"}),
                live_status: json!({"state": "waiting", "message": "runs on trading days from 09:16"}),
                last_minute: None,
                last_half: None,
                reported: None,
                digested: None,
                preopen: None,
                preopen_day: None,
                stale_since: None,
                stale_told: None,
                moved: None,
            }),
            busy: Mutex::new(()),
            charts: Mutex::new(None),
            frame: Mutex::new(None),
            live: Mutex::new(None),
            drows: Mutex::new(None),
            kit: Mutex::new(None),
        }
    }

    /// The ranker helpers the live simulators' multi-day model reads (set before the first step).
    pub fn set_rank_kit(&self, kit: Arc<dyn crate::algo_live::RankKit>) {
        *self.kit.lock() = Some(kit);
    }

    /// `live_status`: what the profile simulators did last.
    pub fn live_status(&self) -> Value {
        self.st.lock().live_status.clone()
    }

    pub fn set_live_status(&self, v: Value) {
        self.st.lock().live_status = v;
    }

    /// `_frame`: the live chain of the last step's quotes.
    pub fn frame(&self) -> Option<Arc<ChainFrame>> {
        self.frame.lock().clone()
    }

    /// `self.live is not None`: whether the profile simulators were made.
    pub fn live_made(&self) -> bool {
        self.live.lock().is_some()
    }

    pub fn status(&self) -> Value {
        self.st.lock().status.clone()
    }

    pub fn set_status(&self, v: Value) {
        self.st.lock().status = v;
    }

    pub fn preopen(&self) -> Option<Value> {
        self.st.lock().preopen.clone()
    }

    /// Whether a job is running (`_busy.locked()`).
    pub fn busy(&self) -> bool {
        self.busy.is_locked()
    }

    fn store_of(state: &dyn AlgoDesk) -> PyResult<&TelemetryStore> {
        state.store().ok_or_else(|| PyErr::new("AttributeError", "'NoneType' object has no attribute 'store'"))
    }

    /// The settings kept in the desk database.
    pub fn settings(&self, conn: &Connection) -> PyResult<Value> {
        settings(conn)
    }

    /// The database is let go of before the engine is asked for: the Algo page holds the engine while it reads the database.
    pub fn save_settings(&self, conn: &Mutex<Connection>, enabled: Option<bool>, limits: Option<&Map<String, Value>>, approve: Option<bool>) -> PyResult<Value> {
        let cur = save_settings(&conn.lock(), enabled, limits, approve)?;
        if let Some(eng) = self.engine.lock().as_mut() {
            eng.limits = limits_from_dict(&cur["limits"])?;
        }
        Ok(cur)
    }

    /// `_engine`: the engine, made on first use (trained estimator, trading clock from the stored days).
    pub fn ensure_engine(&self, state: &dyn AlgoDesk) -> PyResult<()> {
        let store = Self::store_of(state)?;
        let conf = settings(&store.conn())?;
        let mut slot = self.engine.lock();
        if slot.is_none() {
            let est = match (self.estimator)() {
                Ok(e) => Some(e),
                Err(err) => {
                    log::warn!("algo: estimator not loaded ({err}); ATM strikes");
                    None
                }
            };
            let days: Vec<NaiveDate> = store
                .daily_bars(None, None)?
                .iter()
                .map(|r| dcore::clock::parse_date(&r.day).ok_or_else(|| PyErr::value(format!("Invalid isoformat string: '{}'", r.day))))
                .collect::<PyResult<_>>()?;
            let holidays = store.holidays()?;
            let hol: Vec<NaiveDate> = holidays.iter().copied().collect();
            let clock: Arc<dyn TauClock> = Arc::new(TradingClock::with_holidays(&days, &hol));
            *slot = Some(AlgoEngine::new(
                store.shared_conn(),
                &self.cfg,
                Some((self.playbook)()?),
                Some(limits_from_dict(&conf["limits"])?),
                est,
                Some(clock),
                holidays,
            )?);
        }
        Ok(())
    }

    /// Called every beat; starts a job on its own thread when one is due and none is running.
    pub fn tick(self: &Arc<Self>, state: &Arc<dyn AlgoDesk>) -> PyResult<()> {
        let store = match state.store() {
            Some(s) => s,
            None => return Ok(()),
        };
        if self.busy.is_locked() || !state.background() {
            return Ok(());
        }
        let now = localize((self.clock)(), &self.cfg);
        let wall = now.naive_local();
        // Muhurat and other short sessions: open trades are held to their stops and targets twice a minute, on live
        // prices. No step runs, so nothing opens and no time exit falls due.
        let watching = dcore::calendar::watching(&now, &self.cfg);
        if !watching && !is_operating_day(wall.date(), &store.holidays()?) {
            return Ok(());
        }
        let t = wall.time();
        let spawn = |name: &str, job: fn(&AlgoAuto, &Arc<dyn AlgoDesk>, &Dt)| -> PyResult<()> {
            let me = Arc::clone(self);
            let st = Arc::clone(state);
            std::thread::Builder::new()
                .name(name.into())
                .spawn(move || job(&me, &st, &now))
                .map(|_| ())
                .map_err(|e| PyErr::new("RuntimeError", e.to_string()))
        };
        if watching {
            let half = wall.with_second(if wall.second() >= HALF_MINUTE_AT { HALF_MINUTE_AT } else { 0 }).and_then(|w| w.with_nanosecond(0));
            let mut s = self.st.lock();
            if wall.second() < STEP_AFTER_SECONDS || s.last_half == half {
                return Ok(());
            }
            s.last_half = half;
            drop(s);
            return spawn("algo-half", |a, st, now| {
                a.half_check(st, now);
                a.set_live_status(json!({"state": "running", "at": dt_iso_seconds(now), "message": "special session: stops and targets are watched, nothing opens"}));
            });
        }
        {
            let mut s = self.st.lock();
            if preopen_at() <= t && t < hm(9, 16) && s.preopen_day != Some(wall.date()) {
                s.preopen_day = Some(wall.date());
                drop(s);
                return spawn("algo-preopen", |a, st, now| a.run_preopen(st, now));
            }
            if t >= report_at() && s.reported != Some(wall.date()) {
                drop(s);
                return spawn("algo-report", |a, st, now| a.report(&**st, now));
            }
            let half = wall.with_minute(wall.minute() - wall.minute() % 30).and_then(|w| w.with_second(0)).and_then(|w| w.with_nanosecond(0));
            if hm(9, 30) <= t && t <= hm(15, 31) && half.is_some() && s.digested != half && wall.second() >= STEP_AFTER_SECONDS && state.paper_digest() {
                s.digested = half;
                drop(s);
                return spawn("algo-digest", |a, st, now| a.digest(&**st, now));
            }
            let late = t > hm(15, 31) && t < hm(15, 46) && dcore::clock::after_orders(&(now - Duration::minutes(1)), &self.cfg, &Holidays::new());
            if !(late || hm(9, 16) <= t && t <= hm(15, 31)) || wall.second() < STEP_AFTER_SECONDS {
                return Ok(());
            }
            let minute = wall.with_second(0).and_then(|w| w.with_nanosecond(0));
            if late {
                // orders have ended and option prices still move: once a minute the open trades are valued, nothing else
                if s.last_minute == minute {
                    return Ok(());
                }
                s.last_minute = minute;
                drop(s);
                return spawn("algo-value", |a, st, now| a.revalue(st, now));
            }
            if s.last_minute == minute {
                let due = wall.second() >= HALF_MINUTE_AT && s.last_half != minute;
                // `live_made` waits for the books, and whoever has them may want `st`: never ask while holding it
                drop(s);
                if due && self.live_made() {
                    self.st.lock().last_half = minute;
                    return spawn("algo-half", |a, st, now| a.half_check(st, now));
                }
                return Ok(());
            }
            s.last_minute = minute;
        }
        spawn("algo-step", |a, st, now| a.run(st, now))
    }

    /// What would stop today's paper trading: the INDstocks token, the 30 sessions of minutes, the daily bars,
    /// the playbook, disk and memory. Empty when all is well. Loading the bars also warms the cache.
    pub fn checks(&self, state: &Arc<dyn AlgoDesk>, now: &Dt) -> Vec<String> {
        let mut problems = vec![];
        if state.history_feed().is_none() {
            problems.push(
                "the INDstocks token is missing or expired: set today's token in Settings \
                 (without it there are no bars and no trades)"
                    .to_string(),
            );
        } else {
            match self.bars(state, now) {
                Ok((m1, _, daily, _)) => {
                    let sessions = match &m1 {
                        Some(b) if !b.is_empty() => b.day.iter().collect::<BTreeSet<_>>().len(),
                        _ => 0,
                    };
                    if sessions < HISTORY_SESSIONS - 2 {
                        problems.push(format!("only {sessions} of the last {HISTORY_SESSIONS} sessions of {} minutes loaded", dcore::underlyings::active().label));
                    }
                    if daily.as_ref().map(|d| d.c.len() < 250).unwrap_or(true) {
                        problems.push("fewer than 250 daily bars: the daily rules cannot run".into());
                    }
                }
                Err(err) => problems.push(format!("{} minutes not loaded ({err})", dcore::underlyings::active().label)),
            }
        }
        match self.ensure_engine(&**state) {
            Ok(()) => {
                if self.engine.lock().as_ref().map(|e| e.sources.is_empty()).unwrap_or(true) {
                    problems.push(no_rules_text(dcore::underlyings::active().label, ["intraday", "btst", "multiday"].iter().any(|p| crate::algo_live::has_model(p))));
                }
            }
            Err(err) => problems.push(format!("the paper engine did not start ({err})")),
        }
        let base = PathBuf::from(state.db_path().unwrap_or_else(|| ".".into()));
        let resolved = std::fs::canonicalize(&base)
            .unwrap_or_else(|_| std::env::current_dir().map(|d| d.join(&base)).unwrap_or(base));
        let dir = resolved.parent().map(Path::to_path_buf).unwrap_or(resolved);
        if let Some(free) = disk_free(&dir) {
            if free < MIN_FREE_DISK {
                problems.push(format!("only {} MB of disk left", fmt(free as f64 / (1u64 << 20) as f64, ".0f")));
            }
        }
        if let Some(avail) = available_memory_mb() {
            if avail < MIN_FREE_MEMORY_MB {
                problems.push(format!("only {} MB of memory available", fmt(avail, ".0f")));
            }
        }
        problems
    }

    /// `_preopen`: the checks before the first step, told when something is wrong.
    pub fn run_preopen(&self, state: &Arc<dyn AlgoDesk>, now: &Dt) {
        let _busy = self.busy.lock();
        let problems = match Self::store_of(&**state).and_then(|s| settings(&s.conn())) {
            Ok(conf) => {
                if !conf["enabled"].as_bool().unwrap_or(true) {
                    return;
                }
                self.checks(state, now)
            }
            Err(err) => vec![format!("the check itself failed ({err})")],
        };
        self.st.lock().preopen = Some(json!({"at": dt_iso_seconds(now), "ok": problems.is_empty(), "problems": problems}));
        let text = if problems.is_empty() {
            "pre-open check: all well".to_string()
        } else {
            format!("pre-open check: {}", problems.join("; "))
        };
        if self.ensure_engine(&**state).is_ok() {
            if let Some(eng) = self.engine.lock().as_ref() {
                let _ = eng.event(now, "preopen", &text, None);
            }
        }
        if !problems.is_empty() {
            Self::tell(
                &**state,
                &{
                    // an index without a playbook is not a fault: only the older rule book stands still
                    let only_rules = problems.iter().all(|p| p.starts_with(NO_RULES));
                    let head = if only_rules { "Algo pre-open check: the older rule book has no rules here" } else { "Algo paused: pre-open check failed" };
                    let mut c = dcore::tgfmt::Card::new(if only_rules { "ℹ️" } else { "⚠️" }, &dcore::tgfmt::b(head));
                    for p in &problems {
                        c = c.line(format!("• {}", dcore::tgfmt::esc(p)));
                    }
                    if !only_rules {
                        c = c.text("No new paper entries until these are fixed.");
                    }
                    c.foot("Algo paper").html()
                },
                &format!("algo-preopen-{}", date_iso(now.date_naive())),
            );
        }
    }

    /// `_watch_stale`: alert once a day when the session has no fresh Nifty bar for STALE_MINUTES.
    pub fn watch_stale(&self, state: &dyn AlgoDesk, now: &Dt, last_bar: Option<&str>) {
        let wall = now.naive_local();
        if wall.time() < hm(9, 16) || wall.time() > hm(15, 30) {
            return;
        }
        let mut fresh = false;
        if let Some(lb) = last_bar.filter(|s| !s.is_empty()) {
            let head: String = lb.chars().take(16).collect();
            if let Some(last) = dcore::clock::parse_naive(&head) {
                fresh = wall - last <= Duration::minutes(3);
            }
        }
        let mut s = self.st.lock();
        if fresh {
            s.stale_since = None;
            return;
        }
        let since = *s.stale_since.get_or_insert(*now);
        if *now - since >= Duration::minutes(STALE_MINUTES) && s.stale_told != Some(wall.date()) {
            s.stale_told = Some(wall.date());
            drop(s);
            Self::tell(
                state,
                &dcore::tgfmt::Card::new("⚠️", &dcore::tgfmt::b(&format!("Algo paused: no fresh {} bars for {STALE_MINUTES} min", dcore::underlyings::active().label)))
                    .text("Check the INDstocks token or the feed. No new paper entries until bars return.")
                    .foot(&wall.format("%H:%M").to_string())
                    .foot("Algo paper")
                    .html(),
                &format!("algo-stale-{}", date_iso(wall.date())),
            );
        }
    }

    /// Takes note of the index's price at a step (and whether the day has a candle), and says whether prices stand still:
    /// from 09:20 on, no candle of today and the same price as at the day's first look. That is a closed market the
    /// calendar does not know; nothing opens or closes on those prices. One moving price settles it for the day.
    fn standing_still(&self, now: &Dt, todays_bar: bool) -> bool {
        let day = now.naive_local().date();
        let spot = self.frame.lock().as_ref().map(|f| f.spot).filter(|s| s.is_finite());
        let mut s = self.st.lock();
        let (d, first, moved) = s.moved.unwrap_or((day, f64::NAN, false));
        let (first, moved) = if d == day { (first, moved) } else { (f64::NAN, false) };
        let moved = moved || todays_bar || spot.is_some_and(|x| first.is_finite() && x != first);
        s.moved = Some((day, if first.is_finite() { first } else { spot.unwrap_or(f64::NAN) }, moved));
        !moved && spot.is_some() && now.naive_local().time() >= hm(9, 20)
    }

    /// Prices were looked at on `day` and stood still (`standing_still`).
    pub fn frozen_on(&self, day: NaiveDate) -> bool {
        self.st.lock().moved.is_some_and(|(d, first, moved)| d == day && first.is_finite() && !moved)
    }

    /// Finds out whether the profile books have been without prices since their last step, and if so gives the coming
    /// step the minutes it missed (`catch_up`). It waits for the live chain and the broker's history: with no token there
    /// is nothing to look back with yet.
    fn look_back(&self, state: &Arc<dyn AlgoDesk>, now: &Dt) -> PyResult<()> {
        let Some(feed) = state.history_feed() else { return Ok(()) };
        if self.frame().is_none() {
            return Ok(());
        }
        let store = Self::store_of(&**state)?;
        let mut live = self.live(&**state)?;
        if live.gap.is_some() {
            return Ok(()); // gone through already, one of its trades waits for a price
        }
        let (gap, off) = {
            let conn = store.conn();
            let last = dcore::gaps::marked(&conn, GAP_KEY)?;
            let Some(gap) = Gap::since(last, now, &self.cfg, &live.holidays) else { return Ok(()) };
            (gap, dcore::gaps::was_off(&conn, &gap))
        };
        let mut p = Pending { gap, off, minutes: Default::default(), unread: None };
        let wanted = live.contracts_open(now.naive_local().date())?;
        let codes: Vec<(crate::catch_up::Contract, String)> = wanted
            .into_iter()
            .filter_map(|c| {
                let kind = if c.2 { Kind::Upper } else { Kind::Lower };
                Some((c, state.fno_code(c.0, f64::from_bits(c.1), kind).filter(|x| !x.is_empty())?))
            })
            .collect();
        if !codes.is_empty() {
            // a few calls, taking their turn at the broker with everything else on this login
            let list: Vec<String> = codes.iter().map(|x| x.1.clone()).collect();
            match IndstocksHistory::new(&*feed, &self.cfg).minutes(&list, &gap.days(&live.holidays)) {
                Ok(mut got) => p.minutes = codes.into_iter().filter_map(|(c, code)| Some((c, got.swap_remove(&code)?))).collect(),
                Err(e) => p.unread = Some(format!("their minutes were not read: {e}")),
            }
        }
        live.gap = Some(p);
        Ok(())
    }

    /// The one replay of the minutes some open trades had no price (`unseen`), when it is asked for. True while the books
    /// have to wait for it: the broker's minutes have not come yet.
    fn waits_for_replay(&self, state: &Arc<dyn AlgoDesk>, now: &Dt) -> bool {
        let run = || -> PyResult<bool> {
            if self.frame().is_none() || !crate::unseen::due(&**state)? {
                return Ok(false);
            }
            let live = self.live(&**state)?;
            if let Err(err) = crate::unseen::run(&**state, &live, now) {
                let last = crate::unseen::give_up(&live)?;
                log::error!("algo: the unseen minutes were not gone through{}: {}", if last { ", and are left" } else { ", again in a minute" }, err.described());
                if !last {
                    return Ok(true);
                }
            }
            drop(live);
            dcore::gaps::mark(&Self::store_of(&**state)?.conn(), crate::unseen::DONE, now.timestamp())?;
            Ok(false)
        };
        run().unwrap_or_else(|err| {
            log::error!("algo: the unseen minutes: {}", err.described());
            false
        })
    }

    /// Leaves the mark that the books have been looked at on live prices, and saves what a catch-up found.
    fn looked(&self, state: &dyn AlgoDesk, live: &mut crate::algo_live::LiveSims, now: &Dt) -> PyResult<bool> {
        if live.gap.is_some() || self.frame().is_none() || state.history_feed().is_none() {
            return Ok(false);
        }
        let store = Self::store_of(state)?;
        let conn = store.conn();
        let caught = live.caught.take();
        if let Some(r) = &caught {
            dcore::gaps::save(&conn, r)?;
        }
        dcore::gaps::mark(&conn, GAP_KEY, now.timestamp())?;
        Ok(caught.is_some())
    }

    /// `_quote_fn`: quotes from the live chain, and its expiries (no chain: no quotes, no expiries).
    pub fn quote_fn(&self, state: &dyn AlgoDesk) -> (BoxedQuoteFn, Option<Vec<NaiveDate>>) {
        let frame = match state.live_frame() {
            Ok(f) => f.map(Arc::new),
            Err(err) => {
                log::info!("algo: no live chain ({err})");
                None
            }
        };
        *self.frame.lock() = frame.clone();
        let frame = match frame {
            Some(f) => f,
            None => return (Box::new(|_, _, _| None), None),
        };
        let mut book: HashMap<(NaiveDate, u64, bool), Quote> = HashMap::new();
        for r in &frame.rows {
            let mid = r.mid();
            if !mid.is_finite() || mid <= 0.0 {
                continue;
            }
            book.insert((r.expiry, (r.strike + 0.0).to_bits(), r.kind == Kind::Upper), Quote { mid, bid: r.bid, ask: r.ask });
        }
        let expiries = frame.expiries();
        (Box::new(move |e, k, c| book.get(&(e, (k + 0.0).to_bits(), c)).copied()), Some(expiries))
    }

    /// Prices for the open trades whose options are not in the chain the models read. That chain is a fixed number of
    /// strikes around the index, and a trade held for days can be left outside it: it must still see its stop, its target
    /// and its last day.
    pub fn hold(&self, state: &dyn AlgoDesk, now: &Dt, quote: QuoteFn<'_>) -> PyResult<()> {
        let today = localize(*now, &self.cfg).date_naive();
        self.ensure_engine(state)?;
        let mut want = vec![];
        // no chain at all: no price of any kind, as before
        if self.frame().is_some() {
            want = self.live(state)?.contracts_open(today)?;
            if let Some(e) = self.engine.lock().as_ref() {
                want.extend(e.contracts_open(today)?);
            }
            want.sort();
            want.dedup();
            want.retain(|c| quote(c.0, f64::from_bits(c.1), c.2).is_none_or(|q| !q.mid.is_finite()));
        }
        let got = if want.is_empty() { HashMap::new() } else { state.held_quotes(&want) };
        for c in want.iter().filter(|c| !got.contains_key(c)) {
            log::warn!("algo: no price for an open trade's option, {} {} {}: its stop and target wait", date_iso(c.0), f64::from_bits(c.1), if c.2 { "CE" } else { "PE" });
        }
        if let Some(e) = self.engine.lock().as_mut() {
            e.held = got.clone();
        }
        self.live(state)?.held = got;
        Ok(())
    }

    /// The lot of every expiry new trades can be on, by the exchange's contract list: it changes from one expiry to the
    /// next (Sensex 20 until 31 Dec 2026, 25 after). What was read before stays while the broker is away.
    pub fn know_lots(&self, state: &dyn AlgoDesk, expiries: Option<&[NaiveDate]>) -> PyResult<()> {
        self.ensure_engine(state)?;
        let mut all: BTreeSet<NaiveDate> = expiries.unwrap_or_default().iter().copied().collect();
        all.extend(self.frame().iter().flat_map(|f| f.expiries()));
        let read: Vec<(NaiveDate, i64)> = all.iter().filter_map(|e| Some((*e, state.lot_of(*e).filter(|l| *l > 0)?))).collect();
        let lots = {
            let mut live = self.live(state)?;
            let mut lots = live.lots.clone();
            lots.extend(read);
            if live.lots != lots {
                let said: Vec<String> = all.iter().map(|e| format!("{} {}", date_iso(*e), lots.get(e).map_or(format!("not in the contract list, {} used", lot_size()), i64::to_string))).collect();
                log::info!("algo: units in a lot by expiry: {}", said.join(", "));
                live.lots = lots.clone();
            }
            lots
        };
        if let Some(e) = self.engine.lock().as_mut() {
            e.lots = lots;
        }
        Ok(())
    }

    /// `_option_bars_fn`: today's 1-minute candles of a contract from INDstocks (for the premium stop), or None
    /// without a token.
    pub fn option_bars_fn(&self, state: &Arc<dyn AlgoDesk>, now: &Dt) -> Option<BoxedOptionBarsFn> {
        let feed = state.history_feed()?;
        if !state.has_fno_contracts() {
            return None;
        }
        let st = Arc::clone(state);
        let cfg = self.cfg.clone();
        let day = now.date_naive();
        Some(Box::new(move |expiry, strike, is_call| {
            let code = st.fno_code(expiry, strike, if is_call { Kind::Upper } else { Kind::Lower }).filter(|c| !c.is_empty())?;
            let hist = IndstocksHistory::new(&*feed, &cfg);
            let got = match hist.candles(std::slice::from_ref(&code), day, 1) {
                Ok(g) => g.get(&code).cloned().unwrap_or_default(),
                Err(err) => {
                    log::info!("algo: option candles for {code} not fetched: {err}");
                    return None;
                }
            };
            let rows: Vec<CandleRow> = got
                .iter()
                .filter(|c| c.get("ts").map(|v| !v.is_null()).unwrap_or(false) && c.get("c").map(truthy).unwrap_or(false))
                .map(|c| {
                    let g = |k: &str| c.get(k).and_then(py_float);
                    (store::chart_data::py_int(&c["ts"]).unwrap_or(0), g("o"), g("h"), g("l"), g("c"))
                })
                .collect();
            bars_from(&rows)
        }))
    }

    /// `_events`: high- and medium-importance calendar events from yesterday to ten days ahead, at market time.
    pub fn events(&self, state: &dyn AlgoDesk, now: &Dt) -> Vec<EventTime> {
        let store = match state.store() {
            Some(s) => s,
            None => return vec![],
        };
        let day = now.naive_local().date();
        let evs = match store.events_between(day - Duration::days(1), day + Duration::days(10), None) {
            Ok(e) => e,
            Err(err) => {
                log::info!("algo: events not read ({err})");
                return vec![];
            }
        };
        evs.iter()
            .filter(|e| e.importance >= 2)
            .map(|e| EventTime::new(e.day.and_time(e.at.unwrap_or(self.cfg.market_open)), &e.title, e.importance))
            .collect()
    }

    /// `_bars`: the minutes, the VIX 5-minute bars, the daily bars (today's session joined) and where the
    /// minutes came from.
    pub fn bars(&self, state: &Arc<dyn AlgoDesk>, now: &Dt) -> PyResult<LoopBars> {
        let store = Self::store_of(&**state)?;
        let mut charts = self.charts.lock();
        if charts.is_none() {
            let holidays = store.holidays()?;
            let getter = |st: Arc<dyn AlgoDesk>| -> FeedGetter { Box::new(move || st.history_feed()) };
            let nifty = ChartBars::nifty(store.shared_conn(), getter(Arc::clone(state)), &self.cfg, holidays.clone())?;
            let vix = ChartBars::new(store.shared_conn(), getter(Arc::clone(state)), &self.cfg, holidays, "VIX5", VIX_CODE, 5)?;
            *charts = Some((nifty, vix));
        }
        let (nifty, vix) = charts.as_ref().expect("charts made above");
        let (rows, sources) = nifty.series(HISTORY_SESSIONS, Some(now))?;
        let (vrows, _) = vix.series(HISTORY_SESSIONS, Some(now))?;
        drop(charts);
        let day = now.naive_local().date();
        let drows = store.daily_bars(Some(day - Duration::days(DAILY_DAYS)), Some(day - Duration::days(1)))?;
        let tup = |b: &store::chart_data::Bar| -> CandleRow { (b.ts, b.o, b.h, b.l, b.c) };
        let m1 = bars_from(&rows.iter().map(tup).collect::<Vec<_>>());
        let vx = if vrows.is_empty() { None } else { bars_from(&vrows.iter().map(tup).collect::<Vec<_>>()) };
        let mut daily = None;
        if !drows.is_empty() {
            let days: Vec<NaiveDate> = drows
                .iter()
                .map(|r| dcore::clock::parse_date(&r.day).ok_or_else(|| PyErr::value(format!("Invalid isoformat string: '{}'", r.day))))
                .collect::<PyResult<_>>()?;
            let col = |g: fn(&store::telemetry::DailyBar) -> Option<f64>| drows.iter().map(|r| g(r).unwrap_or(f64::NAN)).collect::<Vec<f64>>();
            let mut d = misc::npcore::daily_bars(&days, col(|r| r.open), col(|r| r.high), col(|r| r.low), col(|r| r.close));
            if let Some(m) = m1.as_ref().filter(|m| !m.is_empty()) {
                d = join_today(&d, m);
            }
            daily = Some(d);
        }
        Ok((m1, vx, daily, sources))
    }

    /// `_run`: one step of the engine with the live bars and chain; a failure is told.
    pub fn run(&self, state: &Arc<dyn AlgoDesk>, now: &Dt) {
        let _busy = self.busy.lock();
        if let Err(err) = self.run_inner(state, now) {
            self.set_status(json!({"state": "error", "at": dt_iso_seconds(now), "message": err.described()}));
            log::error!("algo step failed: {err}");
            Self::tell(
                &**state,
                &dcore::tgfmt::Card::new("⚠️", &dcore::tgfmt::b("Algo step failed: no new entries"))
                    .text(&err.described())
                    .text("It retries every minute.")
                    .foot(&now.format("%H:%M").to_string())
                    .foot("Algo paper")
                    .html(),
                &format!("algo-fail-{}", now.format("%Y%m%d%H")),
            );
        }
    }

    fn run_inner(&self, state: &Arc<dyn AlgoDesk>, now: &Dt) -> PyResult<()> {
        let store = Self::store_of(&**state)?;
        let conf = settings(&store.conn())?;
        let enabled = conf["enabled"].as_bool().unwrap_or(true);
        self.ensure_engine(&**state)?;
        let (m1, vx, daily, sources) = self.bars(state, now)?;
        let m1 = match m1.filter(|b| !b.is_empty()) {
            Some(m) => m,
            None => {
                let status = json!({"state": "no data", "at": dt_iso_seconds(now),
                    "message": format!("no {} minute bars: the INDstocks token is needed (Settings)", dcore::underlyings::active().spoken())});
                self.set_live_status(status.clone());
                self.set_status(status);
                self.watch_stale(&**state, now, None);
                return Ok(());
            }
        };
        let (quote, expiries) = self.quote_fn(&**state);
        if self.standing_still(now, m1.day.last() == Some(&misc::npcore::to_days(now.naive_local().date()))) {
            let status = json!({"state": "waiting", "at": dt_iso_seconds(now), "message": "prices have not moved since the last session: nothing opens or closes"});
            self.set_live_status(status.clone());
            self.set_status(status);
            return Ok(());
        }
        self.hold(&**state, now, &*quote)?;
        self.know_lots(&**state, expiries.as_deref())?;
        if let Err(err) = self.look_back(state, now) {
            log::error!("algo: the time without prices was not gone through: {}", err.described());
        }
        if self.waits_for_replay(state, now) {
            self.set_live_status(json!({"state": "waiting", "at": dt_iso_seconds(now), "message": "going through the minutes some open trades had no price"}));
            return Ok(());
        }
        // every day, whether or not the loop is on
        self.live_step(&**state, now, &m1, vx.as_ref(), daily.as_ref(), &*quote, expiries.as_deref());
        if !enabled {
            let open = match self.engine.lock().as_ref() {
                Some(e) => e.rows("status = 'open'", &[])?.len(),
                None => 0,
            };
            if open == 0 {
                self.set_status(json!({"state": "off", "message": "switched off on the Algo page"}));
                return Ok(());
            }
        }
        let ob = self.option_bars_fn(state, now);
        let events = self.events(&**state, now);
        let out = {
            let mut slot = self.engine.lock();
            let eng = slot.as_mut().ok_or_else(|| PyErr::new("RuntimeError", "no engine"))?;
            let obf: Option<OptionBarsFn> = ob.as_ref().map(|f| &**f as OptionBarsFn);
            eng.step(now, &m1, vx.as_ref(), daily.as_ref(), &*quote, expiries.as_deref(), obf, &events, enabled)?
        };
        let bars_text = sources.iter().cloned().collect::<Vec<_>>().join(", ");
        let message = match &out.skipped {
            Some(s) if !s.is_empty() => s.clone(),
            _ if enabled => String::new(),
            _ => "switched off: open trades run to their exits".into(),
        };
        self.set_status(json!({
            "state": if enabled { "running" } else { "off" }, "at": dt_iso_seconds(now),
            "bars": if bars_text.is_empty() { "stored".to_string() } else { bars_text },
            "last_bar": out.decision_bar, "message": message,
        }));
        self.watch_stale(&**state, now, out.decision_bar.as_deref());
        for row in &out.opened {
            if ri0(row, "shadow") == 0 {
                Self::tell(&**state, &entry_text(row), &format!("algo-open-{}", ri0(row, "id")));
            }
        }
        for row in &out.closed {
            if ri0(row, "shadow") == 0 {
                Self::tell(&**state, &exit_text(row), &format!("algo-close-{}", ri0(row, "id")));
            }
        }
        Ok(())
    }

    // ---- the profiles' live simulators (paper; trades are taken directly, nothing to approve)

    /// `_live`: the profile simulators, made on first use (with the engine's holidays).
    fn live<'a>(&'a self, state: &dyn AlgoDesk) -> PyResult<parking_lot::MappedMutexGuard<'a, crate::algo_live::LiveSims>> {
        let mut slot = self.live.lock();
        if slot.is_none() {
            self.ensure_engine(state)?;
            let holidays = self.engine.lock().as_ref().map(|e| e.holidays.clone()).unwrap_or_default();
            let store = Self::store_of(state)?;
            let mut live = crate::algo_live::LiveSims::new(store.shared_conn(), &self.cfg, holidays, self.kit.lock().clone())?;
            live.shared_dir = state.shared_dir();
            *slot = Some(live);
        }
        Ok(parking_lot::MutexGuard::map(slot, |s| s.as_mut().expect("made above")))
    }

    /// The engine's estimator, clock and holidays.
    fn engine_parts(&self) -> EngineParts {
        match self.engine.lock().as_ref() {
            Some(e) => (e.est.clone(), e.clock.clone(), e.holidays.clone()),
            None => (None, None, Holidays::default()),
        }
    }

    /// `_live_step`: one minute of the profile simulators, every day whether or not the loop is on.
    #[allow(clippy::too_many_arguments)]
    pub fn live_step(
        &self,
        state: &dyn AlgoDesk,
        now: &Dt,
        m1: &Bars,
        vx: Option<&Bars>,
        daily: Option<&Resampled>,
        quote: QuoteFn<'_>,
        expiries: Option<&[NaiveDate]>,
    ) {
        let status = match self.live_step_inner(state, now, m1, vx, daily, quote, expiries) {
            Ok(skipped) => {
                let message = skipped.unwrap_or_else(|| {
                    if self.frame().is_some() { String::new() } else { "no live option chain this minute: no entries".into() }
                });
                json!({"state": "running", "at": dt_iso_seconds(now), "message": message})
            }
            Err(err) => {
                log::error!("live simulators step failed: {}", err.described());
                json!({"state": "error", "at": dt_iso_seconds(now), "message": err.described()})
            }
        };
        self.set_live_status(status);
    }

    #[allow(clippy::too_many_arguments)]
    fn live_step_inner(
        &self,
        state: &dyn AlgoDesk,
        now: &Dt,
        m1: &Bars,
        vx: Option<&Bars>,
        daily: Option<&Resampled>,
        quote: QuoteFn<'_>,
        expiries: Option<&[NaiveDate]>,
    ) -> PyResult<Option<String>> {
        let store = Self::store_of(state)?;
        let today = now.naive_local().date();
        let rows = {
            let mut slot = self.drows.lock();
            match slot.as_ref() {
                Some(r) if r.0 == today => r.clone(),
                _ => {
                    let drows: Vec<dcore::trained::HistoryBar> = store
                        .daily_bars(Some(today - Duration::days(520)), Some(today - Duration::days(1)))?
                        .into_iter()
                        .map(|b| dcore::trained::HistoryBar {
                            day: b.day,
                            open: b.open.unwrap_or(f64::NAN),
                            high: b.high.unwrap_or(f64::NAN),
                            low: b.low.unwrap_or(f64::NAN),
                            close: b.close.unwrap_or(f64::NAN),
                            vix_close: b.vix_close,
                            source: b.source.unwrap_or_default(),
                        })
                        .collect();
                    let cal = store.events_between(today - Duration::days(7), today + Duration::days(40), None)?;
                    let got: LiveRows = (today, Arc::new(drows), Arc::new(cal));
                    *slot = Some(got.clone());
                    got
                }
            }
        };
        self.ensure_engine(state)?;
        let (est, clock, holidays) = self.engine_parts();
        let events = self.events(state, now);
        let mut live = self.live(state)?;
        let out = crate::algo_live::live_step(
            &mut live,
            now,
            m1,
            vx,
            daily,
            self.frame(),
            quote,
            expiries,
            est.as_deref(),
            clock.as_deref(),
            &rows.1,
            &events,
            &rows.2,
            &holidays,
            &self.cfg,
        )?;
        // the books are done with this minute: the trade manager writes down what it would do, and does it on Profile 6
        crate::master_watch::after_step(&live, now, m1, vx, &rows.1, clock.as_deref(), &holidays, state.shared_dir());
        // what closed in a catch-up is told in its one summary, not trade by trade
        self.looked(state, &mut live, now)?;
        if let Some(t) = profile_entries_text(&live, &out.opened) {
            Self::tell(state, &t, &format!("live-open-{}", out.opened.iter().map(|r| ri0(r, "id").to_string()).collect::<Vec<_>>().join("-")));
        }
        if let Some(t) = profile_exits_text(&live, &out.closed) {
            Self::tell(state, &t, &format!("live-close-{}", out.closed.iter().map(|r| ri0(r, "id").to_string()).collect::<Vec<_>>().join("-")));
        }
        Ok(out.skipped.filter(|s| !s.is_empty()))
    }

    /// `_half_check`: open trades of the profile simulators against the live Nifty price and chain, halfway
    /// through the minute (skipped while the minute's step runs: it checks them itself).
    pub fn half_check(&self, state: &Arc<dyn AlgoDesk>, now: &Dt) {
        let Some(_busy) = self.busy.try_lock() else { return };
        let (quote, _) = self.quote_fn(&**state);
        let Some(frame) = self.frame() else { return };
        if self.standing_still(now, false) {
            return;
        }
        let got = (|| -> PyResult<()> {
            self.ensure_engine(&**state)?;
            if crate::unseen::due(&**state)? {
                return Ok(()); // the minute's step goes through them first
            }
            self.hold(&**state, now, &*quote)?;
            let (est, clock, holidays) = self.engine_parts();
            let live = self.live(&**state)?;
            let spot = frame.spot;
            let closed = crate::algo_live::exit_check(&live, now, spot, Some(frame), &*quote, est.as_deref(), clock.as_deref(), &holidays, &self.cfg)?;
            if let Some(t) = profile_exits_text(&live, &closed) {
                Self::tell(&**state, &t, &format!("live-close-{}", closed.iter().map(|r| ri0(r, "id").to_string()).collect::<Vec<_>>().join("-")));
            }
            Ok(())
        })();
        if let Err(err) = got {
            log::error!("live simulators half-minute check failed: {}", err.described());
        }
    }

    /// After the last order of the day: what the open trades are worth on the live chain ([`LiveSims::revalue`]).
    ///
    /// [`LiveSims::revalue`]: crate::algo_live::LiveSims::revalue
    pub fn revalue(&self, state: &Arc<dyn AlgoDesk>, now: &Dt) {
        let Some(_busy) = self.busy.try_lock() else { return };
        let (quote, _) = self.quote_fn(&**state);
        let Some(frame) = self.frame() else { return };
        if self.standing_still(now, false) {
            return;
        }
        let got = (|| -> PyResult<()> {
            self.ensure_engine(&**state)?;
            let today = localize(*now, &self.cfg).date_naive();
            self.hold(&**state, now, &*quote)?;
            if let Some(e) = self.engine.lock().as_ref() {
                e.revalue(today, &*quote)?;
            }
            let (est, clock, holidays) = self.engine_parts();
            let ctx = crate::algo_live::Ctx::new(localize(*now, &self.cfg), None, None, 0, frame.spot, &*quote, None, Some(frame.clone()), est.as_deref(), clock.as_deref(), None, &[], &[], &holidays, &self.cfg, &[]);
            self.live(&**state)?.revalue(&ctx)?;
            Ok(())
        })();
        if let Err(err) = got {
            log::error!("algo: valuing the open trades after the close failed: {}", err.described());
        }
    }

    /// `live_view`: the profile simulators on the Algo page (the desk's view puts it under "live").
    /// Greeks and margin of each profile book's open trades (`LiveSims::risk_books`), for the risk view across desks.
    pub fn live_risk_books(&self, state: &dyn AlgoDesk, now: &Dt, spot: f64, frame: Option<&ChainFrame>, vix: f64) -> PyResult<Vec<misc::portfolio_risk::BookRisk>> {
        self.live(state)?.risk_books(now, spot, frame, vix)
    }

    /// The algo's own book and every profile book added up. Shadow trades are not traded, so they do not count.
    pub fn fno_totals(&self, state: &dyn AlgoDesk, today: NaiveDate) -> PyResult<misc::portfolio_risk::FnoTotals> {
        self.ensure_engine(state)?;
        let rows = {
            // released before `live()`, which may lock the engine itself
            let slot = self.engine.lock();
            slot.as_ref().ok_or_else(|| PyErr::new("RuntimeError", "no engine"))?.rows("shadow = 0", &[])?
        };
        let lo = utc_of_minute(to_days(today) * 1440);
        let mut t = self.live(state)?.fno_totals(today)?;
        for r in &rows {
            if rs(r, "status") == "open" {
                t.open += 1;
                t.open_pnl += row_view(r)["open_pnl"].as_f64().unwrap_or(0.0);
            } else if rs(r, "status") == "closed" {
                t.close(rf0(r, "net"), (lo..lo + 86400).contains(&ri(r, "exit_ts").unwrap_or(0)));
            }
        }
        Ok(t)
    }

    /// Each profile book's P and L today and this month, as the day rules count it: (book id, name, P and L).
    pub fn live_book_pnls(&self, state: &dyn AlgoDesk, today: NaiveDate) -> PyResult<Vec<(String, String, misc::day_rules::BookPnl)>> {
        let live = self.live(state)?;
        let mut out = vec![];
        // Profiles 1 to 5 are not held to the day rules (algo_live::day_rules_apply), so they are not listed
        for s in live.sims.iter().filter(|s| crate::algo_live::day_rules_apply(s.profile)) {
            out.push((s.id.clone(), s.name.clone(), live.book_pnl(&s.id, today)?));
        }
        Ok(out)
    }

    pub fn live_view(&self, state: &dyn AlgoDesk) -> PyResult<Value> {
        let today = (self.clock)().with_timezone(&dcore::clock::market_zone(&self.cfg)).date_naive();
        let live = self.live(state)?;
        let mut view = live.view(today)?;
        crate::algo_live::mark_gaps(&mut view, &live.sims, dcore::underlyings::active(), &crate::algo_live::has_model);
        drop(live); // the status has a lock of its own: never both at once
        view["status"] = self.live_status();
        Ok(view)
    }

    /// `_live_report_lines`: the profile simulators' lines of the day's report ([] when they cannot be read).
    pub fn live_report_lines(&self, state: &dyn AlgoDesk, now: &Dt) -> Vec<String> {
        let view = match self.live(state).and_then(|l| l.view(now.naive_local().date())) {
            Ok(v) => v,
            Err(err) => {
                log::error!("live simulators report failed: {}", err.described());
                return vec![];
            }
        };
        let lo = dcore::clock::combine(now.naive_local().date(), NaiveTime::MIN, &self.cfg).timestamp();
        let mut lines = vec!["Profile simulators (paper):".to_string()];
        let int = |v: &Value| v.as_i64().unwrap_or(0);
        for s in view["sims"].as_array().into_iter().flatten() {
            let opened = ["closed", "positions"]
                .iter()
                .flat_map(|k| s[*k].as_array().into_iter().flatten())
                .filter(|r| r["entry_ts"].as_i64().unwrap_or(0) >= lo)
                .count();
            lines.push(format!(
                "{}: {opened} opened today, today Rs {}, open {} (Rs {}), total Rs {}",
                s["name"].as_str().unwrap_or(""),
                crate::util::fmt(int(&s["today"]) as f64, "+,.0f"),
                int(&s["open"]),
                crate::util::fmt(int(&s["open_pnl"]) as f64, "+,.0f"),
                crate::util::fmt(int(&s["net"]) as f64, "+,.0f"),
            ));
        }
        lines
    }

    /// `_live(state).report(sim_id, events)`: one profile book's full report (GET /data/algo/report), today
    /// from the loop's clock.
    pub fn live_report(&self, state: &dyn AlgoDesk, sim_id: &str, events: &Map<String, Value>) -> PyResult<Value> {
        let today = (self.clock)().with_timezone(&dcore::clock::market_zone(&self.cfg)).date_naive();
        let live = self.live(state)?;
        let mut rep = live.report(sim_id, events, today)?;
        let gap = live.sims.iter().find(|s| s.id == sim_id).and_then(|s| crate::algo_live::model_gap(s, dcore::underlyings::active().label, &crate::algo_live::has_model));
        rep["no_model"] = gap.filter(|g| g.0).map(|g| json!(g.1)).unwrap_or(Value::Null);
        Ok(rep)
    }

    /// `_report`: the day's report after the close.
    pub fn report(&self, state: &dyn AlgoDesk, now: &Dt) {
        let _busy = match self.busy.try_lock() {
            Some(g) => g,
            None => return,
        };
        let today = now.naive_local().date();
        {
            let mut s = self.st.lock();
            if s.reported == Some(today) {
                return;
            }
            s.reported = Some(today);
        }
        if !state.sends_day_report() {
            return;
        }
        let made = (|| -> PyResult<String> {
            self.ensure_engine(state)?;
            // Release the engine before the live simulators: `live()` may build them and lock the engine
            // itself (parking_lot mutexes are not re-entrant), which froze the desk on the first report after
            // a restart.
            let summary = {
                let slot = self.engine.lock();
                let eng = slot.as_ref().ok_or_else(|| PyErr::new("RuntimeError", "no engine"))?;
                eng.day_summary(today)?
            };
            let live = match self.live(state).and_then(|l| l.view(today)) {
                Ok(v) => v,
                Err(err) => json!({"error": err.described()}),
            };
            let lo = dcore::clock::combine(today, NaiveTime::MIN, &self.cfg).timestamp();
            let mut days = vec![IndexDay::from_view(dcore::underlyings::active().label, &summary, &live, lo)];
            for (label, got) in state.other_indices_algo() {
                days.push(match got {
                    Ok(v) => IndexDay::from_view(&label, &v["today"], &v["live"], lo),
                    Err(e) => IndexDay::missing(&label, &e),
                });
            }
            Ok(day_report_text(&days, &now.format("%a %d %b").to_string()))
        })();
        match made {
            Ok(text) => Self::tell(state, &text, &format!("algo-report-{}", date_iso(today))),
            Err(err) => log::error!("algo report failed: {err}"),
        }
    }

    /// The half-hourly paper digest: the half hour that just ended, on every index.
    pub fn digest(&self, state: &dyn AlgoDesk, now: &Dt) {
        let wall = now.naive_local();
        let Some(hi) = wall.with_minute(wall.minute() - wall.minute() % 30).and_then(|w| w.with_second(0)).and_then(|w| w.with_nanosecond(0)) else {
            return;
        };
        let lo = hi - Duration::minutes(30);
        let epoch = |w: NaiveDateTime| dcore::clock::combine(w.date(), w.time(), &self.cfg).timestamp();
        let mine = match self.view(state) {
            Ok(mut v) => {
                v["live"] = self.live_view(state).unwrap_or(Value::Null);
                v
            }
            Err(err) => {
                log::error!("paper digest: own view failed: {err}");
                Value::Null
            }
        };
        let mut parts = vec![(dcore::underlyings::active().label.to_string(), mine)];
        for (label, got) in state.other_indices_algo() {
            match got {
                Ok(v) => parts.push((label, v)),
                Err(e) => log::warn!("paper digest: {label} not read ({e})"),
            }
        }
        let window = format!("{}–{}", lo.format("%H:%M"), hi.format("%H:%M"));
        if let Some(text) = digest_text(&parts, epoch(lo), epoch(hi), &window) {
            Self::tell(state, &text, &format!("algo-digest-{}", hi.format("%Y%m%d%H%M")));
        }
    }

    fn tell(state: &dyn AlgoDesk, text: &str, key: &str) {
        if let Err(err) = state.notify("algo", text, key) {
            log::error!("algo notification failed: {err}");
        }
    }

    /// What the Algo page shows.
    pub fn view(&self, state: &dyn AlgoDesk) -> PyResult<Value> {
        let store = Self::store_of(state)?;
        let conf = settings(&store.conn())?;
        self.ensure_engine(state)?;
        let now = localize((self.clock)(), &self.cfg);
        let slot = self.engine.lock();
        let eng = slot.as_ref().ok_or_else(|| PyErr::new("RuntimeError", "no engine"))?;
        let open_rows = eng.rows("status = 'open'", &[])?;
        let mut closed = eng.rows("status = 'closed' AND exit_ts >= ?", &[json!(now.timestamp() - 30 * 86400)])?;
        let book = eng.book(&now)?;
        let today = eng.day_summary(now.date_naive())?;
        let events: Vec<Value> = {
            let conn = store.conn();
            let mut st = conn.prepare("SELECT ts, kind, source, text FROM algo_events ORDER BY ts DESC LIMIT 40")?;
            let names: Vec<String> = ["ts", "kind", "source", "text"].iter().map(|s| s.to_string()).collect();
            let rows = st.query_map([], |r| row_map(r, &names))?;
            rows.map(|r| r.map(Value::Object)).collect::<rusqlite::Result<_>>()?
        };
        let lim = &eng.limits;
        closed.sort_by_key(|r| -ri0(r, "exit_ts"));
        let background = state.background();
        let enabled = conf["enabled"].as_bool().unwrap_or(true);
        let mut status = match self.status() {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        status.insert("enabled".into(), json!(enabled && background));
        status.insert("switched_on".into(), json!(enabled));
        status.insert("server".into(), json!(background));
        let decisions: Vec<Value> = eng.decisions.iter().rev().take(40).cloned().collect();
        Ok(json!({
            "preopen": self.preopen(),
            "status": status,
            "settings": conf, "limits_note": LIMITS_NOTE,
            "book": {"equity": py_round_int(book.equity()), "today_net": py_round_int(book.pnl_since(now.date_naive())),
                     "daily_limit": py_round_int(lim.max_daily_loss * lim.capital),
                     "intraday_used": book.opened_today.get("intraday").copied().unwrap_or(0),
                     "intraday_max": lim.max_intraday_trades,
                     "btst_used": book.opened_today.get("overnight").copied().unwrap_or(0), "btst_max": lim.max_btst_trades},
            "today": today, "open": open_rows.iter().map(row_view).collect::<Vec<_>>(),
            "closed": closed.iter().take(60).map(row_view).collect::<Vec<_>>(),
            "decisions": decisions,
            "events": events,
            "scoreboard": eng.scoreboard()?,
            "playbook": {"sources": eng.sources.len(), "passed": eng.sources.iter().filter(|s| s.passed).count()},
        }))
    }
}

/// The day's report text from `day_summary` (`_report`'s lines).
pub fn report_text(s: &Value, now: &Dt) -> String {
    let (b, sh) = (&s["book"], &s["shadow"]);
    let n = |v: &Value| v.as_i64().unwrap_or(0);
    let mut lines = vec![
        format!("Algo paper report {}", now.format("%d %b")),
        if n(&b["trades"]) != 0 {
            format!("Book: {} trade(s), net Rs {}", n(&b["trades"]), fmt_thousands(n(&b["net"]), false))
        } else {
            "Book: no trade today (nothing qualified)".to_string()
        },
        format!("Shadow: {} trade(s), net Rs {}", n(&sh["trades"]), fmt_thousands(n(&sh["net"]), false)),
    ];
    if let Some(Value::Object(m)) = sh.get("by_source") {
        if !m.is_empty() {
            lines.push(m.iter().map(|(k, v)| format!("{k} {}", fmt_thousands(n(v), true))).collect::<Vec<_>>().join(", "));
        }
    }
    if n(&s["open"]) != 0 {
        lines.push(format!("{} book position(s) held overnight", n(&s["open"])));
    }
    lines.join("\n")
}
