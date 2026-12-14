//! Shared test inputs: rust/golden/data/decide.json holds the frames, histories and simulator positions that
//! other modules make in Python, stored by python/golden/gen_decide.py.
#![allow(dead_code)]

use chrono::{Duration, NaiveDate, NaiveTime};
use dcore::clock::{parse_dt, Dt, Holidays};
use dcore::config::Settings;
use dcore::model::{ChainFrame, ChainRow, Event};
use decide::models_view::{LabLeg, LabPosition, LabView};
use decide::overnight::{NightPositionState, NightSim};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use quant::pricing::{price_chain_arc, PricedChain};
use quant::util::Bar;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use store::news::NewsItem;
use strat::strategies::{Leg, StrategyBuild};

pub static DATA: Lazy<Value> = Lazy::new(|| {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../golden/data/decide.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("run python/golden/gen_decide.py")).unwrap()
});

/// Serializes the tests that read or set the global calibration scales.
pub static CALIBRATION: Mutex<()> = Mutex::new(());

pub fn cfg() -> Settings {
    Settings::default()
}

pub fn inputs() -> &'static Value {
    &DATA["inputs"]
}

pub fn golden() -> &'static Value {
    &DATA["golden"]
}

pub fn f(v: &Value) -> f64 {
    v.as_f64().unwrap_or(f64::NAN)
}

pub fn day(s: &str) -> NaiveDate {
    NaiveDate::parse_from_str(&s[..10], "%Y-%m-%d").unwrap()
}

pub fn dt(s: &str) -> Dt {
    parse_dt(s, &cfg()).unwrap()
}

/// 2026 at the market's local clock (conftest.at).
pub fn at(month: u32, d: u32, hh: u32, mm: u32) -> Dt {
    dcore::clock::combine(NaiveDate::from_ymd_opt(2026, month, d).unwrap(), NaiveTime::from_hms_opt(hh, mm, 0).unwrap(), &cfg())
}

pub fn minutes(m: i64) -> Duration {
    Duration::minutes(m)
}

/// A frame stored by `compact_frame` in gen_decide.py.
pub fn frame_from(v: &Value) -> ChainFrame {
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
    ChainFrame { ts: dt(v["ts"].as_str().unwrap()), spot: f(&v["spot"]), rows, futures: f(&v["futures"]), vix: f(&v["vix"]),
                 source: v["source"].as_str().unwrap_or("feed").to_string() }
}

fn frame_value(key: &str) -> &'static Value {
    let v = if key == "frame" { &inputs()["frame"] } else { &inputs()["frames"][key] };
    assert!(v.is_object(), "no stored frame {key}");
    v
}

static PRICED: Lazy<Mutex<HashMap<String, Arc<PricedChain>>>> = Lazy::new(|| Mutex::new(HashMap::new()));

/// The chain of a stored frame, by its key in `inputs.frames` ("frame" is the conftest chain at `now`).
pub fn frame_chain(key: &str) -> Arc<PricedChain> {
    if let Some(p) = PRICED.lock().get(key) {
        return p.clone();
    }
    let fr = Arc::new(frame_from(frame_value(key)));
    let ts = fr.ts;
    let p = Arc::new(price_chain_arc(fr, &cfg(), Some(ts), "black-76").unwrap());
    PRICED.lock().insert(key.to_string(), p.clone());
    p
}

/// A named chain of gen_decide.py's CHAINS with its time.
pub fn chain(name: &str) -> (Arc<PricedChain>, Dt) {
    let c = &inputs()["chains"][name];
    assert!(c.is_object(), "no chain {name}");
    let key = c["frame"].as_str().unwrap_or("frame");
    (frame_chain(key), dt(c["now"].as_str().unwrap()))
}

pub fn chain_names() -> Vec<String> {
    inputs()["chains"].as_object().unwrap().keys().cloned().collect()
}

/// gen_decide.py's `frame_key`.
pub fn frame_key(when: &Dt, spot: f64, seed: i64, vix: f64, expiries: &str) -> String {
    format!("{}|{}|{}|{}|{}", dcore::clock::dt_iso(when), py_float(spot), seed, py_float(vix), expiries)
}

/// conftest.priced_at(when, spot, seed=3, vix=13.0) from the stored frames.
pub fn priced_at(when: &Dt, spot: f64) -> Arc<PricedChain> {
    frame_chain(&frame_key(when, spot, 3, 13.0, "sim"))
}

fn py_float(x: f64) -> String {
    if x.fract() == 0.0 && x.abs() < 1e16 {
        format!("{x:.1}")
    } else {
        format!("{x}")
    }
}

pub fn now() -> Dt {
    dt(inputs()["now"].as_str().unwrap())
}

pub fn priced() -> Arc<PricedChain> {
    frame_chain("frame")
}

pub fn t0() -> Dt {
    at(11, 30, 10, 0)
}

pub fn p0() -> Arc<PricedChain> {
    priced_at(&t0(), 24000.0)
}

pub fn decision_time() -> Dt {
    at(11, 30, 15, 10)
}

pub fn bars_from(v: &Value) -> Vec<Bar> {
    v.as_array().unwrap().iter().map(bar_from).collect()
}

pub fn bar_from(b: &Value) -> Bar {
    Bar {
        day: b["day"].as_str().unwrap().to_string(),
        open: f(&b["open"]),
        high: f(&b["high"]),
        low: f(&b["low"]),
        close: f(&b["close"]),
        vix_close: b.get("vix_close").and_then(|x| x.as_f64()),
        source: b.get("source").and_then(|x| x.as_str()).unwrap_or("").to_string(),
    }
}

/// synthetic 200 sessions (seed 3, long-term vol 0.10) scaled to a last close of 24000.
pub fn bars_eval() -> Vec<Bar> {
    bars_from(&inputs()["bars_eval"])
}

/// synthetic_daily_bars(2025-01-01, 160, seed=5)
pub fn daily_bars() -> Vec<Bar> {
    bars_from(&inputs()["daily_bars"])
}

/// test_fall_response.scaled_bars: 300 synthetic sessions scaled to a last close.
pub fn scaled300(last_close: f64) -> Vec<Bar> {
    let raw = bars_from(&inputs()["raw300"]);
    let k = last_close / raw[raw.len() - 1].close;
    raw.into_iter().map(|b| Bar { open: b.open * k, high: b.high * k, low: b.low * k, close: b.close * k, ..b }).collect()
}

/// The 1500-session synthetic history the fall table is fitted on, checked against Python's.
pub fn long_bars() -> Vec<Bar> {
    let bars = quant::volatility::synthetic_daily_bars_default(NaiveDate::from_ymd_opt(2018, 1, 1).unwrap(), 1500, 11);
    let c = &inputs()["long_bars_check"];
    assert_eq!(bars.len() as u64, c["n"].as_u64().unwrap());
    assert_eq!(bars[0], bar_from(&c["first"]));
    assert_eq!(bars[bars.len() - 1], bar_from(&c["last"]));
    let sum: f64 = bars.iter().map(|b| b.close).sum();
    assert!((sum - f(&c["close_sum"])).abs() <= 1e-6 * sum.abs(), "synthetic history differs from Python's");
    bars
}

static FALL_TABLE: Lazy<quant::fall_response::FallResponseTable> =
    Lazy::new(|| quant::fall_response::FallResponseTable::from_bars_default(&long_bars()).unwrap());

pub fn fall_table() -> &'static quant::fall_response::FallResponseTable {
    &FALL_TABLE
}

pub fn event(day_: NaiveDate, category: &str, title: &str, importance: i64, at: &str) -> Event {
    Event::new(day_, category, title, importance, Some(NaiveTime::parse_from_str(at, "%H:%M").unwrap()), "manual").unwrap()
}

pub fn event_from(v: &Value) -> Event {
    let at = v["at"].as_str().map(|s| NaiveTime::parse_from_str(s, "%H:%M:%S").unwrap());
    Event::new(day(v["day"].as_str().unwrap()), v["category"].as_str().unwrap(), v["title"].as_str().unwrap(),
               v["importance"].as_i64().unwrap(), at, v["source"].as_str().unwrap_or("manual"))
        .unwrap()
}

pub fn news(ts: Dt, headline: &str) -> NewsItem {
    store::news::make_item(&ts, headline, "manual", None, None, None, &cfg()).unwrap()
}

/// A stored simulator position (what the overnight plan reads).
pub fn position(key: &str) -> NightPositionState {
    let v = &inputs()["positions"][key];
    assert!(v.is_object(), "no position {key}");
    NightPositionState {
        trade_id: v["trade_id"].as_str().unwrap().into(),
        family: v["family"].as_str().unwrap().into(),
        holding: v["holding"].as_str().unwrap().into(),
        build: StrategyBuild::from_dict(&v["build"], &cfg()).unwrap(),
        units_open: v["units_open"].as_array().unwrap().iter().map(|u| u.as_i64().unwrap()).collect(),
        last_gd: v["last_gd"].as_f64(),
        direction: v["direction"].as_i64().unwrap_or(0),
        sl_gd: f(&v["sl_gd"]),
        original_sl_gd: f(&v["original_sl_gd"]),
        status: v["status"].as_str().unwrap().into(),
    }
}

/// A gap model of gen_decide.py's GAP_MODELS.
pub fn gap_model(name: &str) -> strat::carry::GapModel {
    let records = inputs()["gap_models"][name].as_array().unwrap().iter().map(strat::carry::GapRecord::from_json).collect();
    strat::carry::GapModel { records, ..Default::default() }
}

/// A simulator stand-in that records what the plan asks of it (gen_decide.py's RecSim).
pub struct RecSim {
    pub positions: Vec<NightPositionState>,
    pub costs: dcore::costs::CostModel,
    pub calls: Vec<Value>,
}

impl RecSim {
    pub fn new(positions: Vec<NightPositionState>) -> Self {
        RecSim { positions, costs: dcore::costs::CostModel::from_settings(&cfg()), calls: vec![] }
    }
}

impl NightSim for RecSim {
    type Pos = NightPositionState;
    fn open_positions(&self) -> Vec<&NightPositionState> {
        self.positions.iter().filter(|p| p.status == "open").collect()
    }
    fn position(&self, trade_id: &str) -> Option<&NightPositionState> {
        self.positions.iter().find(|p| p.trade_id == trade_id)
    }
    fn costs(&self) -> &dcore::costs::CostModel {
        &self.costs
    }
    fn note(&mut self, kind: &str, trade_id: &str, now: &Dt, fields: Value) {
        self.calls.push(json!(["note", kind, trade_id, dcore::clock::dt_iso(now), fields]));
    }
    fn exit(&mut self, trade_id: &str, reason: &str, _priced: &PricedChain, now: &Dt) {
        self.calls.push(json!(["exit", trade_id, reason, dcore::clock::dt_iso(now)]));
    }
    fn book(&mut self, trade_id: &str, fraction: f64, reason: &str, _priced: &PricedChain, now: &Dt) {
        self.calls.push(json!(["book", trade_id, fraction, reason, dcore::clock::dt_iso(now)]));
    }
    fn add_legs(&mut self, trade_id: &str, legs: &[Leg], reason: &str, _priced: &PricedChain, now: &Dt) {
        let legs: Vec<Value> = legs.iter().map(Leg::to_dict).collect();
        self.calls.push(json!(["add_legs", trade_id, legs, reason, dcore::clock::dt_iso(now)]));
    }
}

/// A SimLab stand-in with fixed P and L (gen_decide.py's Lab).
pub struct Lab {
    pub spot: f64,
    pub positions: Vec<(LabPosition, f64)>,
}

impl Lab {
    pub fn from_inputs(spot: f64) -> Lab {
        let positions = inputs()["lab_positions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                let legs = p["legs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|l| LabLeg {
                        kind: dcore::model::Kind::parse(l["kind"].as_str().unwrap()).unwrap(),
                        strike: f(&l["strike"]),
                        expiry: day(l["expiry"].as_str().unwrap()),
                        side: l["side"].as_i64().unwrap(),
                        units: l["units"].as_i64().unwrap(),
                        entry: f(&l["entry"]),
                        entry_iv: f(&l["entry_iv"]),
                        status: l["status"].as_str().unwrap().into(),
                        exit_price: l["exit_price"].as_f64(),
                    })
                    .collect();
                (
                    LabPosition {
                        trade_id: p["trade_id"].as_str().unwrap().into(),
                        title: p["title"].as_str().unwrap().into(),
                        status: p["status"].as_str().unwrap().into(),
                        multiple: p["multiple"].as_i64().unwrap(),
                        sl_gd: f(&p["sl_gd"]),
                        target_gd: f(&p["target_gd"]),
                        legs,
                    },
                    f(&p["pnl"]),
                )
            })
            .collect();
        Lab { spot, positions }
    }
}

impl LabView for Lab {
    fn sim_spot(&self) -> f64 {
        self.spot
    }
    fn positions(&self) -> Vec<LabPosition> {
        self.positions.iter().map(|(p, _)| p.clone()).collect()
    }
    fn position_pnl(&self, pos: &LabPosition) -> f64 {
        self.positions.iter().find(|(p, _)| p.trade_id == pos.trade_id).map(|(_, x)| *x).unwrap_or(0.0)
    }
}

/// Holidays from ISO days.
pub fn holidays_of(days: &[&str]) -> Holidays {
    days.iter().map(|d| day(d)).collect()
}

/// Compare with Python's answer at rtol 1e-9, atol 1e-9; panics listing the differences.
pub fn check(name: &str, rust: &Value, py: &Value) -> f64 {
    let mut out = vec![];
    dcore::pyjson::json_diff(rust, py, 1e-9, 1e-9, name, &mut out, 20);
    assert!(out.is_empty(), "{name}: {} difference(s):\n{}", out.len(), out.join("\n"));
    max_rel(rust, py)
}

/// The largest relative difference between two JSON trees' numbers (for the report).
pub fn max_rel(a: &Value, b: &Value) -> f64 {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (x.as_f64().unwrap(), y.as_f64().unwrap());
            if x == y {
                0.0
            } else {
                (x - y).abs() / x.abs().max(y.abs()).max(1e-300)
            }
        }
        (Value::Array(x), Value::Array(y)) => x.iter().zip(y).map(|(p, q)| max_rel(p, q)).fold(0.0, f64::max),
        (Value::Object(x), Value::Object(y)) => x.iter().filter_map(|(k, p)| y.get(k).map(|q| max_rel(p, q))).fold(0.0, f64::max),
        _ => 0.0,
    }
}
