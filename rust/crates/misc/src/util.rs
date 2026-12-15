//! Small Python-compatible helpers shared by the modules of this crate: `str()` of JSON values, float
//! format specs, `str.strip()`, hex and URL-safe base64, random bytes, `~` expansion and an injectable
//! environment (the `env=` argument of the Python functions).

use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// The `env` argument of the Python functions: `None` reads the process environment (`os.environ`).
pub type Env<'a> = Option<&'a HashMap<String, String>>;

/// `env.get(key, "")`.
pub fn env_get(env: Env, key: &str) -> String {
    match env {
        Some(map) => map.get(key).cloned().unwrap_or_default(),
        None => std::env::var(key).unwrap_or_default(),
    }
}

/// Python `str.isspace()` for one character.
pub fn py_isspace(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// Python `str.strip()`.
pub fn py_strip(s: &str) -> &str {
    s.trim_matches(py_isspace)
}

/// Python `str.rstrip()`.
pub fn py_rstrip(s: &str) -> &str {
    s.trim_end_matches(py_isspace)
}

/// `Path(p).expanduser()`.
pub fn expand_user(p: &Path) -> PathBuf {
    let text = p.to_string_lossy();
    if text == "~" || text.starts_with("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            let rest = text.trim_start_matches('~').trim_start_matches('/');
            return if rest.is_empty() { PathBuf::from(home) } else { Path::new(&home).join(rest) };
        }
    }
    p.to_path_buf()
}

/// `repr(str)`.
pub fn py_repr_str(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

fn num_text(n: &serde_json::Number) -> String {
    if let Some(i) = n.as_i64() {
        i.to_string()
    } else if let Some(u) = n.as_u64() {
        u.to_string()
    } else {
        dcore::pyjson::py_float_repr(n.as_f64().unwrap_or(f64::NAN))
    }
}

/// `repr()` of a value loaded by `json.loads`.
pub fn py_repr(v: &Value) -> String {
    match v {
        Value::String(s) => py_repr_str(s),
        Value::Array(a) => format!("[{}]", a.iter().map(py_repr).collect::<Vec<_>>().join(", ")),
        Value::Object(m) => format!(
            "{{{}}}",
            m.iter().map(|(k, x)| format!("{}: {}", py_repr_str(k), py_repr(x))).collect::<Vec<_>>().join(", ")
        ),
        other => py_str(other),
    }
}

/// `str()` of a value loaded by `json.loads` (None, True/False, `1`, `1.0`, strings as they are).
pub fn py_str(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(b) => if *b { "True" } else { "False" }.into(),
        Value::Number(n) => num_text(n),
        Value::String(s) => s.clone(),
        other => py_repr(other),
    }
}

/// `float(value)` for a JSON value; None when Python would raise (TypeError/ValueError).
pub fn py_float(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::String(s) => py_float_str(s),
        _ => None,
    }
}

/// `float(text)`: surrounding whitespace, `_` between digits, `inf`/`nan` in any case.
pub fn py_float_str(s: &str) -> Option<f64> {
    let t = py_strip(s);
    if t.is_empty() || t.starts_with('_') || t.ends_with('_') || t.contains("__") {
        return None;
    }
    let cleaned: String = t.chars().filter(|&c| c != '_').collect();
    if t.contains('_') {
        // an underscore must sit between two digits
        let b: Vec<char> = t.chars().collect();
        for (i, &c) in b.iter().enumerate() {
            if c == '_' && !(i > 0 && b[i - 1].is_ascii_digit() && i + 1 < b.len() && b[i + 1].is_ascii_digit()) {
                return None;
            }
        }
    }
    let lower = cleaned.to_ascii_lowercase();
    let body = lower.trim_start_matches(['+', '-']);
    if !matches!(body, "inf" | "infinity" | "nan") && !body.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | '+' | '-')) {
        return None;
    }
    cleaned.parse::<f64>().ok()
}

/// `int(text)` (base 10): surrounding whitespace, a sign, `_` between digits.
pub fn py_int_str(s: &str) -> Option<i64> {
    let t = py_strip(s);
    let (neg, digits) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    if digits.is_empty() || digits.starts_with('_') || digits.ends_with('_') || digits.contains("__") {
        return None;
    }
    if !digits.chars().all(|c| c.is_ascii_digit() || c == '_') {
        return None;
    }
    let clean: String = digits.chars().filter(|&c| c != '_').collect();
    let v: i64 = clean.parse().ok()?;
    Some(if neg { -v } else { v })
}

/// Python's `len()` of a JSON value (0 where Python would raise).
pub fn py_len(v: &Value) -> usize {
    match v {
        Value::Array(a) => a.len(),
        Value::Object(m) => m.len(),
        Value::String(s) => s.chars().count(),
        _ => 0,
    }
}

fn group_thousands(int_part: &str) -> String {
    let b = int_part.as_bytes();
    let mut out = String::with_capacity(b.len() + b.len() / 3);
    for (i, &c) in b.iter().enumerate() {
        if i > 0 && (b.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c as char);
    }
    out
}

/// `format(x, spec)` for the fixed-point specs the desk uses: `[+][,].Nf` (e.g. `,.0f`, `+,.0f`, `.2f`).
pub fn format_fixed(x: f64, spec: &str) -> String {
    let plus = spec.starts_with('+');
    let rest = spec.trim_start_matches('+');
    let comma = rest.starts_with(',');
    let rest = rest.trim_start_matches(',');
    let prec: usize = rest.trim_start_matches('.').trim_end_matches('f').parse().unwrap_or(6);
    if x.is_nan() {
        return if plus { "+nan".into() } else { "nan".into() };
    }
    if x.is_infinite() {
        let s = if x > 0.0 { if plus { "+inf" } else { "inf" } } else { "-inf" };
        return s.into();
    }
    let body = format!("{:.*}", prec, x.abs());
    let neg = x.is_sign_negative();
    let body = if comma {
        match body.split_once('.') {
            Some((i, f)) => format!("{}.{}", group_thousands(i), f),
            None => group_thousands(&body),
        }
    } else {
        body
    };
    let sign = if neg { "-" } else if plus { "+" } else { "" };
    format!("{sign}{body}")
}

/// `format(x, "g")` (6 significant digits, trailing zeros removed, exponent form outside 1e-4..1e6).
pub fn format_g(x: f64) -> String {
    format_g_prec(x, 6)
}

/// `format(x, ".{prec}g")`.
pub fn format_g_prec(x: f64, prec: usize) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf".into() } else { "-inf".into() };
    }
    let p = prec.max(1);
    if x == 0.0 {
        return if x.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    // exponent after rounding to p significant digits
    let sci = format!("{:.*e}", p - 1, x);
    let (mant, exp) = sci.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    if exp >= -4 && exp < p as i32 {
        let decimals = (p as i32 - 1 - exp).max(0) as usize;
        let fixed = format!("{:.*}", decimals, x);
        if fixed.contains('.') {
            fixed.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            fixed
        }
    } else {
        let m = if mant.contains('.') { mant.trim_end_matches('0').trim_end_matches('.') } else { mant };
        format!("{}e{}{:02}", m, if exp < 0 { '-' } else { '+' }, exp.abs())
    }
}

/// Lower-case hex of bytes (`bytes.hex()`).
pub fn hex(bytes: &[u8]) -> String {
    const D: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(D[(b >> 4) as usize] as char);
        s.push(D[(b & 15) as usize] as char);
    }
    s
}

/// `bytes.fromhex(text)`: pairs of hex digits, ASCII whitespace allowed between pairs.
pub fn from_hex(text: &str) -> Option<Vec<u8>> {
    let mut out = vec![];
    let mut chars = text.chars().peekable();
    loop {
        while matches!(chars.peek(), Some(c) if matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')) {
            chars.next();
        }
        let Some(a) = chars.next() else { break };
        let b = chars.next()?;
        let hi = a.to_digit(16)?;
        let lo = b.to_digit(16)?;
        out.push((hi * 16 + lo) as u8);
    }
    Some(out)
}

/// URL-safe base64 without padding (`secrets.token_urlsafe`).
pub fn b64url_nopad(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut s = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = match chunk.len() {
            3 => (chunk[0] as u32) << 16 | (chunk[1] as u32) << 8 | chunk[2] as u32,
            2 => (chunk[0] as u32) << 16 | (chunk[1] as u32) << 8,
            _ => (chunk[0] as u32) << 16,
        };
        let chars = chunk.len() + 1;
        for i in 0..chars {
            s.push(A[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    s
}

/// `secrets.token_bytes(n)`.
pub fn random_bytes(n: usize) -> Vec<u8> {
    let mut v = vec![0u8; n];
    getrandom::getrandom(&mut v).expect("the system random source failed");
    v
}

/// `hmac.compare_digest` (constant time for equal lengths).
pub fn compare_digest(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

/// `datetime.fromisoformat(text)` reduced to its wall-clock time and offset (None when Python would raise).
pub fn parse_iso_wall(text: &str) -> Option<(chrono::NaiveDateTime, Option<chrono::FixedOffset>)> {
    use chrono::DateTime;
    let t = text.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(t) {
        return Some((dt.naive_local(), Some(*dt.offset())));
    }
    for fmt in ["%Y-%m-%dT%H:%M:%S%.f%:z", "%Y-%m-%d %H:%M:%S%.f%:z", "%Y-%m-%dT%H:%M%:z", "%Y-%m-%d %H:%M%:z",
        "%Y-%m-%dT%H:%M:%S%.f%z", "%Y-%m-%dT%H:%M%z"] {
        if let Ok(dt) = DateTime::parse_from_str(t, fmt) {
            return Some((dt.naive_local(), Some(*dt.offset())));
        }
    }
    if let Some(stripped) = t.strip_suffix('Z') {
        if let Some(n) = dcore::clock::parse_naive(stripped) {
            return Some((n, Some(chrono::FixedOffset::east_opt(0).unwrap())));
        }
    }
    if t.len() < 10 || t.as_bytes().get(4) != Some(&b'-') {
        return None;
    }
    dcore::clock::parse_naive(t).map(|n| (n, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_like_python() {
        assert_eq!(format_fixed(-1234.5, ",.0f"), "-1,234");
        assert_eq!(format_fixed(1520.0, "+,.0f"), "+1,520");
        assert_eq!(format_fixed(0.42, ".2f"), "0.42");
        assert_eq!(format_fixed(1234567.891, ",.2f"), "1,234,567.89");
        assert_eq!(format_fixed(-0.4, ",.0f"), "-0");
        assert_eq!(b64url_nopad(&[0xfb, 0xff]), "-_8");
        assert_eq!(b64url_nopad(&[1, 2, 3]), "AQID");
        assert_eq!(from_hex("0a ff"), Some(vec![10, 255]));
        assert_eq!(from_hex("0"), None);
        assert_eq!(py_int_str(" 1_000 "), Some(1000));
        assert_eq!(py_int_str("1__0"), None);
        assert_eq!(py_float_str("1e3"), Some(1000.0));
        assert_eq!(py_float_str("abc"), None);
        assert_eq!(format_g(100.0 * 0.07), "7");
        assert_eq!(format_g(2.0), "2");
        assert_eq!(format_g(0.1234567), "0.123457");
        assert_eq!(format_g(1234567.0), "1.23457e+06");
        assert_eq!(format_g(0.00001), "1e-05");
        assert_eq!(format_g(2.5), "2.5");
        assert_eq!(py_repr(&serde_json::json!(["a", 1, 1.5, null])), "['a', 1, 1.5, None]");
    }
}
