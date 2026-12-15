//! Range calibration from the track record, kept in the desk's memory (calibration.py).

use parking_lot::Mutex;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

struct Cal {
    scales: BTreeMap<String, f64>,
    info: BTreeMap<String, Map<String, Value>>,
}

static STATE: Mutex<Cal> = Mutex::new(Cal { scales: BTreeMap::new(), info: BTreeMap::new() });

pub fn scale(name: &str) -> f64 {
    STATE.lock().scales.get(name).copied().unwrap_or(1.0)
}

pub fn info() -> Map<String, Value> {
    let s = STATE.lock();
    s.info.iter().map(|(k, v)| (k.clone(), Value::Object(v.clone()))).collect()
}

/// `set_scale(name, value, **details)`; `None` removes it.
pub fn set_scale(name: &str, value: Option<f64>, details: Map<String, Value>) {
    let mut s = STATE.lock();
    match value {
        None => {
            s.scales.remove(name);
            s.info.remove(name);
        }
        Some(v) => {
            s.scales.insert(name.to_string(), v);
            let mut m = Map::new();
            m.insert("scale".into(), serde_json::json!(v));
            for (k, val) in details {
                m.insert(k, val);
            }
            s.info.insert(name.to_string(), m);
        }
    }
}

pub fn reset() {
    let mut s = STATE.lock();
    s.scales.clear();
    s.info.clear();
}

/// Spread `values` around their median by `s` (1.0 returns them unchanged).
pub fn widen(values: &[f64], s: f64) -> Vec<f64> {
    if s == 1.0 || values.is_empty() {
        return values.to_vec();
    }
    let mid = crate::num::np_median(values);
    values.iter().map(|&x| mid + s * (x - mid)).collect()
}
