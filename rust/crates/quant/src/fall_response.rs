//! Step 7: fall-response study (fall_response.py).
//!
//! How volatility and VIX behave after Nifty falls, learned from daily history: fall events, an event study
//! by fall band and regime, location-scale quantile regressions, the lookup table the evaluator and the exit
//! manager read, and the stability check across periods.
//!
//! The event study is kept as JSON (`serde_json::Value` with insertion order), the way the Python desk keeps
//! and stores it; the regressions are typed.

use crate::regime::{regime_static, AsRegime, REGIMES};
use crate::util::{day10, dot_small, fmt_f, fmt_g, fmt_pct, lstsq, matmul, pinv, Bar, DayMap};
use crate::volatility::{daily_variances, rule_regime_default, is_real_history, Estimator};
use chrono::{Duration, NaiveDate};
use dcore::clock::{is_operating_day, Holidays};
use dcore::num::{np_maximum, np_mean, np_nanmean, np_quantile, py_max, py_round};
use dcore::pyjson::{fnum, onum, py_dumps, Get};
use indexmap::IndexMap;
use once_cell::sync::{Lazy, OnceCell};
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::Arc;

pub const ALL: &str = "all";
pub const BANDS: [(f64, f64); 4] = [(0.5, 1.0), (1.0, 2.0), (2.0, 3.0), (3.0, f64::INFINITY)];
pub const BAND_LABELS: [&str; 4] = ["0.5-1%", "1-2%", "2-3%", "3%+"];
pub const NO_FALL: &str = "no fall";
pub const EXPIRIES: [usize; 5] = [1, 2, 3, 4, 5];
pub const QUANTILES: [f64; 5] = [0.1, 0.25, 0.5, 0.75, 0.9];
pub const QKEYS: [&str; 5] = ["q10", "q25", "q50", "q75", "q90"];
pub const PAYOFFS: [&str; 6] = ["vix_change", "vol_multiple_1", "vol_multiple_2", "vol_multiple_3", "vol_multiple_4", "vol_multiple_5"];
pub const KEY_PAYOFFS: [&str; 3] = ["vix_change", "vol_multiple_1", "vol_multiple_5"];

/// Multiples are fitted on the log scale.
pub fn is_log_payoff(name: &str) -> bool {
    name != "vix_change" && PAYOFFS.contains(&name)
}

/// `band_label(lo, hi)`.
pub fn band_label(lo: f64, hi: f64) -> String {
    if hi.is_infinite() {
        format!("{}%+", fmt_g(lo))
    } else {
        format!("{}-{}%", fmt_g(lo), fmt_g(hi))
    }
}

/// Fall band of a signed move in percent; None when it is not a fall of at least the smallest band.
pub fn band_of(move_pct: f64) -> Option<&'static str> {
    if !move_pct.is_finite() {
        return None;
    }
    let drop = -move_pct;
    BANDS.iter().zip(BAND_LABELS).find(|((lo, hi), _)| *lo <= drop && drop < *hi).map(|(_, l)| l)
}

/// `_qkey(q)`: "q10" and so on.
pub fn qkey(q: f64) -> String {
    format!("q{}", py_round(q * 100.0, 0) as i64)
}

fn vol_name(k: usize) -> &'static str {
    PAYOFFS[k]
}

// ------------------------------------------------------------------------------------------------
// Events
// ------------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct FallEvents {
    pub days: Vec<String>,
    pub move_pct: Vec<f64>,
    pub regime: Vec<Option<&'static str>>,
    /// One vector per name in `PAYOFFS`, in that order.
    pub payoffs: Vec<Vec<f64>>,
}

impl FallEvents {
    pub fn len(&self) -> usize {
        self.days.len()
    }

    pub fn is_empty(&self) -> bool {
        self.days.is_empty()
    }

    pub fn payoff(&self, name: &str) -> &[f64] {
        &self.payoffs[PAYOFFS.iter().position(|p| *p == name).expect("unknown payoff")]
    }

    pub fn subset(&self, mask: &[bool]) -> FallEvents {
        let pick = |v: &[f64]| v.iter().zip(mask).filter(|(_, m)| **m).map(|(x, _)| *x).collect::<Vec<f64>>();
        FallEvents {
            days: self.days.iter().zip(mask).filter(|(_, m)| **m).map(|(d, _)| d.clone()).collect(),
            move_pct: pick(&self.move_pct),
            regime: self.regime.iter().zip(mask).filter(|(_, m)| **m).map(|(r, _)| *r).collect(),
            payoffs: self.payoffs.iter().map(|p| pick(p)).collect(),
        }
    }

    /// Records `start..end` (a contiguous subset).
    pub fn slice(&self, start: usize, end: usize) -> FallEvents {
        FallEvents {
            days: self.days[start..end].to_vec(),
            move_pct: self.move_pct[start..end].to_vec(),
            regime: self.regime[start..end].to_vec(),
            payoffs: self.payoffs.iter().map(|p| p[start..end].to_vec()).collect(),
        }
    }

    pub fn regime_mask(&self, regime: &str) -> Vec<bool> {
        if regime == ALL {
            return vec![true; self.len()];
        }
        self.regime.iter().map(|s| *s == Some(regime)).collect()
    }

    pub fn falls(&self) -> Vec<bool> {
        self.move_pct.iter().map(|m| *m <= -BANDS[0].0).collect()
    }

    pub fn fall_count(&self) -> usize {
        self.move_pct.iter().filter(|m| **m <= -BANDS[0].0).count()
    }
}

fn has_parkinsons(bars: &[Bar]) -> bool {
    bars.iter().all(|b| b.high > 0.0 && b.low > 0.0 && b.open > 0.0)
}

fn fall_events_impl(
    bars: &[Bar],
    regime_at: &dyn Fn(&str) -> Option<&'static str>,
    trailing: usize,
    estimator: Option<Estimator>,
) -> Result<FallEvents, String> {
    let n = bars.len();
    if n < trailing + 3 {
        return Err(format!("need at least {} daily bars", trailing + 3));
    }
    let estimator = estimator.unwrap_or(if has_parkinsons(bars) { Estimator::Total } else { Estimator::Close });
    let closes: Vec<f64> = bars.iter().map(|b| b.close).collect();
    let vix: Vec<f64> = bars
        .iter()
        .map(|b| match b.vix_close {
            Some(v) if v > 0.0 => v,
            _ => f64::NAN,
        })
        .collect();
    let vol = daily_variances(bars, estimator);
    let mut ev = FallEvents { days: vec![], move_pct: vec![], regime: vec![], payoffs: vec![vec![]; PAYOFFS.len()] };
    let mut ahead = Vec::with_capacity(EXPIRIES.len());
    for i in trailing + 1..n - 1 {
        let base = np_nanmean(&vol[i - trailing..i]);
        if !(base > 0.0) || !(closes[i - 1] > 0.0) {
            continue;
        }
        ev.days.push(day10(&bars[i].day).to_string());
        ev.move_pct.push((closes[i] / closes[i - 1] - 1.0) * 100.0);
        ev.regime.push(regime_at(day10(&bars[i - 1].day)));
        ev.payoffs[0].push(vix[i + 1] - vix[i]);
        for k in EXPIRIES {
            let value = if i + k < n {
                ahead.clear();
                ahead.extend(vol[i + 1..i + 1 + k].iter().copied().filter(|v| v.is_finite()));
                if ahead.is_empty() {
                    f64::NAN
                } else {
                    (np_mean(&ahead) / base).sqrt()
                }
            } else {
                f64::NAN
            };
            ev.payoffs[k].push(value);
        }
    }
    Ok(ev)
}

/// One record per session with a full trailing window and a next session (Python defaults: rule-based
/// regimes, trailing 20, estimator "total" when the bars have open, high and low, else "close"). `regimes`
/// maps a day to a regime name or a RegimeCall; the regime of a record is the one at the previous close.
pub fn fall_events<V: AsRegime>(
    bars: &[Bar],
    regimes: Option<&DayMap<V>>,
    trailing: usize,
    estimator: Option<Estimator>,
) -> Result<FallEvents, String> {
    match regimes {
        Some(map) => fall_events_impl(bars, &|d| map.get(d).and_then(|v| regime_static(v.regime_name())), trailing, estimator),
        None => {
            let rules = rule_regime_default(bars);
            fall_events_impl(bars, &|d| rules.get(d).copied(), trailing, estimator)
        }
    }
}

/// `fall_events(bars)` with the rule-based regimes and the default window.
pub fn fall_events_default(bars: &[Bar]) -> Result<FallEvents, String> {
    fall_events::<&str>(bars, None, 20, None)
}

// ------------------------------------------------------------------------------------------------
// Event study
// ------------------------------------------------------------------------------------------------

/// `describe(values)`: {"count": 0} or count, mean and the quantiles of the finite values.
pub fn describe(values: &[f64]) -> Value {
    let v: Vec<f64> = values.iter().copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return json!({"count": 0});
    }
    let mut m = Map::new();
    m.insert("count".into(), json!(v.len()));
    m.insert("mean".into(), fnum(np_mean(&v)));
    for (q, key) in QUANTILES.iter().zip(QKEYS) {
        m.insert(key.into(), fnum(np_quantile(&v, *q)));
    }
    Value::Object(m)
}

fn band_mask(ev: &FallEvents, label: &str) -> Vec<bool> {
    if label == NO_FALL {
        return ev.move_pct.iter().map(|m| *m > -BANDS[0].0).collect();
    }
    let (lo, hi) = BANDS[BAND_LABELS.iter().position(|l| *l == label).expect("unknown band")];
    ev.move_pct.iter().map(|m| -m >= lo && -m < hi).collect()
}

fn masked(v: &[f64], mask: &[bool]) -> Vec<f64> {
    v.iter().zip(mask).filter(|(_, m)| **m).map(|(x, _)| *x).collect()
}

/// {regime or "all": {band label or "no fall": {payoff: describe(...)}}}.
pub fn event_study(ev: &FallEvents) -> Value {
    let mut out = Map::new();
    for regime in std::iter::once(ALL).chain(REGIMES) {
        let smask = ev.regime_mask(regime);
        let mut cells = Map::new();
        for label in BAND_LABELS.iter().copied().chain(std::iter::once(NO_FALL)) {
            let mask: Vec<bool> = smask.iter().zip(band_mask(ev, label)).map(|(a, b)| *a && b).collect();
            let mut cell = Map::new();
            for (name, values) in PAYOFFS.iter().zip(&ev.payoffs) {
                cell.insert((*name).into(), describe(&masked(values, &mask)));
            }
            cells.insert(label.into(), Value::Object(cell));
        }
        out.insert(regime.into(), Value::Object(cells));
    }
    Value::Object(out)
}

// ------------------------------------------------------------------------------------------------
// Quantile regression
// ------------------------------------------------------------------------------------------------

/// payoff = location(move) + scale(move) * z, with location and scale linear in the fall size and the rise
/// size (percent) and z drawn from the standardized residuals.
#[derive(Clone, Debug, PartialEq)]
pub struct LocationScale {
    /// intercept, per percent of fall, per percent of rise
    pub loc: [f64; 3],
    pub scale: [f64; 3],
    /// standardized residual quantiles at QUANTILES
    pub z: [f64; 5],
    pub n: i64,
    pub falls: i64,
    /// robust standard error of the per-percent-of-fall location term
    pub se_fall: f64,
    pub log: bool,
    pub scale_floor: f64,
}

/// Quantiles keyed q10..q90 (in that order; a band cell may lack some).
pub type QMap = IndexMap<String, f64>;

fn regressors(move_pct: f64) -> [f64; 3] {
    [1.0, py_max(-move_pct, 0.0), py_max(move_pct, 0.0)]
}

impl LocationScale {
    pub fn fall_slope(&self) -> f64 {
        self.loc[1]
    }

    pub fn quantiles(&self, move_pct: f64) -> QMap {
        let x = regressors(move_pct);
        let loc = dot_small(&self.loc, &x);
        let sc = py_max(dot_small(&self.scale, &x), self.scale_floor);
        let mut out = QMap::with_capacity(5);
        for (key, z) in QKEYS.iter().zip(self.z) {
            let value = loc + sc * z;
            out.insert((*key).into(), if self.log { value.exp() } else { value });
        }
        out
    }

    pub fn to_dict(&self) -> Value {
        json!({"loc": self.loc.map(fnum), "scale": self.scale.map(fnum), "z": self.z.map(fnum), "n": self.n,
               "falls": self.falls, "se_fall": fnum(self.se_fall), "log": self.log, "scale_floor": fnum(self.scale_floor)})
    }

    pub fn from_dict(raw: &Value) -> Result<LocationScale, String> {
        let arr = |name: &str| -> Result<Vec<f64>, String> {
            raw.get(name)
                .and_then(|v| v.as_array())
                .map(|a| a.iter().map(|x| x.as_f64().unwrap_or(f64::NAN)).collect())
                .ok_or_else(|| format!("{name} missing"))
        };
        let three = |v: Vec<f64>| -> Result<[f64; 3], String> { v.try_into().map_err(|_| "three terms expected".to_string()) };
        let z: [f64; 5] = arr("z")?.try_into().map_err(|_| "five quantiles expected".to_string())?;
        Ok(LocationScale {
            loc: three(arr("loc")?)?,
            scale: three(arr("scale")?)?,
            z,
            n: raw.i("n").ok_or("n missing")?,
            falls: raw.i("falls").ok_or("falls missing")?,
            se_fall: raw.f("se_fall").unwrap_or(f64::NAN),
            log: raw.b("log").unwrap_or(false),
            scale_floor: raw.f("scale_floor").unwrap_or(1e-6),
        })
    }
}

/// Fit a location-scale regression of `values` on the fall and rise sizes (Python defaults: min_points 40,
/// min_falls 8); None when there are too few points or falls.
pub fn fit_location_scale(move_pct: &[f64], values: &[f64], log: bool, min_points: usize, min_falls: usize) -> Option<LocationScale> {
    let mut xs = Vec::with_capacity(move_pct.len());
    let mut ys = Vec::with_capacity(move_pct.len());
    let mut falls = 0usize;
    for (&x, &y0) in move_pct.iter().zip(values) {
        let y = if log {
            if y0 > 0.0 {
                y0.ln()
            } else {
                f64::NAN
            }
        } else {
            y0
        };
        if x.is_finite() && y.is_finite() {
            xs.push(x);
            ys.push(y);
            if x <= -BANDS[0].0 {
                falls += 1;
            }
        }
    }
    if xs.len() < min_points || falls < min_falls {
        return None;
    }
    let n = xs.len();
    const K: usize = 3;
    let mut design = Vec::with_capacity(n * K);
    for &x in &xs {
        design.extend_from_slice(&[1.0, np_maximum(-x, 0.0), np_maximum(x, 0.0)]);
    }
    let beta = lstsq(&design, n, K, &ys, None);
    let resid: Vec<f64> = (0..n).map(|i| ys[i] - dot_small(&design[i * K..(i + 1) * K], &beta)).collect();
    let abs_resid: Vec<f64> = resid.iter().map(|r| r.abs()).collect();
    let width = lstsq(&design, n, K, &abs_resid, None);
    let floor = py_max(0.1 * np_mean(&abs_resid), 1e-9);
    let z: Vec<f64> = (0..n).map(|i| resid[i] / np_maximum(dot_small(&design[i * K..(i + 1) * K], &width), floor)).collect();
    let mut zq = [0.0; 5];
    for (slot, q) in zq.iter_mut().zip(QUANTILES) {
        *slot = np_quantile(&z, q);
    }
    // Heteroscedasticity-robust (HC1) standard error of the fall term.
    let mut xt = vec![0.0; K * n];
    let mut weighted = vec![0.0; n * K];
    for i in 0..n {
        let r2 = resid[i] * resid[i];
        for j in 0..K {
            xt[j * n + i] = design[i * K + j];
            weighted[j * n + i] = design[i * K + j] * r2;
        }
    }
    let xtx_inv = pinv(&matmul(&xt, K, n, &design, K), K);
    let meat = matmul(&weighted, K, n, &design, K);
    let cov = matmul(&matmul(&xtx_inv, K, K, &meat, K), K, K, &xtx_inv, K);
    let c11 = cov[K + 1] * n as f64 / (n.saturating_sub(K).max(1)) as f64;
    let se = py_max(c11, 0.0).sqrt();
    Some(LocationScale {
        loc: [beta[0], beta[1], beta[2]],
        scale: [width[0], width[1], width[2]],
        z: zq,
        n: n as i64,
        falls: falls as i64,
        se_fall: se,
        log,
        scale_floor: floor,
    })
}

/// {regime or "all": {payoff: LocationScale}} for the cells with enough data.
pub type Regressions = IndexMap<String, IndexMap<String, LocationScale>>;

/// `fit_regressions(ev, min_points)` (Python default 40).
pub fn fit_regressions(ev: &FallEvents, min_points: usize) -> Regressions {
    let mut out = Regressions::new();
    for regime in std::iter::once(ALL).chain(REGIMES) {
        let mask = ev.regime_mask(regime);
        let moves = masked(&ev.move_pct, &mask);
        let mut fits = IndexMap::new();
        for (name, values) in PAYOFFS.iter().zip(&ev.payoffs) {
            if let Some(fit) = fit_location_scale(&moves, &masked(values, &mask), is_log_payoff(name), min_points, 8) {
                fits.insert((*name).to_string(), fit);
            }
        }
        out.insert(regime.to_string(), fits);
    }
    out
}

// ------------------------------------------------------------------------------------------------
// Lookup table
// ------------------------------------------------------------------------------------------------

/// How the evaluator and the exit manager read the table.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FallRules {
    /// median next-session VIX rise worth a warning (or a tighter SL)
    pub vix_warn_points: f64,
    /// volatility over the window this many times the level before the fall
    pub warn_multiple: f64,
    /// open-risk selling fails at or above this
    pub fail_multiple: f64,
    /// widen the evaluator's bootstrapped moves by the median multiple
    pub scale_paths: bool,
    /// exit manager: tighten the SL at or above this (next session)
    pub tighten_multiple: f64,
    /// exit manager: exit at or above this (next session)
    pub exit_multiple: f64,
    /// share of the SL distance kept when tightening
    pub keep: f64,
}

impl Default for FallRules {
    fn default() -> Self {
        FallRules {
            vix_warn_points: 1.0,
            warn_multiple: 1.25,
            fail_multiple: 1.6,
            scale_paths: true,
            tighten_multiple: 1.25,
            exit_multiple: 1.8,
            keep: 0.5,
        }
    }
}

/// Medians for sessions that did not fall.
#[derive(Clone, Debug, PartialEq)]
pub struct NoFall {
    pub vix_change: f64,
    /// Sessions 1..5.
    pub vol_multiple: [f64; 5],
    pub count: i64,
}

impl NoFall {
    pub fn to_json(&self) -> Value {
        let mut vm = Map::new();
        for (i, k) in EXPIRIES.iter().enumerate() {
            vm.insert(k.to_string(), fnum(self.vol_multiple[i]));
        }
        json!({"vix_change": fnum(self.vix_change), "vol_multiple": vm, "count": self.count})
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FallResponse {
    pub move_pct: f64,
    pub band: Option<&'static str>,
    pub regime: &'static str,
    /// "band", "regression" or "none" (not a fall)
    pub source: &'static str,
    /// falls behind the numbers (band cell or regression)
    pub count: i64,
    pub vix_change: QMap,
    /// {sessions: {q10..q90}}
    pub vol_multiple: Vec<(usize, QMap)>,
    pub no_fall: NoFall,
}

fn qmap_json(q: &QMap) -> Value {
    Value::Object(q.iter().map(|(k, v)| (k.clone(), fnum(*v))).collect())
}

impl FallResponse {
    pub fn is_fall(&self) -> bool {
        self.band.is_some()
    }

    pub fn vix_median(&self) -> f64 {
        self.vix_change.get("q50").copied().unwrap_or(f64::NAN)
    }

    pub fn vol_median(&self, sessions: i64) -> f64 {
        let k = sessions.clamp(EXPIRIES[0] as i64, EXPIRIES[4] as i64) as usize;
        self.vol_multiple
            .iter()
            .find(|(s, _)| *s == k)
            .and_then(|(_, q)| q.get("q50").copied())
            .unwrap_or(f64::NAN)
    }

    pub fn summary(&self) -> Value {
        let mut vm = Map::new();
        for (k, q) in &self.vol_multiple {
            vm.insert(k.to_string(), qmap_json(q));
        }
        json!({"move_pct": fnum(self.move_pct), "band": self.band, "regime": self.regime, "source": self.source,
               "count": self.count, "vix_change": qmap_json(&self.vix_change), "vol_multiple": vm,
               "no_fall": self.no_fall.to_json()})
    }

    /// One line (Python default sessions 1).
    pub fn text(&self, sessions: i64) -> String {
        if !self.is_fall() {
            return format!("move {}% is not a fall", fmt_f(self.move_pct, 2, true, false));
        }
        let k = sessions.clamp(1, EXPIRIES[4] as i64);
        format!(
            "after a fall of {}% ({}, {}, {}, {} falls): volatility over the next {} session{} x{} the level before it, VIX {} next session",
            fmt_f(-self.move_pct, 1, false, false),
            self.band.unwrap_or(""),
            self.regime,
            self.source,
            self.count,
            k,
            if k > 1 { "s" } else { "" },
            fmt_f(self.vol_median(k), 2, false, false),
            fmt_f(self.vix_median(), 1, true, false),
        )
    }
}

/// Event-study cells and regressions, read with `lookup(move_pct, regime)`.
#[derive(Clone, Debug, PartialEq)]
pub struct FallResponseTable {
    pub study: Value,
    pub regressions: Regressions,
    pub meta: Value,
    pub min_count: i64,
}

impl FallResponseTable {
    /// Python defaults: min_count 15, no extra meta.
    pub fn from_events(ev: &FallEvents, min_count: i64, meta: Option<&Value>) -> FallResponseTable {
        let mut info = Map::new();
        info.insert("sessions".into(), json!(ev.len()));
        info.insert("falls".into(), json!(ev.fall_count()));
        info.insert("first".into(), json!(ev.days.first()));
        info.insert("last".into(), json!(ev.days.last()));
        if let Some(Value::Object(m)) = meta {
            for (k, v) in m {
                info.insert(k.clone(), v.clone());
            }
        }
        FallResponseTable { study: event_study(ev), regressions: fit_regressions(ev, 40), meta: Value::Object(info), min_count }
    }

    /// Python defaults: regimes None (rule-based), min_count 15, trailing 20.
    pub fn from_bars<V: AsRegime>(bars: &[Bar], regimes: Option<&DayMap<V>>, min_count: i64, trailing: usize) -> Result<FallResponseTable, String> {
        let ev = fall_events(bars, regimes, trailing, None)?;
        let meta = json!({"regimes": if regimes.is_some() { "given" } else { "rules" }});
        Ok(Self::from_events(&ev, min_count, Some(&meta)))
    }

    /// `FallResponseTable.from_bars(bars)`.
    pub fn from_bars_default(bars: &[Bar]) -> Result<FallResponseTable, String> {
        Self::from_bars::<&str>(bars, None, 15, 20)
    }

    fn cell(&self, regime: &str, label: &str) -> Option<&Value> {
        self.study.get(regime).and_then(|r| r.get(label))
    }

    fn no_fall(&self, regime: &str) -> NoFall {
        let cell = self.cell(regime, NO_FALL);
        let q50 = |name: &str| cell.and_then(|c| c.get(name)).and_then(|d| d.get("q50")).map(|v| v.as_f64().unwrap_or(f64::NAN)).unwrap_or(f64::NAN);
        let mut vm = [f64::NAN; 5];
        for k in EXPIRIES {
            vm[k - 1] = q50(vol_name(k));
        }
        NoFall {
            vix_change: q50("vix_change"),
            vol_multiple: vm,
            count: cell.and_then(|c| c.get("vix_change")).and_then(|d| d.i("count")).unwrap_or(0),
        }
    }

    fn pick(d: Option<&Value>) -> QMap {
        let mut out = QMap::new();
        if let Some(d) = d {
            for key in QKEYS {
                if let Some(v) = d.get(key) {
                    out.insert(key.to_string(), v.as_f64().unwrap_or(f64::NAN));
                }
            }
        }
        out
    }

    fn from_band(&self, regime: &str, band: &str) -> Option<(i64, QMap, Vec<(usize, QMap)>)> {
        let cell = self.cell(regime, band)?;
        if !dcore::pyjson::truthy(cell) {
            return None;
        }
        let count = cell.get("vix_change").and_then(|d| d.i("count")).unwrap_or(0);
        if count < self.min_count {
            return None;
        }
        Some((count, Self::pick(cell.get("vix_change")), EXPIRIES.iter().map(|&k| (k, Self::pick(cell.get(vol_name(k))))).collect()))
    }

    fn from_regression(&self, regime: &str, move_pct: f64) -> Option<(i64, QMap, Vec<(usize, QMap)>)> {
        let fits = self.regressions.get(regime)?;
        if PAYOFFS.iter().any(|p| !fits.contains_key(*p)) {
            return None;
        }
        Some((
            fits["vix_change"].falls,
            fits["vix_change"].quantiles(move_pct),
            EXPIRIES.iter().map(|&k| (k, fits[vol_name(k)].quantiles(move_pct))).collect(),
        ))
    }

    /// What the evaluator and the exit manager read: a band cell with enough falls comes first, then the
    /// regime's regression, then the pooled band and the pooled regression.
    pub fn lookup(&self, move_pct: f64, regime: Option<&str>) -> FallResponse {
        let band = band_of(move_pct);
        let regime = regime.and_then(regime_static);
        let mut tried: Vec<&'static str> = regime.into_iter().collect();
        tried.push(ALL);
        let Some(band) = band else {
            let r = regime.unwrap_or(ALL);
            return FallResponse {
                move_pct,
                band: None,
                regime: r,
                source: "none",
                count: 0,
                vix_change: QMap::new(),
                vol_multiple: vec![],
                no_fall: self.no_fall(r),
            };
        };
        for sc in tried {
            for source in ["band", "regression"] {
                let hit = if source == "band" { self.from_band(sc, band) } else { self.from_regression(sc, move_pct) };
                if let Some((count, vix_q, vol_q)) = hit {
                    return FallResponse {
                        move_pct,
                        band: Some(band),
                        regime: sc,
                        source,
                        count,
                        vix_change: vix_q,
                        vol_multiple: vol_q,
                        no_fall: self.no_fall(sc),
                    };
                }
            }
        }
        FallResponse {
            move_pct,
            band: Some(band),
            regime: ALL,
            source: "none",
            count: 0,
            vix_change: QMap::new(),
            vol_multiple: vec![],
            no_fall: self.no_fall(ALL),
        }
    }

    /// Per regime and payoff: the location change per percent of fall (log scale for multiples).
    pub fn slopes(&self) -> Value {
        let mut out = Map::new();
        for (sc, fits) in &self.regressions {
            let mut m = Map::new();
            for (name, f) in fits {
                m.insert(name.clone(), json!({"per_pct_fall": fnum(f.fall_slope()), "se": fnum(f.se_fall), "falls": f.falls}));
            }
            out.insert(sc.clone(), Value::Object(m));
        }
        Value::Object(out)
    }

    pub fn to_dict(&self) -> Value {
        let mut regs = Map::new();
        for (sc, fits) in &self.regressions {
            regs.insert(sc.clone(), Value::Object(fits.iter().map(|(n, f)| (n.clone(), f.to_dict())).collect()));
        }
        json!({"kind": "fall_response", "version": 1, "min_count": self.min_count, "meta": self.meta,
               "study": self.study, "regressions": regs})
    }

    pub fn from_dict(raw: &Value) -> Result<FallResponseTable, String> {
        if raw.s("kind") != Some("fall_response") {
            return Err("not a fall-response table".into());
        }
        let mut regs = Regressions::new();
        if let Some(Value::Object(m)) = raw.get("regressions") {
            for (sc, fits) in m {
                let mut out = IndexMap::new();
                if let Value::Object(fm) = fits {
                    for (name, f) in fm {
                        out.insert(name.clone(), LocationScale::from_dict(f)?);
                    }
                }
                regs.insert(sc.clone(), out);
            }
        }
        let meta = match raw.get("meta") {
            Some(Value::Object(m)) => Value::Object(m.clone()),
            _ => Value::Object(Map::new()),
        };
        Ok(FallResponseTable { study: raw.get("study").cloned().ok_or("study missing")?, regressions: regs, meta, min_count: raw.i_or("min_count", 15) })
    }

    /// Write as JSON (indent 1). Non-finite numbers are written as null (Python writes NaN).
    pub fn save(&self, path: &std::path::Path) -> std::io::Result<()> {
        std::fs::write(path, py_dumps(&self.to_dict(), Some(1)))
    }

    pub fn load(path: &std::path::Path) -> Result<FallResponseTable, String> {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        // Python's json reads NaN literals; map them to null for serde.
        let text = text.replace("NaN", "null");
        let raw: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        Self::from_dict(&raw)
    }
}

static TRAINED: OnceCell<Option<Arc<FallResponseTable>>> = OnceCell::new();

/// The table trained on the real Nifty history (trained/fall.json), for real stored bars only.
pub fn trained_fall_table(bars: &[Bar]) -> Option<Arc<FallResponseTable>> {
    if !is_real_history(bars) {
        return None;
    }
    TRAINED
        .get_or_init(|| {
            dcore::trained::load_model_json("fall")
                .and_then(|raw| raw.get("table").and_then(|t| FallResponseTable::from_dict(t).ok()))
                .map(Arc::new)
        })
        .clone()
}

type TableKey = (usize, String, String, u64);
static CACHE: Lazy<Mutex<HashMap<TableKey, Arc<FallResponseTable>>>> = Lazy::new(|| Mutex::new(HashMap::new()));

/// A table from the rule-based regimes of these bars, cached on their length, first and last day and last
/// close (desk use; Python default min_bars 250).
pub fn fall_table_cached(bars: &[Bar], min_bars: usize) -> Option<Arc<FallResponseTable>> {
    if bars.is_empty() || bars.len() < min_bars {
        return None;
    }
    let key = (
        bars.len(),
        day10(&bars[0].day).to_string(),
        day10(&bars[bars.len() - 1].day).to_string(),
        py_round(bars[bars.len() - 1].close, 4).to_bits(),
    );
    if let Some(hit) = CACHE.lock().get(&key) {
        return Some(hit.clone());
    }
    if let Some(trained) = trained_fall_table(bars) {
        CACHE.lock().insert(key, trained.clone());
        return Some(trained);
    }
    let table = Arc::new(FallResponseTable::from_bars_default(bars).ok()?);
    let mut cache = CACHE.lock();
    if cache.len() > 8 {
        cache.clear();
    }
    cache.insert(key, table.clone());
    Some(table)
}

/// Percent move of `spot` from the last close before `today` (an ISO day).
pub fn session_move_pct(bars: &[Bar], spot: f64, today: &str) -> f64 {
    let day = day10(today);
    let prev = bars.iter().filter(|b| day10(&b.day) < day).last();
    let Some(prev) = prev else { return f64::NAN };
    if spot == 0.0 || !spot.is_finite() {
        return f64::NAN;
    }
    let close = prev.close;
    if close > 0.0 {
        (spot / close - 1.0) * 100.0
    } else {
        f64::NAN
    }
}

// ------------------------------------------------------------------------------------------------
// Stability across periods ("done when")
// ------------------------------------------------------------------------------------------------

/// Options of `stability_report` (Python defaults).
#[derive(Clone, Debug)]
pub struct StabilityOptions<'a> {
    pub periods: usize,
    pub payoffs: &'a [&'a str],
    pub rel_tol: f64,
    pub se_mult: f64,
    pub min_falls: i64,
    pub trailing: usize,
}

impl Default for StabilityOptions<'_> {
    fn default() -> Self {
        StabilityOptions { periods: 3, payoffs: &KEY_PAYOFFS, rel_tol: 0.5, se_mult: 2.0, min_falls: 20, trailing: 20 }
    }
}

fn copysign1(x: f64) -> f64 {
    1.0f64.copysign(x)
}

/// The study on `periods` consecutive stretches of the history. For each payoff the fall effect is the
/// regression's location change per percent of fall; it is stable when the pooled effect is clear (more than
/// two standard errors from zero) and every period's effect has the same sign and lies within `rel_tol` of
/// the pooled one (or within `se_mult` of its own standard errors). Every period needs `min_falls` falls.
pub fn stability_report<V: AsRegime>(bars: &[Bar], regimes: Option<&DayMap<V>>, opts: &StabilityOptions) -> Result<Value, String> {
    let ev = fall_events(bars, regimes, opts.trailing, None)?;
    let pooled_all = fit_regressions(&ev, 40);
    let pooled = &pooled_all[ALL];
    let n = ev.len();
    // np.array_split: the first n % periods parts get one more.
    let (base, extra) = (n / opts.periods, n % opts.periods);
    let mut parts = vec![];
    let mut effects_by_part: Vec<Vec<Option<(f64, f64)>>> = vec![];
    let mut by_regime_by_part: Vec<Vec<Vec<Option<f64>>>> = vec![];
    let mut falls_by_part = vec![];
    let mut start = 0;
    for p in 0..opts.periods {
        let len = base + usize::from(p < extra);
        let sub = ev.slice(start, start + len);
        start += len;
        let fits = fit_regressions(&sub, 40);
        let study = event_study(&sub);
        let all_fits = &fits[ALL];
        let effects: Vec<Option<(f64, f64)>> = opts.payoffs.iter().map(|name| all_fits.get(*name).map(|f| (f.fall_slope(), f.se_fall))).collect();
        let by_regime: Vec<Vec<Option<f64>>> = REGIMES
            .iter()
            .map(|sc| opts.payoffs.iter().map(|name| fits.get(*sc).and_then(|m| m.get(*name)).map(|f| f.fall_slope())).collect())
            .collect();
        let falls = sub.fall_count() as i64;
        let mut eff = Map::new();
        let mut band = Map::new();
        let mut nofall = Map::new();
        for (name, e) in opts.payoffs.iter().zip(&effects) {
            eff.insert((*name).into(), match e {
                Some((b, se)) => json!({"per_pct_fall": fnum(*b), "se": fnum(*se)}),
                None => Value::Null,
            });
            band.insert((*name).into(), study[ALL][BAND_LABELS[1]][*name].get("q50").cloned().unwrap_or(Value::Null));
            nofall.insert((*name).into(), study[ALL][NO_FALL][*name].get("q50").cloned().unwrap_or(Value::Null));
        }
        let mut regs = Map::new();
        for (sc, vals) in REGIMES.iter().zip(&by_regime) {
            regs.insert((*sc).into(), Value::Object(opts.payoffs.iter().zip(vals).map(|(n, v)| ((*n).to_string(), onum(*v))).collect()));
        }
        parts.push(json!({"period": p + 1, "first": sub.days.first(), "last": sub.days.last(), "sessions": sub.len(),
                          "falls": falls, "effects": eff, "band_1_2": band, "no_fall": nofall, "by_regime": regs}));
        effects_by_part.push(effects);
        by_regime_by_part.push(by_regime);
        falls_by_part.push(falls);
    }
    let mut reasons: Vec<String> = vec![];
    let mut checks = Map::new();
    for (p, falls) in falls_by_part.iter().enumerate() {
        if *falls < opts.min_falls {
            reasons.push(format!("period {} has only {} falls (need {})", p + 1, falls, opts.min_falls));
        }
    }
    for (j, name) in opts.payoffs.iter().enumerate() {
        let Some(fit) = pooled.get(*name) else {
            reasons.push(format!("{name}: too few falls for a pooled fit"));
            checks.insert((*name).into(), json!({"stable": false}));
            continue;
        };
        let (b, se) = (fit.fall_slope(), fit.se_fall);
        let clear = b.abs() > 2.0 * se;
        let per: Vec<Option<(f64, f64)>> = effects_by_part.iter().map(|e| e[j]).collect();
        let same_sign = per.iter().all(|e| matches!(e, Some((x, _)) if copysign1(*x) == copysign1(b)));
        let close = per.iter().all(|e| matches!(e, Some((x, s)) if (x - b).abs() <= py_max(opts.rel_tol * b.abs(), opts.se_mult * s)));
        let ok = clear && same_sign && close;
        checks.insert((*name).into(), json!({"pooled": fnum(b), "pooled_se": fnum(se), "clear": clear, "same_sign": same_sign,
                                            "close": close, "periods": per.iter().map(|e| onum(e.map(|x| x.0))).collect::<Vec<_>>(),
                                            "stable": ok}));
        if !clear {
            reasons.push(format!("{name}: no clear fall effect ({} per % of fall, se {})", fmt_f(b, 3, true, false), fmt_f(se, 3, false, false)));
        } else if !same_sign {
            reasons.push(format!("{name}: the fall effect changes sign between periods"));
        } else if !close {
            reasons.push(format!("{name}: the fall effect differs by more than {} between periods", fmt_pct(opts.rel_tol, 0)));
        }
    }
    let mut regime_agree = Map::new();
    for (r, sc) in REGIMES.iter().enumerate() {
        let mut signs = vec![];
        for (j, name) in opts.payoffs.iter().enumerate() {
            let Some(b) = pooled.get(*name).map(|f| f.fall_slope()) else { continue };
            let vals: Vec<Option<f64>> = by_regime_by_part.iter().map(|part| part[r][j]).collect();
            if vals.iter().any(|v| v.is_none()) {
                continue;
            }
            signs.push(vals.iter().all(|v| copysign1(v.unwrap()) == copysign1(b)));
        }
        regime_agree.insert((*sc).into(), json!({"payoffs_checked": signs.len(), "same_sign": signs.iter().filter(|s| **s).count()}));
    }
    Ok(json!({"sessions": n, "falls": ev.fall_count(), "periods": parts, "payoffs": checks, "by_regime": regime_agree,
              "stable": reasons.is_empty(), "reasons": reasons}))
}

/// Join two daily histories: the second is rescaled to start at the first's last close and placed on the
/// trading days that follow.
pub fn concatenate_bars(first: &[Bar], second: &[Bar], holidays: &Holidays) -> Vec<Bar> {
    if first.is_empty() {
        return second.to_vec();
    }
    let scale = first[first.len() - 1].close / second[0].open;
    let mut day = NaiveDate::parse_from_str(day10(&first[first.len() - 1].day), "%Y-%m-%d").expect("bad day");
    let mut out = first.to_vec();
    for b in second {
        day += Duration::days(1);
        while !is_operating_day(day, holidays) {
            day += Duration::days(1);
        }
        let mut nb = b.clone();
        nb.day = day.format("%Y-%m-%d").to_string();
        nb.open = b.open * scale;
        nb.high = b.high * scale;
        nb.low = b.low * scale;
        nb.close = b.close * scale;
        out.push(nb);
    }
    out
}
