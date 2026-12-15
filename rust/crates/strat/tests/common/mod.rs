//! Shared test inputs: rust/golden/data/strat.json holds the frames, histories, simulator positions and marks
//! that other modules make in Python, stored by python/golden/gen_strat.py.
#![allow(dead_code)]

use chrono::{NaiveDate, NaiveTime};
use dcore::clock::{parse_dt, Dt, Holidays};
use dcore::config::Settings;
use dcore::model::{ChainFrame, ChainRow, Event};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use quant::pricing::{price_chain_arc, Greeks, PricedChain};
use quant::util::Bar;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use strat::buyer::{BuyerExitRules, Mark, PositionView};
use strat::strategies::StrategyBuild;

pub static DATA: Lazy<Value> = Lazy::new(|| {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../golden/data/strat.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("run python/golden/gen_strat.py")).unwrap()
});

/// Serializes the tests that set the global calibration scales (they would change other tests' gap draws).
pub static CALIBRATION: Mutex<()> = Mutex::new(());

pub fn cfg() -> Settings {
    Settings::default()
}

/// The altered settings of gen_strat.py (`cfg2`).
pub fn cfg2() -> Settings {
    let v = &inputs()["cfg2"];
    Settings {
        scan_move_pct: f(&v["scan_move_pct"]),
        scan_iv_shift: f(&v["scan_iv_shift"]),
        extreme_move_multiple: f(&v["extreme_move_multiple"]),
        extreme_weight: f(&v["extreme_weight"]),
        exposure_pct: f(&v["exposure_pct"]),
        unit_multiple: v["unit_multiple"].as_i64().unwrap(),
        fee_per_order: f(&v["fee_per_order"]),
        levy_pct: f(&v["levy_pct"]),
        slippage_points: f(&v["slippage_points"]),
        ..Settings::default()
    }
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

pub fn of(v: &Value) -> Option<f64> {
    v.as_f64()
}

pub fn fl(v: &Value) -> Vec<f64> {
    v.as_array().unwrap().iter().map(f).collect()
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

/// A frame stored by `compact_frame` in gen_strat.py.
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

fn price(v: &Value) -> Arc<PricedChain> {
    let fr = Arc::new(frame_from(v));
    let ts = fr.ts;
    Arc::new(price_chain_arc(fr, &cfg(), Some(ts), "black-76").unwrap())
}

static CHAINS: Lazy<Mutex<HashMap<String, Arc<PricedChain>>>> = Lazy::new(|| Mutex::new(HashMap::new()));

/// The chain of a stored frame, by its key in `inputs.frames` ("frame" is the conftest chain at `now`).
pub fn chain(key: &str) -> Arc<PricedChain> {
    if let Some(p) = CHAINS.lock().get(key) {
        return p.clone();
    }
    let v = if key == "frame" { &inputs()["frame"] } else { &inputs()["frames"][key] };
    assert!(v.is_object(), "no stored frame {key}");
    let p = price(v);
    CHAINS.lock().insert(key.to_string(), p.clone());
    p
}

/// gen_strat.py's `frame_key` (conftest.priced_at with expiries "sim", the feed's own with "auto").
pub fn frame_key(when: &Dt, spot: f64, seed: i64, vix: f64, expiries: &str) -> String {
    format!("{}|{}|{}|{}|{}", dcore::clock::dt_iso(when), py_float(spot), seed, py_float(vix), expiries)
}

/// conftest.priced_at(when, spot, seed=3, vix=13.0) from the stored frames.
pub fn priced_at(when: &Dt, spot: f64, vix: f64) -> Arc<PricedChain> {
    chain(&frame_key(when, spot, 3, vix, "sim"))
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

pub fn t0() -> Dt {
    dt(inputs()["t0"].as_str().unwrap())
}

pub fn priced() -> Arc<PricedChain> {
    chain("frame")
}

pub fn p0() -> Arc<PricedChain> {
    chain(inputs()["p0"].as_str().unwrap())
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

pub fn event_from(v: &Value) -> Event {
    let at = v["at"].as_str().map(|s| NaiveTime::parse_from_str(s, "%H:%M:%S").unwrap());
    Event::new(day(v["day"].as_str().unwrap()), v["category"].as_str().unwrap(), v["title"].as_str().unwrap(),
               v["importance"].as_i64().unwrap(), at, v["source"].as_str().unwrap_or("manual"))
        .unwrap()
}

pub fn events_from(v: &Value) -> Vec<Event> {
    v.as_array().map(|a| a.iter().map(event_from).collect()).unwrap_or_default()
}

pub fn holidays_from(v: &Value) -> Holidays {
    v.as_array().map(|a| a.iter().map(|d| day(d.as_str().unwrap())).collect()).unwrap_or_default()
}

pub fn mark_from(v: &Value) -> Mark {
    let g = &v["net_greeks"];
    Mark {
        trade_id: v["trade_id"].as_str().unwrap_or("").to_string(),
        ts: dt(v["ts"].as_str().unwrap()),
        spot: f(&v["spot"]),
        gd: f(&v["gd"]),
        open_value: f(&v["open_value"]),
        premium_paid: f(&v["premium_paid"]),
        premium_left_pct: f(&v["premium_left_pct"]),
        margin_used: f(&v["margin_used"]),
        net_greeks: Greeks { delta: f(&g["delta"]), gamma: f(&g["gamma"]), theta: f(&g["theta"]), vega: f(&g["vega"]) },
        decay_per_day: f(&v["decay_per_day"]),
        distance_to_sl: f(&v["distance_to_sl"]),
        distance_to_target: f(&v["distance_to_target"]),
        breakeven_distance: f(&v["breakeven_distance"]),
        days_held: f(&v["days_held"]),
        sessions_held: v["sessions_held"].as_i64().unwrap_or(0),
    }
}

/// A simulator position as gen_strat.py's `pos_json` stored it.
#[derive(Clone, Debug)]
pub struct FakePos {
    pub trade_id: String,
    pub build: StrategyBuild,
    pub family: String,
    pub holding: String,
    pub opened_at: Dt,
    pub spot_at_entry: f64,
    pub direction: i64,
    pub sl_gd: f64,
    pub buyer_rules: Option<BuyerExitRules>,
    pub units_open: Vec<i64>,
    pub costs_paid: f64,
    pub premium_paid: f64,
    pub underlying_sl: Option<f64>,
    pub wall_gd: f64,
    pub first_target_hit: bool,
    pub event_reduced: bool,
    pub decay_accrued: f64,
    pub last_mark: Option<Mark>,
    pub spot_marks: VecDeque<f64>,
    pub call_wall: Option<f64>,
    pub put_wall: Option<f64>,
    pub vix_at_entry: f64,
    pub max_profit_at_entry: f64,
    pub flags: HashMap<String, bool>,
    pub exit_reason: Option<String>,
    pub final_gd: Option<f64>,
}

pub fn pos_from(v: &Value) -> FakePos {
    FakePos {
        trade_id: v["trade_id"].as_str().unwrap().to_string(),
        build: StrategyBuild::from_dict(&v["build"], &cfg()).unwrap(),
        family: v["family"].as_str().unwrap().to_string(),
        holding: v["holding"].as_str().unwrap().to_string(),
        opened_at: dt(v["opened_at"].as_str().unwrap()),
        spot_at_entry: f(&v["spot_at_entry"]),
        direction: v["direction"].as_i64().unwrap(),
        sl_gd: f(&v["sl_gd"]),
        buyer_rules: if v["buyer_rules"].is_null() { None } else { Some(BuyerExitRules::from_json(&v["buyer_rules"]).unwrap()) },
        units_open: v["units_open"].as_array().unwrap().iter().map(|u| u.as_i64().unwrap()).collect(),
        costs_paid: f(&v["costs_paid"]),
        premium_paid: f(&v["premium_paid"]),
        underlying_sl: of(&v["underlying_sl"]),
        wall_gd: v["wall_gd"].as_f64().unwrap_or(f64::NEG_INFINITY),
        first_target_hit: v["first_target_hit"].as_bool().unwrap(),
        event_reduced: v["event_reduced"].as_bool().unwrap(),
        decay_accrued: f(&v["decay_accrued"]),
        last_mark: if v["last_mark"].is_null() { None } else { Some(mark_from(&v["last_mark"])) },
        spot_marks: fl(&v["spot_marks"]).into_iter().collect(),
        call_wall: of(&v["call_wall"]),
        put_wall: of(&v["put_wall"]),
        vix_at_entry: f(&v["vix_at_entry"]),
        // the maximum profit of an open-ended structure is infinite (stored as null)
        max_profit_at_entry: v["max_profit_at_entry"].as_f64().unwrap_or(f64::INFINITY),
        flags: v["flags"].as_object().map(|m| m.iter().map(|(k, x)| (k.clone(), dcore::pyjson::truthy(x))).collect()).unwrap_or_default(),
        exit_reason: v["exit_reason"].as_str().map(|s| s.to_string()),
        final_gd: of(&v["final_gd"]),
    }
}

impl PositionView for FakePos {
    type Mark = Mark;
    fn trade_id(&self) -> &str {
        &self.trade_id
    }
    fn build(&self) -> &StrategyBuild {
        &self.build
    }
    fn family(&self) -> &str {
        &self.family
    }
    fn holding(&self) -> &str {
        &self.holding
    }
    fn opened_at(&self) -> Dt {
        self.opened_at
    }
    fn spot_at_entry(&self) -> f64 {
        self.spot_at_entry
    }
    fn direction(&self) -> i64 {
        self.direction
    }
    fn sl_gd(&self) -> f64 {
        self.sl_gd
    }
    fn buyer_rules(&self) -> Option<&BuyerExitRules> {
        self.buyer_rules.as_ref()
    }
    fn units_open(&self) -> &[i64] {
        &self.units_open
    }
    fn costs_paid(&self) -> f64 {
        self.costs_paid
    }
    fn premium_paid(&self) -> f64 {
        self.premium_paid
    }
    fn underlying_sl(&self) -> Option<f64> {
        self.underlying_sl
    }
    fn wall_gd(&self) -> f64 {
        self.wall_gd
    }
    fn first_target_hit(&self) -> bool {
        self.first_target_hit
    }
    fn event_reduced(&self) -> bool {
        self.event_reduced
    }
    fn decay_accrued(&self) -> f64 {
        self.decay_accrued
    }
    fn last_mark(&self) -> Option<&Mark> {
        self.last_mark.as_ref()
    }
    fn spot_marks(&self) -> &VecDeque<f64> {
        &self.spot_marks
    }
    fn levels_at_entry(&self) -> (Option<f64>, Option<f64>) {
        (self.call_wall, self.put_wall)
    }
    fn vix_at_entry(&self) -> f64 {
        self.vix_at_entry
    }
    fn max_profit_at_entry(&self) -> f64 {
        self.max_profit_at_entry
    }
    fn flag(&self, name: &str) -> bool {
        self.flags.get(name).copied().unwrap_or(false)
    }
    fn exit_reason(&self) -> Option<&str> {
        self.exit_reason.as_deref()
    }
    fn final_gd(&self) -> Option<f64> {
        self.final_gd
    }
}

/// `[kind, reason, value]` as gen_strat.py's `act_json`.
pub fn acts_json(acts: &[strat::buyer::Action]) -> Value {
    Value::Array(acts.iter().map(|a| json!([a.kind, a.reason, dcore::pyjson::onum(a.value)])).collect())
}

/// Largest relative difference between the numbers of two documents of the same shape (numbers below 1e-12
/// in size, which the checks compare with an absolute floor, are left out).
pub fn max_rel(a: &Value, b: &Value) -> f64 {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (x.as_f64().unwrap(), y.as_f64().unwrap());
            let m = x.abs().max(y.abs());
            if m < 1e-12 {
                0.0
            } else {
                (x - y).abs() / m
            }
        }
        (Value::Object(x), Value::Object(y)) => x.iter().filter_map(|(k, v)| y.get(k).map(|w| max_rel(v, w))).fold(0.0, f64::max),
        (Value::Array(x), Value::Array(y)) => x.iter().zip(y).map(|(v, w)| max_rel(v, w)).fold(0.0, f64::max),
        _ => 0.0,
    }
}

/// Fails with the first differences when the documents differ beyond `rtol` (absolute floor `atol`);
/// returns the largest relative difference seen.
pub fn check_tol(label: &str, rust: &Value, python: &Value, rtol: f64, atol: f64) -> f64 {
    let mut out = vec![];
    dcore::pyjson::json_diff(rust, python, rtol, atol, label, &mut out, 25);
    let m = max_rel(rust, python);
    assert!(out.is_empty(), "{label} differs from Python:\n{}", out.join("\n"));
    m
}

/// `check_tol` at rtol 1e-9 with an absolute floor of 1e-9.
pub fn check(label: &str, rust: &Value, python: &Value) -> f64 {
    check_tol(label, rust, python, 1e-9, 1e-9)
}

pub fn approx(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-6 * b.abs().max(1e-12)
}
