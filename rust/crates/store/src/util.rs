//! Helpers shared by the store modules: errors, SQLite value access, Python-compatible text parsing and
//! formatting, a `csv` module look-alike, a small zip reader and a stop event for background loops.

use indexmap::IndexMap;
use rusqlite::types::ValueRef;
use serde_json::{Map, Value};
use std::fmt;

// --------------------------------------------------------------------------------------------
// Errors
// --------------------------------------------------------------------------------------------

/// Errors of the store modules. `Value` and `Key` stand for Python's `ValueError` and `KeyError`.
#[derive(Debug)]
pub enum StoreError {
    Sql(rusqlite::Error),
    Value(String),
    Key(String),
    Io(String),
    /// A feed that does not implement a call (Python's `NotImplementedError`), passed through the collector.
    NotImplemented(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Sql(e) => write!(f, "{e}"),
            StoreError::Value(m) | StoreError::Io(m) | StoreError::NotImplemented(m) => f.write_str(m),
            StoreError::Key(m) => write!(f, "{m:?}"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError::Sql(e)
    }
}

impl From<std::io::Error> for StoreError {
    fn from(e: std::io::Error) -> Self {
        StoreError::Io(e.to_string())
    }
}

pub type Result<T, E = StoreError> = std::result::Result<T, E>;

// --------------------------------------------------------------------------------------------
// SQLite values
// --------------------------------------------------------------------------------------------

/// `_db(value)`: SQLite value for a float, NULL for NaN.
pub fn db(x: f64) -> Option<f64> {
    if x.is_nan() {
        None
    } else {
        Some(x)
    }
}

/// `_num(value)`: NaN for NULL.
pub fn num(x: Option<f64>) -> f64 {
    x.unwrap_or(f64::NAN)
}

/// A REAL (or INTEGER) column as f64; NULL and text that is not a number give None.
pub fn get_f(row: &rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<Option<f64>> {
    Ok(match row.get_ref(idx)? {
        ValueRef::Null => None,
        ValueRef::Integer(i) => Some(i as f64),
        ValueRef::Real(f) => Some(f),
        ValueRef::Text(t) => std::str::from_utf8(t).ok().and_then(py_float),
        ValueRef::Blob(_) => None,
    })
}

/// An INTEGER column (REAL values truncated like Python's `int()`).
pub fn get_i(row: &rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<Option<i64>> {
    Ok(match row.get_ref(idx)? {
        ValueRef::Null => None,
        ValueRef::Integer(i) => Some(i),
        ValueRef::Real(f) => Some(f as i64),
        ValueRef::Text(t) => std::str::from_utf8(t).ok().and_then(|s| s.trim().parse().ok()),
        ValueRef::Blob(_) => None,
    })
}

/// A TEXT column (numbers are turned into their text form).
pub fn get_s(row: &rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<Option<String>> {
    Ok(match row.get_ref(idx)? {
        ValueRef::Null => None,
        ValueRef::Text(t) => Some(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Integer(i) => Some(i.to_string()),
        ValueRef::Real(f) => Some(dcore::pyjson::py_float_repr(f)),
        ValueRef::Blob(b) => Some(String::from_utf8_lossy(b).into_owned()),
    })
}

/// A SQLite value as the JSON value Python's `dict(row)` would give.
pub fn sql_to_json(v: ValueRef<'_>) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::from(i),
        ValueRef::Real(f) => dcore::pyjson::fnum(f),
        ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => Value::String(String::from_utf8_lossy(b).into_owned()),
    }
}

/// `dict(row)` for a whole row, keyed by the statement's column names.
pub fn row_to_map(row: &rusqlite::Row<'_>) -> rusqlite::Result<Map<String, Value>> {
    let stmt = row.as_ref();
    let mut out = Map::new();
    for i in 0..stmt.column_count() {
        out.insert(stmt.column_name(i)?.to_string(), sql_to_json(row.get_ref(i)?));
    }
    Ok(out)
}

/// A JSON value as a SQLite value (what Python's sqlite3 stores for the same Python object).
pub fn json_to_sql(v: Option<&Value>) -> rusqlite::types::Value {
    use rusqlite::types::Value as S;
    match v {
        None | Some(Value::Null) => S::Null,
        Some(Value::Bool(b)) => S::Integer(*b as i64),
        Some(Value::Number(n)) => match n.as_i64() {
            Some(i) => S::Integer(i),
            None => S::Real(n.as_f64().unwrap_or(f64::NAN)),
        },
        Some(Value::String(s)) => S::Text(s.clone()),
        Some(other) => S::Text(other.to_string()),
    }
}

// --------------------------------------------------------------------------------------------
// Python text conversions
// --------------------------------------------------------------------------------------------

/// Python's `float(text)`: surrounding whitespace allowed, `nan`/`inf`/`infinity` with a sign, `_` between digits.
pub fn py_float(text: &str) -> Option<f64> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    let (sign, body) = match t.as_bytes()[0] {
        b'-' => (-1.0, &t[1..]),
        b'+' => (1.0, &t[1..]),
        _ => (1.0, t),
    };
    match body.to_ascii_lowercase().as_str() {
        "nan" => return Some(f64::NAN),
        "inf" | "infinity" => return Some(sign * f64::INFINITY),
        _ => {}
    }
    if body.is_empty() || !body.bytes().all(|c| c.is_ascii_digit() || matches!(c, b'.' | b'e' | b'E' | b'+' | b'-' | b'_')) {
        return None;
    }
    let cleaned: String;
    let body = if body.contains('_') {
        let b = body.as_bytes();
        for (i, &c) in b.iter().enumerate() {
            if c == b'_' && !(i > 0 && i + 1 < b.len() && b[i - 1].is_ascii_digit() && b[i + 1].is_ascii_digit()) {
                return None;
            }
        }
        cleaned = body.replace('_', "");
        cleaned.as_str()
    } else {
        body
    };
    body.parse::<f64>().ok().map(|x| sign * x)
}

/// Python's `str(value)` for a JSON value (None, True, ints, float repr, text as is).
pub fn py_str(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(b) => if *b { "True" } else { "False" }.into(),
        Value::Number(n) => match n.as_i64() {
            Some(i) => i.to_string(),
            None => match n.as_u64() {
                Some(u) => u.to_string(),
                None => dcore::pyjson::py_float_repr(n.as_f64().unwrap_or(f64::NAN)),
            },
        },
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// `json.loads` for text written by Python's `json.dumps`: `NaN`, `Infinity` and `-Infinity` (outside strings)
/// become null, since a JSON value cannot hold them.
pub fn py_loads(text: &str) -> std::result::Result<Value, String> {
    match serde_json::from_str(text) {
        Ok(v) => Ok(v),
        Err(first) => {
            let mut out = String::with_capacity(text.len());
            let mut in_str = false;
            let mut escaped = false;
            let b = text.as_bytes();
            let mut i = 0;
            while i < b.len() {
                let c = b[i];
                if in_str {
                    out.push(c as char);
                    if escaped {
                        escaped = false;
                    } else if c == b'\\' {
                        escaped = true;
                    } else if c == b'"' {
                        in_str = false;
                    }
                    if c >= 0x80 {
                        // copy the rest of a multi-byte character untouched
                        out.pop();
                        let ch = text[i..].chars().next().unwrap();
                        out.push(ch);
                        i += ch.len_utf8();
                        continue;
                    }
                    i += 1;
                    continue;
                }
                let rest = &text[i..];
                if c == b'"' {
                    in_str = true;
                    out.push('"');
                    i += 1;
                } else if rest.starts_with("NaN") {
                    out.push_str("null");
                    i += 3;
                } else if rest.starts_with("-Infinity") {
                    out.push_str("null");
                    i += 9;
                } else if rest.starts_with("Infinity") {
                    out.push_str("null");
                    i += 8;
                } else {
                    let ch = rest.chars().next().unwrap();
                    out.push(ch);
                    i += ch.len_utf8();
                }
            }
            serde_json::from_str(&out).map_err(|_| first.to_string())
        }
    }
}

/// Python's `format(x, ".0f")`.
pub fn fmt_f0(x: f64) -> String {
    format!("{:.0}", dcore::num::py_round0(x))
}

/// Python's `format(n, ",")` (and `"+,"` with `plus`).
pub fn fmt_thousands(n: i64, plus: bool) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    if n < 0 {
        format!("-{out}")
    } else if plus {
        format!("+{out}")
    } else {
        out
    }
}

// --------------------------------------------------------------------------------------------
// csv (the Python module's default dialect)
// --------------------------------------------------------------------------------------------

/// `csv.reader(text)`: rows of fields; quoted fields may hold commas, quotes (doubled) and line breaks.
pub fn csv_rows(text: &str) -> Vec<Vec<String>> {
    let mut rows = vec![];
    let mut row: Vec<String> = vec![];
    let mut field = String::new();
    let mut in_quotes = false;
    let mut field_started = false; // something (even an empty quoted string) was seen in this field
    let mut chars = text.chars().peekable();
    let mut line_has_content = false;
    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(c);
            }
            continue;
        }
        match c {
            '"' if !field_started => {
                in_quotes = true;
                field_started = true;
                line_has_content = true;
            }
            ',' => {
                row.push(std::mem::take(&mut field));
                field_started = false;
                line_has_content = true;
            }
            '\r' | '\n' => {
                if c == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                if line_has_content || field_started || !field.is_empty() {
                    row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut row));
                } else {
                    rows.push(vec![]);
                }
                field_started = false;
                line_has_content = false;
            }
            _ => {
                field.push(c);
                field_started = true;
                line_has_content = true;
            }
        }
    }
    if line_has_content || field_started || !field.is_empty() || in_quotes {
        row.push(field);
        rows.push(row);
    }
    rows
}

/// One `csv.DictReader` record: header -> value, None where the row is short (`restval`). Extra fields are
/// dropped (they go under the `None` key in Python, which no caller reads).
pub type DictRow = IndexMap<String, Option<String>>;

/// `csv.DictReader(text)`: the header names and the records (blank lines skipped).
pub fn dict_reader(text: &str) -> (Vec<String>, Vec<DictRow>) {
    dict_reader_with(text, |h| h.to_string())
}

/// `csv.DictReader` with the header names passed through `rename` (e.g. stripped).
pub fn dict_reader_with(text: &str, rename: impl Fn(&str) -> String) -> (Vec<String>, Vec<DictRow>) {
    let mut rows = csv_rows(text).into_iter();
    let mut header: Option<Vec<String>> = None;
    for r in rows.by_ref() {
        if !r.is_empty() {
            header = Some(r.iter().map(|h| rename(h)).collect());
            break;
        }
    }
    let Some(header) = header else { return (vec![], vec![]) };
    let mut out = vec![];
    for r in rows {
        if r.is_empty() {
            continue;
        }
        let mut rec = DictRow::new();
        for (i, h) in header.iter().enumerate() {
            rec.insert(h.clone(), r.get(i).cloned());
        }
        out.push(rec);
    }
    (header, out)
}

/// Text without a leading UTF-8 byte-order mark (`encoding="utf-8-sig"`).
pub fn strip_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

/// One cell for [`csv_line`]: None is written empty, like Python's csv writer.
pub fn csv_cell(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        other => Some(py_str(other)),
    }
}

/// `csv.writer(...).writerow(cells)`: minimal quoting, `\r\n` line end.
pub fn csv_line(cells: &[Option<String>]) -> String {
    let mut out = String::new();
    for (i, cell) in cells.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        if let Some(s) = cell {
            if s.contains([',', '"', '\r', '\n']) || (s.is_empty() && cells.len() == 1) {
                out.push('"');
                out.push_str(&s.replace('"', "\"\""));
                out.push('"');
            } else {
                out.push_str(s);
            }
        }
    }
    out.push_str("\r\n");
    out
}

// --------------------------------------------------------------------------------------------
// zip (first member only; stored or deflated)
// --------------------------------------------------------------------------------------------

fn le16(b: &[u8], at: usize) -> Option<usize> {
    b.get(at..at + 2).map(|x| u16::from_le_bytes([x[0], x[1]]) as usize)
}

fn le32(b: &[u8], at: usize) -> Option<usize> {
    b.get(at..at + 4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]) as usize)
}

/// `zipfile.ZipFile(raw).read(namelist()[0])`: the first member of a zip archive (stored or deflated).
pub fn zip_first_member(raw: &[u8]) -> std::result::Result<Vec<u8>, String> {
    let bad = || "File is not a zip file".to_string();
    // End of central directory: the last "PK\x05\x06" within the trailing 64 KiB + 22 bytes.
    let lo = raw.len().saturating_sub(65_557);
    let eocd = (lo..raw.len().saturating_sub(21)).rev().find(|&i| raw[i..].starts_with(b"PK\x05\x06")).ok_or_else(bad)?;
    let entries = le16(raw, eocd + 10).ok_or_else(bad)?;
    let cd = le32(raw, eocd + 16).ok_or_else(bad)?;
    if entries == 0 {
        return Err("zip archive is empty".into());
    }
    if !raw.get(cd..).map(|x| x.starts_with(b"PK\x01\x02")).unwrap_or(false) {
        return Err(bad());
    }
    let method = le16(raw, cd + 10).ok_or_else(bad)?;
    let csize = le32(raw, cd + 20).ok_or_else(bad)?;
    let usize_ = le32(raw, cd + 24).ok_or_else(bad)?;
    let local = le32(raw, cd + 42).ok_or_else(bad)?;
    if !raw.get(local..).map(|x| x.starts_with(b"PK\x03\x04")).unwrap_or(false) {
        return Err(bad());
    }
    let start = local + 30 + le16(raw, local + 26).ok_or_else(bad)? + le16(raw, local + 28).ok_or_else(bad)?;
    let data = raw.get(start..start + csize).ok_or_else(bad)?;
    match method {
        0 => Ok(data.to_vec()),
        8 => {
            use std::io::Read;
            let mut out = Vec::with_capacity(usize_);
            flate2::read::DeflateDecoder::new(data).read_to_end(&mut out).map_err(|e| format!("Bad zip data: {e}"))?;
            Ok(out)
        }
        m => Err(format!("That compression method is not supported ({m})")),
    }
}

/// CRC-32 (IEEE), for zip files.
pub fn crc32(data: &[u8]) -> u32 {
    let mut h = flate2::Crc::new();
    h.update(data);
    h.sum()
}

/// A zip archive with one deflated member (what `zipfile.ZipFile(..., "w").writestr` makes, compressed).
pub fn zip_single(name: &str, data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(data).unwrap();
    let comp = enc.finish().unwrap();
    let crc = crc32(data);
    let mut out = Vec::new();
    let header = |out: &mut Vec<u8>, central: bool| {
        if central {
            out.extend_from_slice(b"PK\x01\x02");
            out.extend_from_slice(&20u16.to_le_bytes());
        } else {
            out.extend_from_slice(b"PK\x03\x04");
        }
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&8u16.to_le_bytes()); // deflate
        out.extend_from_slice(&0u16.to_le_bytes()); // time
        out.extend_from_slice(&0x21u16.to_le_bytes()); // date (1980-01-01)
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra
        if central {
            out.extend_from_slice(&0u16.to_le_bytes()); // comment
            out.extend_from_slice(&0u16.to_le_bytes()); // disk
            out.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
            out.extend_from_slice(&0u32.to_le_bytes()); // external attrs
            out.extend_from_slice(&0u32.to_le_bytes()); // local header offset
        }
        out.extend_from_slice(name.as_bytes());
    };
    header(&mut out, false);
    out.extend_from_slice(&comp);
    let cd = out.len();
    header(&mut out, true);
    let cd_len = out.len() - cd;
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(cd_len as u32).to_le_bytes());
    out.extend_from_slice(&(cd as u32).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

// --------------------------------------------------------------------------------------------
// threading.Event
// --------------------------------------------------------------------------------------------

/// Python's `threading.Event` for background loops: `set`, `is_set` and `wait(timeout)`.
#[derive(Default)]
pub struct StopEvent {
    flag: parking_lot::Mutex<bool>,
    cv: parking_lot::Condvar,
}

impl StopEvent {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&self) {
        *self.flag.lock() = true;
        self.cv.notify_all();
    }

    pub fn is_set(&self) -> bool {
        *self.flag.lock()
    }

    /// Waits up to `seconds` (or until set); returns whether the event is set.
    pub fn wait(&self, seconds: f64) -> bool {
        let mut g = self.flag.lock();
        if !*g {
            let dur = std::time::Duration::from_secs_f64(seconds.max(0.0));
            let _ = self.cv.wait_for(&mut g, dur);
        }
        *g
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_like_python() {
        let rows = csv_rows("a,b\r\n\"x, y\",\"q\"\"z\"\n\n1,\n");
        assert_eq!(rows, vec![vec!["a", "b"], vec!["x, y", "q\"z"], vec![], vec!["1", ""]]);
        assert_eq!(csv_line(&[Some("a,b".into()), None, Some("1".into())]), "\"a,b\",,1\r\n");
        let (h, recs) = dict_reader("x,y\n1\n");
        assert_eq!(h, vec!["x", "y"]);
        assert_eq!(recs[0]["y"], None);
    }

    #[test]
    fn floats_like_python() {
        assert_eq!(py_float(" 1_000.5 "), Some(1000.5));
        assert!(py_float("-").is_none());
        assert!(py_float("nan").unwrap().is_nan());
        assert_eq!(py_float("-Infinity"), Some(f64::NEG_INFINITY));
        assert!(py_float("1__0").is_none());
        assert_eq!(fmt_thousands(1234567, false), "1,234,567");
        assert_eq!(fmt_thousands(-1234, true), "-1,234");
        assert_eq!(fmt_thousands(12, true), "+12");
        assert_eq!(fmt_f0(2.5), "2");
        assert_eq!(fmt_f0(3.5), "4");
    }

    #[test]
    fn zip_roundtrip_and_nan_json() {
        let z = zip_single("f.csv", b"hello,world\n");
        assert_eq!(zip_first_member(&z).unwrap(), b"hello,world\n");
        assert_eq!(py_loads("{\"a\": NaN, \"b\": \"NaN\", \"c\": -Infinity}").unwrap()["b"], "NaN");
    }
}
