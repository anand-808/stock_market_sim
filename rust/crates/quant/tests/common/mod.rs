//! Shared test inputs: rust/golden/data/quant.json holds the frames and histories that other crates make in
//! Python (SyntheticFeed, harness histories), stored compactly by python/golden/gen_quant.py.
#![allow(dead_code)]

use chrono::NaiveDate;
use dcore::clock::{parse_dt, Dt};
use dcore::config::Settings;
use dcore::model::{ChainFrame, ChainRow};
use once_cell::sync::Lazy;
use quant::moves::{Sample, Snapshot};
use quant::pricing::{price_chain_arc, PricedChain};
use quant::util::Bar;
use serde_json::{json, Value};
use std::sync::Arc;

pub static DATA: Lazy<Value> = Lazy::new(|| {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../golden/data/quant.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("run python/golden/gen_quant.py")).unwrap()
});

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

pub fn fl(v: &Value) -> Vec<f64> {
    v.as_array().unwrap().iter().map(f).collect()
}

pub fn day(s: &str) -> NaiveDate {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
}

pub fn dt(s: &str) -> Dt {
    parse_dt(s, &cfg()).unwrap()
}

/// A frame stored by `compact_frame` in gen_quant.py.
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

pub fn bars_from(v: &Value) -> Vec<Bar> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|b| Bar {
            day: b["day"].as_str().unwrap().to_string(),
            open: f(&b["open"]),
            high: f(&b["high"]),
            low: f(&b["low"]),
            close: f(&b["close"]),
            vix_close: b["vix_close"].as_f64(),
            source: b["source"].as_str().unwrap_or("").to_string(),
        })
        .collect()
}

pub fn now() -> Dt {
    dt(inputs()["now"].as_str().unwrap())
}

pub static FRAME: Lazy<Arc<ChainFrame>> = Lazy::new(|| Arc::new(frame_from(&inputs()["frame"])));
pub static FRAME2: Lazy<Arc<ChainFrame>> = Lazy::new(|| Arc::new(frame_from(&inputs()["frame2"])));
pub static PRICED: Lazy<PricedChain> = Lazy::new(|| price_chain_arc(FRAME.clone(), &cfg(), Some(now()), "black-76").unwrap());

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
    println!("{label}: max relative difference {m:.3e}");
    m
}

/// `check_tol` at rtol 1e-9 with an absolute floor of 1e-12 (for values that are zero up to rounding).
pub fn check(label: &str, rust: &Value, python: &Value) -> f64 {
    check_tol(label, rust, python, 1e-9, 1e-12)
}

/// The 30-day hourly harness history (seed 2); chains are stored for the frames from 12:00 on.
pub fn move_history() -> Vec<(Dt, Snapshot)> {
    inputs()["move_history"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            let fr = frame_from(v);
            (fr.ts, Snapshot::Raw(Arc::new(fr)))
        })
        .collect()
}

/// The fake samples of gen_quant.py (only ret_1d among the features).
pub fn fake_samples() -> Vec<Sample> {
    inputs()["move_fake"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let d = day(r[0].as_str().unwrap());
            let mut features = [f64::NAN; 28];
            features[0] = f(&r[1]);
            Sample {
                ts: dt(&format!("{}T15:15:00+05:30", r[0].as_str().unwrap())),
                day: d,
                spot: 20000.0,
                features,
                move_: f(&r[2]),
                move_points: f(&r[3]),
                regime: r[4].as_str().unwrap().to_string(),
                weekday: r[5].as_u64().unwrap() as u32,
            }
        })
        .collect()
}

