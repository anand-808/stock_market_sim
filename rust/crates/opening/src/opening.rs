//! Opening-price model: predict each Nifty option's first print at 9:15 from pre-open information (opening.py).
//!
//! A pricing model, not machine learning: nothing is trained, its settings are priors. Implied volatility from
//! each contract's previous close (Black-76), time on a variance clock (an intraday U-shape, Muhurat sessions,
//! gap blocks for closed periods), the forward from put-call parity shifted by the futures move, IV
//! adjustments (smile slope, VIX scaling, realised-vol blend), Black-76 for the point and a Monte-Carlo over
//! the futures and IV levels for P10 to P90. Every prediction is compared with the baselines it must beat.
//!
//! The prediction log (SQLite tables `opening_runs`, `opening_predictions`, `opening_batches`,
//! `opening_scores` and the view `opening_errors`) is the same as the Python desk's.

use crate::util::{json_sql, row_map, PyErr, PyResult};
use chrono::{Duration, NaiveDate, NaiveDateTime};
use dcore::clock::{date_iso, localize, localize_naive, naive_iso, trading_days, Dt, Holidays};
use dcore::model::{ChainFrame, Kind};
use dcore::num::{py_max, py_min, py_round_int, py_sum};
use dcore::pyjson::py_dumps;
use dcore::pyrand::PyRandom;
use dcore::Settings;
use indexmap::IndexMap;
use once_cell::sync::Lazy;
use quant::pricing::{black_76_value, norm_cdf, norm_pdf, solve_iv_bounded};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use store::telemetry::{TelemetryStore, CAPTURE_KINDS};

/// 09:15-15:30.
pub const SESSION_MIN: f64 = 375.0;
/// Trading minutes per year.
pub const MIN_PER_YEAR: f64 = SESSION_MIN * 250.0;
/// Strikes nearest the futures used for the parity forward.
pub const PARITY_STRIKES: i64 = 12;
/// An IV below this came from a price at or under intrinsic: not usable.
pub const IV_VALID: f64 = 0.01;
/// The adjusted IV never goes below this.
pub const IV_FLOOR: f64 = 0.03;

static OPENING_PY: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../python/optionselling/opening.py"));

static VERSION: Lazy<String> = Lazy::new(|| {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(OPENING_PY);
    digest.iter().map(|b| format!("{b:02x}")).collect::<String>()[..10].to_string()
});

/// Short hash of the model's source (opening.py, which this module ports): the record of which model made a
/// prediction. The same text as the Python desk's while the two are in step.
pub fn model_version() -> String {
    VERSION.clone()
}

// --------------------------------------------------------------------------------------------
// Pricing (Black-76 on the futures, no discounting, as in the guide)
// --------------------------------------------------------------------------------------------

fn price(fwd: f64, strike: f64, tau: f64, iv: f64, kind: Kind) -> f64 {
    black_76_value(fwd, strike, tau, iv, 0.0, kind)
}

/// The package's solver; a price at or below intrinsic falls back to the guide's bisection, which settles
/// near the 0.01% floor instead of giving up.
pub fn implied_vol(px: f64, fwd: f64, strike: f64, tau: f64, kind: Kind) -> f64 {
    let iv = solve_iv_bounded(px, fwd, strike, tau, 0.0, kind, 1e-4, 6.0);
    if iv.is_finite() {
        return iv;
    }
    let (mut lo, mut hi) = (1e-4, 6.0);
    for _ in 0..120 {
        let mid = 0.5 * (lo + hi);
        if price(fwd, strike, tau, mid, kind) > px {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    0.5 * (lo + hi)
}

fn delta_gamma(fwd: f64, strike: f64, tau: f64, iv: f64, kind: Kind) -> PyResult<(f64, f64)> {
    let s = iv * tau.sqrt();
    if strike == 0.0 {
        return Err(PyErr::new("ZeroDivisionError", "float division by zero"));
    }
    if fwd / strike <= 0.0 {
        return Err(PyErr::value("math domain error"));
    }
    if s == 0.0 {
        return Err(PyErr::new("ZeroDivisionError", "float division by zero"));
    }
    let d1 = ((fwd / strike).ln() + 0.5 * s * s) / s;
    let delta = if kind == Kind::Upper { norm_cdf(d1) } else { norm_cdf(d1) - 1.0 };
    Ok((delta, norm_pdf(d1) / (fwd * s)))
}

// --------------------------------------------------------------------------------------------
// Settings (priors, not fitted)
// --------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct OpeningParams {
    /// closed-market gap variance after a weekend or holiday, fraction of a session
    pub gap_weekend: f64,
    /// the same for a normal overnight gap
    pub gap_overnight: f64,
    /// variance per minute in a Muhurat session vs a normal one
    pub muhurat_w: f64,
    /// how strongly a VIX change scales IV
    pub vix_beta: f64,
    /// 0 = IV sticks to the strike, 1 = IV moves with moneyness
    pub smile_beta: f64,
    /// weight of realised vol in the IV blend
    pub w_rv: f64,
    /// option-book imbalance: the book is empty at pre-open, so 0
    pub k_imb: f64,
    /// open-interest build since the previous close (unvalidated)
    pub k_oi: f64,
    /// "parity": forward from the call/put closes; "futures": futures close
    pub anchor: String,
    /// log-sd of IV uncertainty for the band
    pub iv_sd: f64,
    /// sd of the futures at the print vs the input level, in points
    pub f_sd_pts: f64,
    /// "otm": a strike's IV from its out-of-the-money side; "contract": each contract's own close
    pub iv_from: String,
    /// strikes nearest the futures for the parity forward; 0 = all (the guide)
    pub parity_strikes: i64,
}

impl Default for OpeningParams {
    fn default() -> Self {
        OpeningParams {
            gap_weekend: 0.30,
            gap_overnight: 0.25,
            muhurat_w: 1.00,
            vix_beta: 1.00,
            smile_beta: 0.50,
            w_rv: 0.10,
            k_imb: 0.00,
            k_oi: 0.00,
            anchor: "parity".into(),
            iv_sd: 0.10,
            f_sd_pts: 10.0,
            iv_from: "otm".into(),
            parity_strikes: PARITY_STRIKES,
        }
    }
}

pub const PARAM_NAMES: [&str; 13] = [
    "gap_weekend",
    "gap_overnight",
    "muhurat_w",
    "vix_beta",
    "smile_beta",
    "w_rv",
    "k_imb",
    "k_oi",
    "anchor",
    "iv_sd",
    "f_sd_pts",
    "iv_from",
    "parity_strikes",
];

impl OpeningParams {
    /// `OpeningParams.from_dict`: known fields only; the rest keep their defaults.
    pub fn from_dict(data: Option<&Value>) -> Self {
        let mut p = OpeningParams::default();
        if let Some(Value::Object(m)) = data {
            for (k, v) in m {
                p.set_value(k, v);
            }
        }
        p
    }

    fn set_value(&mut self, name: &str, v: &Value) {
        match name {
            "anchor" => self.anchor = misc::util::py_str(v),
            "iv_from" => self.iv_from = misc::util::py_str(v),
            "parity_strikes" => self.parity_strikes = v.as_i64().or_else(|| v.as_f64().map(|x| x as i64)).unwrap_or(PARITY_STRIKES),
            _ => {
                if let Some(x) = v.as_f64() {
                    self.set(name, x);
                }
            }
        }
    }

    /// `replace(p, **{name: value})` for a numeric field.
    pub fn set(&mut self, name: &str, x: f64) {
        match name {
            "gap_weekend" => self.gap_weekend = x,
            "gap_overnight" => self.gap_overnight = x,
            "muhurat_w" => self.muhurat_w = x,
            "vix_beta" => self.vix_beta = x,
            "smile_beta" => self.smile_beta = x,
            "w_rv" => self.w_rv = x,
            "k_imb" => self.k_imb = x,
            "k_oi" => self.k_oi = x,
            "iv_sd" => self.iv_sd = x,
            "f_sd_pts" => self.f_sd_pts = x,
            "parity_strikes" => self.parity_strikes = x as i64,
            _ => {}
        }
    }

    /// `asdict(p)`.
    pub fn to_dict(&self) -> Value {
        json!({
            "gap_weekend": self.gap_weekend, "gap_overnight": self.gap_overnight, "muhurat_w": self.muhurat_w,
            "vix_beta": self.vix_beta, "smile_beta": self.smile_beta, "w_rv": self.w_rv, "k_imb": self.k_imb,
            "k_oi": self.k_oi, "anchor": self.anchor, "iv_sd": self.iv_sd, "f_sd_pts": self.f_sd_pts,
            "iv_from": self.iv_from, "parity_strikes": self.parity_strikes,
        })
    }
}

// --------------------------------------------------------------------------------------------
// Variance clock
// --------------------------------------------------------------------------------------------

fn ushape(a: f64, b: f64, t1: f64, t2: f64) -> Vec<f64> {
    let n = SESSION_MIN as usize;
    let w: Vec<f64> = (0..n)
        .map(|i| {
            let x = (i as f64 + 0.5) / SESSION_MIN;
            1.0 + a * (-x / t1).exp() + b * (-(1.0 - x) / t2).exp()
        })
        .collect();
    let k = SESSION_MIN / py_sum(w.iter().copied());
    let mut cum = Vec::with_capacity(n + 1);
    cum.push(0.0);
    for v in &w {
        let last = cum[cum.len() - 1];
        cum.push(last + v * k);
    }
    cum
}

static CUM: Lazy<Vec<f64>> = Lazy::new(|| ushape(1.0, 0.6, 0.06, 0.08));

/// `_CUM`: the cumulative intraday variance share at each minute of a session (0..=375).
pub fn ushape_cum() -> &'static [f64] {
    &CUM
}

/// Market-local wall time without a zone from an ISO text (an offset is converted to the market zone first).
pub fn naive_text(text: &str) -> PyResult<NaiveDateTime> {
    if let Some((wall, off)) = misc::util::parse_iso_wall(text) {
        return Ok(match off {
            None => wall,
            Some(o) => {
                let aware = chrono::TimeZone::from_local_datetime(&o, &wall).single().ok_or_else(|| PyErr::value("bad time"))?;
                localize(aware, dcore::default_settings()).naive_local()
            }
        });
    }
    Err(PyErr::value(format!("Invalid isoformat string: {}", misc::util::py_repr_str(text))))
}

/// `_naive(value)` for an aware datetime.
pub fn naive_dt(dt: &Dt) -> NaiveDateTime {
    localize(*dt, dcore::default_settings()).naive_local()
}

fn naive_value(v: &Value) -> PyResult<NaiveDateTime> {
    match v {
        Value::String(s) => naive_text(s),
        other => Err(PyErr::new("TypeError", format!("not a time: {other}"))),
    }
}

fn cum_at(m: f64) -> f64 {
    let i = m as usize;
    CUM[i] + (m - i as f64) * (CUM[(i + 1).min(SESSION_MIN as usize)] - CUM[i])
}

/// One session (or Muhurat session) to expiry, parsed from its JSON form.
#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
    pub kind: String,
    /// None when the key holds null (the gap then adds nothing); a missing key reads "overnight".
    pub gap_before: Option<String>,
}

impl Segment {
    pub fn from_value(v: &Value) -> PyResult<Segment> {
        let get = |k: &str| v.get(k).ok_or_else(|| PyErr::key(format!("'{k}'")));
        Ok(Segment {
            start: naive_value(get("start")?)?,
            end: naive_value(get("end")?)?,
            kind: misc::util::py_str(get("kind")?),
            gap_before: match v.get("gap_before") {
                None => Some("overnight".into()),
                Some(Value::Null) => None,
                Some(g) => Some(misc::util::py_str(g)),
            },
        })
    }
}

pub fn parse_segments(segments: &[Value]) -> PyResult<Vec<Segment>> {
    segments.iter().map(Segment::from_value).collect()
}

fn minutes_between(t1: NaiveDateTime, t0: NaiveDateTime) -> f64 {
    dcore::clock::total_seconds(t1 - t0) / 60.0
}

fn segment_var(seg: &Segment, t0: NaiveDateTime, t1: NaiveDateTime, p: &OpeningParams) -> f64 {
    if seg.kind == "muhurat" {
        return py_max(minutes_between(t1, t0), 0.0) * p.muhurat_w;
    }
    let s0 = seg.start;
    let i0 = py_min(py_max(minutes_between(t0, s0), 0.0), SESSION_MIN);
    let i1 = py_min(py_max(minutes_between(t1, s0), 0.0), SESSION_MIN);
    cum_at(i1) - cum_at(i0)
}

/// Remaining variance to expiry, in session-equivalent minutes.
pub fn remaining_var_minutes(now: NaiveDateTime, segments: &[Segment], p: &OpeningParams, reflects_next_open: bool) -> f64 {
    let mut total = 0.0;
    let mut seen = false;
    for seg in segments {
        let end = seg.end;
        if now >= end {
            continue;
        }
        let start = seg.start;
        let t0 = if now < start {
            if !(reflects_next_open && !seen) {
                let frac = match seg.gap_before.as_deref() {
                    Some("weekend") => p.gap_weekend,
                    Some("overnight") => p.gap_overnight,
                    _ => 0.0,
                };
                total += frac * SESSION_MIN;
            }
            start
        } else {
            now
        };
        seen = true;
        total += segment_var(seg, t0, end, p);
    }
    total
}

pub fn tau_years(now: NaiveDateTime, segments: &[Segment], p: &OpeningParams, reflects_next_open: bool) -> f64 {
    remaining_var_minutes(now, segments, p, reflects_next_open) / MIN_PER_YEAR
}

/// Regular sessions for each trading date up to expiry. A closed gap longer than one calendar day (weekend or
/// holiday) is labelled "weekend".
pub fn make_segments(trading_dates: &[NaiveDate], first_gap: &str, session_open: chrono::NaiveTime, session_close: chrono::NaiveTime) -> Vec<Value> {
    let mut segs = vec![];
    let mut prev: Option<NaiveDate> = None;
    for &d in trading_dates {
        let gap = match prev {
            None => first_gap.to_string(),
            Some(p) => if (d - p).num_days() > 1 { "weekend" } else { "overnight" }.to_string(),
        };
        segs.push(json!({"start": naive_iso(&d.and_time(session_open)), "end": naive_iso(&d.and_time(session_close)),
                         "kind": "normal", "gap_before": gap}));
        prev = Some(d);
    }
    segs
}

/// `make_segments(days)` with the defaults (overnight first gap, 09:15 to 15:30).
pub fn make_segments_default(trading_dates: &[NaiveDate]) -> Vec<Value> {
    make_segments(
        trading_dates,
        "overnight",
        chrono::NaiveTime::from_hms_opt(9, 15, 0).unwrap(),
        chrono::NaiveTime::from_hms_opt(15, 30, 0).unwrap(),
    )
}

// --------------------------------------------------------------------------------------------
// Realised vol
// --------------------------------------------------------------------------------------------

/// EWMA realised vol of daily closes, annualised; None with fewer than 12 closes.
pub fn ewma_vol_annual(closes: &[f64], lam: f64) -> Option<f64> {
    if closes.len() < 12 {
        return None;
    }
    let r: Vec<f64> = (1..closes.len()).map(|i| (closes[i] / closes[i - 1]).ln()).collect();
    let mut v = py_sum(r[..10].iter().map(|x| x * x)) / 10.0;
    for x in &r[10..] {
        v = lam * v + (1.0 - lam) * x * x;
    }
    Some((v * 250.0).sqrt())
}

// --------------------------------------------------------------------------------------------
// Inputs
// --------------------------------------------------------------------------------------------

pub fn contract_tag(strike: f64, kind: Kind) -> String {
    format!("{}{}", py_round_int(strike), if kind == Kind::Upper { "CE" } else { "PE" })
}

pub fn parse_tag(tag: &str) -> PyResult<(f64, Kind)> {
    let text = misc::util::py_strip(tag).to_uppercase().replace(' ', "");
    for (suffix, kind) in [("CE", Kind::Upper), ("PE", Kind::Lower), ("U", Kind::Upper), ("L", Kind::Lower)] {
        if let Some(head) = text.strip_suffix(suffix) {
            return misc::util::py_float_str(head)
                .map(|k| (k, kind))
                .ok_or_else(|| PyErr::value(format!("could not convert string to float: {}", misc::util::py_repr_str(head))));
        }
    }
    Err(PyErr::value(format!("not a contract: {} (use e.g. 25000CE or 25000PE)", misc::util::py_repr_str(tag))))
}

fn fkey(k: f64) -> u64 {
    if k == 0.0 {
        0
    } else {
        k.to_bits()
    }
}

/// strike -> previous close, in insertion order (a Python dict keyed by float).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Book {
    items: IndexMap<u64, (f64, f64)>,
}

impl Book {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_pairs<I: IntoIterator<Item = (f64, f64)>>(pairs: I) -> Self {
        let mut b = Book::new();
        for (k, v) in pairs {
            b.insert(k, v);
        }
        b
    }

    /// `book[k] = v` (a key already there keeps its place).
    pub fn insert(&mut self, k: f64, v: f64) {
        self.items.insert(fkey(k), (k, v));
    }

    pub fn get(&self, k: f64) -> Option<f64> {
        self.items.get(&fkey(k)).map(|x| x.1)
    }

    pub fn contains(&self, k: f64) -> bool {
        self.items.contains_key(&fkey(k))
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// (strike, price) in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (f64, f64)> + '_ {
        self.items.values().copied()
    }

    pub fn keys(&self) -> impl Iterator<Item = f64> + '_ {
        self.items.values().map(|x| x.0)
    }

    pub fn sorted_keys(&self) -> Vec<f64> {
        let mut k: Vec<f64> = self.keys().collect();
        k.sort_by(|a, b| a.total_cmp(b));
        k
    }
}

/// Everything the model needs for one open. JSON form matches the guide's spec.json, plus optional `closes`
/// (daily closes for the realised-vol blend) and `expiry`.
#[derive(Clone, Debug, PartialEq)]
pub struct OpeningSpec {
    pub id: String,
    /// time of the previous close the prices come from
    pub ref_time: NaiveDateTime,
    /// the open being predicted (09:15)
    pub open_time: NaiveDateTime,
    pub fut_close: f64,
    pub fut_preopen: f64,
    /// strike -> previous close, calls
    pub ce: Book,
    /// strike -> previous close, puts
    pub pe: Book,
    /// sessions to expiry (see make_segments), as their JSON dicts
    pub segments: Vec<Value>,
    pub vix_ref: Option<f64>,
    pub vix_now: Option<f64>,
    pub closes: Vec<f64>,
    pub expiry: Option<NaiveDate>,
    /// "25000CE" -> first print, filled in after the open
    pub truth: IndexMap<String, f64>,
}

fn median_sorted(f: &[f64]) -> f64 {
    let mid = f.len() / 2;
    if f.len() % 2 == 1 {
        f[mid]
    } else {
        0.5 * (f[mid - 1] + f[mid])
    }
}

/// `_strike_key`: "24800" for a whole strike, the float's repr otherwise.
pub fn strike_key(k: f64) -> String {
    if k.fract() == 0.0 && k.is_finite() {
        format!("{}", k as i64)
    } else {
        dcore::pyjson::py_float_repr(k)
    }
}

fn opt_num(v: Option<f64>) -> Value {
    match v {
        Some(x) => json!(x),
        None => Value::Null,
    }
}

fn json_float(v: &Value) -> PyResult<f64> {
    misc::util::py_float(v).ok_or_else(|| PyErr::value(format!("could not convert to float: {v}")))
}

impl OpeningSpec {
    /// K + C - P at the `strikes` nearest the futures, median: far strikes trade rarely and their stale closes
    /// would drag an average off. strikes=0: the mean over all (the guide).
    pub fn parity_forward(&self, strikes: i64) -> Option<f64> {
        let both: Vec<(f64, f64, f64)> =
            self.ce.iter().filter_map(|(k, c)| self.pe.get(k).map(|p| (k, c, p))).collect();
        if both.is_empty() {
            return None;
        }
        if strikes <= 0 {
            return Some(py_sum(both.iter().map(|(k, c, p)| k + c - p)) / both.len() as f64);
        }
        let mut near = both.clone();
        near.sort_by(|a, b| (a.0 - self.fut_close).abs().total_cmp(&(b.0 - self.fut_close).abs()));
        near.truncate(strikes as usize);
        let mut f: Vec<f64> = near.iter().map(|(k, c, p)| k + c - p).collect();
        f.sort_by(|a, b| a.total_cmp(b));
        Some(median_sorted(&f))
    }

    pub fn to_dict(&self) -> Value {
        let book = |b: &Book| -> Value {
            let mut m = Map::new();
            for (k, v) in b.iter() {
                m.insert(strike_key(k), json!(v));
            }
            Value::Object(m)
        };
        let mut truth = Map::new();
        for (k, v) in &self.truth {
            truth.insert(k.clone(), json!(v));
        }
        json!({
            "id": self.id, "ref_time": naive_iso(&self.ref_time), "open_time": naive_iso(&self.open_time),
            "fut_close": self.fut_close, "fut_preopen": self.fut_preopen, "vix_ref": opt_num(self.vix_ref),
            "vix_now": opt_num(self.vix_now), "ce": book(&self.ce), "pe": book(&self.pe), "segments": self.segments,
            "closes": self.closes, "expiry": self.expiry.map(date_iso), "truth": truth,
        })
    }

    pub fn from_dict(d: &Value) -> PyResult<OpeningSpec> {
        let get = |k: &str| d.get(k).ok_or_else(|| PyErr::key(format!("'{k}'")));
        let book = |k: &str| -> PyResult<Book> {
            let mut b = Book::new();
            match get(k)? {
                Value::Object(m) => {
                    for (s, v) in m {
                        let strike = misc::util::py_float_str(s)
                            .ok_or_else(|| PyErr::value(format!("could not convert string to float: {}", misc::util::py_repr_str(s))))?;
                        b.insert(strike, json_float(v)?);
                    }
                }
                other => return Err(PyErr::new("AttributeError", format!("'{other}' has no attribute 'items'"))),
            }
            Ok(b)
        };
        let opt = |k: &str| -> Option<f64> { d.get(k).and_then(|v| v.as_f64()) };
        let closes = match d.get("closes") {
            Some(Value::Array(a)) => a.iter().map(json_float).collect::<PyResult<Vec<f64>>>()?,
            _ => vec![],
        };
        let expiry = match d.get("expiry") {
            Some(v) if dcore::pyjson::truthy(v) => Some(
                v.as_str()
                    .and_then(dcore::clock::parse_date)
                    .ok_or_else(|| PyErr::value(format!("Invalid isoformat string: {v}")))?,
            ),
            _ => None,
        };
        let mut truth = IndexMap::new();
        if let Some(Value::Object(m)) = d.get("truth") {
            for (k, v) in m {
                truth.insert(k.to_uppercase(), json_float(v)?);
            }
        }
        Ok(OpeningSpec {
            id: misc::util::py_str(get("id")?),
            ref_time: naive_value(get("ref_time")?)?,
            open_time: naive_value(get("open_time")?)?,
            fut_close: json_float(get("fut_close")?)?,
            fut_preopen: json_float(get("fut_preopen")?)?,
            ce: book("ce")?,
            pe: book("pe")?,
            segments: match get("segments")? {
                Value::Array(a) => a.clone(),
                _ => vec![],
            },
            vix_ref: opt("vix_ref"),
            vix_now: opt("vix_now"),
            closes,
            expiry,
            truth,
        })
    }

    fn book(&self, kind: Kind) -> &Book {
        if kind == Kind::Upper {
            &self.ce
        } else {
            &self.pe
        }
    }
}

/// Spec for a normal 09:15 open. The sessions run from open_date to expiry, skipping weekends and holidays;
/// the gap before the open is a "weekend" one when the previous close was more than one calendar day earlier.
#[allow(clippy::too_many_arguments)]
pub fn regular_open_spec(
    open_date: NaiveDate,
    expiry: NaiveDate,
    ref_time: NaiveDateTime,
    fut_close: f64,
    fut_preopen: f64,
    ce: Book,
    pe: Book,
    vix_ref: Option<f64>,
    vix_now: Option<f64>,
    holidays: &Holidays,
    closes: Vec<f64>,
    cfg: &Settings,
    spec_id: Option<String>,
) -> PyResult<OpeningSpec> {
    let days = trading_days(open_date, expiry, holidays);
    if days.is_empty() {
        return Err(PyErr::value(format!("no trading day from {} to expiry {}", date_iso(open_date), date_iso(expiry))));
    }
    let first_gap = if (open_date - ref_time.date()).num_days() > 1 { "weekend" } else { "overnight" };
    Ok(OpeningSpec {
        id: spec_id.filter(|s| !s.is_empty()).unwrap_or_else(|| format!("{}-open", date_iso(open_date))),
        ref_time,
        open_time: open_date.and_time(cfg.market_open),
        fut_close,
        fut_preopen,
        ce,
        pe,
        segments: make_segments(&days, first_gap, cfg.market_open, cfg.market_close),
        vix_ref,
        vix_now,
        closes,
        expiry: Some(expiry),
        truth: IndexMap::new(),
    })
}

// --------------------------------------------------------------------------------------------
// Prediction
// --------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct OpeningPrediction {
    pub contract: String,
    pub strike: f64,
    pub kind: Kind,
    pub point: f64,
    pub p10: f64,
    pub p50: f64,
    pub p90: f64,
    pub iv: f64,
    pub iv_ref: f64,
    pub delta: f64,
    pub gamma: f64,
    pub var_minutes: f64,
    pub prev_close: f64,
    pub base_delta: f64,
    pub base_calendar: f64,
    pub truth: Option<f64>,
}

/// `OpeningPrediction.errors()`.
#[derive(Clone, Debug, PartialEq)]
pub struct PredErrors {
    pub model: f64,
    pub prev_close: f64,
    pub delta_adjusted: f64,
    pub calendar: f64,
    pub in_band: bool,
}

impl PredErrors {
    pub fn to_dict(&self) -> Value {
        json!({"model": self.model, "prev_close": self.prev_close, "delta_adjusted": self.delta_adjusted,
               "calendar": self.calendar, "in_band": self.in_band})
    }
}

/// A float as JSON with NaN kept as NaN (`json.dumps` writes NaN; the goldens compare it as null).
fn jnum(x: f64) -> Value {
    crate::util::jf(x)
}

impl OpeningPrediction {
    pub fn errors(&self) -> Option<PredErrors> {
        let t = self.truth?;
        Some(PredErrors {
            model: self.point - t,
            prev_close: self.prev_close - t,
            delta_adjusted: self.base_delta - t,
            calendar: self.base_calendar - t,
            in_band: self.p10 <= t && t <= self.p90,
        })
    }

    pub fn to_dict(&self) -> Value {
        json!({
            "contract": self.contract, "strike": self.strike, "kind": self.kind.value(), "point": jnum(self.point),
            "p10": jnum(self.p10), "p50": jnum(self.p50), "p90": jnum(self.p90), "iv": jnum(self.iv),
            "iv_ref": jnum(self.iv_ref), "delta": jnum(self.delta), "gamma": jnum(self.gamma),
            "var_minutes": jnum(self.var_minutes), "prev_close": jnum(self.prev_close),
            "base_delta": jnum(self.base_delta), "base_calendar": jnum(self.base_calendar), "truth": opt_num(self.truth),
        })
    }
}

fn truthy_f(x: Option<f64>) -> bool {
    matches!(x, Some(v) if v != 0.0)
}

fn ref_forward(f_par: Option<f64>, spec: &OpeningSpec, p: &OpeningParams) -> f64 {
    match f_par {
        Some(f) if p.anchor == "parity" && f != 0.0 => f,
        _ => spec.fut_close,
    }
}

/// Parity forward shifted by the futures move (or the futures pre-open price itself).
fn new_forward(f_par: Option<f64>, spec: &OpeningSpec, p: &OpeningParams) -> f64 {
    match f_par {
        Some(f) if p.anchor == "parity" && f != 0.0 => f + (spec.fut_preopen - spec.fut_close),
        _ => spec.fut_preopen,
    }
}

/// IV at a strike from its out-of-the-money option; the contract's own close when that is missing. A call
/// and a put at one strike share it, as put-call parity requires. None if neither works.
fn strike_iv(spec: &OpeningSpec, strike: f64, f_ref: f64, tau_ref: f64, kind: Kind, iv_from: &str) -> Option<f64> {
    if iv_from == "contract" {
        return spec.book(kind).get(strike).map(|px| implied_vol(px, f_ref, strike, tau_ref, kind));
    }
    let otm = if strike >= f_ref { Kind::Upper } else { Kind::Lower };
    for k in [otm, kind] {
        if let Some(px) = spec.book(k).get(strike) {
            if px > 0.0 {
                let iv = implied_vol(px, f_ref, strike, tau_ref, k);
                if iv.is_finite() && iv >= IV_VALID {
                    return Some(iv);
                }
            }
        }
    }
    None
}

/// What every contract of one spec shares: parsed sessions, the forwards and times.
struct Context {
    tau_ref: f64,
    f_ref: f64,
    tau: f64,
    fwd: f64,
    rv: Option<f64>,
    expiry_end: Option<NaiveDateTime>,
}

impl Context {
    fn new(spec: &OpeningSpec, p: &OpeningParams) -> PyResult<Context> {
        let segs = parse_segments(&spec.segments)?;
        let f_par = spec.parity_forward(p.parity_strikes);
        let expiry_end = segs.last().map(|s| s.end);
        Ok(Context {
            tau_ref: tau_years(spec.ref_time, &segs, p, false),
            f_ref: ref_forward(f_par, spec, p),
            tau: tau_years(spec.open_time, &segs, p, true),
            fwd: new_forward(f_par, spec, p),
            rv: ewma_vol_annual(&spec.closes, 0.94),
            expiry_end,
        })
    }
}

/// One contract's prediction (defaults: n_mc 4000, seed 7, no order book, no OI change).
#[allow(clippy::too_many_arguments)]
pub fn predict_contract(
    spec: &OpeningSpec,
    strike: f64,
    kind: Kind,
    p: &OpeningParams,
    n_mc: usize,
    seed: i64,
    buy_qty: Option<f64>,
    sell_qty: Option<f64>,
    oi_chg: f64,
) -> PyResult<OpeningPrediction> {
    let ctx = Context::new(spec, p)?;
    predict_with(spec, &ctx, strike, kind, p, n_mc, seed, buy_qty, sell_qty, oi_chg)
}

#[allow(clippy::too_many_arguments)]
fn predict_with(
    spec: &OpeningSpec,
    ctx: &Context,
    strike: f64,
    kind: Kind,
    p: &OpeningParams,
    n_mc: usize,
    seed: i64,
    buy_qty: Option<f64>,
    sell_qty: Option<f64>,
    oi_chg: f64,
) -> PyResult<OpeningPrediction> {
    let book = spec.book(kind);
    let prev = book.get(strike).ok_or_else(|| PyErr::key(dcore::pyjson::py_float_repr(strike)))?;
    let strikes = book.sorted_keys();
    let i = strikes.iter().position(|k| *k == strike).unwrap_or(0);
    let neighbours = &strikes[i.saturating_sub(1)..(i + 2).min(strikes.len())];

    // 1. IV anchored on the previous close, on the variance clock, plus the local smile slope.
    let (tau_ref, f_ref) = (ctx.tau_ref, ctx.f_ref);
    let iv_ref = match strike_iv(spec, strike, f_ref, tau_ref, kind, &p.iv_from) {
        Some(v) => v,
        None => py_max(implied_vol(prev, f_ref, strike, tau_ref, kind), IV_FLOOR),
    };
    let mut pts: Vec<(f64, f64)> = vec![];
    for &k in neighbours {
        if let Some(v) = strike_iv(spec, k, f_ref, tau_ref, kind, &p.iv_from) {
            if p.iv_from == "contract" || v >= IV_VALID {
                pts.push(((k / f_ref).ln(), v));
            }
        }
    }
    let mut slope = 0.0;
    if pts.len() >= 2 {
        let n = pts.len() as f64;
        let mx = py_sum(pts.iter().map(|x| x.0)) / n;
        let my = py_sum(pts.iter().map(|x| x.1)) / n;
        let den = py_sum(pts.iter().map(|(x, _)| (x - mx) * (x - mx)));
        slope = if den != 0.0 { py_sum(pts.iter().map(|(x, y)| (x - mx) * (y - my))) / den } else { 0.0 };
    }

    // 2-4. Remaining variance at the open, the shifted forward, the IV adjustments.
    let (tau, fwd) = (ctx.tau, ctx.fwd);
    let mut iv = iv_ref + slope * p.smile_beta * ((strike / fwd).ln() - (strike / f_ref).ln());
    if truthy_f(spec.vix_now) && truthy_f(spec.vix_ref) {
        iv *= (spec.vix_now.unwrap() / spec.vix_ref.unwrap()).powf(p.vix_beta);
    }
    if let Some(rv) = ctx.rv {
        iv = (1.0 - p.w_rv) * iv + p.w_rv * rv;
    }
    let imb = match (buy_qty, sell_qty) {
        (Some(b), Some(s)) if b + s > 0.0 => (b - s) / (b + s),
        _ => 0.0,
    };
    iv *= 1.0 + p.k_imb * imb + p.k_oi * py_max(-1.0, py_min(1.0, oi_chg / 0.10));
    iv = py_max(iv, IV_FLOOR);

    // 5. Point and band.
    let point = price(fwd, strike, tau, iv, kind);
    let mut rng = PyRandom::new(seed);
    let mut sims: Vec<f64> = Vec::with_capacity(n_mc);
    for _ in 0..n_mc {
        let df = rng.gauss(0.0, p.f_sd_pts);
        let dv = rng.gauss(0.0, p.iv_sd);
        sims.push(price(fwd + df, strike, tau, iv * dv.exp(), kind));
    }
    sims.sort_by(|a, b| a.total_cmp(b));
    let q = |x: f64| -> f64 { sims[(x * (n_mc as f64 - 1.0)) as usize] };

    let (delta, gamma) = delta_gamma(fwd, strike, tau, iv, kind)?;

    // Baselines the model must beat.
    let (d_ref, _) = delta_gamma(spec.fut_close, strike, tau_ref, iv_ref, kind)?;
    let base_delta = py_max(prev + d_ref * (spec.fut_preopen - spec.fut_close), 0.0);
    let expiry_end = ctx.expiry_end.ok_or_else(|| PyErr::new("IndexError", "list index out of range"))?;
    let cal_ref = dcore::clock::total_seconds(expiry_end - spec.ref_time) / 86400.0 / 365.0;
    let cal_now = dcore::clock::total_seconds(expiry_end - spec.open_time) / 86400.0 / 365.0;
    let iv_cal = implied_vol(prev, spec.fut_close, strike, cal_ref, kind);
    let base_calendar = price(spec.fut_preopen, strike, cal_now, iv_cal, kind);

    let tag = contract_tag(strike, kind);
    let truth = spec.truth.get(&tag).copied();
    Ok(OpeningPrediction {
        contract: tag,
        strike,
        kind,
        point,
        p10: q(0.10),
        p50: q(0.50),
        p90: q(0.90),
        iv,
        iv_ref,
        delta,
        gamma,
        var_minutes: tau * MIN_PER_YEAR,
        prev_close: prev,
        base_delta,
        base_calendar,
        truth,
    })
}

/// One prediction per strike with a previous close, calls then puts.
pub fn predict_open(spec: &OpeningSpec, p: &OpeningParams, n_mc: usize) -> PyResult<Vec<OpeningPrediction>> {
    let ctx = Context::new(spec, p)?;
    let mut out = Vec::with_capacity(spec.ce.len() + spec.pe.len());
    for kind in [Kind::Upper, Kind::Lower] {
        for k in spec.book(kind).sorted_keys() {
            out.push(predict_with(spec, &ctx, k, kind, p, n_mc, 7, None, None, 0.0)?);
        }
    }
    Ok(out)
}

/// Mean absolute error of the model and the baselines over the scored contracts.
pub fn summarize(preds: &[OpeningPrediction]) -> Value {
    let scored: Vec<PredErrors> = preds.iter().filter_map(|p| p.errors()).collect();
    if scored.is_empty() {
        return json!({"scored": 0});
    }
    let n = scored.len() as f64;
    let mae = |f: fn(&PredErrors) -> f64| py_sum(scored.iter().map(|e| f(e).abs())) / n;
    json!({
        "scored": scored.len(),
        "mae": {"model": mae(|e| e.model), "prev_close": mae(|e| e.prev_close),
                "delta_adjusted": mae(|e| e.delta_adjusted), "calendar": mae(|e| e.calendar)},
        "in_band": scored.iter().filter(|e| e.in_band).count(),
        "prev_close_closer": scored.iter().filter(|e| e.prev_close.abs() < e.model.abs()).count(),
    })
}

pub fn loss(specs: &[OpeningSpec], p: &OpeningParams) -> PyResult<f64> {
    let mut errs = vec![];
    for spec in specs {
        for r in predict_open(spec, p, 4000)? {
            if truthy_f(r.truth) {
                let e = (py_max(r.point, 0.05) / r.truth.unwrap()).ln();
                errs.push(e * e);
            }
        }
    }
    Ok(if errs.is_empty() { f64::INFINITY } else { py_sum(errs.iter().copied()) / errs.len() as f64 })
}

/// The grid `calibrate` sweeps, in order.
pub fn calibration_grid() -> Vec<(&'static str, Vec<f64>)> {
    vec![
        ("gap_weekend", vec![0.0, 0.15, 0.3, 0.5, 0.8]),
        ("gap_overnight", vec![0.1, 0.25, 0.4]),
        ("k_imb", vec![0.0, 0.05, 0.10, 0.2]),
        ("k_oi", vec![0.0, 0.05, 0.1]),
        ("vix_beta", vec![0.5, 1.0, 1.5]),
    ]
}

pub const MIN_EVENTS_TO_FIT: usize = 10;

/// Two coordinate-descent sweeps over the calibration grid. With fewer than MIN_EVENTS_TO_FIT opens the result
/// is noise: report it, do not adopt it.
pub fn calibrate(specs: &[OpeningSpec], start: &OpeningParams) -> PyResult<(OpeningParams, f64)> {
    let mut best = start.clone();
    let mut best_l = loss(specs, &best)?;
    for _ in 0..2 {
        for (name, vals) in calibration_grid() {
            for v in vals {
                let mut cand = best.clone();
                cand.set(name, v);
                let cand_l = loss(specs, &cand)?;
                if cand_l < best_l {
                    best = cand;
                    best_l = cand_l;
                }
            }
        }
    }
    Ok((best, best_l))
}

// --------------------------------------------------------------------------------------------
// Inputs from the desk's own store, and the prediction log
// --------------------------------------------------------------------------------------------

pub const LOG_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS opening_runs (
    run_id INTEGER PRIMARY KEY AUTOINCREMENT,
    made_at TEXT NOT NULL,          -- when the predictions were made (market-local wall time)
    open_time TEXT NOT NULL,        -- the open they are for
    spec_id TEXT NOT NULL,
    model_version TEXT NOT NULL,
    params TEXT NOT NULL,
    spec TEXT NOT NULL              -- every input, so a run can be re-scored or re-run later
);
CREATE TABLE IF NOT EXISTS opening_predictions (
    run_id INTEGER NOT NULL REFERENCES opening_runs (run_id),
    contract TEXT NOT NULL,
    point REAL, p10 REAL, p50 REAL, p90 REAL,
    prev_close REAL, base_delta REAL, base_calendar REAL, iv REAL,
    actual REAL,                    -- the first print, filled in by score_run
    actual_source TEXT,
    PRIMARY KEY (run_id, contract)
);
CREATE TABLE IF NOT EXISTS opening_batches (
    batch_id INTEGER PRIMARY KEY AUTOINCREMENT,
    made_at TEXT NOT NULL,
    open_time TEXT NOT NULL,
    source TEXT NOT NULL,           -- \"auto\" (the desk at 9:10) or \"manual\"
    inputs TEXT NOT NULL,           -- what was fetched or typed, and where it came from
    scored_at TEXT,
    score_source TEXT
);
";

pub const SCORES_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS opening_scores (
    run_id INTEGER PRIMARY KEY REFERENCES opening_runs (run_id),
    batch_id INTEGER,
    open_date TEXT NOT NULL,
    expiry TEXT,
    scored_at TEXT NOT NULL,
    source TEXT,
    model_version TEXT,
    gap REAL,                       -- futures pre-open minus close
    contracts INTEGER NOT NULL,     -- contracts with a first print
    mae_model REAL, mae_prev_close REAL, mae_delta REAL, mae_calendar REAL,
    bias_model REAL,                -- mean of (predicted - actual): above 0 means the model guessed high
    mape_model REAL,                -- mean of |predicted - actual| / actual
    in_band INTEGER                 -- first prints inside P10-P90
);
";

/// One row per scored contract with everything known about it: the data set for improving the model.
pub const ERRORS_VIEW: &str = "
CREATE VIEW opening_errors AS
SELECT substr(r.open_time, 1, 10) AS open_date, r.expiry,
       CAST(julianday(r.expiry) - julianday(substr(r.open_time, 1, 10)) AS INTEGER) AS days_to_expiry,
       b.source AS run_source, r.model_version, r.made_at, r.run_id, p.contract,
       CAST(substr(p.contract, 1, length(p.contract) - 2) AS REAL) AS strike, substr(p.contract, -2) AS kind,
       json_extract(r.spec, '$.fut_close') AS fut_close, json_extract(r.spec, '$.fut_preopen') AS fut_preopen,
       json_extract(r.spec, '$.fut_preopen') - json_extract(r.spec, '$.fut_close') AS gap,
       json_extract(r.spec, '$.vix_ref') AS vix_ref, json_extract(r.spec, '$.vix_now') AS vix_now,
       p.prev_close, p.point, p.p10, p.p50, p.p90, p.iv, p.iv_ref, p.delta, p.gamma, p.var_minutes,
       p.base_delta, p.base_calendar, p.actual, p.actual_source,
       p.point - p.actual AS error, abs(p.point - p.actual) AS abs_error,
       (p.point - p.actual) / p.actual AS pct_error,
       p.prev_close - p.actual AS prev_close_error, p.base_delta - p.actual AS delta_error,
       CASE WHEN p.actual BETWEEN p.p10 AND p.p90 THEN 1 ELSE 0 END AS in_band
FROM opening_predictions p
JOIN opening_runs r ON r.run_id = p.run_id
LEFT JOIN opening_batches b ON b.batch_id = r.batch_id
WHERE p.actual IS NOT NULL AND p.actual > 0
";

/// The log tables, with the columns later versions added (one run per expiry, in a batch; the features of
/// every prediction; daily scores; the opening_errors view).
pub fn ensure_log_schema(conn: &Connection) -> PyResult<()> {
    conn.execute_batch(&format!("{LOG_SCHEMA}{SCORES_SCHEMA}"))?;
    for (table, columns) in [
        ("opening_runs", &["batch_id INTEGER", "expiry TEXT"][..]),
        ("opening_predictions", &["iv_ref REAL", "delta REAL", "gamma REAL", "var_minutes REAL"][..]),
    ] {
        let have: Vec<String> = {
            let mut st = conn.prepare(&format!("PRAGMA table_info({table})"))?;
            let rows = st.query_map([], |r| r.get::<_, String>(1))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for column in columns {
            let name = column.split_whitespace().next().unwrap_or("");
            if !have.iter().any(|h| h == name) {
                conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {column}"), [])?;
            }
        }
    }
    let row: Option<Option<String>> = conn
        .query_row("SELECT sql FROM sqlite_master WHERE type = 'view' AND name = 'opening_errors'", [], |r| r.get(0))
        .optional()?;
    let same = matches!(&row, Some(Some(sql)) if sql.trim() == ERRORS_VIEW.trim());
    if !same {
        conn.execute("DROP VIEW IF EXISTS opening_errors", [])?;
        conn.execute(ERRORS_VIEW, [])?;
    }
    Ok(())
}

fn finite_pos(x: f64) -> bool {
    x.is_finite() && x > 0.0
}

/// The previous closes of one expiry and kind in a frame: last traded price, else the mid, when positive.
fn closes_of(frame: &ChainFrame, expiry: NaiveDate, kind: Kind) -> Book {
    let mut out = Book::new();
    for r in frame.rows_for(expiry, Some(kind)) {
        let px = if finite_pos(r.ltp) { r.ltp } else { r.mid() };
        if finite_pos(px) {
            out.insert(r.strike, px);
        }
    }
    out
}

/// Daily closes for the realised-vol blend: the last 51 stored daily bars before `open_date`.
pub fn recent_closes(store: &TelemetryStore, open_date: NaiveDate) -> PyResult<Vec<f64>> {
    let bars = store.daily_bars(None, Some(open_date - Duration::days(1)))?;
    let from = bars.len().saturating_sub(51);
    Ok(bars[from..].iter().filter_map(|b| b.close.filter(|c| *c != 0.0)).collect())
}

/// Build the spec from the last snapshot before the open: its calls and puts of the nearest expiry (last
/// traded prices), futures and VIX, plus the store's daily closes and holidays (strikes_each_side default 6).
#[allow(clippy::too_many_arguments)]
pub fn spec_from_store(
    store: &TelemetryStore,
    open_date: NaiveDate,
    fut_preopen: f64,
    vix_now: Option<f64>,
    fut_close: Option<f64>,
    expiry: Option<NaiveDate>,
    strikes_each_side: Option<usize>,
    cfg: &Settings,
) -> PyResult<OpeningSpec> {
    let open_dt = open_date.and_time(cfg.market_open);
    let caps = store.captures_between(
        &localize_naive(open_dt - Duration::days(10), cfg),
        &localize_naive(open_dt, cfg),
        &CAPTURE_KINDS,
    )?;
    let last = caps.last().ok_or_else(|| {
        PyErr::value(format!(
            "no snapshot in the 10 days before {}; run the data logger first",
            open_dt.format("%Y-%m-%d %H:%M")
        ))
    })?;
    let frame = store.load_frame(last.capture_id)?;
    let expiry = match expiry.or_else(|| frame.nearest_expiry(Some(open_date))) {
        Some(e) => e,
        None => {
            return Err(PyErr::value(format!(
                "the snapshot at {} has no expiry on or after {}",
                frame.ts.format("%Y-%m-%d %H:%M"),
                date_iso(open_date)
            )))
        }
    };
    let f_close = fut_close.unwrap_or(frame.futures);
    if !f_close.is_finite() {
        return Err(PyErr::value("the last snapshot has no futures price; give the futures close (--fut-close)"));
    }
    let ce = closes_of(&frame, expiry, Kind::Upper);
    let pe = closes_of(&frame, expiry, Kind::Lower);
    // sorted(set(ce) & set(pe), key=distance): ties (a futures price exactly between two strikes) go to the
    // lower strike here; Python's order there follows its set's hash layout.
    let mut common: Vec<f64> = ce.keys().filter(|k| pe.contains(*k)).collect();
    common.sort_by(|a, b| a.total_cmp(b));
    common.sort_by(|a, b| (a - f_close).abs().total_cmp(&(b - f_close).abs()));
    let atm = *common
        .first()
        .ok_or_else(|| PyErr::value(format!("no strike of {} has both a call and a put price", date_iso(expiry))))?;
    let mut ladder: Vec<f64> = ce.keys().chain(pe.keys()).collect();
    ladder.sort_by(|a, b| a.total_cmp(b));
    ladder.dedup();
    let i = ladder.iter().position(|k| *k == atm).unwrap_or(0);
    let keep: Vec<f64> = match strikes_each_side {
        None => ladder.clone(),
        Some(n) => ladder[i.saturating_sub(n)..(i + n + 1).min(ladder.len())].to_vec(),
    };
    let keep_book = |b: &Book| Book::from_pairs(b.iter().filter(|(k, _)| keep.contains(k)));
    let closes = recent_closes(store, open_date)?;
    let vix_ref = if frame.vix.is_finite() { Some(frame.vix) } else { None };
    let holidays = store.holidays()?;
    regular_open_spec(
        open_date,
        expiry,
        naive_dt(&frame.ts),
        f_close,
        fut_preopen,
        keep_book(&ce),
        keep_book(&pe),
        vix_ref,
        vix_now,
        &holidays,
        closes,
        cfg,
        None,
    )
}

fn iso_seconds(t: &NaiveDateTime) -> String {
    t.format("%Y-%m-%dT%H:%M:%S").to_string()
}

pub fn log_run(
    conn: &Connection,
    spec: &OpeningSpec,
    preds: &[OpeningPrediction],
    p: &OpeningParams,
    made_at: NaiveDateTime,
    batch_id: Option<i64>,
) -> PyResult<i64> {
    ensure_log_schema(conn)?;
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "INSERT INTO opening_runs (made_at, open_time, spec_id, model_version, params, spec, batch_id, expiry) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        params![
            iso_seconds(&made_at),
            naive_iso(&spec.open_time),
            spec.id,
            model_version(),
            py_dumps(&p.to_dict(), None),
            py_dumps(&spec.to_dict(), None),
            batch_id,
            spec.expiry.map(date_iso),
        ],
    )?;
    let run_id = tx.last_insert_rowid();
    {
        let mut st = tx.prepare(
            "INSERT INTO opening_predictions (run_id, contract, point, p10, p50, p90, prev_close, base_delta, \
             base_calendar, iv, iv_ref, delta, gamma, var_minutes) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )?;
        for r in preds {
            let n = |x: f64| if x.is_nan() { None } else { Some(x) };
            st.execute(params![
                run_id,
                r.contract,
                n(r.point),
                n(r.p10),
                n(r.p50),
                n(r.p90),
                n(r.prev_close),
                n(r.base_delta),
                n(r.base_calendar),
                n(r.iv),
                n(r.iv_ref),
                n(r.delta),
                n(r.gamma),
                n(r.var_minutes)
            ])?;
        }
    }
    tx.commit()?;
    Ok(run_id)
}

pub const RUN_FIELDS: [&str; 9] =
    ["run_id", "made_at", "open_time", "spec_id", "model_version", "batch_id", "expiry", "contracts", "scored"];

pub fn runs(conn: &Connection) -> PyResult<Vec<Value>> {
    ensure_log_schema(conn)?;
    let names: Vec<String> = RUN_FIELDS.iter().map(|s| s.to_string()).collect();
    let mut st = conn.prepare(
        "SELECT r.run_id, r.made_at, r.open_time, r.spec_id, r.model_version, r.batch_id, r.expiry, \
         COUNT(p.contract), COUNT(p.actual) FROM opening_runs r LEFT JOIN opening_predictions p ON p.run_id = r.run_id \
         GROUP BY r.run_id ORDER BY r.run_id",
    )?;
    let rows = st.query_map([], |r| row_map(r, &names))?;
    Ok(rows.map(|r| r.map(Value::Object)).collect::<rusqlite::Result<_>>()?)
}

pub fn load_run(conn: &Connection, run_id: i64) -> PyResult<(OpeningSpec, OpeningParams, Value)> {
    ensure_log_schema(conn)?;
    let row: Option<(String, String, String, String)> = conn
        .query_row(
            "SELECT made_at, model_version, params, spec FROM opening_runs WHERE run_id = ?",
            [run_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let (made_at, version, params_text, spec_text) = row.ok_or_else(|| PyErr::value(format!("no opening run {run_id}")))?;
    let spec_json = store::util::py_loads(&spec_text).map_err(PyErr::value)?;
    let mut spec = OpeningSpec::from_dict(&spec_json)?;
    let mut st = conn.prepare("SELECT contract, actual FROM opening_predictions WHERE run_id = ? AND actual IS NOT NULL")?;
    let rows = st.query_map([run_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))?;
    for row in rows {
        let (c, a) = row?;
        spec.truth.insert(c, a);
    }
    let params_json = store::util::py_loads(&params_text).map_err(PyErr::value)?;
    Ok((spec, OpeningParams::from_dict(Some(&params_json)), json!({"made_at": made_at, "model_version": version})))
}

/// Last traded prices in the first snapshot at or after 9:15, if it is within `within_minutes` of the open
/// (default 3). Only an approximation of the first print: say so in the score.
pub fn first_prints_from_store(
    store: &TelemetryStore,
    open_date: NaiveDate,
    within_minutes: f64,
    cfg: &Settings,
    expiry: Option<NaiveDate>,
) -> PyResult<(IndexMap<String, f64>, String)> {
    let open_dt = open_date.and_time(cfg.market_open);
    let end = open_dt + Duration::microseconds((within_minutes * 60e6).round() as i64);
    let caps = store.captures_between(&localize_naive(open_dt, cfg), &localize_naive(end, cfg), &CAPTURE_KINDS)?;
    let first = match caps.first() {
        Some(c) => c,
        None => return Ok((IndexMap::new(), String::new())),
    };
    let frame = store.load_frame(first.capture_id)?;
    let expiry = expiry.or_else(|| frame.nearest_expiry(Some(open_date)));
    let mut prints = IndexMap::new();
    for r in &frame.rows {
        if Some(r.expiry) == expiry && finite_pos(r.ltp) {
            prints.insert(contract_tag(r.strike, r.kind), r.ltp);
        }
    }
    Ok((prints, format!("snapshot {}", frame.ts.format("%H:%M:%S"))))
}

/// A last price exactly equal to the previous close is the broker repeating yesterday's close for a contract
/// that has not traded yet today, not a first print.
pub fn is_stale_print(price: f64, prev_close: Option<f64>) -> bool {
    matches!(prev_close, Some(p) if p.is_finite() && (price - p).abs() < 1e-9)
}

/// Store the first prints for a run and return its predictions, scored.
pub fn score_run(conn: &Connection, run_id: i64, prints: &IndexMap<String, f64>, source: &str) -> PyResult<Vec<OpeningPrediction>> {
    score_run_at(conn, run_id, prints, source, None)
}

/// The first prints that count for a run: contracts it predicted (`closes`: their previous closes), without a price
/// that is still yesterday's.
pub fn usable_prints(prints: &IndexMap<String, f64>, closes: &IndexMap<String, Option<f64>>) -> PyResult<IndexMap<String, f64>> {
    let mut wanted: IndexMap<String, f64> = IndexMap::new();
    for (tag, px) in prints {
        let (strike, kind) = parse_tag(tag)?;
        let t = contract_tag(strike, kind);
        if let Some(prev) = closes.get(&t) {
            if !is_stale_print(*px, *prev) {
                wanted.insert(t, *px);
            }
        }
    }
    Ok(wanted)
}

/// `score_run` with the time the score is saved at (None: now).
pub fn score_run_at(
    conn: &Connection,
    run_id: i64,
    prints: &IndexMap<String, f64>,
    source: &str,
    scored_at: Option<NaiveDateTime>,
) -> PyResult<Vec<OpeningPrediction>> {
    let (mut spec, _p, _) = load_run(conn, run_id)?;
    let closes: IndexMap<String, Option<f64>> = {
        let mut st = conn.prepare("SELECT contract, prev_close FROM opening_predictions WHERE run_id = ?")?;
        let rows = st.query_map([run_id], |r| Ok((r.get::<_, String>(0)?, store::util::get_f(r, 1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let wanted = usable_prints(prints, &closes)?;
    // A new score replaces the old one: earlier first prints (and the day's summary) go.
    {
        let tx = conn.unchecked_transaction()?;
        tx.execute("UPDATE opening_predictions SET actual = NULL, actual_source = NULL WHERE run_id = ?", [run_id])?;
        tx.execute("DELETE FROM opening_scores WHERE run_id = ?", [run_id])?;
        {
            let mut st = tx.prepare("UPDATE opening_predictions SET actual = ?, actual_source = ? WHERE run_id = ? AND contract = ?")?;
            for (t, px) in &wanted {
                st.execute(params![px, source, run_id, t])?;
            }
        }
        tx.commit()?;
    }
    spec.truth = wanted;
    let preds = stored_predictions(conn, run_id)?;
    save_score(conn, run_id, &spec, &preds, source, scored_at)?;
    Ok(preds)
}

/// The predictions saved for a run before the open, with their first prints.
pub fn stored_predictions(conn: &Connection, run_id: i64) -> PyResult<Vec<OpeningPrediction>> {
    let mut st = conn.prepare(
        "SELECT contract, point, p10, p50, p90, prev_close, base_delta, base_calendar, iv, actual \
         FROM opening_predictions WHERE run_id = ?",
    )?;
    let rows = st.query_map([run_id], |r| {
        let g = |i: usize| store::util::get_f(r, i).map(|x| x.unwrap_or(f64::NAN));
        Ok((r.get::<_, String>(0)?, g(1)?, g(2)?, g(3)?, g(4)?, g(5)?, g(6)?, g(7)?, g(8)?, store::util::get_f(r, 9)?))
    })?;
    let mut out = vec![];
    for row in rows {
        let (tag, point, p10, p50, p90, prev, bd, bc, iv, actual) = row?;
        let (strike, kind) = parse_tag(&tag)?;
        out.push(OpeningPrediction {
            contract: tag,
            strike,
            kind,
            point,
            p10,
            p50,
            p90,
            iv,
            iv_ref: f64::NAN,
            delta: f64::NAN,
            gamma: f64::NAN,
            var_minutes: f64::NAN,
            prev_close: prev,
            base_delta: bd,
            base_calendar: bc,
            truth: actual,
        });
    }
    out.sort_by(|a, b| a.kind.value().cmp(b.kind.value()).then(a.strike.total_cmp(&b.strike)));
    Ok(out)
}

/// The day's error for one run (one expiry), kept in opening_scores to follow the model over time.
pub fn save_score(
    conn: &Connection,
    run_id: i64,
    spec: &OpeningSpec,
    preds: &[OpeningPrediction],
    source: &str,
    scored_at: Option<NaiveDateTime>,
) -> PyResult<Option<Value>> {
    let scored: Vec<(&OpeningPrediction, PredErrors)> =
        preds.iter().filter(|r| truthy_f(r.truth)).filter_map(|r| r.errors().map(|e| (r, e))).collect();
    if scored.is_empty() {
        return Ok(None);
    }
    let n = scored.len() as f64;
    let row: Option<(Option<i64>, Option<String>)> = conn
        .query_row("SELECT batch_id, model_version FROM opening_runs WHERE run_id = ?", [run_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    let scored_at = scored_at.unwrap_or_else(|| chrono::Local::now().naive_local());
    let mean = |f: &dyn Fn(&(&OpeningPrediction, PredErrors)) -> f64| py_sum(scored.iter().map(f)) / n;
    let mut rec = Map::new();
    rec.insert("run_id".into(), json!(run_id));
    rec.insert("batch_id".into(), row.as_ref().and_then(|r| r.0).map(Value::from).unwrap_or(Value::Null));
    rec.insert("open_date".into(), json!(date_iso(spec.open_time.date())));
    rec.insert("expiry".into(), spec.expiry.map(|e| json!(date_iso(e))).unwrap_or(Value::Null));
    rec.insert("scored_at".into(), json!(iso_seconds(&scored_at)));
    rec.insert("source".into(), json!(source));
    rec.insert(
        "model_version".into(),
        match &row {
            Some((_, v)) => v.clone().map(Value::from).unwrap_or(Value::Null),
            None => json!(model_version()),
        },
    );
    rec.insert("gap".into(), json!(spec.fut_preopen - spec.fut_close));
    rec.insert("contracts".into(), json!(scored.len()));
    rec.insert("mae_model".into(), json!(mean(&|x| x.1.model.abs())));
    rec.insert("mae_prev_close".into(), json!(mean(&|x| x.1.prev_close.abs())));
    rec.insert("mae_delta".into(), json!(mean(&|x| x.1.delta_adjusted.abs())));
    rec.insert("mae_calendar".into(), json!(mean(&|x| x.1.calendar.abs())));
    rec.insert("bias_model".into(), json!(mean(&|x| x.1.model)));
    rec.insert("mape_model".into(), json!(mean(&|x| x.1.model.abs() / x.0.truth.unwrap())));
    rec.insert("in_band".into(), json!(scored.iter().filter(|x| x.1.in_band).count()));
    let cols: Vec<&String> = rec.keys().collect();
    let sql = format!(
        "INSERT OR REPLACE INTO opening_scores ({}) VALUES ({})",
        cols.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "),
        vec!["?"; cols.len()].join(", ")
    );
    let vals: Vec<rusqlite::types::Value> = rec.values().map(json_sql).collect();
    conn.execute(&sql, rusqlite::params_from_iter(vals))?;
    Ok(Some(Value::Object(rec)))
}

/// The saved daily errors, newest first: one batch per open (the automatic run when it was scored, else the
/// latest scored one), with the errors as a share of the price.
pub fn daily_scores(conn: &Connection, limit: usize) -> PyResult<Vec<Map<String, Value>>> {
    ensure_log_schema(conn)?;
    let mut st = conn.prepare(
        "SELECT s.*, b.source AS batch_source FROM opening_scores s \
         LEFT JOIN opening_batches b ON b.batch_id = s.batch_id ORDER BY s.open_date DESC, s.expiry",
    )?;
    let names: Vec<String> = st.column_names().iter().map(|s| s.to_string()).collect();
    let rows: Vec<Map<String, Value>> = st.query_map([], |r| row_map(r, &names))?.collect::<rusqlite::Result<_>>()?;
    let mut order: Vec<&Map<String, Value>> = rows.iter().collect();
    let bid = |r: &Map<String, Value>| r.get("batch_id").and_then(|v| v.as_i64()).unwrap_or(0);
    order.sort_by_key(|r| (r.get("batch_source").and_then(|v| v.as_str()) != Some("auto"), -bid(r)));
    let mut chosen: IndexMap<String, Value> = IndexMap::new();
    for r in order {
        let day = misc::util::py_str(r.get("open_date").unwrap_or(&Value::Null));
        chosen.entry(day).or_insert_with(|| r.get("batch_id").cloned().unwrap_or(Value::Null));
    }
    let mut out = vec![];
    let mut q = conn.prepare(
        "SELECT point, prev_close, base_delta, actual FROM opening_predictions \
         WHERE run_id = ? AND actual IS NOT NULL AND actual > 0",
    )?;
    for mut r in rows {
        let day = misc::util::py_str(r.get("open_date").unwrap_or(&Value::Null));
        if r.get("batch_id").unwrap_or(&Value::Null) != chosen.get(&day).unwrap_or(&Value::Null) {
            continue;
        }
        let run_id = r.get("run_id").and_then(|v| v.as_i64()).unwrap_or(0);
        let got: Vec<(f64, f64, Option<f64>, f64)> = q
            .query_map([run_id], |x| {
                Ok((
                    store::util::get_f(x, 0)?.unwrap_or(f64::NAN),
                    store::util::get_f(x, 1)?.unwrap_or(f64::NAN),
                    store::util::get_f(x, 2)?,
                    store::util::get_f(x, 3)?.unwrap_or(f64::NAN),
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let total = py_sum(got.iter().map(|g| g.3));
        if total > 0.0 {
            r.insert("pct_model".into(), json!(py_sum(got.iter().map(|g| (g.0 - g.3).abs())) / total));
            r.insert("pct_prev_close".into(), json!(py_sum(got.iter().map(|g| (g.1 - g.3).abs())) / total));
            r.insert(
                "pct_delta".into(),
                json!(py_sum(got.iter().filter_map(|g| g.2.map(|bd| (bd - g.3).abs()))) / total),
            );
            let mut pcts: Vec<f64> = got.iter().map(|g| (g.0 - g.3).abs() / g.3).collect();
            pcts.sort_by(|a, b| a.total_cmp(b));
            r.insert("pct_median".into(), json!(pcts[pcts.len() / 2]));
        }
        out.push(r);
    }
    out.truncate(limit);
    Ok(out)
}

/// Every scored contract (the opening_errors view), oldest first, plus a moneyness column.
pub fn error_rows(conn: &Connection, since: Option<NaiveDate>) -> PyResult<(Vec<String>, Vec<Vec<Value>>)> {
    ensure_log_schema(conn)?;
    let since = since.unwrap_or_else(|| NaiveDate::from_ymd_opt(2000, 1, 1).unwrap());
    let mut st = conn.prepare("SELECT * FROM opening_errors WHERE open_date >= ? ORDER BY open_date, expiry, strike, kind")?;
    let mut names: Vec<String> = st.column_names().iter().map(|s| s.to_string()).collect();
    let i_k = names.iter().position(|n| n == "strike").unwrap_or(0);
    let i_f = names.iter().position(|n| n == "fut_preopen").unwrap_or(0);
    let n = names.len();
    let rows = st.query_map([date_iso(since)], |r| {
        let mut row: Vec<Value> = (0..n).map(|i| r.get_ref(i).map(crate::util::sql_json)).collect::<rusqlite::Result<_>>()?;
        let k = row[i_k].as_f64();
        let f = row[i_f].as_f64();
        let m = match (k, f) {
            (Some(k), Some(f)) if f != 0.0 => json!(k / f - 1.0),
            _ => Value::Null,
        };
        row.push(m);
        Ok(row)
    })?;
    let rows: Vec<Vec<Value>> = rows.collect::<rusqlite::Result<_>>()?;
    names.push("moneyness".into());
    Ok((names, rows))
}

pub fn write_errors_csv(conn: &Connection, path: &std::path::Path, since: Option<NaiveDate>) -> PyResult<usize> {
    use store::util::{csv_cell, csv_line};
    let (names, rows) = error_rows(conn, since)?;
    let mut text = csv_line(&names.iter().map(|n| Some(n.clone())).collect::<Vec<_>>());
    for r in &rows {
        text.push_str(&csv_line(&r.iter().map(csv_cell).collect::<Vec<_>>()));
    }
    std::fs::write(path, text)?;
    Ok(rows.len())
}

// --------------------------------------------------------------------------------------------
// The guide's built-in case: Diwali Muhurat open, 8 Nov 2026 (in-sample)
// --------------------------------------------------------------------------------------------

pub const MUHURAT_CLOSES: [f64; 51] = [
    24334.55, 24207.75, 24090.85, 24175.65, 24080.4, 24055.8, 23914.45, 23873.45, 23897.7, 23779.15, 23635.1,
    23431.5, 23477.8, 23398.1, 23118.6, 23217.6, 23270.6, 23346.4, 23414.3, 23329.0, 23446.8, 23063.1, 23140.5,
    22780.25, 22716.2, 22620.45, 22421.95, 22555.75, 22776.1, 22603.05, 22231.8, 22520.45, 22363.35, 22721.95,
    22622.7, 22997.35, 23146.15, 22888.95, 22811.35, 22687.65, 22600.0, 22753.2, 22749.75, 22698.85, 22936.75,
    23053.1, 23440.8, 23810.85, 23960.6, 24536.6, 25030.35,
];

/// `MUHURAT_2026`: the guide's spec.
pub fn muhurat_2026() -> Value {
    json!({
        "id": "2026-11-08-muhurat",
        "ref_time": "2026-11-06T15:30:00", "open_time": "2026-11-08T14:20:00",
        "fut_close": 25032.4, "fut_preopen": 25055.0, "vix_ref": 17.47, "vix_now": null,
        "ce": {"24800": 286.35, "24900": 223.25, "25000": 169.4, "25100": 125.95, "25150": 107.95, "25200": 92.6},
        "pe": {"24800": 89.2, "24900": 124.7, "25000": 169.4, "25100": 226.45, "25200": 292.0},
        "segments": [
            {"start": "2026-11-08T14:20:00", "end": "2026-11-08T15:40:00", "kind": "muhurat", "gap_before": "weekend"},
            {"start": "2026-11-09T09:15:00", "end": "2026-11-09T15:30:00", "kind": "normal", "gap_before": "overnight"},
        ],
        "closes": MUHURAT_CLOSES.to_vec(),
        "expiry": "2026-11-09",
        "truth": {"24900CE": 220.0, "24900PE": 98.25, "25000CE": 159.0, "25000PE": 135.5,
                  "25100CE": 127.45, "25100PE": 216.2, "25150CE": 106.9},
    })
}

pub fn muhurat_case() -> OpeningSpec {
    OpeningSpec::from_dict(&muhurat_2026()).expect("the built-in case parses")
}
