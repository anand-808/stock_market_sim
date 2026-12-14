//! Shared helpers of the misc tests: the golden file, bars from JSON, and column summaries like gen_misc.py's.
#![allow(dead_code)]

use dcore::num::np_sum;
use misc::npcore::Bars;
use serde_json::Value;
use std::sync::OnceLock;

pub fn golden() -> &'static Value {
    static G: OnceLock<Value> = OnceLock::new();
    G.get_or_init(|| {
        let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../golden/data/misc.json");
        serde_json::from_str(&std::fs::read_to_string(p).expect("run python/golden/gen_misc.py")).unwrap()
    })
}

pub fn fl(v: &Value) -> Vec<f64> {
    v.as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect()
}

pub fn il(v: &Value) -> Vec<i64> {
    v.as_array().unwrap().iter().map(|x| x.as_i64().unwrap()).collect()
}

pub fn bars(j: &Value) -> Bars {
    Bars::new(il(&j["ts"]), fl(&j["o"]), fl(&j["h"]), fl(&j["l"]), fl(&j["c"]))
}

/// Runs [start, end) of non-finite values.
pub fn nan_runs(v: &[f64]) -> Vec<(usize, usize)> {
    let mut runs = vec![];
    let mut i = 0;
    while i < v.len() {
        if !v[i].is_finite() {
            let mut j = i;
            while j < v.len() && !v[j].is_finite() {
                j += 1;
            }
            runs.push((i, j));
            i = j;
        } else {
            i += 1;
        }
    }
    runs
}

/// Compares a column with gen_misc.py's summary; returns the largest relative difference seen, or an error.
pub fn check_summary(name: &str, v: &[f64], s: &Value, rtol: f64) -> Result<f64, String> {
    if v.len() as u64 != s["n"].as_u64().unwrap() {
        return Err(format!("{name}: length {} != {}", v.len(), s["n"]));
    }
    let runs: Vec<(usize, usize)> =
        s["nan_runs"].as_array().unwrap().iter().map(|r| (r[0].as_u64().unwrap() as usize, r[1].as_u64().unwrap() as usize)).collect();
    let mine = nan_runs(v);
    if mine != runs {
        return Err(format!("{name}: missing values differ: {:?} vs {:?}", &mine[..mine.len().min(6)], &runs[..runs.len().min(6)]));
    }
    let fin: Vec<f64> = v.iter().copied().filter(|x| x.is_finite()).collect();
    let abs: Vec<f64> = fin.iter().map(|x| x.abs()).collect();
    let mut worst = 0.0f64;
    let mut cmp = |what: String, a: f64, b: f64| -> Result<(), String> {
        let d = (a - b).abs();
        let rel = d / a.abs().max(b.abs()).max(1e-300);
        if d > 1e-9 && rel > worst {
            worst = rel;
        }
        if d > 1e-9 + rtol * a.abs().max(b.abs()) {
            return Err(format!("{name}: {what}: {a} != {b}"));
        }
        Ok(())
    };
    // the sums use a scale so values near zero are compared against the column's size
    let scale = np_sum(&abs);
    let sum = np_sum(&fin);
    let want = s["sum"].as_f64().unwrap();
    if (sum - want).abs() > 1e-9 + rtol * scale.max(1.0) {
        return Err(format!("{name}: sum {sum} != {want}"));
    }
    cmp("abs_sum".into(), scale, s["abs_sum"].as_f64().unwrap())?;
    for pair in s["sample"].as_array().unwrap() {
        let i = pair[0].as_u64().unwrap() as usize;
        match pair[1].as_f64() {
            None => {
                if v[i].is_finite() {
                    return Err(format!("{name}[{i}]: {} where Python has no value", v[i]));
                }
            }
            Some(x) => cmp(format!("[{i}]"), v[i], x)?,
        }
    }
    Ok(worst)
}
