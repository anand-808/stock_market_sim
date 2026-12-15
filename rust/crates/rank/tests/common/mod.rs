//! Shared test inputs: rust/golden/data/rank.json holds the frames and histories that other modules make in
//! Python, stored by python/golden/gen_rank.py.
#![allow(dead_code)]

use chrono::{NaiveDate, NaiveTime};
use dcore::clock::{parse_dt, Dt};
use dcore::config::Settings;
use dcore::model::{ChainFrame, ChainRow, Event};
use once_cell::sync::Lazy;
use quant::util::Bar;
use serde_json::{json, Value};
use store::news::NewsItem;

pub static DATA: Lazy<Value> = Lazy::new(|| {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../golden/data/rank.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("run python/golden/gen_rank.py")).unwrap()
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

pub fn day(s: &str) -> NaiveDate {
    NaiveDate::parse_from_str(&s[..10], "%Y-%m-%d").unwrap()
}

pub fn dt(s: &str) -> Dt {
    parse_dt(s, &cfg()).unwrap()
}

pub fn at(month: u32, d: u32, hh: u32, mm: u32) -> Dt {
    dcore::clock::combine(NaiveDate::from_ymd_opt(2026, month, d).unwrap(), NaiveTime::from_hms_opt(hh, mm, 0).unwrap(), &cfg())
}

/// A frame stored by `compact_frame` in gen_rank.py.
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

pub fn frame(name: &str) -> ChainFrame {
    let v = &inputs()["frames"][name];
    assert!(v.is_object(), "no stored frame {name}");
    frame_from(v)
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

pub fn stored_bars(name: &str) -> Vec<Bar> {
    bars_from(&inputs()["bars"][name])
}

/// The shipped history before a day (ISO text).
pub fn real_bars(before: &str) -> Vec<Bar> {
    dcore::trained::history_bars().into_iter().filter(|b| b.day.as_str() < before).collect()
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

pub fn news(ts: Dt, headline: &str) -> NewsItem {
    store::news::make_item(&ts, headline, "manual", None, None, None, &cfg()).unwrap()
}

pub fn news_from(v: &Value) -> Vec<NewsItem> {
    v.as_array().unwrap().iter().map(|n| news(dt(n["ts"].as_str().unwrap()), n["headline"].as_str().unwrap())).collect()
}

/// Compare with Python's answer at rtol 1e-9, atol 1e-9, object keys in the same order; panics listing the
/// differences. Returns the largest relative difference.
pub fn check(name: &str, rust: &Value, py: &Value) -> f64 {
    let mut out = vec![];
    dcore::pyjson::json_diff(rust, py, 1e-9, 1e-9, name, &mut out, 20);
    if out.is_empty() {
        key_order(rust, py, name, &mut out);
    }
    assert!(out.is_empty(), "{name}: {} difference(s):\n{}", out.len(), out.join("\n"));
    max_rel(rust, py)
}

fn key_order(a: &Value, b: &Value, path: &str, out: &mut Vec<String>) {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            let kx: Vec<&String> = x.keys().filter(|k| !(dcore::pyjson::is_extension_key(k) && !y.contains_key(k.as_str()))).collect();
            let ky: Vec<&String> = y.keys().filter(|k| !(dcore::pyjson::is_extension_key(k) && !x.contains_key(k.as_str()))).collect();
            if kx != ky {
                out.push(format!("{path}: key order {kx:?} != {ky:?}"));
            }
            for (k, v) in x {
                if let Some(w) = y.get(k) {
                    key_order(v, w, &format!("{path}.{k}"), out);
                }
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            for (i, (v, w)) in x.iter().zip(y).enumerate() {
                key_order(v, w, &format!("{path}[{i}]"), out);
            }
        }
        _ => {}
    }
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
