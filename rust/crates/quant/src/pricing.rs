//! Step 2: pricing engine (pricing.py).
//!
//! Fair value, implied volatility (IV) and Greeks for any option: Black-76 on the futures and
//! Black-Scholes on the spot with carry; an IV solver (Newton steps with a Brent fallback); the IV smile per
//! expiry; `price_chain` for a whole chain; holding-period tools (scenario grid, theta cost, implied move,
//! IV percentile).
//!
//! Conventions: tau is in years; theta is the value change per calendar day; vega is the value change per one
//! IV point (0.01).

use crate::util::polyfit;
use chrono::NaiveDate;
use dcore::clock::{localize, tau_years, Dt};
use dcore::model::{finite, ChainFrame, ChainRow, Kind};
use dcore::num::{brentq, erfc, ndtr, np_maximum, np_mean, np_polyval, py_max, py_median, py_min, py_sum, BRENTQ_RTOL};
use dcore::Settings;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

pub const SQRT_2: f64 = std::f64::consts::SQRT_2;
/// `math.sqrt(2.0 * math.pi)`.
pub const SQRT_2PI: f64 = 2.5066282746310002;
pub const IV_POINT: f64 = 0.01;
pub const MODELS: [&str; 2] = ["black-76", "black_scholes"];

/// Standard normal CDF (`0.5 * erfc(-x / sqrt(2))`).
pub fn norm_cdf(x: f64) -> f64 {
    0.5 * erfc(-x / SQRT_2)
}

/// Standard normal density.
pub fn norm_pdf(x: f64) -> f64 {
    (-0.5 * x * x).exp() / SQRT_2PI
}

/// Delta, gamma, theta (per calendar day) and vega (per IV point).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Greeks {
    pub delta: f64,
    pub gamma: f64,
    pub theta: f64,
    pub vega: f64,
}

impl Greeks {
    pub fn new(delta: f64, gamma: f64, theta: f64, vega: f64) -> Greeks {
        Greeks { delta, gamma, theta, vega }
    }

    pub fn scaled(&self, factor: f64) -> Greeks {
        Greeks::new(self.delta * factor, self.gamma * factor, self.theta * factor, self.vega * factor)
    }

    pub fn to_json(&self) -> Value {
        json!({"delta": self.delta, "gamma": self.gamma, "theta": self.theta, "vega": self.vega})
    }
}

impl std::ops::Add for Greeks {
    type Output = Greeks;
    fn add(self, o: Greeks) -> Greeks {
        Greeks::new(self.delta + o.delta, self.gamma + o.gamma, self.theta + o.theta, self.vega + o.vega)
    }
}

pub fn intrinsic(kind: Kind, underlying: f64, strike: f64) -> f64 {
    match kind {
        Kind::Upper => py_max(underlying - strike, 0.0),
        Kind::Lower => py_max(strike - underlying, 0.0),
    }
}

fn step_delta(kind: Kind, underlying: f64, strike: f64, scale: f64) -> f64 {
    match kind {
        Kind::Upper => {
            if underlying > strike {
                scale
            } else {
                0.0
            }
        }
        Kind::Lower => {
            if underlying < strike {
                -scale
            } else {
                0.0
            }
        }
    }
}

#[inline]
fn d1_d2(fwd: f64, strike: f64, tau: f64, iv: f64) -> (f64, f64) {
    let root = iv * tau.sqrt();
    let d1 = ((fwd / strike).ln() + 0.5 * root * root) / root;
    (d1, d1 - root)
}

// ------------------------------------------------------------------------------------------------
// Black-76 model (on the futures)
// ------------------------------------------------------------------------------------------------

/// Black-76 value of an option on the futures.
pub fn black_76_value(fwd: f64, strike: f64, tau: f64, iv: f64, rate: f64, kind: Kind) -> f64 {
    if tau <= 0.0 || iv <= 0.0 {
        return (-rate * py_max(tau, 0.0)).exp() * intrinsic(kind, fwd, strike);
    }
    let disc = (-rate * tau).exp();
    let (d1, d2) = d1_d2(fwd, strike, tau, iv);
    match kind {
        Kind::Upper => disc * (fwd * norm_cdf(d1) - strike * norm_cdf(d2)),
        Kind::Lower => disc * (strike * norm_cdf(-d2) - fwd * norm_cdf(-d1)),
    }
}

/// d(value)/d(IV) per 1.00 of IV.
fn black_76_noise_raw(fwd: f64, strike: f64, tau: f64, iv: f64, rate: f64) -> f64 {
    let (d1, _) = d1_d2(fwd, strike, tau, iv);
    (-rate * tau).exp() * fwd * norm_pdf(d1) * tau.sqrt()
}

/// Greeks of the Black-76 value; delta and gamma are taken against the futures.
pub fn black_76_greeks(fwd: f64, strike: f64, tau: f64, iv: f64, rate: f64, kind: Kind, year_days: f64) -> Greeks {
    if tau <= 0.0 || iv <= 0.0 {
        return Greeks::new(step_delta(kind, fwd, strike, (-rate * py_max(tau, 0.0)).exp()), 0.0, 0.0, 0.0);
    }
    let disc = (-rate * tau).exp();
    let root_t = tau.sqrt();
    let (d1, _) = d1_d2(fwd, strike, tau, iv);
    let pdf = norm_pdf(d1);
    let jac = match kind {
        Kind::Upper => disc * norm_cdf(d1),
        Kind::Lower => -disc * norm_cdf(-d1),
    };
    let hess = disc * pdf / (fwd * iv * root_t);
    let value = black_76_value(fwd, strike, tau, iv, rate, kind);
    let dv_dtau = -rate * value + disc * fwd * pdf * iv / (2.0 * root_t);
    Greeks::new(jac, hess, -dv_dtau / year_days, disc * fwd * pdf * root_t * IV_POINT)
}

// ------------------------------------------------------------------------------------------------
// Black-Scholes model (on the spot with carry)
// ------------------------------------------------------------------------------------------------

pub fn black_scholes_value(spot: f64, strike: f64, tau: f64, iv: f64, rate: f64, yld: f64, kind: Kind) -> f64 {
    if tau <= 0.0 || iv <= 0.0 {
        let t0 = py_max(tau, 0.0);
        return (-rate * t0).exp() * intrinsic(kind, spot * ((rate - yld) * t0).exp(), strike);
    }
    let carry_disc = (-yld * tau).exp();
    let disc = (-rate * tau).exp();
    let root = iv * tau.sqrt();
    let d1 = ((spot / strike).ln() + (rate - yld + 0.5 * iv * iv) * tau) / root;
    let d2 = d1 - root;
    match kind {
        Kind::Upper => spot * carry_disc * norm_cdf(d1) - strike * disc * norm_cdf(d2),
        Kind::Lower => strike * disc * norm_cdf(-d2) - spot * carry_disc * norm_cdf(-d1),
    }
}

/// Greeks of the Black-Scholes value; delta and gamma are taken against the spot.
#[allow(clippy::too_many_arguments)]
pub fn black_scholes_greeks(
    spot: f64,
    strike: f64,
    tau: f64,
    iv: f64,
    rate: f64,
    yld: f64,
    kind: Kind,
    year_days: f64,
) -> Greeks {
    if tau <= 0.0 || iv <= 0.0 {
        let t0 = py_max(tau, 0.0);
        return Greeks::new(
            step_delta(kind, spot * ((rate - yld) * t0).exp(), strike, (-yld * t0).exp()),
            0.0,
            0.0,
            0.0,
        );
    }
    let carry_disc = (-yld * tau).exp();
    let disc = (-rate * tau).exp();
    let root_t = tau.sqrt();
    let root = iv * root_t;
    let d1 = ((spot / strike).ln() + (rate - yld + 0.5 * iv * iv) * tau) / root;
    let d2 = d1 - root;
    let pdf = norm_pdf(d1);
    let common = -spot * carry_disc * pdf * iv / (2.0 * root_t);
    let (jac, dv_dt) = match kind {
        Kind::Upper => (
            carry_disc * norm_cdf(d1),
            common - rate * strike * disc * norm_cdf(d2) + yld * spot * carry_disc * norm_cdf(d1),
        ),
        Kind::Lower => (
            -carry_disc * norm_cdf(-d1),
            common + rate * strike * disc * norm_cdf(-d2) - yld * spot * carry_disc * norm_cdf(-d1),
        ),
    };
    let hess = carry_disc * pdf / (spot * iv * root_t);
    let noise = spot * carry_disc * pdf * root_t * IV_POINT;
    Greeks::new(jac, hess, dv_dt / year_days, noise)
}

// ------------------------------------------------------------------------------------------------
// IV solver
// ------------------------------------------------------------------------------------------------

/// No-arbitrage floor and ceiling of an option's value.
pub fn value_limits(kind: Kind, fwd: f64, strike: f64, tau: f64, rate: f64) -> (f64, f64) {
    let disc = (-rate * tau).exp();
    match kind {
        Kind::Upper => (disc * py_max(fwd - strike, 0.0), disc * fwd),
        Kind::Lower => (disc * py_max(strike - fwd, 0.0), disc * strike),
    }
}

fn start_guess(price: f64, floor: f64, fwd: f64, strike: f64, tau: f64, rate: f64) -> f64 {
    let disc = (-rate * tau).exp();
    let by_distance = (2.0 * (fwd / strike).ln().abs() / tau).sqrt();
    let by_time_value = SQRT_2PI / tau.sqrt() * (price - floor) / (disc * fwd);
    py_max(py_max(by_distance, by_time_value), 0.05)
}

fn bracketed_root<F: FnMut(f64) -> f64>(f: F, a: f64, b: f64, xtol: f64) -> f64 {
    // scipy's brentq(fn, a, b, xtol=xtol, maxiter=200); Python raises where this gives NaN.
    brentq(f, a, b, xtol, BRENTQ_RTOL, 200).unwrap_or(f64::NAN)
}

/// IV that reproduces `price` under the Black-76 model, or NaN when none can (defaults: lo 1e-4, hi 5.0,
/// tol 1e-12, max_iter 60). For the Black-Scholes model pass fwd = spot * exp((rate - yld) * tau).
pub fn solve_iv(price: f64, fwd: f64, strike: f64, tau: f64, rate: f64, kind: Kind) -> f64 {
    solve_iv_full(price, fwd, strike, tau, rate, kind, 1e-4, 5.0, 1e-12, 60)
}

/// `solve_iv(..., lo=, hi=)` with the default tolerance and iteration count.
#[allow(clippy::too_many_arguments)]
pub fn solve_iv_bounded(price: f64, fwd: f64, strike: f64, tau: f64, rate: f64, kind: Kind, lo: f64, hi: f64) -> f64 {
    solve_iv_full(price, fwd, strike, tau, rate, kind, lo, hi, 1e-12, 60)
}

/// `solve_iv` with every option.
#[allow(clippy::too_many_arguments)]
pub fn solve_iv_full(
    price: f64,
    fwd: f64,
    strike: f64,
    tau: f64,
    rate: f64,
    kind: Kind,
    lo: f64,
    hi: f64,
    tol: f64,
    max_iter: usize,
) -> f64 {
    if !(finite(price) && finite(fwd) && fwd > 0.0 && strike > 0.0 && tau > 0.0) {
        return f64::NAN;
    }
    let (floor, ceiling) = value_limits(kind, fwd, strike, tau, rate);
    if price <= floor + 1e-12 * py_max(1.0, fwd) || price >= ceiling {
        return f64::NAN;
    }
    let miss = |iv: f64| black_76_value(fwd, strike, tau, iv, rate, kind) - price;
    let scale = tol * py_max(1.0, price);
    let mut iv = py_min(py_max(start_guess(price, floor, fwd, strike, tau, rate), 2.0 * lo), 0.5 * hi);
    for _ in 0..max_iter {
        let diff = miss(iv);
        if diff.abs() <= scale {
            return iv;
        }
        let slope = black_76_noise_raw(fwd, strike, tau, iv, rate);
        if slope <= 1e-14 {
            break;
        }
        let nxt = iv - diff / slope;
        if !(lo < nxt && nxt < hi) {
            break;
        }
        if (nxt - iv).abs() < 1e-15 {
            return nxt;
        }
        iv = nxt;
    }
    let (f_lo, f_hi) = (miss(lo), miss(hi));
    if f_lo * f_hi > 0.0 {
        return f64::NAN;
    }
    bracketed_root(miss, lo, hi, 1e-12)
}

// ------------------------------------------------------------------------------------------------
// Finite-difference checks
// ------------------------------------------------------------------------------------------------

/// Central-difference Greeks of value_fn(underlying, tau, iv) (defaults: year_days 365, rel_step 1e-4).
pub fn finite_difference_greeks<F: Fn(f64, f64, f64) -> f64>(
    value_fn: F,
    underlying: f64,
    tau: f64,
    iv: f64,
    year_days: f64,
    rel_step: f64,
) -> Greeks {
    let h = underlying * rel_step;
    let up = value_fn(underlying + h, tau, iv);
    let mid = value_fn(underlying, tau, iv);
    let dn = value_fn(underlying - h, tau, iv);
    let jac = (up - dn) / (2.0 * h);
    let hess = (up - 2.0 * mid + dn) / (h * h);
    let dt = py_min(1e-5, 0.25 * tau);
    let dv_dtau = (value_fn(underlying, tau + dt, iv) - value_fn(underlying, tau - dt, iv)) / (2.0 * dt);
    let dl = 1e-4;
    let noise = (value_fn(underlying, tau, iv + dl) - value_fn(underlying, tau, iv - dl)) / (2.0 * dl) * IV_POINT;
    Greeks::new(jac, hess, -dv_dtau / year_days, noise)
}

// ------------------------------------------------------------------------------------------------
// Futures from parity, IV smile
// ------------------------------------------------------------------------------------------------

/// Futures implied by upper/lower parity at the `near` strikes nearest the spot (default 3); NaN without pairs.
pub fn parity_futures(rows: &[&ChainRow], spot: f64, tau: f64, rate: f64, near: usize) -> f64 {
    // quotes: strike -> (upper, lower), in first-seen order like the Python dict.
    let mut quotes: Vec<(f64, Option<f64>, Option<f64>)> = Vec::with_capacity(rows.len() / 2 + 1);
    for r in rows {
        let value = r.mid();
        if finite(value) && value > 0.0 {
            let slot = match quotes.iter().rposition(|q| q.0 == r.strike) {
                Some(i) => i,
                None => {
                    quotes.push((r.strike, None, None));
                    quotes.len() - 1
                }
            };
            match r.kind {
                Kind::Upper => quotes[slot].1 = Some(value),
                Kind::Lower => quotes[slot].2 = Some(value),
            }
        }
    }
    let mut pairs: Vec<(f64, f64, f64)> =
        quotes.iter().filter_map(|&(k, u, l)| Some((k, u?, l?))).collect();
    if pairs.is_empty() || !finite(spot) {
        return f64::NAN;
    }
    pairs.sort_by(|a, b| {
        let ka = ((a.0 - spot).abs(), a.0);
        let kb = ((b.0 - spot).abs(), b.0);
        ka.partial_cmp(&kb).unwrap_or(std::cmp::Ordering::Equal)
    });
    let growth = (rate * py_max(tau, 0.0)).exp();
    let vals: Vec<f64> = pairs.iter().take(near).map(|&(k, u, l)| k + growth * (u - l)).collect();
    py_median(&vals)
}

/// IV as a polynomial in moneyness k = ln(strike / futures) for one expiry.
#[derive(Clone, Debug, PartialEq)]
pub struct IVSmile {
    pub expiry: Option<NaiveDate>,
    pub futures: f64,
    pub tau: f64,
    /// Highest degree first.
    pub coeffs: Vec<f64>,
    pub degree: usize,
    pub points: usize,
    pub rmse: f64,
    pub iv_floor: f64,
    pub iv_ceiling: f64,
}

impl IVSmile {
    /// Weighted polynomial fit of IV on moneyness (`IVSmile.fit`); Err with fewer than two finite points.
    #[allow(clippy::too_many_arguments)]
    pub fn fit(
        expiry: Option<NaiveDate>,
        strikes: &[f64],
        ivs: &[f64],
        futures: f64,
        tau: f64,
        degree: usize,
        weights: Option<&[f64]>,
        iv_floor: f64,
        iv_ceiling: f64,
    ) -> Result<IVSmile, String> {
        let n = strikes.len();
        let mut kx = Vec::with_capacity(n);
        let mut yy = Vec::with_capacity(n);
        let mut ww = Vec::with_capacity(n);
        for i in 0..n {
            let k = (strikes[i] / futures).ln();
            let y = ivs[i];
            if k.is_finite() && y.is_finite() {
                kx.push(k);
                yy.push(y);
                if let Some(w) = weights {
                    ww.push(w[i]);
                }
            }
        }
        let count = kx.len();
        if count < 2 {
            return Err("need at least two finite points to fit a IV smile".into());
        }
        let deg = degree.min(count - 1);
        let coeffs = polyfit(&kx, &yy, deg, weights.map(|_| ww.as_slice()));
        let sq: Vec<f64> = kx
            .iter()
            .zip(&yy)
            .map(|(&k, &y)| {
                let d = np_polyval(&coeffs, k) - y;
                d * d
            })
            .collect();
        let rmse = np_mean(&sq).sqrt();
        Ok(IVSmile { expiry, futures, tau, coeffs, degree: deg, points: count, rmse, iv_floor, iv_ceiling })
    }

    pub fn iv_at(&self, strike: f64) -> f64 {
        let k = (strike / self.futures).ln();
        let value = np_polyval(&self.coeffs, k);
        py_min(py_max(value, self.iv_floor), self.iv_ceiling)
    }

    /// IV at futures*(1-pct) minus IV at futures*(1+pct); positive when the lower side is richer.
    pub fn asymmetry_pct(&self, pct: f64) -> f64 {
        self.iv_at(self.futures * (1.0 - pct)) - self.iv_at(self.futures * (1.0 + pct))
    }
}

// ------------------------------------------------------------------------------------------------
// Pricing a full chain
// ------------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct PricedRow {
    pub row: ChainRow,
    pub futures: f64,
    pub tau: f64,
    pub market_value: f64,
    pub iv: f64,
    pub sens: Option<Greeks>,
    pub moneyness: f64,
    pub curve_iv: f64,
    pub model_value: f64,
    /// Market value minus model value from the IV smile.
    pub gap: f64,
}

impl PricedRow {
    pub fn strike(&self) -> f64 {
        self.row.strike
    }
    pub fn kind(&self) -> Kind {
        self.row.kind
    }
    pub fn expiry(&self) -> NaiveDate {
        self.row.expiry
    }
}

#[derive(Clone, Debug)]
pub struct PricedChain {
    pub frame: Arc<ChainFrame>,
    pub now: Dt,
    pub rate: f64,
    pub model: String,
    pub rows: BTreeMap<NaiveDate, Vec<PricedRow>>,
    pub curves: BTreeMap<NaiveDate, IVSmile>,
    pub futures: BTreeMap<NaiveDate, f64>,
    pub taus: BTreeMap<NaiveDate, f64>,
}

impl PricedChain {
    pub fn expiries(&self) -> Vec<NaiveDate> {
        self.rows.keys().copied().collect()
    }

    pub fn nearest_expiry(&self) -> Option<NaiveDate> {
        self.rows.keys().copied().find(|h| self.taus.get(h).copied().unwrap_or(f64::NAN) > 0.0)
    }

    /// The same chain with `first` as its nearest expiry: the earlier ones left out, as if they had run out. What
    /// reads "the nearest expiry" then reads the one that was picked.
    pub fn from_expiry(&self, first: NaiveDate) -> PricedChain {
        fn keep<T: Clone>(m: &BTreeMap<NaiveDate, T>, first: NaiveDate) -> BTreeMap<NaiveDate, T> {
            m.range(first..).map(|(e, v)| (*e, v.clone())).collect()
        }
        let rows = self.frame.rows.iter().filter(|r| r.expiry >= first).cloned().collect();
        PricedChain {
            frame: Arc::new(ChainFrame { rows, ..(*self.frame).clone() }),
            now: self.now,
            rate: self.rate,
            model: self.model.clone(),
            rows: keep(&self.rows, first),
            curves: keep(&self.curves, first),
            futures: keep(&self.futures, first),
            taus: keep(&self.taus, first),
        }
    }

    /// Rows of one expiry (all kinds when `kind` is None), in strike order.
    pub fn rows_of(&self, expiry: NaiveDate, kind: Option<Kind>) -> Vec<&PricedRow> {
        match self.rows.get(&expiry) {
            Some(v) => v.iter().filter(|p| kind.map(|k| p.kind() == k).unwrap_or(true)).collect(),
            None => vec![],
        }
    }

    pub fn row(&self, expiry: NaiveDate, strike: f64, kind: Kind) -> Option<&PricedRow> {
        self.rows.get(&expiry)?.iter().find(|p| p.strike() == strike && p.kind() == kind)
    }

    /// The priced row whose delta is closest to `desired` (ties: lower strike).
    pub fn nearest_delta(&self, expiry: NaiveDate, kind: Kind, desired: f64) -> Option<&PricedRow> {
        let mut best: Option<(&PricedRow, f64)> = None;
        for p in self.rows.get(&expiry)?.iter() {
            if p.kind() != kind {
                continue;
            }
            let Some(s) = p.sens else { continue };
            let key = (s.delta - desired).abs();
            match best {
                None => best = Some((p, key)),
                Some((b, bk)) => {
                    if key < bk || (key == bk && p.strike() < b.strike()) {
                        best = Some((p, key));
                    }
                }
            }
        }
        best.map(|(p, _)| p)
    }

    /// The strike closest to the expiry's futures (ties: the lower strike).
    pub fn central_strike(&self, expiry: NaiveDate) -> f64 {
        let fwd = self.futures[&expiry];
        let mut best: Option<(f64, f64)> = None;
        for p in self.rows.get(&expiry).map(|v| v.as_slice()).unwrap_or(&[]) {
            let n = p.strike();
            let key = (n - fwd).abs();
            match best {
                None => best = Some((n, key)),
                Some((bn, bk)) => {
                    if key < bk || (key == bk && n < bn) {
                        best = Some((n, key));
                    }
                }
            }
        }
        best.map(|b| b.0).expect("min() arg is an empty sequence")
    }

    pub fn current_iv(&self, expiry: NaiveDate, strike: f64, kind: Kind) -> f64 {
        match self.row(expiry, strike, kind) {
            None => f64::NAN,
            Some(p) => {
                if finite(p.iv) {
                    p.iv
                } else {
                    p.curve_iv
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn greeks_for(
    model: &str,
    fwd: f64,
    spot: f64,
    strike: f64,
    tau: f64,
    iv: f64,
    rate: f64,
    yld: f64,
    kind: Kind,
    year_days: f64,
) -> Greeks {
    if model == "black_scholes" {
        black_scholes_greeks(spot, strike, tau, iv, rate, yld, kind, year_days)
    } else {
        black_76_greeks(fwd, strike, tau, iv, rate, kind, year_days)
    }
}

fn is_outer(p: &PricedRow, fwd: f64) -> bool {
    (p.kind() == Kind::Lower && p.strike() <= fwd) || (p.kind() == Kind::Upper && p.strike() >= fwd)
}

/// IV, Greeks, IV smile and model-vs-market gap for every strike of every expiry (model "black-76" by
/// default). Black-76: futures from upper/lower parity near the spot (falls back to the carried spot).
/// Black-Scholes: spot with cfg.carry_rate and cfg.carry_yield.
pub fn price_chain(frame: &ChainFrame, cfg: &Settings, now: Option<Dt>, model: &str) -> Result<PricedChain, String> {
    price_chain_arc(Arc::new(frame.clone()), cfg, now, model)
}

/// `price_chain` on a frame the caller already shares.
pub fn price_chain_arc(frame: Arc<ChainFrame>, cfg: &Settings, now: Option<Dt>, model: &str) -> Result<PricedChain, String> {
    if !MODELS.contains(&model) {
        return Err(format!("model must be one of {:?}", MODELS));
    }
    let now = localize(now.unwrap_or(frame.ts), cfg);
    let (rate, yld) = (cfg.carry_rate, cfg.carry_yield);
    let mut out = PricedChain {
        frame: frame.clone(),
        now,
        rate,
        model: model.to_string(),
        rows: BTreeMap::new(),
        curves: BTreeMap::new(),
        futures: BTreeMap::new(),
        taus: BTreeMap::new(),
    };
    let mut outer_strikes: Vec<f64> = vec![];
    let mut outer_ivs: Vec<f64> = vec![];
    let mut outer_w: Vec<f64> = vec![];
    for expiry in frame.expiries() {
        let tau = tau_years(&now, expiry, cfg);
        let rows = frame.rows_for(expiry, None);
        let carried = frame.spot * ((rate - yld) * tau).exp();
        let mut fwd = carried;
        if model == "black-76" && tau > 0.0 {
            let implied = parity_futures(&rows, frame.spot, tau, rate, 3);
            if finite(implied) {
                fwd = implied;
            }
        }
        let mut priced: Vec<PricedRow> = Vec::with_capacity(rows.len());
        for r in &rows {
            let value = r.mid();
            let iv = if tau > 0.0 {
                solve_iv_bounded(value, fwd, r.strike, tau, rate, r.kind, cfg.iv_floor, cfg.iv_ceiling)
            } else {
                f64::NAN
            };
            let sens = if finite(iv) {
                Some(greeks_for(model, fwd, frame.spot, r.strike, tau, iv, rate, yld, r.kind, cfg.year_days))
            } else {
                None
            };
            priced.push(PricedRow {
                row: (*r).clone(),
                futures: fwd,
                tau,
                market_value: value,
                iv,
                sens,
                moneyness: (r.strike / fwd).ln(),
                curve_iv: f64::NAN,
                model_value: f64::NAN,
                gap: f64::NAN,
            });
        }
        out.futures.insert(expiry, fwd);
        out.taus.insert(expiry, tau);

        // Fit on outer options that carry real information: skip near-tick prices, weight by vega.
        outer_strikes.clear();
        outer_ivs.clear();
        outer_w.clear();
        for p in &priced {
            if let Some(s) = p.sens {
                if finite(p.iv) && is_outer(p, fwd) && p.market_value >= cfg.curve_min_value {
                    outer_strikes.push(p.strike());
                    outer_ivs.push(p.iv);
                    outer_w.push(s.vega);
                }
            }
        }
        if tau > 0.0 && outer_strikes.len() as i64 >= cfg.curve_min_points {
            let fitted = IVSmile::fit(
                Some(expiry),
                &outer_strikes,
                &outer_ivs,
                fwd,
                tau,
                cfg.curve_degree.max(0) as usize,
                Some(&outer_w),
                cfg.iv_floor,
                cfg.iv_ceiling,
            );
            if let Ok(curve) = fitted {
                for p in priced.iter_mut() {
                    p.curve_iv = curve.iv_at(p.strike());
                    p.model_value = black_76_value(fwd, p.strike(), tau, p.curve_iv, rate, p.kind());
                    if finite(p.market_value) {
                        p.gap = p.market_value - p.model_value;
                    }
                }
                out.curves.insert(expiry, curve);
            }
        }
        out.rows.insert(expiry, priced);
    }
    Ok(out)
}

// ------------------------------------------------------------------------------------------------
// Holding-period tools
// ------------------------------------------------------------------------------------------------

pub const DEFAULT_GRID_DAYS: [f64; 5] = [0.0, 1.0, 2.0, 3.0, 5.0];
pub const DEFAULT_GRID_MOVES: [f64; 7] = [-3.0, -2.0, -1.0, 0.0, 1.0, 2.0, 3.0];
pub const DEFAULT_GRID_IV_SHIFTS: [f64; 3] = [-0.02, 0.0, 0.02];

#[derive(Clone, Debug, PartialEq)]
pub struct ScenarioRow {
    pub days: f64,
    pub iv_shift: f64,
    pub values: Vec<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScenarioGrid {
    pub moves_pct: Vec<f64>,
    pub rows: Vec<ScenarioRow>,
}

fn int_like(x: f64) -> Value {
    if x.fract() == 0.0 && x.abs() < 1e15 {
        json!(x as i64)
    } else {
        json!(x)
    }
}

impl ScenarioGrid {
    /// `{"moves_pct": [...], "rows": [{"days", "iv_shift", "values"}]}` (whole days and moves as integers,
    /// like the Python defaults).
    pub fn to_json(&self) -> Value {
        json!({
            "moves_pct": self.moves_pct.iter().map(|&m| int_like(m)).collect::<Vec<_>>(),
            "rows": self.rows.iter().map(|r| json!({
                "days": int_like(r.days),
                "iv_shift": r.iv_shift,
                "values": r.values.iter().map(|&v| dcore::pyjson::fnum(v)).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        })
    }
}

/// An option's value after N days for a set of spot moves (percent) and IV changes (absolute).
#[allow(clippy::too_many_arguments)]
pub fn scenario_grid(
    kind: Kind,
    strike: f64,
    fwd: f64,
    tau: f64,
    iv: f64,
    rate: f64,
    days: &[f64],
    moves_pct: &[f64],
    iv_shifts: &[f64],
    year_days: f64,
    iv_floor: f64,
) -> ScenarioGrid {
    let mut rows = Vec::with_capacity(days.len() * iv_shifts.len());
    for &d in days {
        let left = py_max(tau - d / year_days, 0.0);
        for &shift in iv_shifts {
            let v = py_max(iv + shift, iv_floor);
            rows.push(ScenarioRow {
                days: d,
                iv_shift: shift,
                values: moves_pct
                    .iter()
                    .map(|&m| black_76_value(fwd * (1.0 + m / 100.0), strike, left, v, rate, kind))
                    .collect(),
            });
        }
    }
    ScenarioGrid { moves_pct: moves_pct.to_vec(), rows }
}

/// `scenario_grid` with the default days, moves, IV shifts, year_days 365 and iv_floor 1e-4.
pub fn scenario_grid_default(kind: Kind, strike: f64, fwd: f64, tau: f64, iv: f64, rate: f64) -> ScenarioGrid {
    scenario_grid(
        kind,
        strike,
        fwd,
        tau,
        iv,
        rate,
        &DEFAULT_GRID_DAYS,
        &DEFAULT_GRID_MOVES,
        &DEFAULT_GRID_IV_SHIFTS,
        365.0,
        1e-4,
    )
}

/// Value lost to theta over a holding window with spot and IV unchanged (calendar days).
#[allow(clippy::too_many_arguments)]
pub fn holding_decay_cost(
    kind: Kind,
    strike: f64,
    fwd: f64,
    tau: f64,
    iv: f64,
    rate: f64,
    window_days: f64,
    year_days: f64,
) -> f64 {
    let later = py_max(tau - window_days / year_days, 0.0);
    black_76_value(fwd, strike, tau, iv, rate, kind) - black_76_value(fwd, strike, later, iv, rate, kind)
}

/// Mean of the upper and lower IVs at the central strike.
pub fn atm_iv(priced: &PricedChain, expiry: NaiveDate) -> f64 {
    let strike = priced.central_strike(expiry);
    let ivs: Vec<f64> = [Kind::Upper, Kind::Lower]
        .iter()
        .map(|&k| priced.current_iv(expiry, strike, k))
        .filter(|v| finite(*v))
        .collect();
    if ivs.is_empty() {
        f64::NAN
    } else {
        py_sum(ivs.iter().copied()) / ivs.len() as f64
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImpliedMove {
    pub strike: f64,
    pub iv: f64,
    pub points: f64,
    pub pct: f64,
    pub window_days: Option<f64>,
    pub tau_days: f64,
}

impl ImpliedMove {
    pub fn to_json(&self) -> Value {
        use dcore::pyjson::{fnum, onum};
        let mut m = Map::new();
        m.insert("strike".into(), fnum(self.strike));
        m.insert("iv".into(), fnum(self.iv));
        m.insert("points".into(), fnum(self.points));
        m.insert("pct".into(), fnum(self.pct));
        m.insert("window_days".into(), onum(self.window_days));
        m.insert("tau_days".into(), fnum(self.tau_days));
        Value::Object(m)
    }
}

/// Implied move from the ATM straddle, in points and percent of the spot. Without a window it is the
/// market price of the ATM straddle to the expiry; with a window, that straddle priced for the window only.
pub fn implied_move(priced: &PricedChain, expiry: NaiveDate, window_days: Option<f64>) -> ImpliedMove {
    let strike = priced.central_strike(expiry);
    let tau = priced.taus[&expiry];
    let fwd = priced.futures[&expiry];
    let iv = atm_iv(priced, expiry);
    let (points, tau_used) = match window_days {
        None => {
            let pts = py_sum(
                [Kind::Upper, Kind::Lower]
                    .iter()
                    .filter_map(|&k| priced.row(expiry, strike, k))
                    .filter(|r| finite(r.market_value))
                    .map(|r| r.market_value),
            );
            (pts, tau)
        }
        Some(w) => {
            let tu = py_min(py_max(w, 0.0) / 365.0, tau);
            let pts = if finite(iv) {
                black_76_value(fwd, strike, tu, iv, priced.rate, Kind::Upper)
                    + black_76_value(fwd, strike, tu, iv, priced.rate, Kind::Lower)
            } else {
                f64::NAN
            };
            (pts, tu)
        }
    };
    let spot = priced.frame.spot;
    let pct = if finite(points) && spot != 0.0 { points / spot * 100.0 } else { f64::NAN };
    ImpliedMove { strike, iv, points, pct, window_days, tau_days: tau_used * 365.0 }
}

/// Percent of the history at or below `value` (ties count half); NaN without history.
pub fn percentile_rank(value: f64, history: &[f64]) -> f64 {
    let mut n = 0usize;
    let mut below = 0usize;
    let mut equal = 0usize;
    for &h in history {
        if !finite(h) {
            continue;
        }
        n += 1;
        if h < value {
            below += 1;
        } else if h == value {
            equal += 1;
        }
    }
    if n == 0 || !finite(value) {
        return f64::NAN;
    }
    (below as f64 + 0.5 * equal as f64) / n as f64 * 100.0
}

/// A scalar or a per-element array, for the array forms (numpy broadcasting of tau and IV).
pub trait Broadcast {
    fn at(&self, i: usize) -> f64;
}

impl Broadcast for f64 {
    #[inline]
    fn at(&self, _i: usize) -> f64 {
        *self
    }
}

impl Broadcast for &[f64] {
    #[inline]
    fn at(&self, i: usize) -> f64 {
        self[i]
    }
}

impl Broadcast for Vec<f64> {
    #[inline]
    fn at(&self, i: usize) -> f64 {
        self[i]
    }
}

impl Broadcast for &Vec<f64> {
    #[inline]
    fn at(&self, i: usize) -> f64 {
        self[i]
    }
}

/// Vectorised Black-76 value over an array of futures (tau and IV may be scalars or arrays).
pub fn black_76_value_array<T: Broadcast, V: Broadcast>(fwd: &[f64], strike: f64, tau: T, iv: V, rate: f64, kind: Kind) -> Vec<f64> {
    let mut out = Vec::with_capacity(fwd.len());
    black_76_value_array_into(fwd, strike, tau, iv, rate, kind, &mut out);
    out
}

/// `black_76_value_array` writing into a reused buffer (cleared first).
pub fn black_76_value_array_into<T: Broadcast, V: Broadcast>(
    fwd: &[f64],
    strike: f64,
    tau: T,
    iv: V,
    rate: f64,
    kind: Kind,
    out: &mut Vec<f64>,
) {
    out.clear();
    out.reserve(fwd.len());
    for (i, &f) in fwd.iter().enumerate() {
        let t = tau.at(i);
        let v = iv.at(i);
        let disc = (-rate * np_maximum(t, 0.0)).exp();
        let live = t > 0.0 && v > 0.0;
        let value = if live {
            let root = v * np_maximum(t, 1e-300).sqrt();
            let d1 = ((f / strike).ln() + 0.5 * root * root) / root;
            let d2 = d1 - root;
            match kind {
                Kind::Upper => disc * (f * ndtr(d1) - strike * ndtr(d2)),
                Kind::Lower => disc * (strike * ndtr(-d2) - f * ndtr(-d1)),
            }
        } else {
            match kind {
                Kind::Upper => disc * np_maximum(f - strike, 0.0),
                Kind::Lower => disc * np_maximum(strike - f, 0.0),
            }
        };
        out.push(value);
    }
}

/// The lowest strike of a set by distance to a level (ties: lower strike) — Python's
/// `min(strikes, key=lambda n: (abs(n - level), n))`.
pub fn closest_strike(strikes: &[f64], level: f64) -> Option<f64> {
    let mut best: Option<(f64, f64)> = None;
    for &n in strikes {
        let key = (n - level).abs();
        match best {
            None => best = Some((n, key)),
            Some((bn, bk)) => {
                if key < bk || (key == bk && n < bn) {
                    best = Some((n, key));
                }
            }
        }
    }
    best.map(|b| b.0)
}
