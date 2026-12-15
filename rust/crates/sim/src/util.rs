//! Small helpers shared by the sim modules: an injectable clock and Python-style conversions of JSON values.

use chrono::NaiveDate;
use dcore::clock::{now_local, parse_date, Dt};
use dcore::config::Settings;
use serde_json::Value;
use std::sync::Arc;

/// An injectable `now_local(cfg)` (tests and golden runs pin it).
pub type Clock = Arc<dyn Fn() -> Dt + Send + Sync>;

/// The clock's time, or `now_local(cfg)`.
pub fn now_from(clock: &Option<Clock>, cfg: &Settings) -> Dt {
    match clock {
        Some(c) => c(),
        None => now_local(cfg),
    }
}

/// `str(value)`.
pub fn py_str_v(v: &Value) -> String {
    misc::util::py_str(v)
}

/// `float(value)`; Err with Python's message where it would raise.
pub fn py_float_v(v: &Value) -> Result<f64, String> {
    misc::util::py_float(v).ok_or_else(|| match v {
        Value::String(s) => format!("could not convert string to float: {}", misc::util::py_repr_str(s)),
        other => format!("float() argument must be a string or a real number, not {}", py_type(other)),
    })
}

/// `int(value)`: floats truncate, strings parse as base-10 integers.
pub fn py_int_v(v: &Value) -> Result<i64, String> {
    match v {
        Value::Number(n) => match n.as_i64() {
            Some(i) => Ok(i),
            None => {
                let f = n.as_f64().unwrap_or(f64::NAN);
                if f.is_finite() {
                    Ok(f.trunc() as i64)
                } else {
                    Err("cannot convert float NaN or infinity to integer".into())
                }
            }
        },
        Value::Bool(b) => Ok(*b as i64),
        Value::String(s) => misc::util::py_int_str(s)
            .ok_or_else(|| format!("invalid literal for int() with base 10: {}", misc::util::py_repr_str(s))),
        other => Err(format!("int() argument must be a string, a bytes-like object or a real number, not {}", py_type(other))),
    }
}

/// `as_day(value)`: `date.fromisoformat(str(value).strip()[:10])`.
pub fn as_day_v(v: &Value) -> Result<NaiveDate, String> {
    let text = py_str_v(v);
    parse_date(&text).ok_or_else(|| format!("Invalid isoformat string: {}", misc::util::py_repr_str(text.trim())))
}

fn py_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "'NoneType'",
        Value::Bool(_) => "'bool'",
        Value::Number(_) => "'float'",
        Value::String(_) => "'str'",
        Value::Array(_) => "'list'",
        Value::Object(_) => "'dict'",
    }
}
