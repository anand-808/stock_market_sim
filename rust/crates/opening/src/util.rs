//! Helpers shared by the modules of this crate: a Python-like error (type name and message) and small
//! SQLite and formatting helpers.

use rusqlite::types::ValueRef;
use serde_json::{Map, Value};
use std::fmt;

/// An exception as the Python code raises it: its type name (`ValueError`, ...) and message. Messages that
/// reach the page or the notes are `f"{type(err).__name__}: {err}"`, so both parts are kept.
#[derive(Clone, Debug, PartialEq)]
pub struct PyErr {
    pub kind: String,
    pub msg: String,
}

impl PyErr {
    pub fn new(kind: &str, msg: impl Into<String>) -> Self {
        PyErr { kind: kind.into(), msg: msg.into() }
    }
    pub fn value(msg: impl Into<String>) -> Self {
        Self::new("ValueError", msg)
    }
    pub fn key(msg: impl Into<String>) -> Self {
        Self::new("KeyError", msg)
    }
    /// `f"{type(err).__name__}: {err}"`.
    pub fn described(&self) -> String {
        format!("{}: {}", self.kind, self.msg)
    }
}

impl fmt::Display for PyErr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for PyErr {}

impl From<rusqlite::Error> for PyErr {
    fn from(e: rusqlite::Error) -> Self {
        PyErr::new("OperationalError", e.to_string())
    }
}

impl From<store::util::StoreError> for PyErr {
    fn from(e: store::util::StoreError) -> Self {
        match e {
            store::util::StoreError::Value(m) => PyErr::value(m),
            store::util::StoreError::Key(m) => PyErr::key(format!("{m:?}")),
            store::util::StoreError::Sql(e) => e.into(),
            store::util::StoreError::Io(m) => PyErr::new("OSError", m),
            store::util::StoreError::NotImplemented(m) => PyErr::new("NotImplementedError", m),
        }
    }
}

impl From<std::io::Error> for PyErr {
    fn from(e: std::io::Error) -> Self {
        PyErr::new("OSError", e.to_string())
    }
}

pub type PyResult<T> = Result<T, PyErr>;

/// A SQLite value as JSON (REAL as float, INTEGER as int, TEXT as string, NULL as null).
pub fn sql_json(v: ValueRef<'_>) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::from(i),
        ValueRef::Real(x) => serde_json::Number::from_f64(x).map(Value::Number).unwrap_or(Value::Null),
        ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => Value::String(String::from_utf8_lossy(b).into_owned()),
    }
}

/// `dict(zip(names, row))` of a query row.
pub fn row_map(row: &rusqlite::Row<'_>, names: &[String]) -> rusqlite::Result<Map<String, Value>> {
    let mut m = Map::new();
    for (i, n) in names.iter().enumerate() {
        m.insert(n.clone(), sql_json(row.get_ref(i)?));
    }
    Ok(m)
}

/// A JSON value as a SQLite parameter.
pub fn json_sql(v: &Value) -> rusqlite::types::Value {
    use rusqlite::types::Value as S;
    match v {
        Value::Null => S::Null,
        Value::Bool(b) => S::Integer(*b as i64),
        Value::Number(n) => match n.as_i64() {
            Some(i) => S::Integer(i),
            None => n.as_f64().map(S::Real).unwrap_or(S::Null),
        },
        Value::String(s) => S::Text(s.clone()),
        other => S::Text(other.to_string()),
    }
}

/// An f64 as JSON; NaN and infinities as null (a SQLite REAL can hold neither).
pub fn jf(x: f64) -> Value {
    dcore::pyjson::fnum(x)
}

/// Python's `format(x, spec)` for fixed-point specs (`.2f`, `+.1f`, `,.0f`, `+,.0f`).
pub fn fmt(x: f64, spec: &str) -> String {
    misc::util::format_fixed(x, spec)
}
