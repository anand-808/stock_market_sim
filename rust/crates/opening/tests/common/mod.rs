//! Shared test inputs and fakes: rust/golden/data/opening.json holds the frames, minute bars and other inputs that
//! other modules make in Python (stored by python/golden/gen_opening.py), and what the Python code made of them.
#![allow(dead_code)]

use chrono::{Duration, NaiveDate, NaiveDateTime, NaiveTime};
use dcore::charges::{Charges, Slippage};
use dcore::clock::{combine, localize_naive, parse_dt, Dt, Holidays};
use dcore::config::Settings;
use dcore::model::{ChainFrame, ChainRow};
use misc::algo_risk::{EventTime, RiskLimits};
use misc::npcore::{from_minutes, Bars};
use once_cell::sync::Lazy;
use opening::algo_auto::{parse_hm, AlgoEngine, Quote, Source};
use opening::option_estimator::{StrikePicker, TauClock};
use parking_lot::Mutex;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

pub static DATA: Lazy<Value> = Lazy::new(|| {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../golden/data/opening.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("run python/golden/gen_opening.py")).unwrap()
});

pub fn inputs() -> &'static Value {
    &DATA["inputs"]
}

pub fn golden() -> &'static Value {
    &DATA["golden"]
}

pub fn cfg() -> Settings {
    Settings::default()
}

pub fn f(v: &Value) -> f64 {
    v.as_f64().unwrap_or(f64::NAN)
}

pub fn fl(v: &Value) -> Vec<f64> {
    v.as_array().unwrap().iter().map(f).collect()
}

pub fn il(v: &Value) -> Vec<i64> {
    v.as_array().unwrap().iter().map(|x| x.as_i64().unwrap()).collect()
}

pub fn s(v: &Value) -> &str {
    v.as_str().unwrap()
}

pub fn day(text: &str) -> NaiveDate {
    NaiveDate::parse_from_str(&text[..10], "%Y-%m-%d").unwrap()
}

pub fn ymd(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).unwrap()
}

pub fn hms(h: u32, m: u32, s: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(h, m, s).unwrap()
}

pub fn naive(text: &str) -> NaiveDateTime {
    opening::opening::naive_text(text).unwrap()
}

pub fn dt(text: &str) -> Dt {
    parse_dt(text, &cfg()).unwrap()
}

/// `localize(datetime.combine(day, time(hh, mm, ss)))`
pub fn at(d: NaiveDate, hh: u32, mm: u32, ss: u32) -> Dt {
    combine(d, hms(hh, mm, ss), &cfg())
}

/// A stored frame (gen_opening.py `compact_frame`), by its key in `inputs.frames`.
pub fn frame(key: &str) -> ChainFrame {
    let v = &inputs()["frames"][key];
    assert!(v.is_object(), "no stored frame {key}");
    let expiries: Vec<&str> = v["expiries"].as_array().unwrap().iter().map(|e| e.as_str().unwrap()).collect();
    let rows = v["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let r = r.as_array().unwrap();
            let rec = json!({"expiry": expiries[r[0].as_u64().unwrap() as usize], "strike": r[1], "kind": r[2], "ltp": r[3],
                             "bid": r[4], "ask": r[5], "bid_qty": r[6], "ask_qty": r[7], "volume": r[8], "oi": r[9], "iv": r[10]});
            ChainRow::from_record(&rec).unwrap()
        })
        .collect();
    ChainFrame { ts: dt(s(&v["ts"])), spot: f(&v["spot"]), rows, futures: f(&v["futures"]), vix: f(&v["vix"]),
                 source: v["source"].as_str().unwrap_or("feed").to_string() }
}

// ---------------------------------------------------------------------------------------------- comparing

/// The largest relative difference seen by `check`, per test binary (reported by the golden tests).
pub static MAX_DIFF: Mutex<(f64, String)> = Mutex::new((0.0, String::new()));

fn max_rel(a: &Value, b: &Value, path: &str, best: &mut (f64, String)) {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (x.as_f64().unwrap(), y.as_f64().unwrap());
            let d = (x - y).abs();
            if d > 0.0 {
                let rel = d / x.abs().max(y.abs()).max(1e-300);
                let r = if x.abs().max(y.abs()) < 1e-6 { d } else { rel };
                if r > best.0 {
                    *best = (r, path.to_string());
                }
            }
        }
        (Value::Object(x), Value::Object(y)) => {
            for (k, xv) in x {
                if let Some(yv) = y.get(k) {
                    max_rel(xv, yv, &format!("{path}.{k}"), best);
                }
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            for (i, (xv, yv)) in x.iter().zip(y).enumerate() {
                max_rel(xv, yv, &format!("{path}[{i}]"), best);
            }
        }
        _ => {}
    }
}

/// Compares `got` with the golden value (rtol 1e-9, atol 1e-9) and panics with the differences.
pub fn check(name: &str, got: &Value, want: &Value) {
    let mut out = vec![];
    dcore::pyjson::json_diff(got, want, 1e-9, 1e-9, name, &mut out, 30);
    assert!(out.is_empty(), "{name} differs from Python:\n{}", out.join("\n"));
    let mut best = (0.0, String::new());
    max_rel(got, want, name, &mut best);
    let mut m = MAX_DIFF.lock();
    if best.0 > m.0 {
        *m = best;
    }
}

/// A copy without `key` anywhere (times that are `datetime.now()` in Python).
pub fn strip(v: &Value, key: &str) -> Value {
    match v {
        Value::Object(m) => Value::Object(m.iter().filter(|(k, _)| k.as_str() != key).map(|(k, x)| (k.clone(), strip(x, key))).collect()),
        Value::Array(a) => Value::Array(a.iter().map(|x| strip(x, key)).collect()),
        other => other.clone(),
    }
}

// ---------------------------------------------------------------------------------------------- files

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// A fresh directory under the system temp dir, removed on drop.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> TempDir {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let p = std::env::temp_dir().join(format!("opening-test-{}-{tag}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }

    pub fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn db(&self, name: &str) -> String {
        self.join(name).to_string_lossy().into_owned()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ---------------------------------------------------------------------------------------------- the algo fakes

pub const EXPIRY: (i32, u32, u32) = (2026, 12, 31);

pub fn expiry() -> NaiveDate {
    ymd(EXPIRY.0, EXPIRY.1, EXPIRY.2)
}

/// tests/test_algo_auto.NO_SLIP
pub fn no_slip() -> Slippage {
    Slippage { floor: 0.0, limit_share: 0.0, stop_share: 0.0, cheap_floor: 0.0 }
}

/// tests/test_algo_auto.value: a linear option.
pub fn value(spot: f64, is_call: bool) -> f64 {
    if is_call {
        spot - 23900.0
    } else {
        24100.0 - spot
    }
}

pub struct StubEstimator;

impl StrikePicker for StubEstimator {
    fn strike_for_delta(&self, _spot: f64, _tau: f64, _vix: f64, _is_call: bool, _target: f64, _step: f64) -> f64 {
        24000.0
    }
    fn delta(&self, _spot: f64, _strike: f64, _tau: f64, _vix: f64, is_call: bool) -> f64 {
        if is_call {
            1.0
        } else {
            -1.0
        }
    }
}

pub struct StubClock;

impl TauClock for StubClock {
    fn tau(&self, _ts: NaiveDateTime, _expiry: NaiveDate) -> f64 {
        3.0 / 252.0
    }
}

/// Minute bars stored as {"ts": minutes since the epoch, "o", "h", "l", "c"}.
pub struct Minutes {
    pub ts: Vec<i64>,
    pub o: Vec<f64>,
    pub h: Vec<f64>,
    pub l: Vec<f64>,
    pub c: Vec<f64>,
}

pub fn minutes(key: &str) -> Minutes {
    let v = &inputs()[key];
    Minutes { ts: il(&v["ts"]), o: fl(&v["o"]), h: fl(&v["h"]), l: fl(&v["l"]), c: fl(&v["c"]) }
}

/// The bars a step sees at minute j: bars up to j-1 complete, bar j in progress (only its open is known).
pub fn bars_at(m: &Minutes, j: usize) -> Bars {
    let (mut h, mut l, mut c) = (m.h[..=j].to_vec(), m.l[..=j].to_vec(), m.c[..=j].to_vec());
    h[j] = m.o[j];
    l[j] = m.o[j];
    c[j] = m.o[j];
    Bars::new(m.ts[..=j].to_vec(), m.o[..=j].to_vec(), h, l, c)
}

/// tests/test_algo_auto.source_for, with a starter rule's settings from the golden inputs.
pub fn source_for(rule: &str, passed: bool, expected_r: f64) -> Source {
    let r = &inputs()["rules"][rule];
    let w = r["window"].as_array().unwrap();
    let mut src = Source::named(rule);
    src.style = s(&r["style"]).into();
    src.trade = "buy".into();
    src.atr_col = s(&r["atr_col"]).into();
    src.window = (parse_hm(s(&w[0])).unwrap(), parse_hm(s(&w[1])).unwrap());
    src.stop_atr = 0.75;
    src.target_r = Some(1.5);
    src.trail_after_r = Some(1.0);
    src.trail_atr = 1.0;
    src.premium_stop = Some(0.5);
    src.exit_by = hms(15, 15, 0);
    src.hold_days = 0;
    src.delta = 0.5;
    src.min_days_left = 1.0;
    src.max_per_day = r["max_per_day"].as_i64().unwrap();
    src.passed = passed;
    src.expected_r = expected_r;
    src
}

/// tests/test_algo_auto.run_engine: the paper loop minute by minute over `m`, stub estimator and clock.
pub fn run_engine(m: &Minutes, src: Source, limits: Option<RiskLimits>, events: &[EventTime], off_after: Option<NaiveDateTime>) -> AlgoEngine {
    run_engine_lots(m, src, limits, events, off_after, Default::default())
}

/// The same with the contract list's lots by expiry.
pub fn run_engine_lots(m: &Minutes, src: Source, limits: Option<RiskLimits>, events: &[EventTime], off_after: Option<NaiveDateTime>,
                       lots: std::collections::HashMap<NaiveDate, i64>) -> AlgoEngine {
    let conn = Arc::new(Mutex::new(Connection::open_in_memory().unwrap()));
    let mut eng = AlgoEngine::new(conn, &cfg(), Some(vec![src]), limits, Some(Arc::new(StubEstimator)), Some(Arc::new(StubClock)),
                                  Holidays::default())
        .unwrap();
    eng.charges = Charges::default();
    eng.slippage = no_slip();
    eng.lots = lots;
    let exp = [expiry()];
    for j in 1..m.ts.len() {
        let start = from_minutes(m.ts[j]);
        let now = localize_naive(start + Duration::seconds(4), &cfg());
        let b = bars_at(m, j);
        let spot = m.o[j];
        let quote = |_e: NaiveDate, _k: f64, is_call: bool| Some(Quote::mid(value(spot, is_call)));
        let option_bars = |_e: NaiveDate, _k: f64, is_call: bool| {
            let vo: Vec<f64> = m.o[..j].iter().map(|x| value(*x, is_call)).collect();
            let vc: Vec<f64> = m.c[..j].iter().map(|x| value(*x, is_call)).collect();
            let (vh, vl): (Vec<f64>, Vec<f64>) = if is_call {
                (m.h[..j].iter().map(|x| value(*x, true)).collect(), m.l[..j].iter().map(|x| value(*x, true)).collect())
            } else {
                (m.l[..j].iter().map(|x| value(*x, false)).collect(), m.h[..j].iter().map(|x| value(*x, false)).collect())
            };
            Some(Bars::new(m.ts[..j].to_vec(), vo, vh, vl, vc))
        };
        let entries = off_after.map_or(true, |off| start < off);
        eng.step(&now, &b, None, None, &quote, Some(&exp), Some(&option_bars), events, entries).unwrap();
    }
    eng
}

/// `[dict(zip(names, r)) for r in conn.execute("SELECT ts, kind, source, text FROM algo_events ORDER BY rowid")]`
pub fn algo_events(eng: &AlgoEngine) -> Value {
    let conn = eng.conn.lock();
    let mut st = conn.prepare("SELECT ts, kind, source, text FROM algo_events ORDER BY rowid").unwrap();
    let rows: Vec<Value> = st
        .query_map([], |r| {
            Ok(json!([r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, String>(3)?]))
        })
        .unwrap()
        .map(|x| x.unwrap())
        .collect();
    Value::Array(rows)
}

/// gen_opening.py `engine_dump`
pub fn engine_dump(eng: &AlgoEngine) -> Value {
    json!({"rows": eng.rows("1=1", &[]).unwrap(), "decisions": eng.decisions, "events": algo_events(eng),
           "scoreboard": eng.scoreboard().unwrap()})
}

/// `pd.Timestamp(epoch + 19800, unit="s")` as a naive IST time.
pub fn ist(epoch: i64) -> NaiveDateTime {
    chrono::DateTime::from_timestamp(epoch + 19800, 0).unwrap().naive_utc()
}

pub fn event(at_text: &str, title: &str, importance: i64) -> EventTime {
    EventTime { at: naive(at_text), title: title.into(), importance }
}

// ---------------------------------------------------------------------------------------------- the opening fakes

use indexmap::IndexMap;
use opening::opening_auto::{LiveFeed, OpeningDesk};
use opening::util::{PyErr, PyResult};
use parking_lot::ReentrantMutex;
use store::history_days::BrokerGet;
use store::telemetry::TelemetryStore;

/// A broker whose chain at each time is a stored frame (`times`: "HH:MM:SS" -> frame key), with an `expiries`
/// setting that fetch_live raises while it reads.
pub struct FrameFeed {
    pub times: Vec<(String, String)>,
    pub expiries: Mutex<i64>,
    pub asked: Mutex<Vec<Value>>,
}

impl FrameFeed {
    pub fn new(times: &[(&str, &str)]) -> FrameFeed {
        FrameFeed { times: times.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect(), expiries: Mutex::new(2),
                    asked: Mutex::new(vec![]) }
    }
}

impl LiveFeed for FrameFeed {
    fn fetch_frame(&self, now: &Dt) -> PyResult<ChainFrame> {
        self.asked.lock().push(json!([dcore::clock::dt_iso(now), *self.expiries.lock()]));
        let hms = now.format("%H:%M:%S").to_string();
        let key = self.times.iter().find(|(t, _)| *t == hms).map(|(_, k)| k.clone())
            .ok_or_else(|| PyErr::new("KeyError", format!("'{hms}'")))?;
        Ok(frame(&key))
    }
    fn expiries(&self) -> Option<i64> {
        Some(*self.expiries.lock())
    }
    fn set_expiries(&self, n: i64) {
        *self.expiries.lock() = n;
    }
}

/// tests/test_opening_auto._CandleBroker: each contract's 09:15 one-minute candle opens at `first[expiry][tag]`
/// (None: no 09:15 trade).
pub struct CandleBroker {
    pub first: IndexMap<NaiveDate, IndexMap<String, Option<f64>>>,
    pub ids: IndexMap<(NaiveDate, String), String>,
    pub calls: Mutex<Vec<String>>,
}

impl CandleBroker {
    pub fn new(first: IndexMap<NaiveDate, IndexMap<String, Option<f64>>>) -> CandleBroker {
        let mut ids = IndexMap::new();
        for (e, tags) in &first {
            for tag in tags.keys() {
                let n = ids.len() + 1000;
                ids.insert((*e, tag.clone()), n.to_string());
            }
        }
        CandleBroker { first, ids, calls: Mutex::new(vec![]) }
    }

    /// From the golden inputs' `candle_first`.
    pub fn from_inputs() -> CandleBroker {
        let mut first = IndexMap::new();
        for (e, rows) in inputs()["candle_first"].as_object().unwrap() {
            let m: IndexMap<String, Option<f64>> = rows.as_object().unwrap().iter().map(|(t, v)| (t.clone(), v.as_f64())).collect();
            first.insert(day(e), m);
        }
        CandleBroker::new(first)
    }
}

impl BrokerGet for CandleBroker {
    fn get_json(&self, path: &str, params: &[(&str, String)], _timeout: f64) -> Result<Value, String> {
        self.calls.lock().push(path.to_string());
        let param = |k: &str| params.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone()).unwrap();
        let data = match path {
            "/market/instruments/search" => {
                let e = day(&param("expiry"));
                let rows: Vec<Value> = self
                    .ids
                    .iter()
                    .filter(|((x, _), _)| *x == e)
                    .map(|((_, tag), sid)| {
                        let (strike, _) = opening::opening::parse_tag(tag).unwrap();
                        json!({"option_type": if tag.ends_with("CE") { "CE" } else { "PE" }, "strike_price": strike, "security_id": sid})
                    })
                    .collect();
                json!({"instruments": rows, "count": rows.len()})
            }
            "/market/historical/1minute" => {
                let start = param("start_time").parse::<i64>().unwrap() / 1000;
                let mut data = serde_json::Map::new();
                for code in param("scrip-codes").split(',') {
                    let ((e, tag), _) = self.ids.iter().find(|(_, v)| format!("NFO_{v}") == code).unwrap();
                    let candles = match self.first[e][tag] {
                        None => json!([]),
                        Some(px) => json!([{"ts": start, "o": px, "h": px, "l": px, "c": px, "v": 100},
                                           {"ts": start + 60, "o": px * 2.0, "h": px * 2.0, "l": px * 2.0, "c": px * 2.0, "v": 100}]),
                    };
                    data.insert(code.to_string(), json!({"candles": candles}));
                }
                Value::Object(data)
            }
            other => panic!("unexpected path {other}"),
        };
        Ok(json!({"data": data}))
    }
}

impl LiveFeed for CandleBroker {
    fn fetch_frame(&self, _now: &Dt) -> PyResult<ChainFrame> {
        Err(PyErr::new("AttributeError", "'NoneType' object has no attribute 'rows'"))
    }
    fn broker(&self) -> Option<&dyn BrokerGet> {
        Some(self)
    }
}

/// The desk as OpeningAuto sees it: the store, the broker, the lock, the away log and the notifier.
pub struct FakeOpeningDesk {
    pub store: TelemetryStore,
    pub feed: Mutex<Option<Arc<dyn LiveFeed>>>,
    pub lock: ReentrantMutex<()>,
    pub notes: Mutex<Vec<Value>>,
    pub sent: Mutex<Vec<Value>>,
    pub notifier: bool,
}

impl FakeOpeningDesk {
    pub fn new(store: TelemetryStore, feed: Option<Arc<dyn LiveFeed>>, notifier: bool) -> FakeOpeningDesk {
        FakeOpeningDesk { store, feed: Mutex::new(feed), lock: ReentrantMutex::new(()), notes: Mutex::new(vec![]),
                          sent: Mutex::new(vec![]), notifier }
    }
}

impl OpeningDesk for FakeOpeningDesk {
    fn store(&self) -> Option<&TelemetryStore> {
        Some(&self.store)
    }
    fn live_feed(&self) -> Option<Arc<dyn LiveFeed>> {
        self.feed.lock().clone()
    }
    fn desk_lock(&self) -> &ReentrantMutex<()> {
        &self.lock
    }
    fn note(&self, kind: &str, text: &str) {
        self.notes.lock().push(json!([kind, text]));
    }
    fn notify(&self, category: &str, text: &str, key: &str, cooldown: f64) -> Result<(), String> {
        if self.notifier {
            self.sent.lock().push(json!([category, text, key, cooldown]));
        }
        Ok(())
    }
}

/// test_opening_auto._store_with_close: the 8 Dec 15:35 close of three weeklies, stored as "eod".
pub fn store_with_close(dir: &TempDir, name: &str) -> TelemetryStore {
    let store = TelemetryStore::open(Some(&dir.db(name)), &cfg()).unwrap();
    store.save_frame(&frame("auto_close"), "eod").unwrap();
    store
}
