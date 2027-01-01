//! Feeds for the data logger, the simulator, and the live desk (feeds.py).
//!
//! [`BrokerFeed`] is the contract: `fetch_frame(now)` returns a ChainFrame. Live broker feeds also expose
//! `status()`, `search_instruments()`, `fetch_quote()`, `watch()` and `live_ticks()`.
//!
//! [`IndstocksFeed`] connects to the Indstocks REST + WebSocket APIs (handling the daily 07:00 IST token expiry).
//! Kite and Groww remain unwired adapters. [`ManualFeed`], [`FileFeed`] and [`SyntheticFeed`] are the
//! offline/simulated fallbacks.

use crate::http::{self, HttpResponse};
use crate::ws::{TcpWsConnector, WsConn, WsConnector, WsError, WsEvent};
use chrono::{Duration, NaiveDate, NaiveTime};
use dcore::clock::{
    date_iso, dt_iso, is_operating_day, localize, now_local, session_bounds, tau_years, timestamp,
    weekday, Dt, Holidays,
};
use dcore::model::{as_float, finite, strike_key, ChainFrame, ChainRow, Kind};
use dcore::num::{py_max, py_min, py_round, py_round0};
use dcore::pyrand::PyRandom;
use dcore::Settings;
use misc::util::{py_repr, py_repr_str, py_str, py_strip};
use once_cell::sync::Lazy;
use parking_lot::{Condvar, Mutex};
use serde_json::{json, Map, Value};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::JoinHandle;

// --------------------------------------------------------------------------------------------
// errors
// --------------------------------------------------------------------------------------------

/// Python's exception classes for feed failures. `Broker`, `Config` and `TokenExpired` are `BrokerError` and its
/// subclasses (what `except BrokerError` catches); the others are Python built-ins that pass through.
#[derive(Clone, Debug, PartialEq)]
pub enum BrokerError {
    /// `BrokerError`.
    Broker(String),
    /// `BrokerConfigError`: unknown or unimplemented broker, missing settings.
    Config(String),
    /// `TokenExpiredError`: token missing, past its daily expiry, or rejected (401/403).
    TokenExpired(String),
    /// `NotImplementedError`.
    NotImplemented(String),
    /// `ValueError` (bad order input and the like).
    Value(String),
    /// A network failure (a `requests` exception).
    Network(String),
    /// Anything else (bad JSON, unreadable file, ...).
    Other(String),
}

impl BrokerError {
    /// `isinstance(err, BrokerError)`.
    pub fn is_broker_error(&self) -> bool {
        matches!(self, BrokerError::Broker(_) | BrokerError::Config(_) | BrokerError::TokenExpired(_))
    }

    pub fn is_token_expired(&self) -> bool {
        matches!(self, BrokerError::TokenExpired(_))
    }

    /// The broker still said "too many requests" (HTTP 429) after the retries.
    pub fn is_rate_limited(&self) -> bool {
        matches!(self, BrokerError::Broker(m) if m.contains("HTTP 429"))
    }

    /// `str(err)`.
    pub fn message(&self) -> &str {
        match self {
            BrokerError::Broker(m)
            | BrokerError::Config(m)
            | BrokerError::TokenExpired(m)
            | BrokerError::NotImplemented(m)
            | BrokerError::Value(m)
            | BrokerError::Network(m)
            | BrokerError::Other(m) => m,
        }
    }

    /// The Python class name (`type(err).__name__`).
    pub fn class_name(&self) -> &'static str {
        match self {
            BrokerError::Broker(_) => "BrokerError",
            BrokerError::Config(_) => "BrokerConfigError",
            BrokerError::TokenExpired(_) => "TokenExpiredError",
            BrokerError::NotImplemented(_) => "NotImplementedError",
            BrokerError::Value(_) => "ValueError",
            BrokerError::Network(_) => "ConnectionError",
            BrokerError::Other(_) => "Exception",
        }
    }
}

impl std::fmt::Display for BrokerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for BrokerError {}

impl From<BrokerError> for store::telemetry::FeedError {
    fn from(e: BrokerError) -> Self {
        match e {
            BrokerError::NotImplemented(m) => store::telemetry::FeedError::NotImplemented(m),
            other => store::telemetry::FeedError::Other(other.to_string()),
        }
    }
}

pub type FeedResult<T> = Result<T, BrokerError>;

// --------------------------------------------------------------------------------------------
// the feed contract
// --------------------------------------------------------------------------------------------

/// `BrokerFeed`: optional calls default to the Python base class behaviour.
pub trait BrokerFeed: Send {
    fn name(&self) -> &str;

    /// Full chain snapshot with spot, futures and VIX as of `now`.
    fn fetch_frame(&mut self, now: &Dt) -> FeedResult<ChainFrame>;

    /// (spot, futures, VIX) for a light-weight tick; None when the feed has no cheap tick.
    fn fetch_tick(&mut self, _now: &Dt) -> Option<(f64, f64, f64)> {
        None
    }

    /// `{"gift_nifty": level, "us_close": level}` in that order; None when unavailable.
    fn fetch_global_cues(&mut self, _now: &Dt) -> Option<Vec<(String, f64)>> {
        None
    }

    fn supports_live_stream(&self) -> bool {
        false
    }

    /// Current connection, stream, and credential status for UI/monitoring.
    fn status(&self) -> Value {
        default_status(self.name())
    }

    fn search_instruments(&self, _query: &str, _limit: usize) -> FeedResult<Vec<Value>> {
        Ok(vec![])
    }

    fn fetch_quote(&self, _instrument: &InstrumentRef) -> FeedResult<Value> {
        Err(BrokerError::NotImplemented(format!("{}: live quote lookup is not implemented", self.name())))
    }

    /// Quotes of many instruments in as few calls as the broker allows, in their order (None: no price for that one).
    /// `Ok(None)` when the feed has no such call: ask for them one by one.
    fn fetch_quotes(&self, _instruments: &[InstrumentRef]) -> FeedResult<Option<Vec<Option<Value>>>> {
        Ok(None)
    }

    /// Today's official Nifty open/high/low/close and the VIX close; None when the feed cannot give them.
    fn fetch_day_bar(&self) -> FeedResult<Option<DayBar>> {
        Ok(None)
    }

    fn watch(&self, _instruments: &[InstrumentRef]) {}

    /// Snapshot of the latest cached real-time ticks keyed by instrument id.
    fn live_ticks(&self) -> HashMap<String, Arc<Tick>> {
        HashMap::new()
    }

    fn close(&self) {}

    /// The Indstocks feed behind this trait object (Python's `hasattr(feed, ...)` checks).
    fn as_indstocks(&self) -> Option<&IndstocksFeed> {
        None
    }

    fn as_synthetic_mut(&mut self) -> Option<&mut SyntheticFeed> {
        None
    }

    fn as_manual_mut(&mut self) -> Option<&mut ManualFeed> {
        None
    }
}

/// `BrokerFeed.status()` of the base class.
pub fn default_status(name: &str) -> Value {
    json!({
        "broker": name,
        "connected": true,
        "stream_active": false,
        "token_present": true,
        "token_status": "not_required",
        "token_expires_at": null,
        "last_tick_at": null,
        "last_error": null,
        "subscribed_count": 0,
    })
}

/// A [`BrokerFeed`] as the data logger's feed (`store::telemetry::Collector`).
pub struct CollectorFeed<F: BrokerFeed>(pub F);

impl<F: BrokerFeed> store::telemetry::Feed for CollectorFeed<F> {
    fn name(&self) -> String {
        self.0.name().to_string()
    }
    fn fetch_frame(&mut self, now: &Dt) -> Result<ChainFrame, store::telemetry::FeedError> {
        self.0.fetch_frame(now).map_err(Into::into)
    }
    fn fetch_global_cues(&mut self, now: &Dt) -> Option<Vec<(String, f64)>> {
        self.0.fetch_global_cues(now)
    }
}

/// Normalise the generic payload both broker adapters return (`frame_from_payload`).
///
/// `{"ts": "...", "spot": .., "futures": .., "vix": .., "rows": [{"expiry", "strike", "kind", "ltp", ...}]}`
pub fn frame_from_payload(payload: &Value, now: &Dt, source: &str, cfg: &Settings) -> FeedResult<ChainFrame> {
    let ts = match payload.get("ts") {
        Some(v) if dcore::pyjson::truthy(v) => {
            let text = py_str(v);
            parse_iso_dt(&text, cfg).ok_or_else(|| BrokerError::Value(format!("Invalid isoformat string: {}", py_repr_str(&text))))?
        }
        _ => *now,
    };
    let mut rows = vec![];
    if let Some(Value::Array(list)) = payload.get("rows") {
        for r in list {
            rows.push(ChainRow::from_record(r).map_err(BrokerError::Value)?);
        }
    }
    let g = |k: &str| as_float(payload.get(k).unwrap_or(&Value::Null));
    Ok(ChainFrame { ts, spot: g("spot"), rows, futures: g("futures"), vix: g("vix"), source: source.to_string() })
}

/// `datetime.fromisoformat` (naive results stay in the market zone).
fn parse_iso_dt(text: &str, cfg: &Settings) -> Option<Dt> {
    dcore::clock::parse_dt(text, cfg)
}

/// The shared shape of the unwired broker adapters (`_APIFeed`: Kite, Groww).
#[derive(Clone, Debug)]
pub struct ApiFeed {
    pub name: &'static str,
    pub expiries: usize,
    pub strikes_each_side: i64,
}

impl ApiFeed {
    pub fn kite() -> Self {
        ApiFeed { name: "kite", expiries: 2, strikes_each_side: 20 }
    }
    pub fn groww() -> Self {
        ApiFeed { name: "groww", expiries: 2, strikes_each_side: 20 }
    }
}

impl BrokerFeed for ApiFeed {
    fn name(&self) -> &str {
        self.name
    }
    fn fetch_frame(&mut self, _now: &Dt) -> FeedResult<ChainFrame> {
        Err(BrokerError::NotImplemented(format!(
            "{}: connect the broker API client here and return the payload shape documented in frame_from_payload \
             (nearest `expiries` expiries, `strikes_each_side` strikes around the spot, both kinds).",
            self.name
        )))
    }
}

// --------------------------------------------------------------------------------------------
// small Python helpers
// --------------------------------------------------------------------------------------------

const MONTHS: [&str; 12] = ["JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC"];
const MONTH_NAMES: [&str; 12] =
    ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];

pub const EXPIRY_FORMATS: [&str; 8] = [
    "%d %b %Y",
    "%m/%d/%Y %H:%M",
    "%m/%d/%Y %H:%M:%S",
    "%m/%d/%Y",
    "%Y-%m-%d %H:%M:%S",
    "%Y-%m-%d",
    "%d-%b-%Y",
    "%d-%B-%Y",
];

fn digit(b: u8) -> bool {
    b.is_ascii_digit()
}

/// Candidate lengths of a directive at `t` (the regex alternatives of `_strptime`, in their order).
fn directive_candidates(d: u8, t: &[u8]) -> Vec<usize> {
    let at = |i: usize| t.get(i).copied();
    let mut out = vec![];
    match d {
        b'Y' => {
            if t.len() >= 4 && t[..4].iter().all(|&c| digit(c)) {
                out.push(4);
            }
        }
        b'm' => {
            if at(0) == Some(b'1') && matches!(at(1), Some(b'0'..=b'2')) {
                out.push(2);
            }
            if at(0) == Some(b'0') && matches!(at(1), Some(b'1'..=b'9')) {
                out.push(2);
            }
            if matches!(at(0), Some(b'1'..=b'9')) {
                out.push(1);
            }
        }
        b'd' => {
            if at(0) == Some(b'3') && matches!(at(1), Some(b'0' | b'1')) {
                out.push(2);
            }
            if matches!(at(0), Some(b'1' | b'2')) && at(1).is_some_and(digit) {
                out.push(2);
            }
            if at(0) == Some(b'0') && matches!(at(1), Some(b'1'..=b'9')) {
                out.push(2);
            }
            if matches!(at(0), Some(b'1'..=b'9')) {
                out.push(1);
            }
            if at(0) == Some(b' ') && matches!(at(1), Some(b'1'..=b'9')) {
                out.push(2);
            }
        }
        b'H' => {
            if at(0) == Some(b'2') && matches!(at(1), Some(b'0'..=b'3')) {
                out.push(2);
            }
            if matches!(at(0), Some(b'0' | b'1')) && at(1).is_some_and(digit) {
                out.push(2);
            }
            if at(0).is_some_and(digit) {
                out.push(1);
            }
        }
        b'M' => {
            if matches!(at(0), Some(b'0'..=b'5')) && at(1).is_some_and(digit) {
                out.push(2);
            }
            if at(0).is_some_and(digit) {
                out.push(1);
            }
        }
        b'S' => {
            if at(0) == Some(b'6') && matches!(at(1), Some(b'0' | b'1')) {
                out.push(2);
            }
            if matches!(at(0), Some(b'0'..=b'5')) && at(1).is_some_and(digit) {
                out.push(2);
            }
            if at(0).is_some_and(digit) {
                out.push(1);
            }
        }
        b'b' | b'B' => {
            let mut names: Vec<String> =
                MONTH_NAMES.iter().map(|m| if d == b'b' { m[..3].to_string() } else { m.to_string() }).collect();
            names.sort_by_key(|n| std::cmp::Reverse(n.len()));
            for n in names {
                if t.len() >= n.len() && t[..n.len()].eq_ignore_ascii_case(n.as_bytes()) {
                    out.push(n.len());
                }
            }
        }
        _ => {}
    }
    out
}

fn month_of(name: &[u8]) -> u32 {
    let lower = String::from_utf8_lossy(name).to_ascii_lowercase();
    MONTH_NAMES.iter().position(|m| *m == lower || m[..3] == lower).map(|i| i as u32 + 1).unwrap_or(0)
}

fn strptime_rec(t: &[u8], f: &[u8], fields: &mut Vec<(u8, Vec<u8>)>) -> bool {
    if f.is_empty() {
        return t.is_empty();
    }
    if f[0] == b'%' && f.len() >= 2 {
        let d = f[1];
        for n in directive_candidates(d, t) {
            fields.push((d, t[..n].to_vec()));
            if strptime_rec(&t[n..], &f[2..], fields) {
                return true;
            }
            fields.pop();
        }
        return false;
    }
    if f[0].is_ascii_whitespace() {
        // `\s+`, greedy with backtracking
        let mut n = 0;
        while n < t.len() && t[n].is_ascii_whitespace() {
            n += 1;
        }
        while n >= 1 {
            if strptime_rec(&t[n..], &f[1..], fields) {
                return true;
            }
            n -= 1;
        }
        return false;
    }
    if !t.is_empty() && t[0].eq_ignore_ascii_case(&f[0]) {
        return strptime_rec(&t[1..], &f[1..], fields);
    }
    false
}

/// `datetime.strptime(text, fmt).date()` for the directives the expiry formats use.
pub fn strptime_date(text: &str, fmt: &str) -> Option<NaiveDate> {
    let mut fields = vec![];
    if !strptime_rec(text.as_bytes(), fmt.as_bytes(), &mut fields) {
        return None;
    }
    let (mut y, mut m, mut d) = (1900i32, 1u32, 1u32);
    for (k, v) in &fields {
        let s = String::from_utf8_lossy(v);
        match k {
            b'Y' => y = s.parse().ok()?,
            b'm' => m = s.trim().parse().ok()?,
            b'd' => d = s.trim().parse().ok()?,
            b'b' | b'B' => m = month_of(v),
            _ => {}
        }
    }
    NaiveDate::from_ymd_opt(y, m, d)
}

/// `date.fromisoformat(text)` (YYYY-MM-DD or YYYYMMDD).
pub fn date_fromisoformat(text: &str) -> Option<NaiveDate> {
    let b = text.as_bytes();
    let num = |s: &[u8]| -> Option<u32> {
        if s.iter().all(|c| c.is_ascii_digit()) {
            std::str::from_utf8(s).ok()?.parse().ok()
        } else {
            None
        }
    };
    let (y, m, d) = match b.len() {
        10 if b[4] == b'-' && b[7] == b'-' => (num(&b[..4])?, num(&b[5..7])?, num(&b[8..10])?),
        8 => (num(&b[..4])?, num(&b[4..6])?, num(&b[6..8])?),
        _ => return None,
    };
    NaiveDate::from_ymd_opt(y as i32, m, d)
}

/// The first `n` characters of a string (Python slicing).
pub(crate) fn chars_prefix(s: &str, n: usize) -> &str {
    match s.char_indices().nth(n) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// The last `n` characters of a string.
pub(crate) fn chars_suffix(s: &str, n: usize) -> &str {
    let count = s.chars().count();
    if count <= n {
        return s;
    }
    match s.char_indices().nth(count - n) {
        Some((i, _)) => &s[i..],
        None => s,
    }
}

/// `_parse_expiry`: the broker's many expiry spellings.
pub fn parse_expiry(text: &str) -> Option<NaiveDate> {
    let text = py_strip(text);
    if text.is_empty() {
        return None;
    }
    for fmt in EXPIRY_FORMATS {
        if let Some(d) = strptime_date(text, fmt) {
            return Some(d);
        }
    }
    date_fromisoformat(chars_prefix(text, 10))
}

/// `_parse_expiry` of a JSON value (`str(value or "")`).
pub fn parse_expiry_value(v: Option<&Value>) -> Option<NaiveDate> {
    match v {
        Some(x) if dcore::pyjson::truthy(x) => parse_expiry(&py_str(x)),
        _ => None,
    }
}

/// `parse_ws_message`: Indstocks WebSocket frames, often JSON inside a JSON string.
pub fn parse_ws_message(raw: &str) -> Option<Map<String, Value>> {
    let load = |t: &str| -> Option<Value> {
        serde_json::from_str(t).ok().or_else(|| store::util::py_loads(t).ok())
    };
    let mut msg = load(raw)?;
    if let Value::String(inner) = &msg {
        msg = load(inner)?;
    }
    match msg {
        Value::Object(m) => Some(m),
        _ => None,
    }
}

/// `_decode_jwt_exp`: an unverified JWT `exp` claim, purely for expiry display.
pub fn decode_jwt_exp(token: &str, cfg: &Settings) -> Option<Dt> {
    use base64::Engine;
    let parts: Vec<&str> = py_strip(token).split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let mut body: String = parts[1].chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).collect();
    while body.len() % 4 != 0 {
        body.push('=');
    }
    let engine = base64::engine::GeneralPurpose::new(
        &base64::alphabet::URL_SAFE,
        base64::engine::GeneralPurposeConfig::new()
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    );
    let bytes = engine.decode(body.as_bytes()).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let payload: Value = serde_json::from_str(&text).ok()?;
    let exp = match payload.get("exp")? {
        Value::Number(n) => n.as_f64()?,
        Value::Bool(true) => 1.0,
        _ => return None,
    };
    if exp > 0.0 && exp.is_finite() {
        Some(dcore::clock::from_timestamp(exp, cfg))
    } else {
        None
    }
}

/// `next_daily_reset`: the next daily token invalidation boundary (07:00 IST for Indstocks).
pub fn next_daily_reset(issued_at: &Dt, reset_clock: NaiveTime, cfg: &Settings) -> Dt {
    let issued = localize(*issued_at, cfg);
    let mut boundary = issued.timezone().from_local_datetime(&issued.date_naive().and_time(reset_clock)).single().unwrap();
    if issued >= boundary {
        boundary += Duration::days(1);
    }
    boundary
}

use chrono::TimeZone;

/// `_normalize_iv`: percent IVs (above 3) become fractions; junk and non-positive values are NaN.
pub fn normalize_iv(raw: Option<&Value>) -> f64 {
    let val = as_float(raw.unwrap_or(&Value::Null));
    if !finite(val) || val <= 0.0 {
        return f64::NAN;
    }
    if val > 3.0 {
        val / 100.0
    } else {
        val
    }
}

fn present(v: &Value) -> bool {
    !(v.is_null() || matches!(v, Value::String(s) if s.is_empty()))
}

/// `_pick`: the first key whose value is neither None nor "".
pub fn pick<'a>(d: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| d.get(*k).filter(|v| present(v)))
}

/// `_first_number`: the first present key whose value converts to a finite float; NaN otherwise.
pub fn first_number(d: &Map<String, Value>, keys: &[&str]) -> f64 {
    for k in keys {
        if let Some(v) = d.get(*k) {
            if present(v) {
                let x = as_float(v);
                if finite(x) {
                    return x;
                }
            }
        }
    }
    f64::NAN
}

/// `_first_number` of a value that may not be a dict (treated as empty).
fn first_number_v(d: Option<&Value>, keys: &[&str]) -> f64 {
    match d {
        Some(Value::Object(m)) => first_number(m, keys),
        _ => f64::NAN,
    }
}

/// `_underlying_prefix`: the leading letters of a symbol (up to a dash, a blank or a digit).
pub fn underlying_prefix(symbol: &str) -> String {
    let s = py_strip(symbol).to_uppercase();
    let end = s.find(|c: char| c == '-' || c.is_whitespace() || c.is_ascii_digit()).unwrap_or(s.len());
    s[..end].to_string()
}

fn finite_or_none(x: f64) -> Option<f64> {
    if x.is_finite() {
        Some(x)
    } else {
        None
    }
}

pub(crate) fn opt_json(x: Option<f64>) -> Value {
    match x {
        Some(v) if v.is_finite() => json!(v),
        _ => Value::Null,
    }
}

/// Python `a or b or ... or last` over optional floats (None and 0.0 are falsy).
fn py_or(vals: &[Option<f64>]) -> Option<f64> {
    for v in &vals[..vals.len() - 1] {
        if let Some(x) = v {
            if *x != 0.0 {
                return Some(*x);
            }
        }
    }
    vals[vals.len() - 1]
}

// --------------------------------------------------------------------------------------------
// CSV (the csv module's default dialect), streaming
// --------------------------------------------------------------------------------------------

/// `csv.reader` over text, one record at a time (blank lines give an empty record).
pub struct CsvRecords<'a> {
    chars: std::iter::Peekable<std::str::Chars<'a>>,
    done: bool,
}

impl<'a> CsvRecords<'a> {
    pub fn new(text: &'a str) -> Self {
        CsvRecords { chars: text.chars().peekable(), done: false }
    }
}

impl Iterator for CsvRecords<'_> {
    type Item = Vec<String>;

    fn next(&mut self) -> Option<Vec<String>> {
        if self.done {
            return None;
        }
        let mut row: Vec<String> = vec![];
        let mut field = String::new();
        let mut in_quotes = false;
        let mut started = false;
        let mut content = false;
        while let Some(c) = self.chars.next() {
            if in_quotes {
                if c == '"' {
                    if self.chars.peek() == Some(&'"') {
                        field.push('"');
                        self.chars.next();
                    } else {
                        in_quotes = false;
                    }
                } else {
                    field.push(c);
                }
                continue;
            }
            match c {
                '"' if !started => {
                    in_quotes = true;
                    started = true;
                    content = true;
                }
                ',' => {
                    row.push(std::mem::take(&mut field));
                    started = false;
                    content = true;
                }
                '\r' | '\n' => {
                    if c == '\r' && self.chars.peek() == Some(&'\n') {
                        self.chars.next();
                    }
                    if content || started || !field.is_empty() {
                        row.push(field);
                    }
                    return Some(row);
                }
                _ => {
                    field.push(c);
                    started = true;
                    content = true;
                }
            }
        }
        self.done = true;
        if content || started || !field.is_empty() || in_quotes {
            row.push(field);
            return Some(row);
        }
        None
    }
}

/// `csv.DictReader` over text: header lookup by name (the last column of a repeated name wins; a short row reads
/// None, like `restval`).
pub struct DictRecords<'a> {
    rows: CsvRecords<'a>,
    index: HashMap<String, usize>,
}

impl<'a> DictRecords<'a> {
    pub fn new(text: &'a str) -> Self {
        let mut rows = CsvRecords::new(text);
        let mut index = HashMap::new();
        for r in rows.by_ref() {
            if !r.is_empty() {
                for (i, h) in r.into_iter().enumerate() {
                    index.insert(h, i);
                }
                break;
            }
        }
        DictRecords { rows, index }
    }
}

/// One DictReader record.
pub struct DictRec<'h> {
    fields: Vec<String>,
    index: &'h HashMap<String, usize>,
}

impl DictRec<'_> {
    /// `row.get(name)`: None when the column is missing or the row is short.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.index.get(name).and_then(|&i| self.fields.get(i)).map(|s| s.as_str())
    }

    /// `_pick(row, *keys, default)`: the first non-empty value.
    pub fn pick(&self, keys: &[&str]) -> Option<&str> {
        keys.iter().find_map(|k| self.get(k).filter(|v| !v.is_empty()))
    }

    /// `_first_number(row, *keys)`.
    pub fn first_number(&self, keys: &[&str]) -> f64 {
        for k in keys {
            if let Some(v) = self.get(k) {
                if !v.is_empty() {
                    let x = misc::util::py_float_str(v).unwrap_or(f64::NAN);
                    if x.is_finite() {
                        return x;
                    }
                }
            }
        }
        f64::NAN
    }
}

impl DictRecords<'_> {
    /// The next record (blank lines skipped).
    pub fn next_rec(&mut self) -> Option<DictRec<'_>> {
        loop {
            let r = self.rows.next()?;
            if !r.is_empty() {
                return Some(DictRec { fields: r, index: &self.index });
            }
        }
    }
}

// --------------------------------------------------------------------------------------------
// instruments, ticks
// --------------------------------------------------------------------------------------------

/// One row of the Indstocks instrument master, kept compact (the master holds ~100k contracts).
#[derive(Clone, Debug, PartialEq)]
pub struct MasterInstrument {
    pub id: Box<str>,
    pub symbol: Box<str>,
    /// None when the name is the symbol.
    pub name: Option<Box<str>>,
    pub underlying: Arc<str>,
    /// "INDEX", "FNO" or "EQUITY".
    pub segment: &'static str,
    pub exchange: Arc<str>,
    pub instrument_type: Arc<str>,
    pub expiry: Option<NaiveDate>,
    pub strike: Option<f64>,
    pub option_type: Option<Arc<str>>,
    /// The code prefix: NIDX/BIDX (index), NFO/BFO (F&O), NSE/BSE (equity).
    pub prefix: &'static str,
    /// Units in one lot, for F&O rows whose master gives it (not part of the instrument's JSON).
    pub lot_size: Option<f64>,
}

/// An instrument: a master row, or a dict the page sent (kept as it came, like Python keeps the dict).
#[derive(Clone, Debug, PartialEq)]
pub enum Instrument {
    Master(MasterInstrument),
    Dict(Map<String, Value>),
}

fn dict_str<'a>(m: &'a Map<String, Value>, k: &str) -> Cow<'a, str> {
    match m.get(k) {
        Some(Value::String(s)) => Cow::Borrowed(s.as_str()),
        Some(Value::Null) | None => Cow::Borrowed(""),
        Some(v) => Cow::Owned(py_str(v)),
    }
}

impl Instrument {
    pub fn id(&self) -> Cow<'_, str> {
        match self {
            Instrument::Master(m) => Cow::Borrowed(&m.id),
            Instrument::Dict(d) => dict_str(d, "id"),
        }
    }
    pub fn symbol(&self) -> Cow<'_, str> {
        match self {
            Instrument::Master(m) => Cow::Borrowed(&m.symbol),
            Instrument::Dict(d) => dict_str(d, "symbol"),
        }
    }
    pub fn name(&self) -> Cow<'_, str> {
        match self {
            Instrument::Master(m) => Cow::Borrowed(m.name.as_deref().unwrap_or(&m.symbol)),
            Instrument::Dict(d) => dict_str(d, "name"),
        }
    }
    pub fn ws_code(&self) -> Cow<'_, str> {
        match self {
            Instrument::Master(m) => Cow::Owned(format!("{}:{}", m.prefix, m.id)),
            Instrument::Dict(d) => dict_str(d, "ws_code"),
        }
    }
    pub fn rest_code(&self) -> Cow<'_, str> {
        match self {
            Instrument::Master(m) => Cow::Owned(format!("{}_{}", m.prefix, m.id)),
            Instrument::Dict(d) => dict_str(d, "rest_code"),
        }
    }
    pub fn segment(&self) -> Cow<'_, str> {
        match self {
            Instrument::Master(m) => Cow::Borrowed(m.segment),
            Instrument::Dict(d) => dict_str(d, "segment"),
        }
    }
    pub fn strike(&self) -> Option<f64> {
        match self {
            Instrument::Master(m) => m.strike,
            Instrument::Dict(d) => d.get("strike").and_then(|v| v.as_f64()),
        }
    }
    /// `inst.get("expiry")` as text.
    pub fn expiry_text(&self) -> Option<String> {
        match self {
            Instrument::Master(m) => m.expiry.map(date_iso),
            Instrument::Dict(d) => match d.get("expiry") {
                Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
                _ => None,
            },
        }
    }

    /// The dict Python keeps for this instrument.
    pub fn to_json(&self) -> Map<String, Value> {
        match self {
            Instrument::Dict(d) => d.clone(),
            Instrument::Master(m) => {
                let mut o = Map::new();
                o.insert("id".into(), json!(&*m.id));
                o.insert("symbol".into(), json!(&*m.symbol));
                o.insert("name".into(), json!(m.name.as_deref().unwrap_or(&m.symbol)));
                o.insert("underlying".into(), json!(&*m.underlying));
                o.insert("segment".into(), json!(m.segment));
                o.insert("exchange".into(), json!(&*m.exchange));
                o.insert("instrument_type".into(), json!(&*m.instrument_type));
                o.insert("expiry".into(), m.expiry.map(|d| json!(date_iso(d))).unwrap_or(Value::Null));
                o.insert("strike".into(), m.strike.map(|s| json!(s)).unwrap_or(Value::Null));
                o.insert("option_type".into(), m.option_type.as_deref().map(|s| json!(s)).unwrap_or(Value::Null));
                o.insert("ws_code".into(), json!(format!("{}:{}", m.prefix, m.id)));
                o.insert("rest_code".into(), json!(format!("{}_{}", m.prefix, m.id)));
                o
            }
        }
    }
}

/// What `watch`, `fetch_quote` and friends accept: an instrument dict or a code/id string.
#[derive(Clone, Debug, PartialEq)]
pub enum InstrumentRef {
    Inst(Arc<Instrument>),
    Dict(Map<String, Value>),
    Code(String),
}

impl InstrumentRef {
    /// From the JSON the page sends (an object or a string).
    pub fn from_value(v: &Value) -> InstrumentRef {
        match v {
            Value::Object(m) => InstrumentRef::Dict(m.clone()),
            Value::String(s) => InstrumentRef::Code(s.clone()),
            other => InstrumentRef::Code(py_str(other)),
        }
    }

    /// `str(ref)`.
    fn text(&self) -> String {
        match self {
            InstrumentRef::Code(s) => s.clone(),
            InstrumentRef::Dict(m) => py_repr(&Value::Object(m.clone())),
            InstrumentRef::Inst(i) => py_repr(&Value::Object(i.to_json())),
        }
    }
}

/// One cached WebSocket tick (non-finite numbers are None).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Tick {
    pub id: String,
    pub ltp: Option<f64>,
    pub bid: Option<f64>,
    pub ask: Option<f64>,
    pub bid_qty: Option<f64>,
    pub ask_qty: Option<f64>,
    pub volume: Option<f64>,
    pub oi: Option<f64>,
    pub high: Option<f64>,
    pub low: Option<f64>,
    pub prev_close: Option<f64>,
    pub iv: Option<f64>,
    pub lag_ms: Option<i64>,
    pub ts: String,
    /// (symbol, ws_code, rest_code) when the instrument is known.
    pub meta: Option<(String, String, String)>,
}

impl Tick {
    pub fn to_json(&self) -> Value {
        let mut o = Map::new();
        o.insert("id".into(), json!(self.id));
        for (k, v) in [
            ("ltp", self.ltp),
            ("bid", self.bid),
            ("ask", self.ask),
            ("bid_qty", self.bid_qty),
            ("ask_qty", self.ask_qty),
            ("volume", self.volume),
            ("oi", self.oi),
            ("high", self.high),
            ("low", self.low),
            ("prev_close", self.prev_close),
            ("iv", self.iv),
        ] {
            o.insert(k.into(), opt_json(v));
        }
        o.insert("lag_ms".into(), self.lag_ms.map(|x| json!(x)).unwrap_or(Value::Null));
        o.insert("ts".into(), json!(self.ts));
        if let Some((s, w, r)) = &self.meta {
            o.insert("symbol".into(), json!(s));
            o.insert("ws_code".into(), json!(w));
            o.insert("rest_code".into(), json!(r));
        }
        Value::Object(o)
    }
}

/// A cached tick older than this gives way to the broker's own answer in [`IndstocksFeed::quote`].
pub const TICK_FRESH_SECONDS: f64 = 5.0;

/// Seconds since a tick's time (endless when the time cannot be read).
pub fn tick_age_seconds(ts: &str, now: &Dt) -> f64 {
    match chrono::DateTime::parse_from_rfc3339(ts) {
        Ok(t) => (now.timestamp_millis() - t.timestamp_millis()) as f64 / 1000.0,
        Err(_) => f64::INFINITY,
    }
}

/// `fetch_day_bar`'s answer (prev_close and vix_close may be NaN).
#[derive(Clone, Debug, PartialEq)]
pub struct DayBar {
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub prev_close: f64,
    pub vix_close: f64,
}

impl DayBar {
    pub fn to_json(&self) -> Value {
        json!({
            "open": dcore::model::nan_json(self.open), "high": dcore::model::nan_json(self.high),
            "low": dcore::model::nan_json(self.low), "close": dcore::model::nan_json(self.close),
            "prev_close": dcore::model::nan_json(self.prev_close), "vix_close": dcore::model::nan_json(self.vix_close),
        })
    }
}

/// Shares repeated strings of the instrument master (exchange, underlying, types).
#[derive(Default)]
pub struct Interner(HashMap<String, Arc<str>>);

impl Interner {
    pub fn get(&mut self, s: &str) -> Arc<str> {
        if let Some(a) = self.0.get(s) {
            return a.clone();
        }
        let a: Arc<str> = Arc::from(s);
        self.0.insert(s.to_string(), a.clone());
        a
    }
}

/// `_OLD_OPT_RE`: `^([A-Z]+)(\d{2})([A-Z]{3})(\d{2})(\d+(?:\.\d+)?)(CE|PE)$` -> (yy, mon, dd, strike, opt).
fn old_option_symbol(sym: &str) -> Option<(u32, String, u32, String, String)> {
    let b = sym.as_bytes();
    let mut i = 0;
    while i < b.len() && b[i].is_ascii_uppercase() {
        i += 1;
    }
    if i == 0 || b.len() < i + 2 + 3 + 2 + 1 + 2 {
        return None;
    }
    let yy = &b[i..i + 2];
    let mon = &b[i + 2..i + 5];
    let dd = &b[i + 5..i + 7];
    if !yy.iter().all(u8::is_ascii_digit) || !mon.iter().all(u8::is_ascii_uppercase) || !dd.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let rest = &sym[i + 7..];
    let (k, opt) = if let Some(k) = rest.strip_suffix("CE") {
        (k, "CE")
    } else if let Some(k) = rest.strip_suffix("PE") {
        (k, "PE")
    } else {
        return None;
    };
    let (int_part, frac) = match k.split_once('.') {
        Some((a, f)) => (a, Some(f)),
        None => (k, None),
    };
    if int_part.is_empty() || !int_part.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    if let Some(f) = frac {
        if f.is_empty() || !f.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
    }
    let s = |x: &[u8]| String::from_utf8_lossy(x).to_string();
    Some((s(yy).parse().ok()?, s(mon), s(dd).parse().ok()?, k.to_string(), opt.to_string()))
}

/// `_parse_instrument_row`: one CSV row of `/market/instruments` (sources fno, index, equity).
pub fn parse_instrument_row(row: &DictRec<'_>, source: &str, intern: &mut Interner) -> Option<MasterInstrument> {
    let sid = py_strip(row.pick(&["SECURITY_ID", "security_id", "TOKEN", "token"]).unwrap_or("")).to_string();
    if sid.is_empty() {
        return None;
    }
    let mut exchange = py_strip(row.pick(&["EXCH", "EXCHANGE", "EXCH_ID", "exchange"]).unwrap_or("NSE")).to_uppercase();
    if exchange.is_empty() {
        exchange = "NSE".into();
    }
    let name_of = |name: String, sym: &str| -> Option<Box<str>> {
        if name == sym {
            None
        } else {
            Some(name.into_boxed_str())
        }
    };
    if source == "index" {
        let sym = py_strip(row.pick(&["TRADING_SYMBOL", "SYMBOL", "SEGMENT", "trading_symbol", "symbol"]).unwrap_or("")).to_uppercase();
        if sym.is_empty() {
            return None;
        }
        let name = py_strip(row.pick(&["SYMBOL_NAME", "SEGMENT", "NAME"]).unwrap_or(&sym)).to_string();
        let prefix = if exchange.starts_with('N') { "NIDX" } else { "BIDX" };
        return Some(MasterInstrument {
            id: sid.into_boxed_str(),
            underlying: intern.get(&underlying_prefix(&sym)),
            name: name_of(name, &sym),
            symbol: sym.into_boxed_str(),
            segment: "INDEX",
            exchange: intern.get(&exchange),
            instrument_type: intern.get("INDEX"),
            expiry: None,
            strike: None,
            option_type: None,
            prefix,
            lot_size: None,
        });
    }
    let sym = py_strip(row.pick(&["TRADING_SYMBOL", "SYMBOL", "trading_symbol", "symbol"]).unwrap_or("")).to_uppercase();
    if sym.is_empty() {
        return None;
    }
    let name = py_strip(row.pick(&["CUSTOM_SYMBOL", "SYMBOL_NAME", "NAME", "company_name"]).unwrap_or(&sym)).to_string();
    if source == "fno" {
        let mut opt = py_strip(row.pick(&["OPTION_TYPE", "option_type"]).unwrap_or("")).to_uppercase();
        if opt != "CE" && opt != "PE" {
            let b = sym.as_bytes();
            let n = b.len();
            opt = if n >= 3 && (b[n - 3].is_ascii_digit() || b[n - 3] == b'-') && (sym.ends_with("CE") || sym.ends_with("PE")) {
                sym[n - 2..].to_string()
            } else {
                String::new()
            };
        }
        let mut exp = row.pick(&["EXPIRY_CODE", "EXPIRY_DATE", "expiry"]).and_then(parse_expiry);
        let mut strike = row.first_number(&["STRIKE_PRICE", "strike_price", "strike"]);
        if let Some((yy, mon, dd, k, opt_m)) = old_option_symbol(&sym) {
            if exp.is_none() {
                if let Some(mi) = MONTHS.iter().position(|m| *m == mon) {
                    exp = NaiveDate::from_ymd_opt(2000 + yy as i32, mi as u32 + 1, dd);
                }
            }
            if !finite(strike) {
                strike = k.parse().unwrap_or(f64::NAN);
            }
            if opt.is_empty() {
                opt = opt_m;
            }
        }
        let prefix = if exchange.starts_with('B') { "BFO" } else { "NFO" };
        let inst_type = if opt == "CE" || opt == "PE" {
            "OPT".to_string()
        } else {
            row.pick(&["INSTRUMENT_TYPE", "INSTRUMENT"]).unwrap_or("FUT").to_uppercase()
        };
        return Some(MasterInstrument {
            id: sid.into_boxed_str(),
            underlying: intern.get(&underlying_prefix(&sym)),
            name: name_of(name, &sym),
            symbol: sym.into_boxed_str(),
            segment: "FNO",
            exchange: intern.get(&exchange),
            instrument_type: intern.get(&inst_type),
            expiry: exp,
            strike: if finite(strike) && strike > 0.0 { Some(strike) } else { None },
            option_type: if opt.is_empty() { None } else { Some(intern.get(&opt)) },
            prefix,
            lot_size: Some(row.first_number(&["LOT_SIZE", "LOT_UNITS", "LOTSIZE", "lot_size", "MARKET_LOT"])).filter(|x| finite(*x) && *x > 0.0),
        });
    }
    let prefix = if exchange.starts_with('B') { "BSE" } else { "NSE" };
    Some(MasterInstrument {
        id: sid.into_boxed_str(),
        underlying: intern.get(&underlying_prefix(&sym)),
        name: name_of(name, &sym),
        symbol: sym.into_boxed_str(),
        segment: "EQUITY",
        exchange: intern.get(&exchange),
        instrument_type: intern.get("EQ"),
        expiry: None,
        strike: None,
        option_type: None,
        prefix,
        lot_size: None,
    })
}

// --------------------------------------------------------------------------------------------
// threading.Event (with clear)
// --------------------------------------------------------------------------------------------

#[derive(Default)]
pub struct Event {
    flag: Mutex<bool>,
    cv: Condvar,
}

impl Event {
    pub fn set(&self) {
        *self.flag.lock() = true;
        self.cv.notify_all();
    }
    pub fn clear(&self) {
        *self.flag.lock() = false;
    }
    pub fn is_set(&self) -> bool {
        *self.flag.lock()
    }
    /// Waits up to `seconds` or until set; returns the flag.
    pub fn wait(&self, seconds: f64) -> bool {
        let mut g = self.flag.lock();
        if !*g {
            let _ = self.cv.wait_for(&mut g, std::time::Duration::from_secs_f64(seconds.max(0.0)));
        }
        *g
    }
}

// --------------------------------------------------------------------------------------------
// Indstocks live feed (REST option chain / quotes + WebSocket real-time ticks)
// --------------------------------------------------------------------------------------------

/// The HTTP GET the feed uses (`http_get(url, headers=, params=, timeout=)` in Python; a fake in tests).
pub trait IndstocksHttp: Send + Sync {
    fn get(&self, url: &str, headers: &[(String, String)], params: &[(String, Value)], timeout: f64) -> Result<HttpResponse, String>;
}

impl<F> IndstocksHttp for F
where
    F: Fn(&str, &[(String, String)], &[(String, Value)], f64) -> Result<HttpResponse, String> + Send + Sync,
{
    fn get(&self, url: &str, headers: &[(String, String)], params: &[(String, Value)], timeout: f64) -> Result<HttpResponse, String> {
        self(url, headers, params, timeout)
    }
}

/// The real transport: the process-wide persistent agent of the broker host. Each call takes its turn ([`crate::pace`]).
pub struct UreqIndstocksHttp;

impl IndstocksHttp for UreqIndstocksHttp {
    fn get(&self, url: &str, headers: &[(String, String)], params: &[(String, Value)], timeout: f64) -> Result<HttpResponse, String> {
        let token = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("authorization")).map_or("", |(_, v)| v.as_str());
        crate::pace::before(url, token)?;
        let r = http::http_call("GET", &http::build_url(url, params), headers, None, timeout).map_err(|e| e.0)?;
        crate::pace::after(url, token, r.status, r.header("Retry-After").and_then(|h| h.trim().parse().ok()));
        Ok(r)
    }
}

pub type Clock = Arc<dyn Fn() -> Dt + Send + Sync>;
pub type Sleeper = Arc<dyn Fn(f64) + Send + Sync>;
pub type TickHook = Arc<dyn Fn(&Tick) + Send + Sync>;
pub type WallClock = Arc<dyn Fn() -> f64 + Send + Sync>;

/// Constructor arguments of [`IndstocksFeed`] (Python keyword arguments), plus the injection points tests use.
#[derive(Clone)]
pub struct IndstocksOptions {
    /// None reads `INDSTOCKS_TOKEN` from the environment.
    pub token: Option<String>,
    pub underlying: String,
    pub underlying_id: String,
    /// "NSE" or "BSE": where the index's options trade (Sensex: BSE, codes BIDX and BFO)
    pub exchange: String,
    /// names the index can carry in the instrument master, to find its code when `underlying_id` is empty
    pub master_symbols: Vec<String>,
    pub expiries: usize,
    pub strikes_each_side: i64,
    /// Strikes each side to ask the broker for when the page's option chain should reach further than
    /// `strikes_each_side` (INDstocks allows 50). The frame, which the models read, keeps `strikes_each_side`; the
    /// rest is kept apart in [`ChainExtra`]. 0: ask for `strikes_each_side` only.
    pub display_each_side: i64,
    pub cache_dir: PathBuf,
    pub token_set_at: Option<Dt>,
    pub cfg: Settings,
    pub http_get: Option<Arc<dyn IndstocksHttp>>,
    pub ws_factory: Option<Arc<dyn WsConnector>>,
    pub on_tick: Option<TickHook>,
    pub auto_stream: bool,
    /// `now_local` (tests pin it).
    pub clock: Option<Clock>,
    /// `time.sleep` (tests replace it).
    pub sleep: Option<Sleeper>,
    /// `time.time` (the tick lag; tests pin it).
    pub wall: Option<WallClock>,
    pub base_url: String,
    pub ws_url: String,
}

impl Default for IndstocksOptions {
    fn default() -> Self {
        IndstocksOptions {
            token: None,
            // the process's index (Nifty unless the desk runs on Bank Nifty)
            underlying: dcore::underlyings::active().fo_symbol.into(),
            underlying_id: dcore::underlyings::active().indstocks_id.into(),
            exchange: dcore::underlyings::active().exchange.into(),
            master_symbols: dcore::underlyings::active().master_symbols.iter().map(|s| s.to_string()).collect(),
            expiries: 2,
            strikes_each_side: 20,
            display_each_side: 0,
            cache_dir: PathBuf::from("data/instruments"),
            token_set_at: None,
            cfg: Settings::default(),
            http_get: None,
            ws_factory: None,
            on_tick: None,
            auto_stream: true,
            clock: None,
            sleep: None,
            wall: None,
            base_url: IndstocksFeed::BASE_URL.into(),
            ws_url: IndstocksFeed::WS_URL.into(),
        }
    }
}

/// What the broker sent about one expiry's chain besides the frame's rows: for the page, not for the models.
#[derive(Clone, Debug, Default)]
pub struct ChainExtra {
    /// the strikes beyond the frame's window
    pub far: Vec<ChainRow>,
    /// the previous day's close by strike key and kind
    pub prev_close: HashMap<(i64, Kind), f64>,
    /// the previous day's open interest by strike key and kind
    pub prev_oi: HashMap<(i64, Kind), f64>,
    /// the market each option had in this answer, by strike key and kind. A row of the frame loses its bid and ask once the
    /// stream has a last price for the option (the models were trained that way); this keeps them.
    pub market: HashMap<(i64, Kind), Market>,
    /// when it was fetched (epoch seconds)
    pub at: i64,
}

/// The best bid and ask of an option, what waits at them and what traded today (units; NaN: not sent).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Market {
    pub bid: f64,
    pub ask: f64,
    pub bid_qty: f64,
    pub ask_qty: f64,
    pub volume: f64,
    pub ltp: f64,
}

type FnoMap = HashMap<(NaiveDate, i64, Kind), Arc<Instrument>>;

struct IndState {
    /// the index's scrip id: the option's `underlying_id`, or the one found in the instrument master
    index_id: String,
    instruments: Arc<Vec<Arc<Instrument>>>,
    by_id: HashMap<String, Arc<Instrument>>,
    by_rest_code: HashMap<String, Arc<Instrument>>,
    by_ws_code: HashMap<String, Arc<Instrument>>,
    fno_contracts: Arc<FnoMap>,
    vix_id: Option<String>,
    fut_id: Option<String>,
    instruments_day: Option<NaiveDate>,
    ticks: HashMap<String, Arc<Tick>>,
    watched: HashSet<String>,
    extra_expiries: BTreeSet<NaiveDate>,
    chain_extra: BTreeMap<NaiveDate, Arc<ChainExtra>>,
    index_prev: HashMap<String, f64>,
    /// Messages for the stream thread to send (Python sends from the caller's thread).
    outbox: Vec<String>,
    stream_connected: bool,
    last_tick_at: Option<Dt>,
    last_error: Option<String>,
    token_rejected: bool,
    token: String,
    token_set_at: Option<Dt>,
    token_expires_at: Option<Dt>,
}

struct IndShared {
    cfg: Settings,
    underlying: String,
    /// the symbol prefix the master gives the index's contracts ("NIFTYNXT" for NIFTYNXT50)
    contract_prefix: String,
    /// "NSE" or "BSE"
    exchange: String,
    master_symbols: Vec<String>,
    expiries: usize,
    strikes_each_side: i64,
    display_each_side: i64,
    cache_dir: PathBuf,
    base_url: String,
    ws_url: String,
    http: Arc<dyn IndstocksHttp>,
    ws_factory: Arc<dyn WsConnector>,
    on_tick: Option<TickHook>,
    clock: Option<Clock>,
    sleep: Sleeper,
    wall: Option<WallClock>,
    auto_stream: std::sync::atomic::AtomicBool,
    st: Mutex<IndState>,
    ws_stop: Event,
    ws_thread: Mutex<Option<JoinHandle<()>>>,
    index_bars_cache: Mutex<Option<(std::time::Instant, HashMap<String, [f64; 3]>, NaiveDate)>>,
}

/// Live broker adapter for the Indstocks REST + WebSocket APIs.
///
/// * Handles the daily 07:00 IST token expiry and 401/403 rejections.
/// * Keeps a background WebSocket stream for the underlying, option contracts and watched instruments.
/// * Overlays live WebSocket ticks onto REST option chain snapshots in `fetch_frame`.
///
/// Cloning gives another handle to the same feed (the stream thread holds one too); call [`IndstocksFeed::close`]
/// to stop the stream.
#[derive(Clone)]
pub struct IndstocksFeed {
    sh: Arc<IndShared>,
}

pub const INDEX_QUOTES: [(&str, &str, &str); 3] =
    [("NIFTY", "Nifty 50", "NIDX_40000001"), ("BANKNIFTY", "Bank Nifty", "NIDX_40000003"), ("SENSEX", "Sensex", "BIDX_40000006")];

fn json_params(pairs: &[(&str, Value)]) -> Vec<(String, Value)> {
    http::params(pairs)
}

impl IndstocksFeed {
    pub const NAME: &'static str = "indstocks";
    pub const BASE_URL: &'static str = "https://api.indstocks.com";
    pub const WS_URL: &'static str = "wss://ws-prices.indstocks.com/api/v1/ws/prices";
    pub const NIFTY_INDEX_ID: &'static str = "40000001";
    /// NIDX scrip ids of the option underlyings.
    pub const INDEX_IDS: [(&'static str, &'static str); 2] = [("NIFTY", "40000001"), ("BANKNIFTY", "40000003")];
    /// Codes in one quotes call, as the quotes recorder sends them (`recorder::quotes::BATCH`).
    pub const QUOTES_PER_CALL: usize = 400;
    /// Seconds to wait after each HTTP 429 before trying again.
    pub const RATE_LIMIT_RETRIES: [f64; 3] = [1.0, 2.5, 5.0];
    /// Pause between the option-chain calls of one snapshot.
    pub const EXPIRY_GAP_SECONDS: f64 = 0.35;

    pub fn token_reset_clock() -> NaiveTime {
        NaiveTime::from_hms_opt(7, 0, 0).unwrap()
    }

    pub fn new(opts: IndstocksOptions) -> FeedResult<IndstocksFeed> {
        let mut watched: HashSet<String> = HashSet::new();
        let bse = opts.exchange.eq_ignore_ascii_case("BSE");
        if !opts.underlying_id.is_empty() {
            watched.insert(format!("{}:{}", if bse { "BIDX" } else { "NIDX" }, opts.underlying_id));
        }
        for (_, _, c) in INDEX_QUOTES {
            watched.insert(c.replace('_', ":"));
        }
        let st = IndState {
            index_id: opts.underlying_id.clone(),
            instruments: Arc::new(vec![]),
            by_id: HashMap::new(),
            by_rest_code: HashMap::new(),
            by_ws_code: HashMap::new(),
            fno_contracts: Arc::new(HashMap::new()),
            vix_id: Some("40000107".into()),
            fut_id: None,
            instruments_day: None,
            ticks: HashMap::new(),
            watched,
            extra_expiries: BTreeSet::new(),
            chain_extra: BTreeMap::new(),
            index_prev: HashMap::new(),
            outbox: vec![],
            stream_connected: false,
            last_tick_at: None,
            last_error: None,
            token_rejected: false,
            token: String::new(),
            token_set_at: None,
            token_expires_at: None,
        };
        let sh = IndShared {
            underlying: opts.underlying.to_uppercase(),
            contract_prefix: underlying_prefix(&opts.underlying),
            exchange: if bse { "BSE".into() } else { "NSE".into() },
            master_symbols: opts.master_symbols.iter().map(|s| s.to_uppercase()).collect(),
            expiries: opts.expiries,
            strikes_each_side: opts.strikes_each_side,
            display_each_side: opts.display_each_side,
            cache_dir: opts.cache_dir.clone(),
            base_url: opts.base_url.clone(),
            ws_url: opts.ws_url.clone(),
            http: opts.http_get.clone().unwrap_or_else(|| Arc::new(UreqIndstocksHttp)),
            ws_factory: opts.ws_factory.clone().unwrap_or_else(|| Arc::new(TcpWsConnector::default())),
            on_tick: opts.on_tick.clone(),
            clock: opts.clock.clone(),
            sleep: opts.sleep.clone().unwrap_or_else(|| Arc::new(|s: f64| std::thread::sleep(std::time::Duration::from_secs_f64(s.max(0.0))))),
            wall: opts.wall.clone(),
            auto_stream: std::sync::atomic::AtomicBool::new(opts.auto_stream),
            st: Mutex::new(st),
            ws_stop: Event::default(),
            ws_thread: Mutex::new(None),
            index_bars_cache: Mutex::new(None),
            cfg: opts.cfg.clone(),
        };
        let feed = IndstocksFeed { sh: Arc::new(sh) };
        let initial = match &opts.token {
            Some(t) => t.clone(),
            None => std::env::var("INDSTOCKS_TOKEN").unwrap_or_default(),
        };
        let initial = py_strip(&initial).to_string();
        if !initial.is_empty() {
            feed.set_token(&initial, opts.token_set_at.as_ref(), Some(false))?;
        }
        Ok(feed)
    }

    fn now(&self) -> Dt {
        match &self.sh.clock {
            Some(c) => c(),
            None => now_local(&self.sh.cfg),
        }
    }

    fn wall_time(&self) -> f64 {
        match &self.sh.wall {
            Some(w) => w(),
            None => dcore::clock::wall_time(),
        }
    }

    pub fn cfg(&self) -> &Settings {
        &self.sh.cfg
    }
    pub fn underlying(&self) -> &str {
        &self.sh.underlying
    }
    /// The index's scrip id (empty until the instrument master names it, for an index without a fixed id).
    pub fn underlying_id(&self) -> String {
        self.sh.st.lock().index_id.clone()
    }

    fn is_bse(&self) -> bool {
        self.sh.exchange == "BSE"
    }

    /// "NIDX" or "BIDX".
    fn index_prefix(&self) -> &'static str {
        if self.is_bse() {
            "BIDX"
        } else {
            "NIDX"
        }
    }

    /// "NFO" or "BFO".
    fn fo_prefix(&self) -> &'static str {
        if self.is_bse() {
            "BFO"
        } else {
            "NFO"
        }
    }

    /// True for a master contract of this feed's index (by symbol prefix and exchange).
    fn is_own_contract(&self, m: &MasterInstrument) -> bool {
        m.segment == "FNO" && *m.underlying == *self.sh.contract_prefix && m.prefix == self.fo_prefix()
    }
    pub fn vix_id(&self) -> Option<String> {
        self.sh.st.lock().vix_id.clone()
    }
    pub fn fut_id(&self) -> Option<String> {
        self.sh.st.lock().fut_id.clone()
    }
    pub fn auto_stream(&self) -> bool {
        self.sh.auto_stream.load(std::sync::atomic::Ordering::Relaxed)
    }
    pub fn set_auto_stream(&self, on: bool) {
        self.sh.auto_stream.store(on, std::sync::atomic::Ordering::Relaxed)
    }
    /// `_fno_contracts`: the underlying's option contracts by (expiry, strike, kind).
    pub fn fno_contracts(&self) -> Arc<HashMap<(NaiveDate, i64, Kind), Arc<Instrument>>> {
        self.sh.st.lock().fno_contracts.clone()
    }
    pub fn fno_contract(&self, expiry: NaiveDate, strike: f64, kind: Kind) -> Option<Arc<Instrument>> {
        self.sh.st.lock().fno_contracts.get(&(expiry, strike_key(strike), kind)).cloned()
    }
    /// `extra_expiries`: later expiries the page asked for, fetched with the nearest ones.
    pub fn extra_expiries(&self) -> BTreeSet<NaiveDate> {
        self.sh.st.lock().extra_expiries.clone()
    }
    pub fn set_extra_expiries(&self, wanted: BTreeSet<NaiveDate>) {
        self.sh.st.lock().extra_expiries = wanted;
    }
    /// The last fetch's far strikes and previous closes of one expiry.
    pub fn chain_extra(&self, expiry: NaiveDate) -> Option<Arc<ChainExtra>> {
        self.sh.st.lock().chain_extra.get(&expiry).cloned()
    }
    /// Units in one lot of this index's options of an expiry, by the exchange's own contract list.
    pub fn lot_of(&self, expiry: NaiveDate) -> Option<f64> {
        let map = self.sh.st.lock().fno_contracts.clone();
        map.iter().filter(|(k, _)| k.0 == expiry).find_map(|(_, i)| match &**i {
            Instrument::Master(m) => m.lot_size,
            Instrument::Dict(_) => None,
        })
    }
    pub fn token(&self) -> String {
        self.sh.st.lock().token.clone()
    }
    pub fn token_set_at(&self) -> Option<Dt> {
        self.sh.st.lock().token_set_at
    }
    pub fn token_expires_at(&self) -> Option<Dt> {
        self.sh.st.lock().token_expires_at
    }
    pub fn instruments_loaded(&self) -> usize {
        self.sh.st.lock().instruments.len()
    }
    /// The watched stream codes, sorted.
    pub fn watched(&self) -> Vec<String> {
        let mut v: Vec<String> = self.sh.st.lock().watched.iter().cloned().collect();
        v.sort();
        v
    }

    // ---- token lifecycle -----------------------------------------------------------------

    pub fn set_token(&self, token: &str, set_at: Option<&Dt>, start_stream: Option<bool>) -> FeedResult<()> {
        let cleaned = py_strip(token).to_string();
        if cleaned.is_empty() {
            return Err(BrokerError::Config("Indstocks token cannot be empty".into()));
        }
        let cfg = &self.sh.cfg;
        let now = localize(set_at.copied().unwrap_or_else(|| self.now()), cfg);
        let daily_exp = next_daily_reset(&now, Self::token_reset_clock(), cfg);
        let expires_at = match decode_jwt_exp(&cleaned, cfg) {
            Some(j) => {
                if j < daily_exp {
                    j
                } else {
                    daily_exp
                }
            }
            None => daily_exp,
        };
        self.stop_stream();
        {
            let mut st = self.sh.st.lock();
            st.token = cleaned;
            st.token_set_at = Some(now);
            st.token_expires_at = Some(expires_at);
            st.token_rejected = false;
            st.last_error = None;
        }
        let should_stream = start_stream.unwrap_or_else(|| self.auto_stream());
        if should_stream && !self.is_token_expired(Some(&now)) {
            self.start_stream();
        }
        Ok(())
    }

    fn token_status_of(&self, st: &IndState, now: Option<&Dt>) -> &'static str {
        if st.token.is_empty() {
            return "missing";
        }
        if st.token_rejected {
            return "expired";
        }
        let current = localize(now.copied().unwrap_or_else(|| self.now()), &self.sh.cfg);
        if let Some(exp) = st.token_expires_at {
            if current >= exp {
                return "expired";
            }
        }
        "active"
    }

    pub fn token_status(&self, now: Option<&Dt>) -> &'static str {
        let st = self.sh.st.lock();
        self.token_status_of(&st, now)
    }

    pub fn is_token_expired(&self, now: Option<&Dt>) -> bool {
        self.token_status(now) != "active"
    }

    fn require_token(&self, now: Option<&Dt>) -> FeedResult<String> {
        let st = self.sh.st.lock();
        match self.token_status_of(&st, now) {
            "missing" => Err(BrokerError::TokenExpired(
                "Indstocks access token is missing. Enter today's token in Broker settings.".into(),
            )),
            "expired" => Err(BrokerError::TokenExpired(
                "Indstocks access token has expired (tokens expire daily at 07:00 IST). Please enter today's new token in Broker settings."
                    .into(),
            )),
            _ => Ok(st.token.clone()),
        }
    }

    fn mark_token_rejected(&self, detail: &str) {
        let mut st = self.sh.st.lock();
        st.token_rejected = true;
        st.stream_connected = false;
        st.last_error = Some(if detail.is_empty() { "Token rejected (401/403) — enter today's fresh token.".into() } else { detail.to_string() });
        self.sh.ws_stop.set();
    }

    pub fn status_json(&self) -> Value {
        let st = self.sh.st.lock();
        let t_status = self.token_status_of(&st, None);
        let masked = if st.token.chars().count() >= 6 {
            format!("••••{}", chars_suffix(&st.token, 6))
        } else if !st.token.is_empty() {
            "••••".to_string()
        } else {
            String::new()
        };
        json!({
            "broker": Self::NAME,
            "label": "Indstocks (Indmoney)",
            "connected": t_status == "active" && (st.stream_connected || st.last_error.is_none()),
            "stream_active": st.stream_connected && !self.sh.ws_stop.is_set(),
            "token_present": !st.token.is_empty(),
            "token_masked": masked,
            "token_status": t_status,
            "token_set_at": st.token_set_at.map(|d| dt_iso(&d)),
            "token_expires_at": st.token_expires_at.map(|d| dt_iso(&d)),
            "daily_token_expiry": "07:00 IST",
            "last_tick_at": st.last_tick_at.map(|d| dt_iso(&d)),
            "last_error": st.last_error,
            "subscribed_count": st.watched.len(),
            "instruments_loaded": st.instruments.len(),
        })
    }

    // ---- HTTP client ---------------------------------------------------------------------

    fn get(&self, path: &str, params: &[(String, Value)], timeout: f64) -> FeedResult<HttpResponse> {
        let token = self.require_token(None)?;
        let headers = vec![("Authorization".to_string(), token)];
        let url = format!("{}{}", self.sh.base_url, path);
        let waits = [Some(Self::RATE_LIMIT_RETRIES[0]), Some(Self::RATE_LIMIT_RETRIES[1]), Some(Self::RATE_LIMIT_RETRIES[2]), None];
        let mut resp = HttpResponse::default();
        for wait in waits {
            resp = self.sh.http.get(&url, &headers, params, timeout).map_err(BrokerError::Network)?;
            let Some(wait) = wait else { break };
            // (a guest's call is not tried again: it is not worth a second one)
            if resp.status != 429 || dcore::guest::on() {
                break;
            }
            // Rate limited: wait (as the broker asks, when it says) and try again.
            let asked = match resp.header("Retry-After") {
                Some(h) if !h.is_empty() => misc::util::py_float_str(h).unwrap_or(0.0),
                _ => 0.0,
            };
            (self.sh.sleep)(py_min(py_max(wait, asked), 10.0));
        }
        if resp.status == 401 || resp.status == 403 {
            self.mark_token_rejected(&format!("HTTP {}: token rejected or expired", resp.status));
            return Err(BrokerError::TokenExpired(
                "Indstocks rejected the token (401/403). Tokens expire daily at 07:00 IST — enter a fresh token.".into(),
            ));
        }
        if resp.status != 200 {
            let text = resp.text();
            return Err(BrokerError::Broker(format!("Indstocks {path} failed: HTTP {} {}", resp.status, chars_prefix(&text, 200))));
        }
        Ok(resp)
    }

    fn get_json(&self, path: &str, params: &[(String, Value)], timeout: f64) -> FeedResult<Value> {
        let resp = self.get(path, params, timeout)?;
        resp.parse_json().map_err(BrokerError::Other)
    }

    // ---- instrument master & search ------------------------------------------------------

    fn load_source_csv(&self, source: &str, day: NaiveDate) -> FeedResult<Option<String>> {
        std::fs::create_dir_all(&self.sh.cache_dir).map_err(|e| BrokerError::Other(e.to_string()))?;
        let cache_file = self.sh.cache_dir.join(format!("indstocks_{source}_{}.csv", date_iso(day)));
        if cache_file.exists() {
            let bytes = std::fs::read(&cache_file).map_err(|e| BrokerError::Other(e.to_string()))?;
            return Ok(Some(String::from_utf8_lossy(&bytes).into_owned()));
        }
        let resp = match self.get("/market/instruments", &json_params(&[("source", json!(source))]), 45.0) {
            Ok(r) => r,
            Err(e) if e.is_token_expired() => return Err(e),
            Err(e) => {
                if source == "fno" || source == "index" {
                    return Err(e);
                }
                log::debug!("Optional Indstocks instrument source {source} unavailable: {e}");
                return Ok(None);
            }
        };
        let text = resp.text();
        std::fs::write(&cache_file, text.as_bytes()).map_err(|e| BrokerError::Other(e.to_string()))?;
        Ok(Some(text))
    }

    /// Load (once a day) the instrument master: indices, equities, F&O contracts.
    pub fn ensure_instruments(&self, now: Option<&Dt>) -> FeedResult<()> {
        let day = localize(now.copied().unwrap_or_else(|| self.now()), &self.sh.cfg).date_naive();
        {
            let st = self.sh.st.lock();
            if st.instruments_day == Some(day) && !st.instruments.is_empty() {
                return Ok(());
            }
        }
        let mut items: Vec<Arc<Instrument>> = vec![];
        let mut by_id = HashMap::new();
        let mut by_rest = HashMap::new();
        let mut by_ws = HashMap::new();
        let mut fno_map: FnoMap = HashMap::new();
        let mut intern = Interner::default();
        for source in ["index", "equity", "fno"] {
            let Some(text) = self.load_source_csv(source, day)? else { continue };
            if text.is_empty() {
                continue;
            }
            let mut reader = DictRecords::new(&text);
            while let Some(raw) = reader.next_rec() {
                let Some(m) = parse_instrument_row(&raw, source, &mut intern) else { continue };
                let key = m.option_type.as_deref().and_then(|o| match o {
                    "CE" => Some(Kind::Upper),
                    "PE" => Some(Kind::Lower),
                    _ => None,
                });
                let fno_key = match (self.is_own_contract(&m), key, m.expiry, m.strike) {
                    (true, Some(kind), Some(exp), Some(strike)) => Some((exp, strike_key(strike), kind)),
                    _ => None,
                };
                let inst = Arc::new(Instrument::Master(m));
                by_id.insert(inst.id().into_owned(), inst.clone());
                by_rest.insert(inst.rest_code().into_owned(), inst.clone());
                by_ws.insert(inst.ws_code().into_owned(), inst.clone());
                if let Some(k) = fno_key {
                    fno_map.insert(k, inst.clone());
                }
                items.push(inst);
            }
        }
        let mut st = self.sh.st.lock();
        if st.index_id.is_empty() {
            // an index without a fixed id (Fin Nifty, Midcap Select, Next 50): its INDEX row in the master
            let prefix = self.index_prefix();
            let found = items.iter().find(|i| match &***i {
                Instrument::Master(m) => {
                    m.segment == "INDEX"
                        && m.prefix == prefix
                        && (self.sh.master_symbols.iter().any(|s| *s == *m.symbol)
                            || m.name.as_deref().is_some_and(|n| self.sh.master_symbols.iter().any(|s| s.eq_ignore_ascii_case(n))))
                }
                _ => false,
            });
            if let Some(i) = found {
                st.index_id = i.id().into_owned();
                st.watched.insert(i.ws_code().into_owned());
            }
        }
        let vix = items.iter().find(|i| matches!(&***i, Instrument::Master(m) if m.segment == "INDEX" && m.symbol.contains("VIX")));
        if let Some(v) = vix {
            st.vix_id = Some(v.id().into_owned());
            st.watched.insert(v.ws_code().into_owned());
        }
        let mut futs: Vec<&Arc<Instrument>> = items
            .iter()
            .filter(|i| match &***i {
                Instrument::Master(m) => {
                    self.is_own_contract(m) && &*m.instrument_type == "FUT" && m.expiry.is_some_and(|e| e >= day)
                }
                _ => false,
            })
            .collect();
        futs.sort_by_key(|i| match &***i {
            Instrument::Master(m) => m.expiry,
            _ => None,
        });
        if let Some(f) = futs.first() {
            st.fut_id = Some(f.id().into_owned());
            st.watched.insert(f.ws_code().into_owned());
        }
        st.instruments = Arc::new(items);
        st.by_id = by_id;
        st.by_rest_code = by_rest;
        st.by_ws_code = by_ws;
        st.fno_contracts = Arc::new(fno_map);
        st.instruments_day = Some(day);
        Ok(())
    }

    fn resolve_in(st: &IndState, r: &InstrumentRef) -> Option<Arc<Instrument>> {
        match r {
            InstrumentRef::Inst(i) if !i.ws_code().is_empty() => return Some(i.clone()),
            InstrumentRef::Dict(d) if dcore::pyjson::truthy(d.get("ws_code").unwrap_or(&Value::Null)) => {
                return Some(Arc::new(Instrument::Dict(d.clone())))
            }
            _ => {}
        }
        let text = r.text();
        let key = py_strip(&text);
        st.by_ws_code.get(key).or_else(|| st.by_rest_code.get(key)).or_else(|| st.by_id.get(key)).cloned()
    }

    /// `_resolve_instrument`.
    pub fn resolve_instrument(&self, r: &InstrumentRef) -> Option<Arc<Instrument>> {
        let st = self.sh.st.lock();
        Self::resolve_in(&st, r)
    }

    /// Search stocks, indices and option contracts matching `query`.
    pub fn search(&self, query: &str, limit: usize) -> FeedResult<Vec<Arc<Instrument>>> {
        let q = py_strip(query).to_uppercase();
        if q.is_empty() {
            return Ok(vec![]);
        }
        self.require_token(None)?;
        self.ensure_instruments(None)?;
        let terms: Vec<&str> = q.split_whitespace().collect();
        let today = self.now().date_naive();
        let (pool, spot_hint) = {
            let st = self.sh.st.lock();
            let hint = st.ticks.get(&st.index_id).and_then(|t| t.ltp);
            (st.instruments.clone(), hint)
        };
        let mut scored: Vec<(u8, String, f64, &str, &Arc<Instrument>)> = vec![];
        for inst in pool.iter() {
            let Instrument::Master(m) = &**inst else { continue };
            if m.expiry.is_some_and(|e| e < today) {
                continue;
            }
            let expiry = m.expiry.map(date_iso).unwrap_or_default();
            // "NIFTYNXT50-..." is the exchange's word; people type its name
            let also = if m.symbol.starts_with("NIFTYNXT") { "NIFTY NEXT 50" } else { "" };
            let hay = format!(
                "{} {} {} {} {} {} {} {also}",
                m.symbol,
                m.name.as_deref().unwrap_or(&m.symbol),
                m.underlying,
                m.strike.map(dcore::pyjson::py_float_repr).unwrap_or_default(),
                m.option_type.as_deref().unwrap_or(""),
                expiry,
                m.segment
            )
            .to_uppercase();
            if !terms.iter().all(|t| hay.contains(t)) {
                continue;
            }
            let sym: &str = &m.symbol;
            let is_spot = m.segment == "EQUITY" || m.segment == "INDEX";
            let rank = if sym == q || (*m.underlying == *q && is_spot) {
                0
            } else if is_spot && sym.starts_with(terms[0]) {
                1
            } else if is_spot {
                2
            } else if sym.starts_with(terms[0]) {
                3
            } else {
                4
            };
            let dist = match (spot_hint, m.strike) {
                (Some(h), Some(k)) if h != 0.0 && k != 0.0 => (k - h).abs(),
                _ => 0.0,
            };
            scored.push((rank, expiry, dist, sym, inst));
        }
        scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.total_cmp(&b.2)).then_with(|| a.3.cmp(b.3)));
        Ok(scored.into_iter().take(limit).map(|s| s.4.clone()).collect())
    }

    // ---- WebSocket real-time streaming ---------------------------------------------------

    /// Subscribe to real-time updates for the given instruments.
    pub fn watch_refs(&self, instruments: &[InstrumentRef]) {
        let mut new_codes: Vec<String> = vec![];
        let mut st = self.sh.st.lock();
        for r in instruments {
            let code: Option<String> = match r {
                InstrumentRef::Dict(d) => {
                    let code = d.get("ws_code").filter(|v| dcore::pyjson::truthy(v)).map(py_str);
                    if let (Some(c), true) = (&code, d.get("id").is_some_and(dcore::pyjson::truthy)) {
                        let inst = Arc::new(Instrument::Dict(d.clone()));
                        st.by_id.entry(py_str(&d["id"])).or_insert_with(|| inst.clone());
                        st.by_ws_code.entry(c.clone()).or_insert(inst);
                    }
                    code
                }
                InstrumentRef::Inst(i) => {
                    let code = i.ws_code().into_owned();
                    let id = i.id().into_owned();
                    if !id.is_empty() && !code.is_empty() {
                        st.by_id.entry(id).or_insert_with(|| i.clone());
                        st.by_ws_code.entry(code.clone()).or_insert_with(|| i.clone());
                    }
                    Some(code)
                }
                InstrumentRef::Code(_) => {
                    let inst = Self::resolve_in(&st, r);
                    Some(match inst {
                        Some(i) => i.ws_code().into_owned(),
                        None => py_strip(&r.text()).to_string(),
                    })
                }
            };
            if let Some(c) = code {
                if !c.is_empty() && !st.watched.contains(&c) {
                    st.watched.insert(c.clone());
                    new_codes.push(c);
                }
            }
        }
        if st.stream_connected && !new_codes.is_empty() {
            st.outbox.push(dcore::pyjson::py_dumps(&json!({"action": "subscribe", "mode": "quote", "instruments": new_codes}), None));
        }
    }

    pub fn start_stream(&self) {
        let _st = self.sh.st.lock();
        if self.token_status_of(&_st, None) != "active" {
            return;
        }
        let mut th = self.sh.ws_thread.lock();
        if th.as_ref().is_some_and(|h| !h.is_finished()) {
            return;
        }
        self.sh.ws_stop.clear();
        let feed = self.clone();
        *th = std::thread::Builder::new().name("indstocks-ws".into()).spawn(move || feed.run_stream()).ok();
    }

    pub fn stop_stream(&self) {
        self.sh.ws_stop.set();
        self.sh.st.lock().stream_connected = false;
    }

    /// Whether the stream thread is running.
    pub fn stream_thread_alive(&self) -> bool {
        self.sh.ws_thread.lock().as_ref().is_some_and(|h| !h.is_finished())
    }

    /// Stop the stream and wait (up to `seconds`) for its thread to end.
    pub fn close_and_join(&self, seconds: f64) {
        self.stop_stream();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs_f64(seconds);
        while self.stream_thread_alive() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// One stream message (`_handle_ws_raw`).
    pub fn handle_ws_raw(&self, raw: &str) {
        let Some(msg) = parse_ws_message(raw) else { return };
        if msg.is_empty() {
            return;
        }
        let inst_id = match msg.get("instrument") {
            None | Some(Value::Null) => return,
            Some(v) => v,
        };
        let Some(Value::Object(data)) = msg.get("data") else { return };
        let sid = py_strip(&py_str(inst_id)).to_string();
        let ltp = first_number(data, &["ltp", "live_price", "last_price", "close"]);
        let now_dt = self.now();
        let lag_ms = match msg.get("timestamp") {
            Some(v) if dcore::pyjson::truthy(v) => match misc::util::py_float(v) {
                Some(ts) => Some((self.wall_time() * 1000.0 - ts) as i64),
                None => {
                    self.sh.st.lock().last_error = Some(format!("could not convert string to float: {}", py_repr(v)));
                    return;
                }
            },
            _ => None,
        };
        let mut tick = Tick {
            id: sid.clone(),
            ltp: finite_or_none(ltp),
            bid: finite_or_none(first_number(data, &["bid", "bid_price", "best_bid_price", "top_bid_price"])),
            ask: finite_or_none(first_number(data, &["ask", "ask_price", "best_ask_price", "top_ask_price"])),
            bid_qty: finite_or_none(first_number(data, &["bid_qty", "best_bid_quantity", "top_bid_quantity"])),
            ask_qty: finite_or_none(first_number(data, &["ask_qty", "best_ask_quantity", "top_ask_quantity"])),
            volume: finite_or_none(first_number(data, &["volume", "vol", "volume_traded"])),
            oi: finite_or_none(first_number(data, &["oi", "open_interest"])),
            high: finite_or_none(first_number(data, &["high", "day_high"])),
            low: finite_or_none(first_number(data, &["low", "day_low"])),
            prev_close: finite_or_none(first_number(data, &["prev_close", "previous_close"])),
            iv: finite_or_none(normalize_iv(data.get("iv"))),
            lag_ms,
            ts: dt_iso(&now_dt),
            meta: None,
        };
        let tick = {
            let mut st = self.sh.st.lock();
            if let Some(meta) = st.by_id.get(&sid) {
                tick.meta = Some((meta.symbol().into_owned(), meta.ws_code().into_owned(), meta.rest_code().into_owned()));
            }
            if let Some(prev) = st.ticks.get(&sid) {
                if tick.ltp.is_none() {
                    tick.ltp = prev.ltp;
                }
                if tick.prev_close.is_none() {
                    tick.prev_close = prev.prev_close;
                }
            }
            let tick = Arc::new(tick);
            st.ticks.insert(sid, tick.clone());
            st.last_tick_at = Some(now_dt);
            st.last_error = None;
            tick
        };
        if let Some(cb) = &self.sh.on_tick {
            cb(&tick);
        }
    }

    fn on_ws_error(&self, err: &WsError) {
        if matches!(err.status_code, Some(401) | Some(403)) {
            self.mark_token_rejected(&format!(
                "WebSocket rejected token (HTTP {}). Enter today's new token.",
                err.status_code.unwrap()
            ));
        } else {
            self.sh.st.lock().last_error = Some(err.message.clone());
        }
    }

    fn run_connection(&self, conn: &mut Box<dyn WsConn>) {
        // on_open
        let instruments = {
            let mut st = self.sh.st.lock();
            st.stream_connected = true;
            st.last_error = None;
            st.outbox.clear();
            let mut v: Vec<String> = st.watched.iter().cloned().collect();
            v.sort();
            v
        };
        if !instruments.is_empty() {
            let msg = dcore::pyjson::py_dumps(&json!({"action": "subscribe", "mode": "quote", "instruments": instruments}), None);
            if let Err(e) = conn.send_text(&msg) {
                self.on_ws_error(&e);
                return;
            }
        }
        loop {
            if self.sh.ws_stop.is_set() {
                conn.close();
                return;
            }
            let pending = std::mem::take(&mut self.sh.st.lock().outbox);
            for m in pending {
                if let Err(e) = conn.send_text(&m) {
                    log::debug!("WS incremental subscribe failed: {e}");
                }
            }
            match conn.recv(std::time::Duration::from_millis(200)) {
                Ok(Some(WsEvent::Text(raw))) => self.handle_ws_raw(&raw),
                Ok(Some(WsEvent::Closed)) => return,
                Ok(None) => {}
                Err(e) => {
                    self.on_ws_error(&e);
                    conn.close();
                    return;
                }
            }
        }
    }

    fn run_stream(&self) {
        let mut backoff = 1.0f64;
        while !self.sh.ws_stop.is_set() {
            if self.is_token_expired(None) {
                self.mark_token_rejected("Token expired (07:00 IST). Enter a new token.");
                break;
            }
            let token = self.sh.st.lock().token.clone();
            let connected_at = self.wall_time();
            match self.sh.ws_factory.connect(&self.sh.ws_url, &[format!("Authorization: {token}")]) {
                Ok(mut conn) => self.run_connection(&mut conn),
                Err(e) => self.on_ws_error(&e),
            }
            // on_close
            self.sh.st.lock().stream_connected = false;
            if self.sh.ws_stop.is_set() {
                break;
            }
            if self.wall_time() - connected_at > 60.0 {
                backoff = 1.0;
            }
            self.sh.ws_stop.wait(backoff);
            backoff = (backoff * 2.0).min(30.0);
        }
    }

    // ---- single quote lookup -------------------------------------------------------------

    /// The underlying index's day open/high/low/last and the India VIX last price from `/market/quotes/full`.
    pub fn day_bar(&self) -> FeedResult<Option<DayBar>> {
        self.require_token(None)?;
        let vix_id = self.vix_id().unwrap_or_else(|| "40000107".into());
        let nifty = format!("{}_{}", self.index_prefix(), self.underlying_id());
        let vix = format!("NIDX_{vix_id}");
        let body = self.get_json("/market/quotes/full", &json_params(&[("scrip-codes", json!(format!("{nifty},{vix}")))]), 15.0)?;
        let empty = Value::Object(Map::new());
        let data = match &body {
            Value::Object(m) => m.get("data").filter(|v| dcore::pyjson::truthy(v)).unwrap_or(&empty),
            _ => &empty,
        };
        let n = data.get(&nifty).filter(|v| dcore::pyjson::truthy(v));
        let v = data.get(&vix).filter(|v| dcore::pyjson::truthy(v));
        let bar = DayBar {
            open: first_number_v(n, &["day_open", "open"]),
            high: first_number_v(n, &["day_high", "high"]),
            low: first_number_v(n, &["day_low", "low"]),
            close: first_number_v(n, &["live_price", "ltp", "close"]),
            prev_close: first_number_v(n, &["prev_close"]),
            vix_close: first_number_v(v, &["live_price", "ltp"]),
        };
        if ![bar.open, bar.high, bar.low, bar.close].iter().all(|x| finite(*x) && *x > 0.0) {
            return Ok(None);
        }
        let lo = py_min(bar.open, bar.close);
        let hi = py_max(bar.open, bar.close);
        if !(bar.low <= lo && lo <= hi && hi <= bar.high) {
            return Ok(None);
        }
        Ok(Some(bar))
    }

    /// Latest quote for a single stock, index or option contract (stream tick, else REST).
    pub fn quote(&self, instrument: &InstrumentRef) -> FeedResult<Value> {
        self.require_token(None)?;
        let inst = self.quoted_instrument(instrument);
        // a guest's look adds nothing to what the stream carries
        if !dcore::guest::on() {
            self.watch_refs(&[InstrumentRef::Inst(inst.clone())]);
            if self.auto_stream() {
                self.start_stream();
            }
        }
        let rest_code = inst.rest_code().into_owned();
        let mut rest_data = Map::new();
        for endpoint in ["/market/quotes/full", "/market/quotes/ltp"] {
            match self.get_json(endpoint, &json_params(&[("scrip-codes", json!(rest_code))]), 15.0) {
                Ok(body) => {
                    if let Some(entry) = body.get("data").and_then(|d| d.get(&rest_code)) {
                        rest_data = entry.as_object().cloned().unwrap_or_default();
                        break;
                    }
                }
                Err(e) if e.is_token_expired() => return Err(e),
                // no price for a guest now: the server still has the last one with its time
                Err(e) if dcore::guest::on() && !self.sh.st.lock().ticks.contains_key(&*inst.id()) => return Err(e),
                Err(_) if dcore::guest::on() => break,
                Err(e) => {
                    log::debug!("Indstocks quote {endpoint} failed for {rest_code}: {e}");
                    if e.is_rate_limited() {
                        break; // the other endpoint has the same limit
                    }
                }
            }
        }
        Ok(self.quote_of(&inst, &rest_data))
    }

    /// The same for many instruments, [`QUOTES_PER_CALL`] codes a call. They are not added to the stream's watch list: this
    /// is for reading a book of trades every few seconds. None in an instrument's place: the broker gave nothing for it.
    pub fn quotes(&self, instruments: &[InstrumentRef]) -> FeedResult<Vec<Option<Value>>> {
        self.require_token(None)?;
        let insts: Vec<Arc<Instrument>> = instruments.iter().map(|i| self.quoted_instrument(i)).collect();
        let mut out = vec![];
        for part in insts.chunks(Self::QUOTES_PER_CALL) {
            let codes: Vec<String> = part.iter().map(|i| i.rest_code().into_owned()).collect();
            let body = self.get_json("/market/quotes/full", &json_params(&[("scrip-codes", json!(codes.join(",")))]), 15.0)?;
            for (inst, code) in part.iter().zip(&codes) {
                out.push(body.get("data").and_then(|d| d.get(code)).and_then(Value::as_object).map(|rest| self.quote_of(inst, rest)));
            }
        }
        Ok(out)
    }

    /// The instrument of the broker's list, or one made from the code when the list has none.
    fn quoted_instrument(&self, instrument: &InstrumentRef) -> Arc<Instrument> {
        match self.resolve_instrument(instrument) {
            Some(i) => i,
            None => {
                let raw = py_strip(&instrument.text()).to_string();
                let rest_code = raw.replace(':', "_");
                let ws_code = raw.replace('_', ":");
                let sid = raw.split(':').next_back().unwrap_or("").split('_').next_back().unwrap_or("").to_string();
                let mut d = Map::new();
                d.insert("id".into(), json!(sid));
                d.insert("symbol".into(), json!(raw));
                d.insert("name".into(), json!(raw));
                d.insert("segment".into(), json!(""));
                d.insert("exchange".into(), json!(""));
                d.insert("ws_code".into(), json!(ws_code));
                d.insert("rest_code".into(), json!(rest_code));
                Arc::new(Instrument::Dict(d))
            }
        }
    }

    /// One instrument's quote from the broker's answer for it and the stream's newest tick.
    fn quote_of(&self, inst: &Instrument, rest_data: &Map<String, Value>) -> Value {
        let id = inst.id().into_owned();
        let cached: Option<Arc<Tick>> = self.sh.st.lock().ticks.get(&id).cloned();
        let rest_code = inst.rest_code().into_owned();
        // The stream's tick is the newest price while ticks keep coming. When it is older than a few seconds (a thin
        // stock option, a stream that stopped) and the broker answered with a price now, that answer is newer.
        let rest_now = finite(first_number(rest_data, &["live_price", "ltp", "last_price"]));
        let c = cached.as_deref().filter(|t| !rest_now || tick_age_seconds(&t.ts, &self.now()) <= TICK_FRESH_SECONDS);
        let mut ltp = c.and_then(|t| t.ltp);
        // only yesterday's close is known: a price, but not today's
        let mut only_close = false;
        if ltp.is_none() {
            ltp = finite_or_none(first_number(rest_data, &["live_price", "ltp", "last_price"]));
            if ltp.is_none() {
                ltp = finite_or_none(first_number(rest_data, &["close"]));
                only_close = ltp.is_some();
            }
        }
        let mut prev_close = first_number(rest_data, &["prev_close", "previous_close", "previous_close_price"]);
        if !finite(prev_close) {
            if let Some(p) = c.and_then(|t| t.prev_close) {
                prev_close = p;
            }
        }
        let change = match ltp {
            Some(l) if finite(prev_close) && prev_close > 0.0 => Some(l - prev_close),
            _ => None,
        };
        let change_pct = change.filter(|_| finite(prev_close) && prev_close > 0.0).map(|ch| ch / prev_close * 100.0);
        let (mut depth_bid, mut depth_ask) = (f64::NAN, f64::NAN);
        if let Some(Value::Object(depth_root)) = rest_data.get("market_depth") {
            let book = depth_root.get(&rest_code).filter(|v| dcore::pyjson::truthy(v)).or_else(|| depth_root.values().next());
            if let Some(Value::Object(book)) = book {
                if let Some(Value::Array(depth)) = book.get("depth") {
                    if let Some(first) = depth.first() {
                        let top = if dcore::pyjson::truthy(first) { first } else { &Value::Null };
                        let price = |side: &str| -> f64 {
                            match top.get(side) {
                                Some(s) if dcore::pyjson::truthy(s) => as_float(s.get("price").unwrap_or(&Value::Null)),
                                _ => f64::NAN,
                            }
                        };
                        depth_bid = price("buy");
                        depth_ask = price("sell");
                    }
                }
            }
        }
        let num = finite_or_none;
        let fnr = |keys: &[&str]| num(first_number(rest_data, keys));
        let mut out = inst.to_json();
        let ts = match c {
            Some(t) if !t.ts.is_empty() => t.ts.clone(),
            _ => dt_iso(&self.now()),
        };
        let fields: Vec<(&str, Value)> = vec![
            ("ltp", opt_json(ltp)),
            ("prev_close", opt_json(num(prev_close))),
            ("change", opt_json(change)),
            ("change_pct", opt_json(change_pct)),
            ("bid", opt_json(py_or(&[c.and_then(|t| t.bid), fnr(&["bid", "bid_price", "best_bid_price", "top_bid_price"]), num(depth_bid)]))),
            ("ask", opt_json(py_or(&[c.and_then(|t| t.ask), fnr(&["ask", "ask_price", "best_ask_price", "top_ask_price"]), num(depth_ask)]))),
            ("volume", opt_json(py_or(&[c.and_then(|t| t.volume), fnr(&["volume", "volume_traded"])]))),
            ("oi", opt_json(py_or(&[c.and_then(|t| t.oi), fnr(&["oi", "open_interest"])]))),
            ("high", opt_json(py_or(&[c.and_then(|t| t.high), fnr(&["high", "day_high"])]))),
            ("low", opt_json(py_or(&[c.and_then(|t| t.low), fnr(&["low", "day_low"])]))),
            ("lag_ms", c.and_then(|t| t.lag_ms).map(|x| json!(x)).unwrap_or(Value::Null)),
            ("ts", json!(ts)),
            ("stream", json!(if c.is_some_and(|t| t.ltp.is_some()) { "websocket" } else if only_close { "close" } else { "rest" })),
        ];
        for (k, v) in fields {
            out.insert(k.into(), v);
        }
        Value::Object(out)
    }

    // ---- full option chain snapshot ------------------------------------------------------

    fn upcoming_expiries(&self, now: &Dt) -> Vec<NaiveDate> {
        let now = localize(*now, &self.sh.cfg);
        let (all, extra) = {
            let st = self.sh.st.lock();
            let set: BTreeSet<NaiveDate> = st.fno_contracts.keys().map(|k| k.0).collect();
            (set, st.extra_expiries.clone())
        };
        let live: Vec<NaiveDate> = all.into_iter().filter(|e| tau_years(&now, *e, &self.sh.cfg) > 0.0).collect();
        let n = self.sh.expiries.min(live.len());
        let mut out = live[..n].to_vec();
        out.extend(extra.into_iter().filter(|e| live[n..].contains(e)));
        out
    }

    /// Every option expiry still running, from the instrument master.
    pub fn available_expiries(&self, now: &Dt) -> FeedResult<Vec<NaiveDate>> {
        let now = localize(*now, &self.sh.cfg);
        self.ensure_instruments(Some(&now))?;
        let all: BTreeSet<NaiveDate> = self.sh.st.lock().fno_contracts.keys().map(|k| k.0).collect();
        Ok(all.into_iter().filter(|e| tau_years(&now, *e, &self.sh.cfg) > 0.0).collect())
    }

    /// Nifty 50, Bank Nifty and Sensex: live price (the stream's last tick, else REST) and the day's change.
    pub fn fetch_indices(&self) -> FeedResult<Vec<Value>> {
        self.require_token(None)?;
        let codes: Vec<&str> = INDEX_QUOTES.iter().map(|q| q.2).collect();
        let mut rest = Map::new();
        match self.get_json("/market/quotes/full", &json_params(&[("scrip-codes", json!(codes.join(",")))]), 10.0) {
            Ok(Value::Object(body)) => {
                if let Some(Value::Object(d)) = body.get("data") {
                    rest = d.clone();
                }
            }
            Ok(_) => {}
            // half an answer would stand on the desk's own page for a moment: a guest gets the last whole one
            Err(e) if e.is_token_expired() || dcore::guest::on() => return Err(e),
            Err(e) => log::debug!("Indstocks index quotes failed: {e}"),
        }
        let mut out: Vec<Map<String, Value>> = vec![];
        for (key, name, code) in INDEX_QUOTES {
            let sid = code.split('_').nth(1).unwrap_or("");
            let tick: Option<Arc<Tick>> = self.sh.st.lock().ticks.get(sid).cloned();
            let data = rest.get(code).filter(|v| dcore::pyjson::truthy(v));
            let mut ltp = tick.as_ref().and_then(|t| t.ltp);
            if ltp.is_none() {
                ltp = finite_or_none(first_number_v(data, &["live_price", "ltp", "last_price"]));
            }
            let mut prev = first_number_v(data, &["prev_close", "previous_close", "previous_close_price"]);
            if !finite(prev) {
                prev = match tick.as_ref().and_then(|t| t.prev_close) {
                    Some(p) if p != 0.0 => p,
                    _ => self.sh.st.lock().index_prev.get(key).copied().unwrap_or(f64::NAN),
                };
            }
            let prev = if finite(prev) && prev > 0.0 {
                self.sh.st.lock().index_prev.insert(key.to_string(), prev);
                Some(prev)
            } else {
                None
            };
            let change = match (ltp, prev) {
                (Some(l), Some(p)) if p != 0.0 => Some(l - p),
                _ => None,
            };
            let th = tick.as_ref().and_then(|t| t.high).filter(|x| finite(*x));
            let tl = tick.as_ref().and_then(|t| t.low).filter(|x| finite(*x));
            let open = first_number_v(data, &["open", "day_open", "open_price"]);
            let high = th.unwrap_or_else(|| first_number_v(data, &["high", "day_high", "high_price"]));
            let low = tl.unwrap_or_else(|| first_number_v(data, &["low", "day_low", "low_price"]));
            let mut item = Map::new();
            item.insert("key".into(), json!(key));
            item.insert("name".into(), json!(name));
            item.insert("ltp".into(), opt_json(ltp));
            item.insert("prev_close".into(), opt_json(prev));
            item.insert("change".into(), opt_json(change));
            item.insert("change_pct".into(), opt_json(change.map(|c| c / prev.unwrap() * 100.0)));
            item.insert("open".into(), opt_json(finite_or_none(open)));
            item.insert("high".into(), opt_json(finite_or_none(high)));
            item.insert("low".into(), opt_json(finite_or_none(low)));
            out.push(item);
        }
        let missing = |it: &Map<String, Value>| ["open", "high", "low"].iter().any(|k| it[*k].is_null());
        if out.iter().any(missing) {
            let bars = self.index_day_bars()?;
            for it in out.iter_mut() {
                let key = it["key"].as_str().unwrap_or("").to_string();
                if let Some(bar) = bars.get(&key) {
                    for (i, k) in ["open", "high", "low"].iter().enumerate() {
                        if it[*k].is_null() && finite(bar[i]) {
                            it.insert(k.to_string(), json!(bar[i]));
                        }
                    }
                }
            }
        }
        Ok(out.into_iter().map(Value::Object).collect())
    }

    /// Today's open/high/low of each strip index from its 5-minute candles (cached a minute).
    fn index_day_bars(&self) -> FeedResult<HashMap<String, [f64; 3]>> {
        let now = self.now();
        {
            let cached = self.sh.index_bars_cache.lock();
            if let Some((at, bars, day)) = cached.as_ref() {
                if at.elapsed().as_secs_f64() < 60.0 && *day == now.date_naive() {
                    return Ok(bars.clone());
                }
            }
        }
        let mut out: HashMap<String, [f64; 3]> = HashMap::new();
        let (open_dt, _) = session_bounds(now.date_naive(), &self.sh.cfg);
        if weekday(now.date_naive()) < 5 && now >= open_dt {
            let codes: Vec<(&str, &str)> = INDEX_QUOTES.iter().map(|q| (q.2, q.0)).collect();
            let joined = codes.iter().map(|c| c.0).collect::<Vec<_>>().join(",");
            let params = json_params(&[
                ("scrip-codes", json!(joined)),
                ("start_time", json!((timestamp(&open_dt) * 1000.0) as i64)),
                ("end_time", json!((timestamp(&now) * 1000.0) as i64)),
            ]);
            match self.get_json("/market/historical/5minute", &params, 10.0) {
                Ok(body) => {
                    let data = body.get("data").filter(|v| dcore::pyjson::truthy(v));
                    for (code, key) in &codes {
                        let candles = data.and_then(|d| d.get(*code)).and_then(|c| c.get("candles"));
                        let Some(Value::Array(candles)) = candles else { continue };
                        if candles.is_empty() {
                            continue;
                        }
                        let mut sorted: Vec<&Value> = candles.iter().collect();
                        sorted.sort_by(|a, b| {
                            let ka = a.get("ts").and_then(|v| v.as_f64()).unwrap_or(0.0);
                            let kb = b.get("ts").and_then(|v| v.as_f64()).unwrap_or(0.0);
                            ka.total_cmp(&kb)
                        });
                        let g = |c: &Value, k: &str| as_float(c.get(k).unwrap_or(&Value::Null));
                        let mut high = g(sorted[0], "h");
                        let mut low = g(sorted[0], "l");
                        for c in &sorted[1..] {
                            high = py_max(high, g(c, "h"));
                            low = py_min(low, g(c, "l"));
                        }
                        out.insert(key.to_string(), [g(sorted[0], "o"), high, low]);
                    }
                }
                Err(e) if e.is_token_expired() => return Err(e),
                Err(e) => log::debug!("Indstocks index candles failed: {e}"),
            }
        }
        *self.sh.index_bars_cache.lock() = Some((std::time::Instant::now(), out.clone(), now.date_naive()));
        Ok(out)
    }

    /// `_extract_chain_payload`: rows of one expiry from an option-chain answer; returns (spot, futures, vix).
    fn extract_chain_payload(
        &self,
        data: &Value,
        expiry: NaiveDate,
        rows_out: &mut Vec<ChainRow>,
        watch_list: &mut Vec<Arc<Instrument>>,
        extra: &mut ChainExtra,
        contracts: Option<Arc<FnoMap>>,
    ) -> FeedResult<(f64, f64, f64)> {
        let Value::Object(data) = data else {
            return Err(BrokerError::Other(format!("'{}' object has no attribute 'get'", json_type(data))));
        };
        let mut spot = first_number(data, &["underlying_ltp", "spot", "spot_price"]);
        let mut futures = first_number(data, &["futures", "future_ltp", "futures_ltp"]);
        let mut vix = first_number(data, &["vix", "india_vix"]);
        let inner = match data.get("data") {
            Some(Value::Object(m)) if !m.is_empty() => Some(m),
            _ => None,
        };
        if let Some(inner) = inner {
            if !finite(spot) {
                spot = first_number(inner, &["underlying_ltp", "spot", "spot_price"]);
            }
            if !finite(futures) {
                futures = first_number(inner, &["futures", "future_ltp", "futures_ltp"]);
            }
            if !finite(vix) {
                vix = first_number(inner, &["vix", "india_vix"]);
            }
        }
        let empty = Map::new();
        let mut raw_entries: Option<Vec<Cow<'_, Map<String, Value>>>> = None;
        fn as_entries(list: &[Value]) -> Vec<Cow<'_, Map<String, Value>>> {
            list.iter()
                .map(|v| match v {
                    Value::Object(m) => Cow::Borrowed(m),
                    _ => Cow::Owned(Map::new()),
                })
                .collect()
        }
        'outer: for container in [data, inner.unwrap_or(&empty)] {
            for key in ["strikes", "option_chain", "chain", "rows", "data"] {
                match container.get(key) {
                    Some(Value::Array(list)) => {
                        raw_entries = Some(as_entries(list));
                        break 'outer;
                    }
                    Some(Value::Object(m)) if key == "strikes" => {
                        raw_entries = Some(
                            m.iter()
                                .map(|(k, v)| match v {
                                    Value::Object(vm) => {
                                        let mut e = Map::new();
                                        e.insert("strike_price".into(), json!(k));
                                        for (a, b) in vm {
                                            e.insert(a.clone(), b.clone());
                                        }
                                        Cow::Owned(e)
                                    }
                                    _ => Cow::Owned(Map::new()),
                                })
                                .collect(),
                        );
                        break 'outer;
                    }
                    _ => {}
                }
            }
        }
        let (ticks, fno_map) = {
            let st = self.sh.st.lock();
            (st.ticks.clone(), contracts.unwrap_or_else(|| st.fno_contracts.clone()))
        };
        let mut add_option_row = |strike_val: f64, kind: Kind, item: &Map<String, Value>| {
            if !finite(strike_val) {
                return;
            }
            let mut sid = py_strip(&pick(item, &["security_id", "SECURITY_ID", "token"]).map(py_str).unwrap_or_default()).to_string();
            let contract = fno_map.get(&(expiry, strike_key(strike_val), kind));
            if sid.is_empty() {
                if let Some(c) = contract {
                    sid = c.id().into_owned();
                }
            }
            if let Some(c) = contract {
                watch_list.push(c.clone());
            }
            let tick = if sid.is_empty() { None } else { ticks.get(&sid) };
            let has_ws_ltp = tick.is_some_and(|t| t.ltp.is_some());
            let tv = |f: fn(&Tick) -> Option<f64>| tick.and_then(|t| f(t));
            let ltp = if has_ws_ltp { tick.unwrap().ltp.unwrap() } else { first_number(item, &["ltp", "last_price", "live_price"]) };
            let bid = tv(|t| t.bid).unwrap_or_else(|| {
                if has_ws_ltp {
                    f64::NAN
                } else {
                    first_number(item, &["top_bid_price", "bid", "bid_price", "best_bid_price"])
                }
            });
            let ask = tv(|t| t.ask).unwrap_or_else(|| {
                if has_ws_ltp {
                    f64::NAN
                } else {
                    first_number(item, &["top_ask_price", "ask", "ask_price", "best_ask_price"])
                }
            });
            let bid_qty = tv(|t| t.bid_qty).unwrap_or_else(|| first_number(item, &["top_bid_quantity", "bid_qty", "best_bid_quantity"]));
            let ask_qty = tv(|t| t.ask_qty).unwrap_or_else(|| first_number(item, &["top_ask_quantity", "ask_qty", "best_ask_quantity"]));
            let volume = tv(|t| t.volume).unwrap_or_else(|| first_number(item, &["volume", "vol", "volume_traded"]));
            let oi = tv(|t| t.oi).unwrap_or_else(|| first_number(item, &["oi", "open_interest"]));
            let iv = tv(|t| t.iv).unwrap_or_else(|| normalize_iv(pick(item, &["iv", "implied_volatility"])));
            let before = first_number(item, &["previous_close_price", "prev_close", "previous_close"]);
            if finite(before) && before > 0.0 {
                extra.prev_close.insert((strike_key(strike_val), kind), before);
            }
            let oi_before = first_number(item, &["previous_oi", "prev_oi"]);
            if finite(oi_before) && oi_before > 0.0 {
                extra.prev_oi.insert((strike_key(strike_val), kind), oi_before);
            }
            extra.market.insert(
                (strike_key(strike_val), kind),
                Market {
                    bid: first_number(item, &["top_bid_price", "bid", "bid_price", "best_bid_price"]),
                    ask: first_number(item, &["top_ask_price", "ask", "ask_price", "best_ask_price"]),
                    bid_qty: first_number(item, &["top_bid_quantity", "bid_qty", "best_bid_quantity"]),
                    ask_qty: first_number(item, &["top_ask_quantity", "ask_qty", "best_ask_quantity"]),
                    volume: first_number(item, &["volume", "vol", "volume_traded"]),
                    ltp: first_number(item, &["ltp", "last_price", "live_price"]),
                },
            );
            let z = |x: f64| if finite(x) { x } else { 0.0 };
            rows_out.push(ChainRow {
                expiry,
                strike: strike_val,
                kind,
                ltp,
                bid,
                ask,
                bid_qty: z(bid_qty),
                ask_qty: z(ask_qty),
                volume: z(volume),
                oi: z(oi),
                iv,
            });
        };
        for entry in raw_entries.unwrap_or_default() {
            let entry: &Map<String, Value> = &entry;
            let strike = first_number(entry, &["strike", "strike_price", "STRIKE_PRICE"]);
            if ["ce", "CE", "call", "CALL", "pe", "PE", "put", "PUT"].iter().any(|k| entry.contains_key(*k)) {
                if let Some(Value::Object(ce)) = pick(entry, &["ce", "CE", "call", "CALL"]) {
                    add_option_row(strike, Kind::Upper, ce);
                }
                if let Some(Value::Object(pe)) = pick(entry, &["pe", "PE", "put", "PUT"]) {
                    add_option_row(strike, Kind::Lower, pe);
                }
            } else {
                let opt = py_strip(&pick(entry, &["option_type", "OPTION_TYPE", "kind", "instrument_type"]).map(py_str).unwrap_or_default())
                    .to_uppercase();
                match opt.as_str() {
                    "CE" | "CALL" | "U" | "UPPER" => add_option_row(strike, Kind::Upper, entry),
                    "PE" | "PUT" | "L" | "LOWER" => add_option_row(strike, Kind::Lower, entry),
                    _ => {}
                }
            }
        }
        Ok((spot, futures, vix))
    }

    /// `_fetch_payload` as a frame: the nearest expiries' chains with live ticks overlaid.
    pub fn fetch_chain(&self, now: &Dt) -> FeedResult<ChainFrame> {
        let now = localize(*now, &self.sh.cfg);
        self.require_token(Some(&now))?;
        self.ensure_instruments(Some(&now))?;
        if self.underlying_id().is_empty() {
            // an empty underlying-scrip only gets a 400 "Invalid exchange, segment, underlying-scrip or expiry"
            return Err(BrokerError::Broker(format!(
                "The {} index is not in today's INDstocks index list under any of the names {:?}.",
                self.sh.underlying, self.sh.master_symbols
            )));
        }
        let expiries = self.upcoming_expiries(&now);
        if expiries.is_empty() {
            return Err(BrokerError::Broker(format!("No upcoming {} option expiries found in instrument master.", self.sh.underlying)));
        }
        let mut rows: Vec<ChainRow> = vec![];
        let mut watch_contracts: Vec<Arc<Instrument>> = vec![];
        let mut extras: BTreeMap<NaiveDate, Arc<ChainExtra>> = BTreeMap::new();
        let (mut spot, mut futures, mut vix) = (f64::NAN, f64::NAN, f64::NAN);
        for (n, expiry) in expiries.iter().enumerate() {
            if n > 0 {
                (self.sh.sleep)(Self::EXPIRY_GAP_SECONDS); // stay under the broker's rate limit
            }
            let params = json_params(&[
                ("exchange", json!(self.sh.exchange)),
                ("segment", json!("INDEX")),
                ("underlying-scrip", json!(self.underlying_id())),
                ("expiry", json!(date_iso(*expiry))),
                ("strike_count", json!(self.sh.strikes_each_side.max(self.sh.display_each_side))),
            ]);
            let body = match self.get_json("/market/option-chain", &params, 20.0) {
                Ok(b) => b,
                // a later expiry someone looks at must not take the nearest ones' prices away from everything else
                Err(e) if n >= self.sh.expiries && !e.is_token_expired() => {
                    log::warn!("the {} chain was not fetched, the others go on: {e}", date_iso(*expiry));
                    continue;
                }
                Err(e) => return Err(e),
            };
            let mut got: Vec<ChainRow> = vec![];
            let mut extra = ChainExtra { at: now.timestamp(), ..ChainExtra::default() };
            let (s, f, v) = self.extract_chain_payload(&body, *expiry, &mut got, &mut watch_contracts, &mut extra, None)?;
            if self.sh.display_each_side > self.sh.strikes_each_side {
                let wide = (2 * self.sh.display_each_side + 1) as usize;
                (got, extra.far) = split_window(got, self.sh.strikes_each_side.max(0) as usize, wide, s);
            }
            rows.append(&mut got);
            extras.insert(*expiry, Arc::new(extra));
            if !finite(spot) && finite(s) {
                spot = s;
            }
            if !finite(futures) && finite(f) {
                futures = f;
            }
            if !finite(vix) && finite(v) {
                vix = v;
            }
        }
        {
            let mut st = self.sh.st.lock();
            let today = now.date_naive();
            st.chain_extra.retain(|e, _| *e >= today);
            st.chain_extra.append(&mut extras);
        }
        // Overlay fresher WebSocket spot / VIX / futures ticks if available.
        let (spot_tick, vix_tick, fut_tick, vix_id, fut_id) = {
            let st = self.sh.st.lock();
            let g = |id: &Option<String>| id.as_ref().and_then(|i| st.ticks.get(i).cloned());
            (st.ticks.get(&st.index_id).cloned(), g(&st.vix_id), g(&st.fut_id), st.vix_id.clone(), st.fut_id.clone())
        };
        if let Some(l) = spot_tick.and_then(|t| t.ltp) {
            spot = l;
        }
        if let Some(l) = vix_tick.and_then(|t| t.ltp) {
            vix = l;
        }
        if let Some(l) = fut_tick.and_then(|t| t.ltp) {
            futures = l;
        }
        // Fetch VIX / futures LTP once via REST if not yet streamed.
        let vix_id = vix_id.filter(|s| !s.is_empty());
        let fut_id = fut_id.filter(|s| !s.is_empty());
        if (!finite(vix) && vix_id.is_some()) || (!finite(futures) && fut_id.is_some()) {
            let mut codes = vec![];
            if !finite(vix) {
                if let Some(v) = &vix_id {
                    codes.push(format!("NIDX_{v}"));
                }
            }
            if !finite(futures) {
                if let Some(f) = &fut_id {
                    codes.push(format!("{}_{f}", self.fo_prefix()));
                }
            }
            if !codes.is_empty() {
                match self.get_json("/market/quotes/ltp", &json_params(&[("scrip-codes", json!(codes.join(",")))]), 10.0) {
                    Ok(q) => {
                        let qdata = q.get("data").filter(|v| dcore::pyjson::truthy(v));
                        if let Some(v) = &vix_id {
                            if !finite(vix) {
                                let val = first_number_v(qdata.and_then(|d| d.get(format!("NIDX_{v}"))), &["live_price", "ltp"]);
                                if finite(val) {
                                    vix = val;
                                }
                            }
                        }
                        if let Some(f) = &fut_id {
                            if !finite(futures) {
                                let val = first_number_v(qdata.and_then(|d| d.get(format!("{}_{f}", self.fo_prefix()))), &["live_price", "ltp"]);
                                if finite(val) {
                                    futures = val;
                                }
                            }
                        }
                    }
                    Err(e) if e.is_token_expired() => return Err(e),
                    Err(_) => {}
                }
            }
        }
        // Subscribe the stream to the ATM-nearest contracts so later ticks stream in real time.
        if !watch_contracts.is_empty() && finite(spot) {
            let mut near: Vec<(String, f64, Arc<Instrument>)> = watch_contracts
                .into_iter()
                .map(|c| (c.expiry_text().unwrap_or_default(), (c.strike().unwrap_or(0.0) - spot).abs(), c))
                .collect();
            near.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
            let refs: Vec<InstrumentRef> = near.into_iter().take(40).map(|x| InstrumentRef::Inst(x.2)).collect();
            self.watch_refs(&refs);
        }
        if self.auto_stream() {
            self.start_stream();
        }
        Ok(ChainFrame {
            ts: now,
            spot: if finite(spot) { spot } else { f64::NAN },
            rows,
            futures: if finite(futures) { futures } else { f64::NAN },
            vix: if finite(vix) { vix } else { f64::NAN },
            source: Self::NAME.into(),
        })
    }

    // ---- F&O stocks and their option chains ----------------------------------------------

    /// Every stock with running NSE options, from the instrument master (symbol, company name, the stock's own
    /// instrument, lot size, expiries), by symbol.
    pub fn fno_stocks(&self) -> FeedResult<Vec<crate::stock_chain::FnoStock>> {
        let now = self.now();
        self.require_token(Some(&now))?;
        self.ensure_instruments(Some(&now))?;
        let pool = self.sh.st.lock().instruments.clone();
        Ok(crate::stock_chain::stock_universe(&pool, localize(now, &self.sh.cfg).date_naive()).into_values().collect())
    }

    /// One F&O stock's option chain from the broker (`segment=EQUITY` with the stock's own scrip id): the
    /// nearest expiry unless `expiry` is one of its running ones, `each_side` strikes each side of the money
    /// (INDstocks sends 50 at most). Live ticks of contracts the stream already watches are laid over it.
    pub fn stock_chain(&self, symbol: &str, expiry: Option<NaiveDate>, each_side: i64) -> FeedResult<Value> {
        use crate::stock_chain::{chain_view, find_stock, stock_contracts, stock_universe, ChainHeader};
        let now = localize(self.now(), &self.sh.cfg);
        self.require_token(Some(&now))?;
        self.ensure_instruments(Some(&now))?;
        let sym = py_strip(symbol).to_uppercase();
        let pool = self.sh.st.lock().instruments.clone();
        let universe = stock_universe(&pool, now.date_naive());
        let Some(stock) = find_stock(&universe, &sym) else {
            return Err(BrokerError::Broker(format!("{sym} has no running stock options in the INDstocks instrument list.")));
        };
        let expiries: Vec<NaiveDate> = stock.expiries.iter().copied().filter(|e| tau_years(&now, *e, &self.sh.cfg) > 0.0).collect();
        let chosen = match expiry {
            Some(e) if expiries.contains(&e) => e,
            _ => *expiries.first().ok_or_else(|| BrokerError::Broker(format!("{sym} has no option expiry still running.")))?,
        };
        let contracts = Arc::new(stock_contracts(&pool, &stock.key, chosen));
        let sym = stock.symbol.clone();
        let params = json_params(&[
            ("exchange", json!("NSE")),
            ("segment", json!("EQUITY")),
            ("underlying-scrip", json!(stock.equity.id())),
            ("expiry", json!(date_iso(chosen))),
            ("strike_count", json!(each_side.clamp(1, 50))),
        ]);
        let body = self.get_json("/market/option-chain", &params, 20.0)?;
        let (mut rows, mut watch, mut extra) = (vec![], vec![], ChainExtra::default());
        let (mut spot, _, _) = self.extract_chain_payload(&body, chosen, &mut rows, &mut watch, &mut extra, Some(contracts.clone()))?;
        if let Some(l) = self.sh.st.lock().ticks.get(&*stock.equity.id()).and_then(|t| t.ltp) {
            spot = l;
        }
        let name = stock.equity.name().into_owned();
        let h = ChainHeader { symbol: &sym, name: &name, spot, expiry: chosen, expiries: &expiries, lot_size: stock.lot_size, source: Self::NAME, ts: &now };
        let mut view = chain_view(&h, &rows, &extra, &|k, kind| contracts.get(&(chosen, strike_key(k), kind)).map(|c| Value::Object(c.to_json())));
        if let Some(m) = view.as_object_mut() {
            m.insert("stock".into(), Value::Object(stock.equity.to_json()));
            m.insert("strike_step".into(), json!(crate::stock_chain::strike_step_of(&rows.iter().map(|r| r.strike).collect::<Vec<_>>())));
        }
        Ok(view)
    }

    /// Snapshot of the cached ticks.
    pub fn ticks(&self) -> HashMap<String, Arc<Tick>> {
        self.sh.st.lock().ticks.clone()
    }
}

/// One expiry's rows as (the `each_side` strikes around the money, the rest). The broker centres its answer on
/// the at-the-money strike, so a full answer (`full` strikes) is split around its middle one, which gives the rows
/// a request for `each_side` strikes would have given; a shorter one around the strike nearest the spot.
fn split_window(rows: Vec<ChainRow>, each_side: usize, full: usize, spot: f64) -> (Vec<ChainRow>, Vec<ChainRow>) {
    let mut strikes: Vec<f64> = rows.iter().map(|r| r.strike).collect();
    strikes.sort_by(f64::total_cmp);
    strikes.dedup();
    if strikes.len() <= 2 * each_side + 1 {
        return (rows, vec![]);
    }
    let mid = if strikes.len() == full || !finite(spot) {
        strikes.len() / 2
    } else {
        (0..strikes.len()).min_by(|&a, &b| (strikes[a] - spot).abs().total_cmp(&(strikes[b] - spot).abs())).unwrap_or(0)
    };
    let (low, high) = (strikes[mid.saturating_sub(each_side)], strikes[(mid + each_side).min(strikes.len() - 1)]);
    rows.into_iter().partition(|r| r.strike >= low && r.strike <= high)
}

fn json_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

impl BrokerFeed for IndstocksFeed {
    fn name(&self) -> &str {
        Self::NAME
    }
    fn fetch_frame(&mut self, now: &Dt) -> FeedResult<ChainFrame> {
        self.fetch_chain(now)
    }
    fn supports_live_stream(&self) -> bool {
        true
    }
    fn status(&self) -> Value {
        self.status_json()
    }
    fn search_instruments(&self, query: &str, limit: usize) -> FeedResult<Vec<Value>> {
        Ok(self.search(query, limit)?.iter().map(|i| Value::Object(i.to_json())).collect())
    }
    fn fetch_quote(&self, instrument: &InstrumentRef) -> FeedResult<Value> {
        self.quote(instrument)
    }
    fn fetch_quotes(&self, instruments: &[InstrumentRef]) -> FeedResult<Option<Vec<Option<Value>>>> {
        self.quotes(instruments).map(Some)
    }
    fn fetch_day_bar(&self) -> FeedResult<Option<DayBar>> {
        self.day_bar()
    }
    fn watch(&self, instruments: &[InstrumentRef]) {
        self.watch_refs(instruments)
    }
    fn live_ticks(&self) -> HashMap<String, Arc<Tick>> {
        self.ticks()
    }
    fn close(&self) {
        self.stop_stream()
    }
    fn as_indstocks(&self) -> Option<&IndstocksFeed> {
        Some(self)
    }
}

// --------------------------------------------------------------------------------------------
// Broker registry
// --------------------------------------------------------------------------------------------

/// `BROKER_SPECS`: what the broker settings page shows for each broker.
pub static BROKER_SPECS: Lazy<Value> = Lazy::new(|| {
    json!({
        "indstocks": {
            "key": "indstocks",
            "label": "Indstocks (Indmoney)",
            "description": "Live option chain over REST + real-time WebSocket ticks.",
            "implemented": true,
            "daily_token_expiry": "07:00 IST",
            "fields": [
                {
                    "name": "token",
                    "label": "Daily access token",
                    "type": "password",
                    "required": true,
                    "placeholder": "Paste today's Indstocks token…",
                    "help": "Indstocks tokens expire every day at 07:00 IST; enter a fresh token each day.",
                }
            ],
        },
        "kite": {
            "key": "kite",
            "label": "Zerodha Kite",
            "description": "Kite Connect adapter (wire KiteConnect SDK in feeds.Kite to enable).",
            "implemented": false,
            "daily_token_expiry": "06:00 IST",
            "fields": [
                {"name": "api_key", "label": "API key", "type": "text", "required": true, "placeholder": "Kite API key"},
                {"name": "access_token", "label": "Access token", "type": "password", "required": true, "placeholder": "Daily access token"},
            ],
        },
        "groww": {
            "key": "groww",
            "label": "Groww",
            "description": "Groww adapter (wire Groww client SDK in feeds.Groww to enable).",
            "implemented": false,
            "daily_token_expiry": null,
            "fields": [
                {"name": "access_token", "label": "Access token", "type": "password", "required": true, "placeholder": "Groww access token"},
            ],
        },
    })
});

pub fn available_brokers() -> Vec<Value> {
    BROKER_SPECS.as_object().map(|m| m.values().cloned().collect()).unwrap_or_default()
}

/// `create_broker_feed(broker, credentials, cfg, **kwargs)`: `opts` carries the Indstocks keyword arguments
/// (its `token` and `cfg` are replaced by `credentials["token"]` and `cfg`).
pub fn create_broker_feed(broker: &str, credentials: Option<&Map<String, Value>>, cfg: &Settings, opts: IndstocksOptions) -> FeedResult<Box<dyn BrokerFeed>> {
    let key = py_strip(broker).to_lowercase();
    match key.as_str() {
        "indstocks" | "indmoney" => {
            let token = credentials.and_then(|c| c.get("token")).and_then(|v| match v {
                Value::Null => None,
                other => Some(match other {
                    Value::String(s) => s.clone(),
                    o => py_str(o),
                }),
            });
            let opts = IndstocksOptions { token, cfg: cfg.clone(), ..opts };
            Ok(Box::new(IndstocksFeed::new(opts)?))
        }
        "kite" | "alpha" => Ok(Box::new(ApiFeed { expiries: opts.expiries, strikes_each_side: opts.strikes_each_side, ..ApiFeed::kite() })),
        "groww" | "beta" => Ok(Box::new(ApiFeed { expiries: opts.expiries, strikes_each_side: opts.strikes_each_side, ..ApiFeed::groww() })),
        _ => Err(BrokerError::Config(format!("Unknown broker {}; expected one of ['groww', 'indstocks', 'kite']", py_repr_str(broker)))),
    }
}

// --------------------------------------------------------------------------------------------
// Offline / synthetic feeds
// --------------------------------------------------------------------------------------------

/// Manual-price mode: prices are typed in or pushed by the simulator.
#[derive(Clone, Debug)]
pub struct ManualFeed {
    pub spot: f64,
    pub rows: Vec<ChainRow>,
    pub vix: f64,
    pub futures: f64,
}

impl ManualFeed {
    pub const NAME: &'static str = "manual";

    pub fn new(spot: f64, rows: Vec<ChainRow>, vix: f64, futures: f64) -> ManualFeed {
        ManualFeed { spot, rows, vix, futures }
    }

    pub fn set_prices(&mut self, spot: Option<f64>, rows: Option<Vec<ChainRow>>, vix: Option<f64>, futures: Option<f64>) {
        if let Some(s) = spot {
            self.spot = s;
        }
        if let Some(r) = rows {
            self.rows = r;
        }
        if let Some(v) = vix {
            self.vix = v;
        }
        if let Some(f) = futures {
            self.futures = f;
        }
    }
}

impl BrokerFeed for ManualFeed {
    fn name(&self) -> &str {
        Self::NAME
    }
    fn fetch_frame(&mut self, now: &Dt) -> FeedResult<ChainFrame> {
        Ok(ChainFrame { ts: *now, spot: self.spot, rows: self.rows.clone(), futures: self.futures, vix: self.vix, source: Self::NAME.into() })
    }
    fn fetch_tick(&mut self, _now: &Dt) -> Option<(f64, f64, f64)> {
        Some((self.spot, self.futures, self.vix))
    }
    fn as_manual_mut(&mut self) -> Option<&mut ManualFeed> {
        Some(self)
    }
}

/// Reads the generic payload from a JSON file on every fetch (manual-price fallback).
#[derive(Clone, Debug)]
pub struct FileFeed {
    pub path: PathBuf,
    pub cfg: Settings,
}

impl FileFeed {
    pub const NAME: &'static str = "file";

    pub fn new(path: impl AsRef<Path>) -> FileFeed {
        FileFeed { path: path.as_ref().to_path_buf(), cfg: Settings::default() }
    }
}

impl BrokerFeed for FileFeed {
    fn name(&self) -> &str {
        Self::NAME
    }
    fn fetch_frame(&mut self, now: &Dt) -> FeedResult<ChainFrame> {
        let text = std::fs::read_to_string(&self.path).map_err(|e| BrokerError::Other(format!("{e}: {}", py_repr_str(&self.path.to_string_lossy()))))?;
        let payload = store::util::py_loads(&text).map_err(|e| BrokerError::Value(e.to_string()))?;
        frame_from_payload(&payload, now, Self::NAME, &self.cfg)
    }
}

/// `(later - earlier).total_seconds()` (microsecond count over 10**6, correctly rounded as Python does).
fn total_seconds(later: &Dt, earlier: &Dt) -> f64 {
    let d = *later - *earlier;
    match d.num_microseconds() {
        Some(us) => us as f64 / 1e6,
        None => d.num_milliseconds() as f64 / 1e3,
    }
}

/// Realistic synthetic chain: IV smile, Black-76 values, OI with a clear wall and trough.
///
/// The call wall sits `wall_steps` strikes above the central strike and the put wall `trough_steps` below it.
/// With `move_spot` the spot follows a random walk scaled by VIX and OI drifts between fetches. The random draws
/// match Python's `random.Random(seed)` one for one.
pub struct SyntheticFeed {
    pub name: String,
    pub spot: f64,
    pub vix: f64,
    pub fixed_expiries: Option<Vec<NaiveDate>>,
    pub expiry_lead_days: Vec<i64>,
    pub strike_step: f64,
    pub strikes_each_side: i64,
    pub slope: f64,
    pub curvature: f64,
    pub wall_steps: f64,
    pub trough_steps: f64,
    pub rate: f64,
    pub price_tick: f64,
    pub move_spot: bool,
    pub cfg: Settings,
    pub expiry_base: Option<NaiveDate>,
    /// Realized volatility of the spot as a share of VIX.
    pub realized_ratio: f64,
    /// Extra log move applied at the next fetch (used to seed overnight gaps).
    pub pending_drift: f64,
    pub rng: PyRandom,
    oi: HashMap<(NaiveDate, i64, Kind), f64>,
    last_ts: Option<Dt>,
    us_close: f64,
}

/// `SyntheticFeed(...)` keyword arguments with Python's defaults.
#[derive(Clone, Debug)]
pub struct SyntheticOptions {
    pub spot: f64,
    pub vix: f64,
    pub expiries: Option<Vec<NaiveDate>>,
    pub expiry_lead_days: Vec<i64>,
    pub strike_step: f64,
    pub strikes_each_side: i64,
    pub slope: f64,
    pub curvature: f64,
    pub wall_steps: f64,
    pub trough_steps: f64,
    pub rate: Option<f64>,
    pub price_tick: f64,
    pub move_spot: bool,
    pub seed: i64,
    pub expiry_base: Option<NaiveDate>,
    pub realized_ratio: f64,
    pub cfg: Settings,
}

impl Default for SyntheticOptions {
    fn default() -> Self {
        // a practice market near the desk's index (Bank Nifty: its level and 100-point strikes)
        let und = dcore::underlyings::active();
        let (spot, strike_step) = (und.practice_spot, und.strike_step);
        SyntheticOptions {
            spot,
            vix: 13.0,
            expiries: None,
            expiry_lead_days: vec![2, 9],
            strike_step,
            strikes_each_side: 20,
            slope: -0.6,
            curvature: 3.0,
            wall_steps: 4.0,
            trough_steps: -6.0,
            rate: None,
            price_tick: 0.05,
            move_spot: true,
            seed: 7,
            expiry_base: None,
            realized_ratio: 1.0,
            cfg: Settings::default(),
        }
    }
}

impl SyntheticFeed {
    pub const NAME: &'static str = "synthetic";

    pub fn new(o: SyntheticOptions) -> SyntheticFeed {
        SyntheticFeed {
            name: Self::NAME.into(),
            spot: o.spot,
            vix: o.vix,
            fixed_expiries: o.expiries.filter(|e| !e.is_empty()),
            expiry_lead_days: o.expiry_lead_days,
            strike_step: o.strike_step,
            strikes_each_side: o.strikes_each_side,
            slope: o.slope,
            curvature: o.curvature,
            wall_steps: o.wall_steps,
            trough_steps: o.trough_steps,
            rate: o.rate.unwrap_or(o.cfg.carry_rate),
            price_tick: o.price_tick,
            move_spot: o.move_spot,
            expiry_base: o.expiry_base,
            realized_ratio: o.realized_ratio,
            pending_drift: 0.0,
            rng: PyRandom::new(o.seed),
            oi: HashMap::new(),
            last_ts: None,
            us_close: 6000.0,
            cfg: o.cfg,
        }
    }

    /// `SyntheticFeed(seed=seed, move_spot=move_spot)`.
    pub fn with_seed(seed: i64, move_spot: bool) -> SyntheticFeed {
        Self::new(SyntheticOptions { seed, move_spot, ..Default::default() })
    }

    pub fn expiries_for(&self, now: &Dt) -> Vec<NaiveDate> {
        let none = Holidays::new();
        let roll = |mut day: NaiveDate| {
            while !is_operating_day(day, &none) {
                day += Duration::days(1);
            }
            day
        };
        if let Some(fixed) = &self.fixed_expiries {
            let mut e = fixed.clone();
            e.sort();
            return e;
        }
        let today = now.date_naive();
        if let Some(base) = self.expiry_base {
            // Weekly expiries anchored on expiry_base: stable from day to day, rolling forward as they pass.
            let mut cands: BTreeSet<NaiveDate> = BTreeSet::new();
            for lead in &self.expiry_lead_days {
                for week in 0..80 {
                    let day = roll(base + Duration::days(lead + 7 * week));
                    if day >= today {
                        cands.insert(day);
                    }
                }
            }
            return cands.into_iter().take(self.expiry_lead_days.len().max(2)).collect();
        }
        let set: BTreeSet<NaiveDate> = self.expiry_lead_days.iter().map(|lead| roll(today + Duration::days(*lead))).collect();
        set.into_iter().collect()
    }

    pub fn iv_for(&self, strike: f64, fwd: f64) -> f64 {
        let k = (strike / fwd).ln();
        py_max(0.03, self.vix / 100.0 + self.slope * k + self.curvature * k * k)
    }

    fn tick_round(&self, value: f64) -> f64 {
        py_max(self.price_tick, py_round0(value / self.price_tick) * self.price_tick)
    }

    fn oi_level(&self, strike: f64, kind: Kind, central: f64) -> f64 {
        let dist = (strike - central) / self.strike_step;
        let bell = (-0.5 * (dist / 8.0).powi(2)).exp();
        let (side, bump) = match kind {
            Kind::Upper => (if dist >= 0.0 { 1.0 } else { 0.45 }, 1.6 * (-0.5 * ((dist - self.wall_steps) / 1.2).powi(2)).exp()),
            Kind::Lower => (if dist <= 0.0 { 1.0 } else { 0.45 }, 1.4 * (-0.5 * ((dist - self.trough_steps) / 1.2).powi(2)).exp()),
        };
        1_000_000.0 * (0.3 + bell * side + bump)
    }

    pub fn frame(&mut self, now: &Dt) -> ChainFrame {
        let now = localize(*now, &self.cfg);
        if self.move_spot {
            if let Some(last) = self.last_ts {
                let years = py_max(total_seconds(&now, &last), 0.0) / (365.0 * 86400.0);
                self.spot *= (self.rng.gauss(0.0, 1.0) * self.vix / 100.0 * self.realized_ratio * years.sqrt() + self.pending_drift).exp();
                self.pending_drift = 0.0;
            }
        }
        self.last_ts = Some(now);
        let unit = self.cfg.unit_multiple as f64;
        let central = py_round0(self.spot / self.strike_step) * self.strike_step;
        let expiries = self.expiries_for(&now);
        let n_rows = expiries.len() * (2 * self.strikes_each_side.max(0) as usize + 1) * 2;
        let mut rows = Vec::with_capacity(n_rows);
        let mut fwd = self.spot;
        for (h_index, expiry) in expiries.iter().enumerate() {
            let tau = tau_years(&now, *expiry, &self.cfg);
            fwd = self.spot * (self.rate * tau).exp();
            for i in -self.strikes_each_side..=self.strikes_each_side {
                let strike = central + i as f64 * self.strike_step;
                let iv = self.iv_for(strike, fwd);
                for kind in [Kind::Upper, Kind::Lower] {
                    let fair = quant::pricing::black_76_value(fwd, strike, tau, iv, self.rate, kind);
                    let ltp = self.tick_round(fair);
                    let half = self.tick_round(0.004 * fair);
                    let key = (*expiry, strike_key(strike), kind);
                    let level = self.oi_level(strike, kind, central) * if h_index == 0 { 1.0 } else { 0.5 };
                    let oi = match self.oi.get(&key) {
                        Some(p) if self.move_spot => py_max(0.0, p * (1.0 + 0.03 * self.rng.uniform(-1.0, 1.0))),
                        _ => level * (1.0 + 0.05 * self.rng.uniform(-1.0, 1.0)),
                    };
                    let oi = py_round0(oi / unit) * unit;
                    self.oi.insert(key, oi);
                    let volume = py_round0(oi * (0.5 + self.rng.random()) * (-(strike - fwd).abs() / (6.0 * self.strike_step)).exp());
                    let bid_qty = unit * self.rng.randint(1, 40) as f64;
                    let ask_qty = unit * self.rng.randint(1, 40) as f64;
                    rows.push(ChainRow {
                        expiry: *expiry,
                        strike,
                        kind,
                        ltp,
                        bid: py_max(self.price_tick, ltp - half),
                        ask: ltp + half,
                        bid_qty,
                        ask_qty,
                        volume,
                        oi,
                        iv,
                    });
                }
            }
        }
        ChainFrame { ts: now, spot: py_round(self.spot, 2), rows, futures: py_round(fwd, 2), vix: self.vix, source: self.name.clone() }
    }

    pub fn tick(&self) -> (f64, f64, f64) {
        (py_round(self.spot, 2), f64::NAN, self.vix)
    }

    /// Synthetic GIFT Nifty (near the spot) and a drifting US market close.
    pub fn global_cues(&mut self) -> Vec<(String, f64)> {
        self.us_close *= self.rng.gauss(0.0, 0.01).exp();
        let gift = py_round(self.spot * (1.0 + self.rng.gauss(0.0, 0.002)), 2);
        vec![("gift_nifty".into(), gift), ("us_close".into(), py_round(self.us_close, 2))]
    }
}

impl BrokerFeed for SyntheticFeed {
    fn name(&self) -> &str {
        &self.name
    }
    fn fetch_frame(&mut self, now: &Dt) -> FeedResult<ChainFrame> {
        Ok(self.frame(now))
    }
    fn fetch_tick(&mut self, _now: &Dt) -> Option<(f64, f64, f64)> {
        Some(self.tick())
    }
    fn fetch_global_cues(&mut self, _now: &Dt) -> Option<Vec<(String, f64)>> {
        Some(self.global_cues())
    }
    fn as_synthetic_mut(&mut self) -> Option<&mut SyntheticFeed> {
        Some(self)
    }
}
