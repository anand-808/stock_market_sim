//! Step 6: volatility forecast and the IV vs vol gap (volatility.py).
//!
//! * Realized volatility estimators from daily bars: close-to-close, Parkinson and Garman-Klass.
//! * Forecasters with one interface (fit on bars, forecast the next day or the average to an expiry, all
//!   annualized over trading days): baseline (recent realized volatility), HAR-RV regression, GJR-GARCH
//!   (maximum likelihood with scipy's Nelder-Mead, ported).
//! * `walk_forward_validation`, `variance_risk_premium`, `forecast_report`, `rule_regime`,
//!   `synthetic_daily_bars`.

use crate::util::{dot_small, lstsq, Bar, DayMap};
use chrono::{Duration, NaiveDate};
use dcore::clock::{date_iso, is_operating_day, Holidays};
use dcore::num::{np_maximum, np_mean, np_nanmean, np_std, np_sum, np_var, py_max, py_round0};
use dcore::pyjson::{fnum, Get};
use dcore::pyrand::PyRandom;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::Arc;

pub const TRADING_DAYS_PER_YEAR: f64 = 252.0;
/// `math.log(2.0)`.
pub const LN2: f64 = std::f64::consts::LN_2;

// ------------------------------------------------------------------------------------------------
// Realized estimators (daily variance, not annualized, unless stated)
// ------------------------------------------------------------------------------------------------

/// Daily variance estimator.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Estimator {
    /// Squared close-to-close return.
    Close,
    Parkinson,
    /// Garman-Klass.
    Multi,
    /// Overnight gap squared plus the Garman-Klass intraday variance.
    Total,
}

impl Estimator {
    pub fn parse(name: &str) -> Result<Estimator, String> {
        match name {
            "close" => Ok(Estimator::Close),
            "parkinson" => Ok(Estimator::Parkinson),
            "multi" => Ok(Estimator::Multi),
            "total" => Ok(Estimator::Total),
            other => Err(format!("unknown estimator {other:?}")),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Estimator::Close => "close",
            Estimator::Parkinson => "parkinson",
            Estimator::Multi => "multi",
            Estimator::Total => "total",
        }
    }
}

/// `np.diff(np.log(closes))`.
pub fn log_returns(bars: &[Bar]) -> Vec<f64> {
    let mut out = Vec::with_capacity(bars.len().saturating_sub(1));
    let mut prev = f64::NAN;
    for (i, b) in bars.iter().enumerate() {
        let l = b.close.ln();
        if i > 0 {
            out.push(l - prev);
        }
        prev = l;
    }
    out
}

/// Parkinson estimator of one day's variance from high and low.
pub fn parkinson_variance(bar: &Bar) -> f64 {
    let hl = (bar.high / bar.low).ln();
    hl * hl / (4.0 * LN2)
}

/// Garman-Klass estimator of one day's variance from open, high, low and close.
pub fn garman_klass_variance(bar: &Bar) -> f64 {
    let hl = (bar.high / bar.low).ln();
    let co = (bar.close / bar.open).ln();
    py_max(0.5 * hl * hl - (2.0 * LN2 - 1.0) * co * co, 0.0)
}

/// Per-day variance for an estimator (index 0 of "close" is NaN, the gap of "total" on day 0 is zero).
pub fn daily_variances(bars: &[Bar], estimator: Estimator) -> Vec<f64> {
    match estimator {
        Estimator::Close => {
            let r = log_returns(bars);
            let mut out = Vec::with_capacity(bars.len());
            out.push(f64::NAN);
            out.extend(r.iter().map(|x| x * x));
            out
        }
        Estimator::Total => {
            let mut out = Vec::with_capacity(bars.len());
            for (i, b) in bars.iter().enumerate() {
                let gap = if i == 0 {
                    0.0
                } else {
                    let g = (b.open / bars[i - 1].close).ln();
                    g * g
                };
                out.push(garman_klass_variance(b) + gap);
            }
            out
        }
        Estimator::Parkinson => bars.iter().map(parkinson_variance).collect(),
        Estimator::Multi => bars.iter().map(garman_klass_variance).collect(),
    }
}

fn tail<T>(v: &[T], n: usize) -> &[T] {
    &v[v.len().saturating_sub(n)..]
}

/// Annualized realized volatility over the last `window` days (defaults 20, "close").
pub fn realized(bars: &[Bar], window: usize, estimator: Estimator) -> f64 {
    if estimator == Estimator::Close {
        let all = log_returns(tail(bars, window + 1));
        let r = tail(&all, window);
        if r.len() < 2 {
            return f64::NAN;
        }
        let sq: Vec<f64> = r.iter().map(|x| x * x).collect();
        return (np_mean(&sq) * TRADING_DAYS_PER_YEAR).sqrt();
    }
    let v = daily_variances(tail(bars, window), estimator);
    (np_nanmean(&v) * TRADING_DAYS_PER_YEAR).sqrt()
}

pub fn annualize(daily_variance: f64) -> f64 {
    (py_max(daily_variance, 0.0) * TRADING_DAYS_PER_YEAR).sqrt()
}

// ------------------------------------------------------------------------------------------------
// Forecasters
// ------------------------------------------------------------------------------------------------

/// Forecast equals recent realized volatility (close-to-close over `window` days, default 20).
#[derive(Clone, Debug, PartialEq)]
pub struct BaselineForecaster {
    pub window: usize,
    pub level: f64,
}

impl Default for BaselineForecaster {
    fn default() -> Self {
        BaselineForecaster::new(20)
    }
}

impl BaselineForecaster {
    pub const NAME: &'static str = "baseline";

    pub fn new(window: usize) -> Self {
        BaselineForecaster { window, level: f64::NAN }
    }

    pub fn fit(mut self, bars: &[Bar]) -> Self {
        // log_returns(bars)[-window:] only needs the last window + 1 closes.
        let all = log_returns(tail(bars, self.window + 1));
        let r = tail(&all, self.window);
        self.level = if r.is_empty() {
            f64::NAN
        } else {
            let sq: Vec<f64> = r.iter().map(|x| x * x).collect();
            np_mean(&sq)
        };
        self
    }

    pub fn daily_path(&self, days: usize) -> Vec<f64> {
        vec![self.level; days]
    }

    pub fn forecast(&self, days: usize) -> f64 {
        annualize(np_mean(&self.daily_path(days.max(1))))
    }
}

/// Next-day variance regressed on the last day, week and month of realized variance (default estimator
/// "total"), fitted by least squares on the next day's squared close-to-close return.
#[derive(Clone, Debug, PartialEq)]
pub struct HARRVForecaster {
    pub estimator: Estimator,
    pub coef: Option<[f64; 4]>,
    pub history: Vec<f64>,
}

impl Default for HARRVForecaster {
    fn default() -> Self {
        HARRVForecaster::new(Estimator::Total)
    }
}

fn finite_filled(v: Vec<f64>) -> Vec<f64> {
    let fill = np_nanmean(&v);
    v.into_iter().map(|x| if x.is_finite() { x } else { fill }).collect()
}

impl HARRVForecaster {
    pub const NAME: &'static str = "har_rv";

    pub fn new(estimator: Estimator) -> Self {
        HARRVForecaster { estimator, coef: None, history: vec![] }
    }

    pub fn fit(mut self, bars: &[Bar]) -> Result<Self, String> {
        let v = finite_filled(daily_variances(bars, self.estimator));
        let actual = daily_variances(bars, Estimator::Close);
        let mut rows: Vec<f64> = vec![];
        let mut ys: Vec<f64> = vec![];
        let n = v.len();
        if n >= 2 {
            for t in 21..n - 1 {
                if !actual[t + 1].is_finite() {
                    continue;
                }
                rows.extend_from_slice(&[1.0, v[t], np_mean(&v[t - 4..t + 1]), np_mean(&v[t - 21..t + 1])]);
                ys.push(actual[t + 1]);
            }
        }
        if ys.len() < 10 {
            return Err("need at least about 35 days of bars".into());
        }
        let c = lstsq(&rows, ys.len(), 4, &ys, None);
        self.coef = Some([c[0], c[1], c[2], c[3]]);
        self.history = tail(&v, 22).to_vec();
        Ok(self)
    }

    pub fn daily_path(&self, days: usize) -> Vec<f64> {
        let coef = self.coef.expect("fit first");
        let mut hist = self.history.clone();
        let mut out = Vec::with_capacity(days);
        let m = np_mean(&hist);
        let floor = 0.05 * m;
        // forecasts are on the close-to-close scale; feed them back on the input scale
        let scale = m / py_max(dot_small(&[1.0, m, m, m], &coef), 1e-18);
        for _ in 0..days {
            let x = [1.0, hist[hist.len() - 1], np_mean(tail(&hist, 5)), np_mean(tail(&hist, 22))];
            let nxt = py_max(dot_small(&x, &coef), floor);
            out.push(nxt);
            hist.push(nxt * scale);
        }
        out
    }

    pub fn forecast(&self, days: usize) -> f64 {
        annualize(np_mean(&self.daily_path(days.max(1))))
    }

    /// Keep the fitted coefficients and take the last month of daily variances from `bars`.
    pub fn refilter(mut self, bars: &[Bar]) -> Result<Self, String> {
        if self.coef.is_none() {
            return Err("fit first".into());
        }
        let v = finite_filled(daily_variances(bars, self.estimator));
        self.history = tail(&v, 22).to_vec();
        Ok(self)
    }

    pub fn to_dict(&self) -> Value {
        json!({"estimator": self.estimator.name(),
               "coef": self.coef.map(|c| c.to_vec()).unwrap_or_default(),
               "coef_names": ["constant", "last day", "last week", "last month"]})
    }

    pub fn from_dict(raw: &Value) -> Result<Self, String> {
        let est = Estimator::parse(raw.s_or("estimator", "total"))?;
        let coef: Vec<f64> = raw
            .get("coef")
            .and_then(|c| c.as_array())
            .ok_or("coef missing")?
            .iter()
            .map(|x| x.as_f64().unwrap_or(f64::NAN))
            .collect();
        if coef.len() != 4 {
            return Err("coef must have four entries".into());
        }
        Ok(HARRVForecaster { estimator: est, coef: Some([coef[0], coef[1], coef[2], coef[3]]), history: vec![] })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AsymmetricParams {
    pub omega: f64,
    pub alpha: f64,
    pub lean: f64,
    pub beta: f64,
}

impl AsymmetricParams {
    pub fn persistence(&self) -> f64 {
        self.alpha + 0.5 * self.lean + self.beta
    }

    pub fn long_trade(&self) -> f64 {
        let p = self.persistence();
        if p < 1.0 {
            self.omega / (1.0 - p)
        } else {
            f64::NAN
        }
    }
}

/// Conditional daily variance for each day given the returns before it (length n + 1).
pub fn asymmetric_variance_path(returns: &[f64], params: &AsymmetricParams, start_vol: f64) -> Vec<f64> {
    let mut vol = Vec::with_capacity(returns.len() + 1);
    vol.push(start_vol);
    let mut v = start_vol;
    for &r in returns {
        let shock = params.alpha + if r < 0.0 { params.lean } else { 0.0 };
        v = params.omega + shock * r * r + params.beta * v;
        vol.push(v);
    }
    vol
}

fn last_variance(returns: &[f64], params: &AsymmetricParams, start_vol: f64) -> f64 {
    let mut v = start_vol;
    for &r in returns {
        let shock = params.alpha + if r < 0.0 { params.lean } else { 0.0 };
        v = params.omega + shock * r * r + params.beta * v;
    }
    v
}

/// GARCH where falls raise volatility more than rises, fitted by maximum likelihood; forecasts revert to the
/// long-run level at the fitted persistence.
#[derive(Clone, Debug, PartialEq)]
pub struct GJRGARCHForecaster {
    pub params: Option<AsymmetricParams>,
    pub next_vol: f64,
}

impl Default for GJRGARCHForecaster {
    fn default() -> Self {
        GJRGARCHForecaster { params: None, next_vol: f64::NAN }
    }
}

fn clamp60(x: f64) -> f64 {
    dcore::num::py_min(py_max(x, -60.0), 60.0)
}

impl GJRGARCHForecaster {
    pub const NAME: &'static str = "gjr_garch";

    pub fn new() -> Self {
        Self::default()
    }

    fn unpack(x: &[f64]) -> AsymmetricParams {
        let omega = clamp60(x[0]).exp();
        let sig = |v: f64| 1.0 / (1.0 + (-clamp60(v)).exp());
        let (a, g, b) = (sig(x[1]), sig(x[2]), sig(x[3]));
        // keep alpha + lean/2 + beta below one
        let scale = if a + 0.5 * g + b >= 0.999 { 0.999 / py_max(a + 0.5 * g + b, 1e-9) } else { 1.0 };
        AsymmetricParams { omega, alpha: a * scale, lean: g * scale, beta: b * scale }
    }

    fn demeaned_returns(bars: &[Bar]) -> Vec<f64> {
        let r = log_returns(bars);
        let m = np_mean(&r);
        r.into_iter().map(|x| x - m).collect()
    }

    pub fn fit(mut self, bars: &[Bar]) -> Result<Self, String> {
        let r = Self::demeaned_returns(bars);
        if r.len() < 60 {
            return Err("need at least 60 days of bars".into());
        }
        let start = np_var(&r, 0);
        let rr: Vec<f64> = r.iter().map(|x| x * x).collect();
        let mut terms = vec![0.0; r.len()];
        let mut nll = |x: &[f64]| -> f64 {
            let p = Self::unpack(x);
            let mut v = start;
            for (t, &ri) in r.iter().enumerate() {
                let vol = np_maximum(v, 1e-12);
                terms[t] = vol.ln() + rr[t] / vol;
                let shock = p.alpha + if ri < 0.0 { p.lean } else { 0.0 };
                v = p.omega + shock * ri * ri + p.beta * v;
            }
            0.5 * np_sum(&terms)
        };
        let x0 = [(start * 0.05).ln(), -2.5, -2.0, 2.0];
        let best = nelder_mead(&mut nll, &x0, 2000, 1e-4, 1e-6);
        let p = Self::unpack(&best);
        self.params = Some(p);
        self.next_vol = last_variance(&r, &p, start);
        Ok(self)
    }

    /// Bring the garch up to date with newer bars, keeping the fitted parameters.
    pub fn refilter(mut self, bars: &[Bar]) -> Result<Self, String> {
        let p = self.params.ok_or("fit first")?;
        let r = Self::demeaned_returns(bars);
        self.next_vol = last_variance(&r, &p, np_var(&r, 0));
        Ok(self)
    }

    pub fn to_dict(&self) -> Value {
        let p = self.params.expect("fit first");
        let pers = p.persistence();
        let half_life = if 0.0 < pers && pers < 1.0 { Some(0.5f64.ln() / pers.ln()) } else { None };
        let lt = p.long_trade();
        json!({"omega": p.omega, "alpha": p.alpha, "lean": p.lean, "beta": p.beta, "persistence": pers,
               "long_run_vol": if lt.is_finite() { fnum(annualize(lt)) } else { Value::Null },
               "half_life_sessions": half_life})
    }

    pub fn from_dict(raw: &Value) -> Result<Self, String> {
        let g = |k: &str| raw.f(k).ok_or_else(|| format!("{k} missing"));
        Ok(GJRGARCHForecaster {
            params: Some(AsymmetricParams { omega: g("omega")?, alpha: g("alpha")?, lean: g("lean")?, beta: g("beta")? }),
            next_vol: f64::NAN,
        })
    }

    pub fn daily_path(&self, days: usize) -> Vec<f64> {
        let p = self.params.expect("fit first");
        let lt = p.long_trade();
        let long_trade = if lt.is_finite() { lt } else { self.next_vol };
        let pers = p.persistence();
        (0..days).map(|k| long_trade + pers.powf(k as f64) * (self.next_vol - long_trade)).collect()
    }

    pub fn forecast(&self, days: usize) -> f64 {
        annualize(np_mean(&self.daily_path(days.max(1))))
    }
}

/// scipy's `minimize(fn, x0, method="Nelder-Mead", options={"maxiter", "xatol", "fatol"})` (no bounds,
/// adaptive off): returns the best point.
pub fn nelder_mead<F: FnMut(&[f64]) -> f64>(func: &mut F, x0: &[f64], maxiter: usize, xatol: f64, fatol: f64) -> Vec<f64> {
    let (rho, chi, psi, sigma) = (1.0, 2.0, 0.5, 0.5);
    let nonzdelt = 0.05;
    let zdelt = 0.00025;
    let n = x0.len();
    let mut sim: Vec<Vec<f64>> = Vec::with_capacity(n + 1);
    sim.push(x0.to_vec());
    for k in 0..n {
        let mut y = x0.to_vec();
        if y[k] != 0.0 {
            y[k] *= 1.0 + nonzdelt;
        } else {
            y[k] = zdelt;
        }
        sim.push(y);
    }
    let mut fsim: Vec<f64> = sim.iter().map(|s| func(s)).collect();
    let reorder = |sim: &mut Vec<Vec<f64>>, fsim: &mut Vec<f64>| {
        let ind = crate::util::argsort(fsim);
        let s2: Vec<Vec<f64>> = ind.iter().map(|&i| sim[i].clone()).collect();
        let f2: Vec<f64> = ind.iter().map(|&i| fsim[i]).collect();
        *sim = s2;
        *fsim = f2;
    };
    reorder(&mut sim, &mut fsim);
    let mut iterations = 1usize;
    let mut xbar = vec![0.0; n];
    let mut xr = vec![0.0; n];
    let mut xe = vec![0.0; n];
    let mut xc = vec![0.0; n];
    while iterations < maxiter {
        let mut maxx = f64::NEG_INFINITY;
        let mut nanx = false;
        for s in &sim[1..] {
            for j in 0..n {
                let d = (s[j] - sim[0][j]).abs();
                if d.is_nan() {
                    nanx = true;
                }
                if d > maxx {
                    maxx = d;
                }
            }
        }
        let mut maxf = f64::NEG_INFINITY;
        let mut nanf = false;
        for f in &fsim[1..] {
            let d = (fsim[0] - f).abs();
            if d.is_nan() {
                nanf = true;
            }
            if d > maxf {
                maxf = d;
            }
        }
        if !nanx && !nanf && maxx <= xatol && maxf <= fatol {
            break;
        }
        for j in 0..n {
            let mut s = 0.0;
            for row in &sim[..n] {
                s += row[j];
            }
            xbar[j] = s / n as f64;
        }
        let last = sim[n].clone();
        for j in 0..n {
            xr[j] = (1.0 + rho) * xbar[j] - rho * last[j];
        }
        let fxr = func(&xr);
        let mut doshrink = false;
        if fxr < fsim[0] {
            for j in 0..n {
                xe[j] = (1.0 + rho * chi) * xbar[j] - rho * chi * last[j];
            }
            let fxe = func(&xe);
            if fxe < fxr {
                sim[n].copy_from_slice(&xe);
                fsim[n] = fxe;
            } else {
                sim[n].copy_from_slice(&xr);
                fsim[n] = fxr;
            }
        } else if fxr < fsim[n - 1] {
            sim[n].copy_from_slice(&xr);
            fsim[n] = fxr;
        } else if fxr < fsim[n] {
            for j in 0..n {
                xc[j] = (1.0 + psi * rho) * xbar[j] - psi * rho * last[j];
            }
            let fxc = func(&xc);
            if fxc <= fxr {
                sim[n].copy_from_slice(&xc);
                fsim[n] = fxc;
            } else {
                doshrink = true;
            }
        } else {
            for j in 0..n {
                xc[j] = (1.0 - psi) * xbar[j] + psi * last[j];
            }
            let fxcc = func(&xc);
            if fxcc < fsim[n] {
                sim[n].copy_from_slice(&xc);
                fsim[n] = fxcc;
            } else {
                doshrink = true;
            }
        }
        if doshrink {
            for j in 1..=n {
                let s0 = sim[0].clone();
                for t in 0..n {
                    sim[j][t] = s0[t] + sigma * (sim[j][t] - s0[t]);
                }
                fsim[j] = func(&sim[j]);
            }
        }
        iterations += 1;
        reorder(&mut sim, &mut fsim);
    }
    sim[0].clone()
}

/// One of the forecasters (`FORECASTERS` in Python).
#[derive(Clone, Debug, PartialEq)]
pub enum Forecaster {
    Baseline(BaselineForecaster),
    HarRv(HARRVForecaster),
    GjrGarch(GJRGARCHForecaster),
}

/// Forecaster names in Python's `FORECASTERS` order.
pub const FORECASTERS: [&str; 3] = ["baseline", "har_rv", "gjr_garch"];

impl Forecaster {
    /// A fresh (unfitted) forecaster by name.
    pub fn by_name(name: &str) -> Result<Forecaster, String> {
        match name {
            "baseline" => Ok(Forecaster::Baseline(BaselineForecaster::default())),
            "har_rv" => Ok(Forecaster::HarRv(HARRVForecaster::default())),
            "gjr_garch" => Ok(Forecaster::GjrGarch(GJRGARCHForecaster::default())),
            other => Err(format!("unknown forecaster {other:?}")),
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Forecaster::Baseline(_) => BaselineForecaster::NAME,
            Forecaster::HarRv(_) => HARRVForecaster::NAME,
            Forecaster::GjrGarch(_) => GJRGARCHForecaster::NAME,
        }
    }

    pub fn fit(self, bars: &[Bar]) -> Result<Forecaster, String> {
        Ok(match self {
            Forecaster::Baseline(f) => Forecaster::Baseline(f.fit(bars)),
            Forecaster::HarRv(f) => Forecaster::HarRv(f.fit(bars)?),
            Forecaster::GjrGarch(f) => Forecaster::GjrGarch(f.fit(bars)?),
        })
    }

    pub fn daily_path(&self, days: usize) -> Vec<f64> {
        match self {
            Forecaster::Baseline(f) => f.daily_path(days),
            Forecaster::HarRv(f) => f.daily_path(days),
            Forecaster::GjrGarch(f) => f.daily_path(days),
        }
    }

    pub fn forecast(&self, days: usize) -> f64 {
        match self {
            Forecaster::Baseline(f) => f.forecast(days),
            Forecaster::HarRv(f) => f.forecast(days),
            Forecaster::GjrGarch(f) => f.forecast(days),
        }
    }

    pub fn as_garch(&self) -> Option<&GJRGARCHForecaster> {
        match self {
            Forecaster::GjrGarch(f) => Some(f),
            _ => None,
        }
    }
}

/// `daily_bars` sources that are real Nifty days.
pub const REAL_SOURCES: [&str; 4] = ["kite", "nse", "own", "broker"];

/// True for stored Nifty history (bars carry a real source), False for synthetic or test bars.
pub fn is_real_history(bars: &[Bar]) -> bool {
    match (bars.first(), bars.last()) {
        (Some(a), Some(b)) => REAL_SOURCES.contains(&a.source.as_str()) && REAL_SOURCES.contains(&b.source.as_str()),
        _ => false,
    }
}

/// The forecaster trained on the real Nifty history (trained/volatility.json), brought up to date with
/// `bars`; None when there is no trained file or `bars` is not real history.
pub fn trained_forecaster(name: &str, bars: &[Bar]) -> Option<Forecaster> {
    if !(name == "har_rv" || name == "gjr_garch") || bars.len() < 60 || !is_real_history(bars) {
        return None;
    }
    let raw = dcore::trained::load_model_json("volatility")?;
    let sub = raw.get(name)?;
    if name == "har_rv" {
        HARRVForecaster::from_dict(sub).ok()?.refilter(bars).ok().map(Forecaster::HarRv)
    } else {
        GJRGARCHForecaster::from_dict(sub).ok()?.refilter(bars).ok().map(Forecaster::GjrGarch)
    }
}

type FitKey = (String, usize, usize, String, u64);

static FIT_CACHE: Lazy<Mutex<HashMap<FitKey, Arc<Forecaster>>>> = Lazy::new(|| Mutex::new(HashMap::new()));

fn bars_key(bars: &[Bar]) -> (usize, usize, String, u64) {
    (
        crate::util::bars_fingerprint(bars) as usize,
        bars.len(),
        bars.last().map(|b| b.day.clone()).unwrap_or_default(),
        bars.last().map(|b| b.close.to_bits()).unwrap_or(0),
    )
}

/// Fitted forecaster for a history, reused while the same bars are passed again. On the real Nifty history
/// the trained parameters are used (rolled forward to the last bar) instead of a fresh fit.
pub fn fit_cached(name: &str, bars: &[Bar]) -> Result<Arc<Forecaster>, String> {
    let (p, n, d, c) = bars_key(bars);
    let key = (name.to_string(), p, n, d, c);
    if let Some(hit) = FIT_CACHE.lock().get(&key) {
        return Ok(hit.clone());
    }
    let model = match trained_forecaster(name, bars) {
        Some(m) => m,
        None => Forecaster::by_name(name)?.fit(bars)?,
    };
    let model = Arc::new(model);
    let mut cache = FIT_CACHE.lock();
    if cache.len() > 16 {
        cache.clear();
    }
    cache.insert(key, model.clone());
    Ok(model)
}

// ------------------------------------------------------------------------------------------------
// Walk-forward validation
// ------------------------------------------------------------------------------------------------

/// QLIKE in the form that ranks forecasts fairly against a noisy but unbiased actual.
fn qlike(actual: f64, forecast: f64) -> f64 {
    actual / forecast + forecast.ln()
}

#[derive(Clone, Debug, PartialEq)]
pub struct WalkForward {
    pub days: usize,
    pub qlike_model: f64,
    pub qlike_baseline: f64,
    pub mse_model: f64,
    pub mse_baseline: f64,
    pub beats_baseline: bool,
    pub improvement_pct: f64,
}

impl WalkForward {
    pub fn to_json(&self) -> Value {
        json!({"days": self.days, "qlike_model": fnum(self.qlike_model), "qlike_baseline": fnum(self.qlike_baseline),
               "mse_model": fnum(self.mse_model), "mse_baseline": fnum(self.mse_baseline),
               "beats_baseline": self.beats_baseline, "improvement_pct": fnum(self.improvement_pct)})
    }
}

/// Refit on data up to each day (every `refit_every` days), forecast the next day's variance, and score
/// against the baseline with QLIKE and mean squared error on variance (Python defaults: start 250,
/// refit_every 20, actual "close", baseline_window 20).
pub fn walk_forward_validation<M: Fn() -> Forecaster>(
    bars: &[Bar],
    make_forecaster: M,
    start: usize,
    refit_every: usize,
    actual: Estimator,
    baseline_window: usize,
) -> Result<WalkForward, String> {
    let actuals = daily_variances(bars, actual);
    let (mut model_scores, mut ref_scores, mut model_se, mut ref_se) = (vec![], vec![], vec![], vec![]);
    let mut model: Option<Forecaster> = None;
    for t in start..bars.len().saturating_sub(1) {
        let window = &bars[..t + 1];
        if model.is_none() || (t - start) % refit_every == 0 {
            model = Some(make_forecaster().fit(window)?);
        } else {
            match model.as_mut().unwrap() {
                Forecaster::GjrGarch(g) => {
                    // roll the garch forward without refitting
                    let r = log_returns(&window[window.len() - 2..])[0] - 0.0;
                    let p = g.params.unwrap();
                    g.next_vol = p.omega + (p.alpha + if r < 0.0 { p.lean } else { 0.0 }) * r * r + p.beta * g.next_vol;
                }
                Forecaster::HarRv(h) => {
                    let last = daily_variances(&window[window.len() - 2..], h.estimator)[1];
                    h.history.push(last);
                    let keep = h.history.len().saturating_sub(22);
                    h.history.drain(..keep);
                }
                Forecaster::Baseline(_) => {}
            }
        }
        let y = actuals[t + 1];
        if !(y.is_finite() && y >= 0.0) {
            continue;
        }
        let f_model = model.as_ref().unwrap().daily_path(1)[0];
        let f_ref = BaselineForecaster::new(baseline_window).fit(window).daily_path(1)[0];
        if f_model <= 0.0 || f_ref <= 0.0 {
            continue;
        }
        model_scores.push(qlike(y, f_model));
        ref_scores.push(qlike(y, f_ref));
        model_se.push((y - f_model) * (y - f_model));
        ref_se.push((y - f_ref) * (y - f_ref));
    }
    let n = model_scores.len();
    if n == 0 {
        return Err("not enough data after the start index".into());
    }
    let (q_model, q_ref) = (np_mean(&model_scores), np_mean(&ref_scores));
    Ok(WalkForward {
        days: n,
        qlike_model: q_model,
        qlike_baseline: q_ref,
        mse_model: np_mean(&model_se),
        mse_baseline: np_mean(&ref_se),
        beats_baseline: q_model < q_ref,
        improvement_pct: (q_ref - q_model) / q_ref.abs() * 100.0,
    })
}

// ------------------------------------------------------------------------------------------------
// IV vs forecast
// ------------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct UncertaintyGap {
    pub iv: f64,
    pub forecast: f64,
    /// IV minus forecast, in volatility units (0.01 = one point).
    pub gap: f64,
    /// rich | fair | cheap
    pub verdict: &'static str,
    /// sellers | buyers | neither
    pub favours: &'static str,
}

impl UncertaintyGap {
    pub fn to_json(&self) -> Value {
        json!({"iv": fnum(self.iv), "forecast": fnum(self.forecast), "gap": fnum(self.gap),
               "verdict": self.verdict, "favours": self.favours})
    }
}

/// IV against the forecast to expiry (band default 0.01). Sellers want IV above the forecast; buyers want it
/// at or below. Within `band` it is fair.
pub fn variance_risk_premium(iv: f64, forecast: f64, band: f64) -> UncertaintyGap {
    let gap = iv - forecast;
    let (verdict, favours) = if gap > band {
        ("rich", "sellers")
    } else if gap < -band {
        ("cheap", "buyers")
    } else {
        ("fair", if gap <= 0.0 { "buyers" } else { "neither" })
    };
    UncertaintyGap { iv, forecast, gap, verdict, favours }
}

/// Output of `forecast_report`.
#[derive(Clone, Debug, PartialEq)]
pub struct ForecastReport {
    /// close_20, parkinson_20, multi_20.
    pub realized: [(&'static str, f64); 3],
    /// Per forecaster: (next_day, to_expiry) or the error text.
    pub forecasts: Vec<(&'static str, Result<(f64, f64), String>)>,
    pub model: String,
    pub to_expiry: f64,
    pub sessions_to_expiry: i64,
    pub gap: Option<UncertaintyGap>,
}

impl ForecastReport {
    pub fn forecast(&self, name: &str) -> Option<&Result<(f64, f64), String>> {
        self.forecasts.iter().find(|(n, _)| *n == name).map(|(_, r)| r)
    }

    pub fn to_json(&self) -> Value {
        let mut realized = Map::new();
        for (k, v) in &self.realized {
            realized.insert((*k).into(), fnum(*v));
        }
        let mut forecasts = Map::new();
        for (k, r) in &self.forecasts {
            forecasts.insert(
                (*k).into(),
                match r {
                    Ok((a, b)) => json!({"next_day": fnum(*a), "to_expiry": fnum(*b)}),
                    Err(e) => json!({"error": e}),
                },
            );
        }
        let mut m = Map::new();
        m.insert("realized".into(), Value::Object(realized));
        m.insert("forecasts".into(), Value::Object(forecasts));
        m.insert("model".into(), json!(self.model));
        m.insert("to_expiry".into(), fnum(self.to_expiry));
        m.insert("sessions_to_expiry".into(), json!(self.sessions_to_expiry));
        if let Some(g) = &self.gap {
            m.insert("gap".into(), g.to_json());
        }
        Value::Object(m)
    }
}

/// Forecasts for the next day and to expiry (from every forecaster, or those in `models`), plus the IV gap
/// against the chosen model (Python defaults: days_to_expiry 5, model "gjr_garch").
pub fn forecast_report(
    bars: &[Bar],
    iv: Option<f64>,
    days_to_expiry: f64,
    model: &str,
    models: Option<&[&str]>,
) -> ForecastReport {
    let sessions = (py_round0(days_to_expiry * 5.0 / 7.0) as i64).max(1);
    let realized = [
        ("close_20", realized(bars, 20, Estimator::Close)),
        ("parkinson_20", realized(bars, 20, Estimator::Parkinson)),
        ("multi_20", realized(bars, 20, Estimator::Multi)),
    ];
    let mut forecasts = vec![];
    for name in FORECASTERS {
        if let Some(ms) = models {
            if !ms.contains(&name) && name != "baseline" {
                continue;
            }
        }
        let res = fit_cached(name, bars).map(|f| (f.forecast(1), f.forecast(sessions as usize)));
        forecasts.push((name, res));
    }
    let pick = |n: &str| -> Option<f64> {
        forecasts.iter().find(|(k, _)| *k == n).and_then(|(_, r)| r.as_ref().ok()).map(|r| r.1)
    };
    let chosen = match pick(model) {
        Some(c) if c.is_finite() => c,
        _ => pick("baseline").unwrap_or(f64::NAN),
    };
    let gap = iv.filter(|v| v.is_finite()).map(|v| variance_risk_premium(v, chosen, 0.01));
    ForecastReport { realized, forecasts, model: model.to_string(), to_expiry: chosen, sessions_to_expiry: sessions, gap }
}

// ------------------------------------------------------------------------------------------------
// Simple regime rules and synthetic history
// ------------------------------------------------------------------------------------------------

fn rule_at(bars: &[Bar], r: &[f64], i: usize, short: usize, long: usize, trend_days: usize) -> &'static str {
    let lo = i.saturating_sub(long);
    let hist = &r[lo..i];
    if hist.len() < 10 {
        return "calm";
    }
    let mut sd_long = np_std(hist, 0);
    if sd_long == 0.0 {
        sd_long = 1e-9;
    }
    let sd_short = if i >= 3 { np_std(&r[i.saturating_sub(short)..i], 0) } else { sd_long };
    let mv = (bars[i].close / bars[i.saturating_sub(trend_days)].close).ln();
    if sd_short > 1.5 * sd_long || r[i - 1] < -2.5 * sd_long {
        "stressed"
    } else if mv.abs() > 1.0 * sd_long * (trend_days as f64).sqrt() {
        "trending"
    } else {
        "calm"
    }
}

/// {day: "calm" | "trending" | "stressed"} from simple rules on daily bars (Python defaults: short 10,
/// long 60, trend_days 20).
pub fn rule_regime(bars: &[Bar], short: usize, long: usize, trend_days: usize) -> DayMap<&'static str> {
    let r = log_returns(bars);
    let mut out = DayMap::with_capacity(bars.len());
    for i in 1..bars.len() {
        out.insert(bars[i].day.clone(), rule_at(bars, &r, i, short, long, trend_days));
    }
    out
}

/// `rule_regime(bars)` with the default windows.
pub fn rule_regime_default(bars: &[Bar]) -> DayMap<&'static str> {
    rule_regime(bars, 10, 60, 20)
}

/// `rule_regime(bars).get(bars[-1]["day"])` without the other days (default windows 10, 60, 20): only the
/// last 61 bars are read, which gives the same numbers.
pub fn rule_regime_last(bars: &[Bar]) -> Option<&'static str> {
    if bars.len() < 2 {
        return None;
    }
    let i = bars.len() - 1;
    let base = i.saturating_sub(60);
    let part = &bars[base..];
    Some(rule_at(part, &log_returns(part), i - base, 10, 60, 20))
}

/// Bars whose volatility follows the GJR-GARCH recursion (falls raise it more), with an intraday path for
/// high and low and a VIX close with an IV markup; also returns each day's true variance (`true_vol`).
#[allow(clippy::too_many_arguments)]
pub fn synthetic_daily_bars_with_vol(
    start: NaiveDate,
    days: usize,
    seed: i64,
    spot: f64,
    long_trade_vol: f64,
    params: Option<AsymmetricParams>,
    iv_markup: f64,
    overnight_share: f64,
    holidays: &Holidays,
) -> (Vec<Bar>, Vec<f64>) {
    let mut rng = PyRandom::new(seed);
    let daily_long = long_trade_vol * long_trade_vol / TRADING_DAYS_PER_YEAR;
    let p = match params {
        Some(p) => p,
        None => {
            let d = AsymmetricParams { omega: daily_long * 0.05, alpha: 0.04, lean: 0.12, beta: 0.85 };
            AsymmetricParams { omega: daily_long * (1.0 - d.persistence()), ..d }
        }
    };
    let mut vol = daily_long;
    let mut close = spot;
    let (mut bars, mut vols) = (Vec::with_capacity(days), Vec::with_capacity(days));
    let mut day = start;
    let mut prev_r = 0.0;
    while bars.len() < days {
        if !is_operating_day(day, holidays) {
            day += Duration::days(1);
            continue;
        }
        vol = p.omega + (p.alpha + if prev_r < 0.0 { p.lean } else { 0.0 }) * prev_r * prev_r + p.beta * vol;
        let sd = vol.sqrt();
        let gap = rng.gauss(0.0, sd * overnight_share.sqrt());
        let open = close * gap.exp();
        let steps = 26.0;
        let step_sd = sd * ((1.0 - overnight_share) / steps).sqrt();
        let (mut price, mut high, mut low) = (open, open, open);
        for _ in 0..26 {
            price *= rng.gauss(0.0, step_sd).exp();
            high = py_max(high, price);
            low = dcore::num::py_min(low, price);
        }
        prev_r = (price / close).ln();
        let lt = p.long_trade();
        let ahead = (py_max(lt + p.persistence().powf(15.0) * (vol - lt), 1e-12) * TRADING_DAYS_PER_YEAR).sqrt();
        let vix = 100.0 * ahead * iv_markup * (1.0 + rng.gauss(0.0, 0.03));
        bars.push(Bar {
            day: date_iso(day),
            open,
            high,
            low,
            close: price,
            vix_close: Some(vix),
            source: String::new(),
        });
        vols.push(vol);
        close = price;
        day += Duration::days(1);
    }
    (bars, vols)
}

/// `synthetic_daily_bars(start, days, seed=11, spot=24000, long_trade_vol=0.15, params=None, iv_markup=1.1,
/// overnight_share=0.2)` without the true variances.
#[allow(clippy::too_many_arguments)]
pub fn synthetic_daily_bars(
    start: NaiveDate,
    days: usize,
    seed: i64,
    spot: f64,
    long_trade_vol: f64,
    params: Option<AsymmetricParams>,
    iv_markup: f64,
    overnight_share: f64,
) -> Vec<Bar> {
    synthetic_daily_bars_with_vol(start, days, seed, spot, long_trade_vol, params, iv_markup, overnight_share, &Holidays::new()).0
}

/// `synthetic_daily_bars(start, days, seed)` with every other option at its default.
pub fn synthetic_daily_bars_default(start: NaiveDate, days: usize, seed: i64) -> Vec<Bar> {
    synthetic_daily_bars(start, days, seed, 24000.0, 0.15, None, 1.1, 0.2)
}
