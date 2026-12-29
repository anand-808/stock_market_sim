//! JSON helpers for code ported from Python dicts: typed getters with defaults, Python's `repr(float)` and
//! `json.dumps` text (for files the Python desk also reads and for hashes over JSON text).

use serde_json::{Map, Value};

/// `float.__repr__`: shortest round-trip digits, decimal between 1e-4 and 1e16, else `1e-05` style.
pub fn py_float_repr(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf".into() } else { "-inf".into() };
    }
    if x == 0.0 {
        return if x.is_sign_negative() { "-0.0".into() } else { "0.0".into() };
    }
    let e = format!("{:e}", x); // e.g. "-1.2345e3", "1e-7"
    let (mant, exp) = e.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    let neg = mant.starts_with('-');
    let digits: String = mant.chars().filter(|c| c.is_ascii_digit()).collect();
    let sign = if neg { "-" } else { "" };
    if (-4..16).contains(&exp) {
        let n = digits.len() as i32;
        let point = exp + 1; // digits before the decimal point
        let body = if point <= 0 {
            format!("0.{}{}", "0".repeat((-point) as usize), digits)
        } else if point >= n {
            format!("{}{}.0", digits, "0".repeat((point - n) as usize))
        } else {
            format!("{}.{}", &digits[..point as usize], &digits[point as usize..])
        };
        format!("{sign}{body}")
    } else {
        let m = if digits.len() == 1 { digits.clone() } else { format!("{}.{}", &digits[..1], &digits[1..]) };
        let es = if exp < 0 { format!("-{:02}", -exp) } else { format!("+{:02}", exp) };
        format!("{sign}{m}e{es}")
    }
}

/// `json.dumps(value)` text with Python's default separators (`", "`, `": "`) or `indent`, ASCII only.
pub fn py_dumps(v: &Value, indent: Option<usize>) -> String {
    let mut out = String::new();
    write_value(v, indent, 0, &mut out, ", ", ": ");
    out
}

/// `json.dumps(value, separators=(",", ":"))`.
pub fn py_dumps_compact(v: &Value) -> String {
    let mut out = String::new();
    write_value(v, None, 0, &mut out, ",", ":");
    out
}

/// `json.dumps(value, sort_keys=True)`.
pub fn py_dumps_sorted(v: &Value) -> String {
    py_dumps(&sort_keys(v), None)
}

pub fn sort_keys(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            let mut out = Map::new();
            for k in keys {
                out.insert(k.clone(), sort_keys(&m[k]));
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(sort_keys).collect()),
        other => other.clone(),
    }
}

fn write_str(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (c as u32) > 0x7e => {
                let mut buf = [0u16; 2];
                for u in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{:04x}", u));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_value(v: &Value, indent: Option<usize>, level: usize, out: &mut String, item_sep: &str, key_sep: &str) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                out.push_str(&i.to_string());
            } else if let Some(u) = n.as_u64() {
                out.push_str(&u.to_string());
            } else {
                let f = n.as_f64().unwrap_or(f64::NAN);
                let r = py_float_repr(f);
                out.push_str(match r.as_str() {
                    "nan" => "NaN",
                    "inf" => "Infinity",
                    "-inf" => "-Infinity",
                    _ => &r,
                });
            }
        }
        Value::String(s) => write_str(s, out),
        Value::Array(a) => {
            if a.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(if indent.is_some() { "," } else { item_sep });
                }
                if let Some(w) = indent {
                    out.push('\n');
                    out.push_str(&" ".repeat(w * (level + 1)));
                }
                write_value(x, indent, level + 1, out, item_sep, key_sep);
            }
            if let Some(w) = indent {
                out.push('\n');
                out.push_str(&" ".repeat(w * level));
            }
            out.push(']');
        }
        Value::Object(m) => {
            if m.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            for (i, (k, x)) in m.iter().enumerate() {
                if i > 0 {
                    out.push_str(if indent.is_some() { "," } else { item_sep });
                }
                if let Some(w) = indent {
                    out.push('\n');
                    out.push_str(&" ".repeat(w * (level + 1)));
                }
                write_str(k, out);
                out.push_str(key_sep);
                write_value(x, indent, level + 1, out, item_sep, key_sep);
            }
            if let Some(w) = indent {
                out.push('\n');
                out.push_str(&" ".repeat(w * level));
            }
            out.push('}');
        }
    }
}

/// Typed access to a JSON object with Python-like defaults (`d.get(k, default)`).
pub trait Get {
    fn f(&self, key: &str) -> Option<f64>;
    fn f_or(&self, key: &str, default: f64) -> f64 {
        self.f(key).unwrap_or(default)
    }
    fn i(&self, key: &str) -> Option<i64>;
    fn i_or(&self, key: &str, default: i64) -> i64 {
        self.i(key).unwrap_or(default)
    }
    fn s(&self, key: &str) -> Option<&str>;
    fn s_or<'a>(&'a self, key: &str, default: &'a str) -> &'a str {
        self.s(key).unwrap_or(default)
    }
    fn b(&self, key: &str) -> Option<bool>;
    /// Python truthiness of the value under `key` (missing is False).
    fn truthy(&self, key: &str) -> bool;
}

/// Python truthiness of a JSON value.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|x| x != 0.0).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

impl Get for Value {
    fn f(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(|v| v.as_f64())
    }
    fn i(&self, key: &str) -> Option<i64> {
        self.get(key).and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|x| x as i64)))
    }
    fn s(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(|v| v.as_str())
    }
    fn b(&self, key: &str) -> Option<bool> {
        self.get(key).and_then(|v| v.as_bool())
    }
    fn truthy(&self, key: &str) -> bool {
        self.get(key).map(truthy).unwrap_or(false)
    }
}

impl Get for Map<String, Value> {
    fn f(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(|v| v.as_f64())
    }
    fn i(&self, key: &str) -> Option<i64> {
        self.get(key).and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|x| x as i64)))
    }
    fn s(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(|v| v.as_str())
    }
    fn b(&self, key: &str) -> Option<bool> {
        self.get(key).and_then(|v| v.as_bool())
    }
    fn truthy(&self, key: &str) -> bool {
        self.get(key).map(truthy).unwrap_or(false)
    }
}

/// A finite float as JSON, None/NaN/inf as null.
pub fn fnum(x: f64) -> Value {
    crate::model::nan_json(x)
}

/// An optional float as JSON (None and non-finite become null).
pub fn onum(x: Option<f64>) -> Value {
    x.map(fnum).unwrap_or(Value::Null)
}

/// Keys the Rust desk adds to answers that the Python version never had (the strategy expiry picker, the
/// simulator's archive, per-position payoff curves and exit GTTs). The golden comparisons skip them when only
/// one side has them; every other key still has to match.
pub const RUST_EXTENSION_KEYS: &[&str] = &[
    "strategy_expiry",
    "strategy_days_to_expiry",
    "strategy_expiries",
    "strategy_volatility",
    "chain_far",
    "day_change_pct",
    "day_oi_change_pct",
    "archived",
    "archived_on",
    "archive",
    "position_curves",
    "exit_gtts",
    "exit_gtt_seq",
    "advice",
    "day_from",
    "leg_spec",
    "saved_in_file",
    "setup_steps",
    "token_shared",
];

/// Whether `key` is one of the Rust-only extension keys.
pub fn is_extension_key(key: &str) -> bool {
    RUST_EXTENSION_KEYS.contains(&key)
}

/// Compare two JSON documents with a relative/absolute float tolerance; returns the first differences found.
pub fn json_diff(a: &Value, b: &Value, rtol: f64, atol: f64, path: &str, out: &mut Vec<String>, limit: usize) {
    if out.len() >= limit {
        return;
    }
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (x.as_f64().unwrap(), y.as_f64().unwrap());
            if (x - y).abs() > atol + rtol * x.abs().max(y.abs()) {
                out.push(format!("{path}: {x} != {y}"));
            }
        }
        (Value::Object(x), Value::Object(y)) => {
            for (k, xv) in x {
                match y.get(k) {
                    Some(yv) => json_diff(xv, yv, rtol, atol, &format!("{path}.{k}"), out, limit),
                    None if is_extension_key(k) => {}
                    None => out.push(format!("{path}.{k}: missing on the right")),
                }
            }
            for k in y.keys() {
                if !x.contains_key(k) && !is_extension_key(k) {
                    out.push(format!("{path}.{k}: missing on the left"));
                }
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            if x.len() != y.len() {
                out.push(format!("{path}: length {} != {}", x.len(), y.len()));
                return;
            }
            for (i, (xv, yv)) in x.iter().zip(y).enumerate() {
                json_diff(xv, yv, rtol, atol, &format!("{path}[{i}]"), out, limit);
            }
        }
        _ => {
            if a != b {
                out.push(format!("{path}: {a} != {b}"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repr_like_python() {
        assert_eq!(py_float_repr(1.0), "1.0");
        assert_eq!(py_float_repr(24000.0), "24000.0");
        assert_eq!(py_float_repr(1e-5), "1e-05");
        assert_eq!(py_float_repr(0.0001), "0.0001");
        assert_eq!(py_float_repr(1e16), "1e+16");
        assert_eq!(py_float_repr(123.456), "123.456");
        assert_eq!(py_float_repr(-2.5e-7), "-2.5e-07");
        assert_eq!(py_float_repr(1234567890123456.0), "1234567890123456.0");
    }
}
