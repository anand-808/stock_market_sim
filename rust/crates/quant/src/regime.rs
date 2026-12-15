//! Step 8: regime model (regime.py).
//!
//! Tags each day as calm, trending or stressed with a hidden Markov model on three daily observations: the
//! size of the recent trend (absolute 5-day return in units of daily volatility), recent realized volatility
//! (whole-day estimator, log scale) and the VIX level. Filtering only uses data up to each day, so the regime
//! and its probability never look ahead.

use crate::util::{argsort, choice_without_replacement, Bar, DayMap};
use crate::volatility::{daily_variances, is_real_history, rule_regime_default, rule_regime_last, Estimator};
use dcore::num::{np_maximum, np_mean, np_nanmean, np_std, np_sum, np_var, py_max};
use dcore::pyjson::{fnum, Get};
use dcore::pyrand::NpRng;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::Arc;

pub const REGIMES: [&str; 3] = ["calm", "trending", "stressed"];
pub const FEATURE_NAMES: [&str; 3] = ["abs_trend", "log_volatility", "vix"];

/// One observation row: abs_trend, log_volatility, vix.
pub type Obs = [f64; 3];
/// Probability of each regime in `REGIMES` order.
pub type RegimeProbs = [f64; 3];

const TWO_PI: f64 = 2.0 * std::f64::consts::PI;

/// The index of a regime name in `REGIMES`.
pub fn regime_index(name: &str) -> Option<usize> {
    REGIMES.iter().position(|r| *r == name)
}

/// The static name for a regime string (None when it is not one of `REGIMES`).
pub fn regime_static(name: &str) -> Option<&'static str> {
    regime_index(name).map(|i| REGIMES[i])
}

/// `{"calm": p, "trending": p, "stressed": p}`.
pub fn probs_json(p: &RegimeProbs) -> Value {
    json!({"calm": fnum(p[0]), "trending": fnum(p[1]), "stressed": fnum(p[2])})
}

/// `max(probs, key=probs.get)`: the first regime with the highest probability.
pub fn top_regime(p: &RegimeProbs) -> usize {
    let mut best = 0;
    for i in 1..3 {
        if p[i] > p[best] {
            best = i;
        }
    }
    best
}

#[inline]
fn log_floor(x: f64) -> f64 {
    np_maximum(x, 1e-300).ln()
}

/// numpy max with NaN propagation, then `where(isfinite(m), m, 0)`.
#[inline]
fn lse_shift(vals: &[f64]) -> f64 {
    let mut m = f64::NEG_INFINITY;
    for &v in vals {
        if v.is_nan() {
            m = f64::NAN;
            break;
        }
        if v > m {
            m = v;
        }
    }
    if m.is_finite() {
        m
    } else {
        0.0
    }
}

/// `_logsumexp` along an axis that numpy reduces element by element (sequential sum).
#[inline]
fn lse_seq(vals: &[f64]) -> f64 {
    let m = lse_shift(vals);
    let mut s = 0.0;
    for &v in vals {
        s += (v - m).exp();
    }
    s.ln() + m
}

/// `_logsumexp` along a contiguous axis (numpy pairwise sum).
#[inline]
fn lse_pw(vals: &[f64], buf: &mut Vec<f64>) -> f64 {
    let m = lse_shift(vals);
    buf.clear();
    buf.extend(vals.iter().map(|v| (v - m).exp()));
    np_sum(buf).ln() + m
}

/// (days, observations) using only data up to each day; the first `min_days` are skipped (Python defaults:
/// trend_days 5, vol_days 5, sd_days 60, min_days 15).
pub fn regime_observations_with(
    bars: &[Bar],
    trend_days: usize,
    vol_days: usize,
    sd_days: usize,
    min_days: usize,
) -> (Vec<String>, Vec<Obs>) {
    let n = bars.len();
    let closes: Vec<f64> = bars.iter().map(|b| b.close).collect();
    let logs: Vec<f64> = closes.iter().map(|c| c.ln()).collect();
    let rets: Vec<f64> = logs.windows(2).map(|w| w[1] - w[0]).collect();
    let vol = daily_variances(bars, Estimator::Total);
    let mut days = vec![];
    let mut rows = vec![];
    for i in min_days.max(trend_days + 1)..n {
        let window = &rets[i.saturating_sub(sd_days)..i];
        let sd = if window.len() >= 5 { np_std(window, 0) } else { f64::NAN };
        if !(sd > 0.0) {
            continue;
        }
        let trend = (closes[i] / closes[i - trend_days]).ln().abs() / (sd * (trend_days as f64).sqrt());
        let recent = &vol[1.max((i + 1).saturating_sub(vol_days))..i + 1];
        let nm = np_nanmean(recent);
        let log_vol = py_max(nm * 252.0, 1e-10).ln();
        let vix = match bars[i].vix_close {
            Some(v) if v != 0.0 => v,
            _ => f64::NAN,
        };
        let level = if vix.is_finite() { vix } else { py_max(nm * 252.0, 1e-10).sqrt() * 100.0 };
        days.push(bars[i].day.clone());
        rows.push([trend, log_vol, level]);
    }
    (days, rows)
}

/// `regime_observations(bars)` with the default windows.
pub fn regime_observations(bars: &[Bar]) -> (Vec<String>, Vec<Obs>) {
    regime_observations_with(bars, 5, 5, 60, 15)
}

/// Three latent states (by default), each with diagonal Gaussian emissions, and day-to-day stay and switch
/// probabilities.
#[derive(Clone, Debug, PartialEq)]
pub struct HiddenMarkovModel {
    pub k: usize,
    pub n_init: usize,
    pub max_iter: usize,
    pub tol: f64,
    pub seed: u64,
    pub vol_floor: f64,
    pub center: [f64; 3],
    pub scale: [f64; 3],
    /// k rows of 3.
    pub means: Vec<Obs>,
    pub vols: Vec<Obs>,
    /// Row-major k x k.
    pub trans: Vec<f64>,
    pub start: Vec<f64>,
    pub loglik: f64,
    /// State -> name, in Python's dict insertion order.
    pub names: Vec<(usize, String)>,
    /// Set when trending comes from the trend observation (see MIN_TREND_GAP).
    pub trend_split: Option<f64>,
}

impl Default for HiddenMarkovModel {
    fn default() -> Self {
        HiddenMarkovModel::new(3, 6, 200, 1e-5, 0, 1e-3)
    }
}

struct EmResult {
    ll: f64,
    means: Vec<Obs>,
    vols: Vec<Obs>,
    trans: Vec<f64>,
    start: Vec<f64>,
}

impl HiddenMarkovModel {
    /// When the two non-stressed states differ in trend by less than this, both are named "calm" and a
    /// non-stressed day is called "trending" when its own trend observation is at least TREND_SPLIT.
    pub const MIN_TREND_GAP: f64 = 0.2;
    pub const TREND_SPLIT: f64 = 1.0;

    pub fn new(n_states: usize, n_init: usize, max_iter: usize, tol: f64, seed: u64, vol_floor: f64) -> Self {
        HiddenMarkovModel {
            k: n_states,
            n_init,
            max_iter,
            tol,
            seed,
            vol_floor,
            center: [f64::NAN; 3],
            scale: [f64::NAN; 3],
            means: vec![],
            vols: vec![],
            trans: vec![],
            start: vec![],
            loglik: f64::NEG_INFINITY,
            names: vec![],
            trend_split: None,
        }
    }

    /// A default model with another seed.
    pub fn with_seed(seed: u64) -> Self {
        HiddenMarkovModel { seed, ..Default::default() }
    }

    pub fn name_of(&self, state: usize) -> &str {
        self.names.iter().find(|(s, _)| *s == state).map(|(_, n)| n.as_str()).expect("state without a name")
    }

    fn z(&self, x: &[Obs]) -> Vec<Obs> {
        x.iter()
            .map(|r| {
                [
                    (r[0] - self.center[0]) / self.scale[0],
                    (r[1] - self.center[1]) / self.scale[1],
                    (r[2] - self.center[2]) / self.scale[2],
                ]
            })
            .collect()
    }

    /// Row-major n x k emission log-likelihoods.
    fn log_emission(z: &[Obs], means: &[Obs], vol: &[Obs]) -> Vec<f64> {
        let k = means.len();
        let logs: Vec<Obs> = vol.iter().map(|v| [(TWO_PI * v[0]).ln(), (TWO_PI * v[1]).ln(), (TWO_PI * v[2]).ln()]).collect();
        let mut out = Vec::with_capacity(z.len() * k);
        for row in z {
            for s in 0..k {
                let mut terms = [0.0; 3];
                for d in 0..3 {
                    let diff = row[d] - means[s][d];
                    terms[d] = diff * diff / vol[s][d] + logs[s][d];
                }
                out.push(-0.5 * np_sum(&terms));
            }
        }
        out
    }

    /// Forward pass: row-major n x k alphas and the log-likelihood.
    fn forward(log_b: &[f64], k: usize, log_start: &[f64], log_trans: &[f64]) -> (Vec<f64>, f64) {
        let n = log_b.len() / k;
        let mut alpha = vec![0.0; n * k];
        for j in 0..k {
            alpha[j] = log_start[j] + log_b[j];
        }
        let mut col = vec![0.0; k];
        for t in 1..n {
            let (prev, cur) = alpha.split_at_mut(t * k);
            let prev = &prev[(t - 1) * k..];
            for j in 0..k {
                for i in 0..k {
                    col[i] = prev[i] + log_trans[i * k + j];
                }
                cur[j] = lse_seq(&col) + log_b[t * k + j];
            }
        }
        let mut buf = Vec::with_capacity(k);
        let ll = if n > 0 { lse_pw(&alpha[(n - 1) * k..], &mut buf) } else { f64::NAN };
        (alpha, ll)
    }

    fn backward(log_b: &[f64], k: usize, log_trans: &[f64]) -> Vec<f64> {
        let n = log_b.len() / k;
        let mut beta = vec![0.0; n * k];
        let mut row = vec![0.0; k];
        let mut buf = Vec::with_capacity(k);
        for t in (0..n.saturating_sub(1)).rev() {
            for i in 0..k {
                for j in 0..k {
                    row[j] = log_trans[i * k + j] + log_b[(t + 1) * k + j] + beta[(t + 1) * k + j];
                }
                beta[t * k + i] = lse_pw(&row, &mut buf);
            }
        }
        beta
    }

    fn em(&self, z: &[Obs], rng: &mut NpRng) -> EmResult {
        let n = z.len();
        let k = self.k;
        let picks = choice_without_replacement(rng, n, k);
        let mut means: Vec<Obs> = picks.iter().map(|&i| z[i]).collect();
        for m in means.iter_mut() {
            for v in m.iter_mut() {
                *v += rng.normal(0.0, 0.1);
            }
        }
        let mut vol: Vec<Obs> = vec![[1.0; 3]; k];
        let mut trans = vec![0.1 / (k as f64 - 1.0); k * k];
        for i in 0..k {
            trans[i * k + i] = 0.9;
        }
        let mut start = vec![1.0 / k as f64; k];
        let mut last = f64::NEG_INFINITY;
        let mut ll = f64::NAN;
        let mut post = vec![0.0; n * k];
        for _ in 0..self.max_iter {
            let log_b = Self::log_emission(z, &means, &vol);
            let log_start: Vec<f64> = start.iter().map(|&x| log_floor(x)).collect();
            let log_trans: Vec<f64> = trans.iter().map(|&x| log_floor(x)).collect();
            let (alpha, l) = Self::forward(&log_b, k, &log_start, &log_trans);
            ll = l;
            let beta = Self::backward(&log_b, k, &log_trans);
            for i in 0..n * k {
                post[i] = (alpha[i] + beta[i] - ll).exp();
            }
            let mut xi = vec![0.0; k * k];
            for t in 0..n.saturating_sub(1) {
                for i in 0..k {
                    let a = alpha[t * k + i];
                    for j in 0..k {
                        let lx = a + log_trans[i * k + j] + log_b[(t + 1) * k + j] + beta[(t + 1) * k + j] - ll;
                        xi[i * k + j] += lx.exp();
                    }
                }
            }
            let s0 = np_sum(&post[..k]);
            start = post[..k].iter().map(|p| p / s0).collect();
            for i in 0..k {
                let row = np_sum(&xi[i * k..(i + 1) * k]);
                let den = np_maximum(row, 1e-12);
                for j in 0..k {
                    trans[i * k + j] = xi[i * k + j] / den;
                }
            }
            let mut weights = vec![0.0; k];
            let mut pz = vec![[0.0; 3]; k];
            let mut pzz = vec![[0.0; 3]; k];
            for t in 0..n {
                for s in 0..k {
                    let p = post[t * k + s];
                    weights[s] += p;
                    for d in 0..3 {
                        pz[s][d] += p * z[t][d];
                        pzz[s][d] += p * (z[t][d] * z[t][d]);
                    }
                }
            }
            for s in 0..k {
                let w = np_maximum(weights[s], 1e-12);
                for d in 0..3 {
                    means[s][d] = pz[s][d] / w;
                }
                for d in 0..3 {
                    let v = pzz[s][d] / w - means[s][d] * means[s][d];
                    vol[s][d] = np_maximum(v, self.vol_floor);
                }
            }
            if ll - last < self.tol {
                break;
            }
            last = ll;
        }
        EmResult { ll, means, vols: vol, trans, start }
    }

    /// Fit by expectation-maximisation from `n_init` starts (Err with fewer than 40 observations).
    pub fn fit(mut self, x: &[Obs]) -> Result<Self, String> {
        let n = x.len();
        if n < 40 {
            return Err("need at least 40 days of observations".into());
        }
        let mut center = [0.0; 3];
        let mut scale = [0.0; 3];
        for d in 0..3 {
            let mut s = 0.0;
            for r in x {
                s += r[d];
            }
            let mean = s / n as f64;
            let mut q = 0.0;
            for r in x {
                let dv = r[d] - mean;
                q += dv * dv;
            }
            let sd = (q / n as f64).sqrt();
            center[d] = mean;
            scale[d] = if sd > 0.0 { sd } else { 1.0 };
        }
        self.center = center;
        self.scale = scale;
        let z = self.z(x);
        let mut rng = NpRng::new(self.seed);
        let mut best: Option<EmResult> = None;
        for _ in 0..self.n_init {
            let result = self.em(&z, &mut rng);
            if best.as_ref().map(|b| result.ll > b.ll).unwrap_or(true) {
                best = Some(result);
            }
        }
        let b = best.ok_or("n_init must be at least one")?;
        self.loglik = b.ll;
        self.means = b.means;
        self.vols = b.vols;
        self.trans = b.trans;
        self.start = b.start;
        self.name_states();
        Ok(self)
    }

    fn name_states(&mut self) {
        let k = self.k;
        // np.argmax: the first maximum, or the first NaN
        let mut stressed = 0;
        let mut best = self.means[0][1] + self.means[0][2];
        for s in 1..k {
            if best.is_nan() {
                break;
            }
            let v = self.means[s][1] + self.means[s][2];
            if v.is_nan() || v > best {
                best = v;
                stressed = s;
            }
        }
        let others: Vec<usize> = (0..k).filter(|&s| s != stressed).collect();
        let keys: Vec<f64> = others.iter().map(|&s| self.means[s][0]).collect();
        let rest: Vec<usize> = argsort(&keys).into_iter().map(|i| others[i]).collect();
        self.names = vec![(stressed, "stressed".to_string())];
        self.trend_split = None;
        if rest.len() >= 2 && self.means[rest[rest.len() - 1]][0] - self.means[rest[0]][0] < Self::MIN_TREND_GAP {
            self.trend_split = Some(Self::TREND_SPLIT);
        } else if let Some(&last) = rest.last() {
            self.names.push((last, "trending".to_string()));
        }
        for s in 0..k {
            if !self.names.iter().any(|(t, _)| *t == s) {
                self.names.push((s, "calm".to_string()));
            }
        }
    }

    fn alphas(&self, x: &[Obs]) -> (Vec<f64>, f64) {
        let log_b = Self::log_emission(&self.z(x), &self.means, &self.vols);
        let log_start: Vec<f64> = self.start.iter().map(|&v| log_floor(v)).collect();
        let log_trans: Vec<f64> = self.trans.iter().map(|&v| log_floor(v)).collect();
        Self::forward(&log_b, self.k, &log_start, &log_trans)
    }

    /// Probability of each state given data up to each day (no look-ahead); row-major n x k.
    pub fn filter(&self, x: &[Obs]) -> Vec<f64> {
        let k = self.k;
        let (alpha, _) = self.alphas(x);
        let mut out = vec![0.0; alpha.len()];
        let mut buf = Vec::with_capacity(k);
        for (t, row) in alpha.chunks(k).enumerate() {
            let l = lse_pw(row, &mut buf);
            for s in 0..k {
                out[t * k + s] = (row[s] - l).exp();
            }
        }
        out
    }

    /// Probability of each state given the whole sample (for study only; it looks ahead).
    pub fn smooth(&self, x: &[Obs]) -> Vec<f64> {
        let log_b = Self::log_emission(&self.z(x), &self.means, &self.vols);
        let log_start: Vec<f64> = self.start.iter().map(|&v| log_floor(v)).collect();
        let log_trans: Vec<f64> = self.trans.iter().map(|&v| log_floor(v)).collect();
        let (alpha, ll) = Self::forward(&log_b, self.k, &log_start, &log_trans);
        let beta = Self::backward(&log_b, self.k, &log_trans);
        alpha.iter().zip(&beta).map(|(a, b)| (a + b - ll).exp()).collect()
    }

    fn row_probs(&self, row: &[f64], trend: Option<f64>) -> RegimeProbs {
        let mut by = [0.0; 3];
        for (state, &p) in row.iter().enumerate() {
            let mut name = self.name_of(state);
            if name == "calm" {
                if let (Some(t), Some(split)) = (trend, self.trend_split) {
                    if t >= split {
                        name = "trending";
                    }
                }
            }
            let i = regime_index(name).expect("unknown regime name");
            by[i] += p;
        }
        by
    }

    /// Probability of each regime name per day (`probs` row-major n x k). With `trend_split` set, pass the
    /// observations: a non-stressed day's probability goes to trending when its trend observation reaches
    /// the split, otherwise to calm.
    pub fn regime_probabilities(&self, probs: &[f64], x: Option<&[Obs]>) -> Vec<RegimeProbs> {
        let n = probs.len() / self.k;
        let trend: Option<&[Obs]> = match (self.trend_split, x) {
            (Some(_), Some(x)) => Some(&x[x.len() - n..]),
            _ => None,
        };
        probs.chunks(self.k).enumerate().map(|(i, row)| self.row_probs(row, trend.map(|t| t[i][0]))).collect()
    }

    /// Regime probabilities for each day from data up to that day (filter, then name).
    pub fn calls(&self, x: &[Obs]) -> Vec<RegimeProbs> {
        self.regime_probabilities(&self.filter(x), Some(x))
    }

    /// `calls(x)[-1]` without the other days' names (same numbers).
    pub fn last_call(&self, x: &[Obs]) -> Option<RegimeProbs> {
        let k = self.k;
        let probs = self.filter(x);
        if probs.is_empty() {
            return None;
        }
        let row = &probs[probs.len() - k..];
        let trend = if self.trend_split.is_some() { Some(x[x.len() - 1][0]) } else { None };
        Some(self.row_probs(row, trend))
    }

    pub fn to_dict(&self) -> Value {
        let k = self.k;
        let mut names = Map::new();
        for (s, n) in &self.names {
            names.insert(s.to_string(), json!(n));
        }
        let trans: Vec<Vec<f64>> = (0..k).map(|i| self.trans[i * k..(i + 1) * k].to_vec()).collect();
        json!({"n_states": k, "center": self.center, "scale": self.scale,
               "means": self.means, "vols": self.vols, "trans": trans,
               "start": self.start, "names": names,
               "trend_split": self.trend_split, "loglik": fnum(self.loglik), "features": FEATURE_NAMES})
    }

    pub fn from_dict(raw: &Value) -> Result<Self, String> {
        let k = raw.i("n_states").ok_or("n_states missing")? as usize;
        let vec_of = |name: &str| -> Result<Vec<f64>, String> {
            raw.get(name)
                .and_then(|v| v.as_array())
                .ok_or_else(|| format!("{name} missing"))
                .map(|a| a.iter().map(|x| x.as_f64().unwrap_or(f64::NAN)).collect())
        };
        let mat_of = |name: &str| -> Result<Vec<Vec<f64>>, String> {
            raw.get(name)
                .and_then(|v| v.as_array())
                .ok_or_else(|| format!("{name} missing"))
                .map(|a| {
                    a.iter()
                        .map(|r| r.as_array().map(|r| r.iter().map(|x| x.as_f64().unwrap_or(f64::NAN)).collect()).unwrap_or_default())
                        .collect()
                })
        };
        let obs = |v: Vec<f64>| -> Result<Obs, String> {
            if v.len() != 3 {
                return Err("three observations expected".into());
            }
            Ok([v[0], v[1], v[2]])
        };
        let mut out = HiddenMarkovModel::new(k, 6, 200, 1e-5, 0, 1e-3);
        out.center = obs(vec_of("center")?)?;
        out.scale = obs(vec_of("scale")?)?;
        out.means = mat_of("means")?.into_iter().map(obs).collect::<Result<_, _>>()?;
        out.vols = mat_of("vols")?.into_iter().map(obs).collect::<Result<_, _>>()?;
        out.trans = mat_of("trans")?.into_iter().flatten().collect();
        out.start = vec_of("start")?;
        out.names = raw
            .get("names")
            .and_then(|v| v.as_object())
            .ok_or("names missing")?
            .iter()
            .map(|(s, n)| Ok((s.parse::<usize>().map_err(|e| e.to_string())?, n.as_str().unwrap_or("").to_string())))
            .collect::<Result<_, String>>()?;
        out.trend_split = raw.f("trend_split");
        out.loglik = raw.f("loglik").unwrap_or(f64::NEG_INFINITY);
        if out.means.len() != k || out.vols.len() != k || out.trans.len() != k * k || out.start.len() != k {
            return Err("model arrays do not match n_states".into());
        }
        Ok(out)
    }

    pub fn describe(&self) -> Value {
        let k = self.k;
        let mut names: Vec<String> = (0..k).map(|s| self.name_of(s).to_string()).collect();
        if self.trend_split.is_some() {
            // two volatility levels both named calm: tell them apart
            let calm: Vec<usize> = (0..k).filter(|&s| names[s] == "calm").collect();
            let keys: Vec<f64> = calm.iter().map(|&s| self.means[s][1]).collect();
            let order: Vec<usize> = argsort(&keys).into_iter().map(|i| calm[i]).collect();
            for (label, s) in ["calm (quiet)", "calm (normal)"].iter().zip(order) {
                names[s] = label.to_string();
            }
        }
        let mut states = Map::new();
        for s in 0..k {
            let mut means = Map::new();
            for d in 0..3 {
                means.insert(FEATURE_NAMES[d].into(), fnum(self.means[s][d] * self.scale[d] + self.center[d]));
            }
            states.insert(names[s].clone(), json!({"means": means, "stay_probability": fnum(self.trans[s * k + s])}));
        }
        json!({"trend_split": self.trend_split, "states": states, "loglik": fnum(self.loglik)})
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RegimeCall {
    pub day: String,
    pub regime: &'static str,
    pub probability: f64,
    pub probabilities: RegimeProbs,
}

impl RegimeCall {
    pub fn from_probs(day: &str, probs: RegimeProbs) -> RegimeCall {
        let top = top_regime(&probs);
        RegimeCall { day: day.to_string(), regime: REGIMES[top], probability: probs[top], probabilities: probs }
    }

    pub fn to_json(&self) -> Value {
        json!({"day": self.day, "regime": self.regime, "probability": fnum(self.probability),
               "probabilities": probs_json(&self.probabilities)})
    }
}

/// A regime given as a name or a RegimeCall (Python accepts both).
pub trait AsRegime {
    fn regime_name(&self) -> &str;
}

impl AsRegime for &str {
    fn regime_name(&self) -> &str {
        self
    }
}

impl AsRegime for String {
    fn regime_name(&self) -> &str {
        self
    }
}

impl AsRegime for RegimeCall {
    fn regime_name(&self) -> &str {
        self.regime
    }
}

/// Today's regime and its probability from the filtered state probabilities (fits a fresh model when none
/// is given).
pub fn current_regime(bars: &[Bar], model: Option<&HiddenMarkovModel>) -> Result<RegimeCall, String> {
    let (days, x) = regime_observations(bars);
    let fitted;
    let model = match model {
        Some(m) => m,
        None => {
            fitted = HiddenMarkovModel::default().fit(&x)?;
            &fitted
        }
    };
    let probs = model.last_call(&x).ok_or("no observations")?;
    Ok(RegimeCall::from_probs(days.last().ok_or("no observations")?, probs))
}

/// {day: RegimeCall} where each day's regime comes from a model fitted and filtered on data up to that day
/// (Python defaults: warmup 120, refit_every 40, seed 0).
pub fn regimes_without_look_ahead(bars: &[Bar], warmup: usize, refit_every: usize, seed: u64) -> Result<DayMap<RegimeCall>, String> {
    let (days, x) = regime_observations(bars);
    let mut out = DayMap::new();
    let mut i = warmup;
    while i < days.len() {
        // A model fitted at day i serves days i .. i + refit_every - 1; filtering a prefix gives the same
        // alphas as filtering the longer sample, so one pass serves the whole block.
        let model = HiddenMarkovModel::with_seed(seed).fit(&x[..i + 1])?;
        let end = (i + refit_every).min(days.len());
        let probs = model.filter(&x[..end]);
        let k = model.k;
        for j in i..end {
            let trend = if model.trend_split.is_some() { Some(x[j][0]) } else { None };
            let p = model.row_probs(&probs[j * k..(j + 1) * k], trend);
            out.insert(days[j].clone(), RegimeCall::from_probs(&days[j], p));
        }
        i = end;
    }
    Ok(out)
}

/// Regime known at entry on each day: the previous day's call (today's needs today's close).
pub fn regimes_for_entry<V: AsRegime>(calls: &DayMap<V>, bars: &[Bar]) -> DayMap<String> {
    let mut out = DayMap::new();
    for w in bars.windows(2) {
        if let Some(c) = calls.get(&w[0].day) {
            out.insert(w[1].day.clone(), c.regime_name().to_string());
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq)]
pub struct RulesComparison {
    pub days: usize,
    pub agreement_with_rules: f64,
    /// Present when true regimes were given: (model vs truth, rules vs truth).
    pub truth: Option<(f64, f64)>,
}

impl RulesComparison {
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("days".into(), json!(self.days));
        m.insert("agreement_with_rules".into(), fnum(self.agreement_with_rules));
        if let Some((a, b)) = self.truth {
            m.insert("model_vs_truth".into(), fnum(a));
            m.insert("rules_vs_truth".into(), fnum(b));
        }
        Value::Object(m)
    }
}

/// Agreement of the model with the rule-based baseline, and with true regimes when known.
pub fn compare_with_rules<V: AsRegime, T: AsRegime>(bars: &[Bar], calls: &DayMap<V>, truth: Option<&DayMap<T>>) -> RulesComparison {
    let rules = rule_regime_default(bars);
    let days: Vec<&String> = calls.keys().filter(|d| rules.contains_key(*d)).collect();
    let frac = |hits: usize, n: usize| if n > 0 { hits as f64 / n as f64 } else { f64::NAN };
    let agree = days.iter().filter(|d| calls[**d].regime_name() == rules[**d]).count();
    let mut out = RulesComparison { days: days.len(), agreement_with_rules: frac(agree, days.len()), truth: None };
    if let Some(truth) = truth.filter(|t| !t.is_empty()) {
        let common: Vec<&&String> = days.iter().filter(|d| truth.contains_key(**d)).collect();
        let m = common.iter().filter(|d| calls[***d].regime_name() == truth[***d].regime_name()).count();
        let r = common.iter().filter(|d| rules[***d] == truth[***d].regime_name()).count();
        out.truth = Some((frac(m, common.len()), frac(r, common.len())));
    }
    out
}

#[derive(Clone, Debug, PartialEq)]
pub struct RegimeSeparation {
    pub n_a: usize,
    pub n_b: usize,
    pub mean_a: Option<f64>,
    pub mean_b: Option<f64>,
    pub difference: f64,
    pub t: f64,
}

impl RegimeSeparation {
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("n_a".into(), json!(self.n_a));
        m.insert("n_b".into(), json!(self.n_b));
        if let (Some(a), Some(b)) = (self.mean_a, self.mean_b) {
            m.insert("mean_a".into(), fnum(a));
            m.insert("mean_b".into(), fnum(b));
        }
        m.insert("difference".into(), fnum(self.difference));
        m.insert("t".into(), fnum(self.t));
        Value::Object(m)
    }
}

/// How differently trades behaved in two regimes: difference in mean P and L and Welch's t. `trades` gives
/// each trade's (regime, P and L).
pub fn regime_separation<'a, I: IntoIterator<Item = (&'a str, f64)>>(trades: I, a: &str, b: &str) -> RegimeSeparation {
    let (mut xa, mut xb) = (vec![], vec![]);
    for (regime, gd) in trades {
        if regime == a {
            xa.push(gd);
        }
        if regime == b {
            xb.push(gd);
        }
    }
    if xa.len() < 3 || xb.len() < 3 {
        return RegimeSeparation { n_a: xa.len(), n_b: xb.len(), mean_a: None, mean_b: None, difference: f64::NAN, t: f64::NAN };
    }
    let se = (np_var(&xa, 1) / xa.len() as f64 + np_var(&xb, 1) / xb.len() as f64).sqrt();
    let (ma, mb) = (np_mean(&xa), np_mean(&xb));
    let diff = ma - mb;
    RegimeSeparation {
        n_a: xa.len(),
        n_b: xb.len(),
        mean_a: Some(ma),
        mean_b: Some(mb),
        difference: diff,
        t: if se > 0.0 { diff / se } else { f64::INFINITY },
    }
}

/// The regime model trained on the real Nifty history (trained/regime.json), for real stored bars only.
pub fn trained_regime_model(bars: &[Bar]) -> Option<HiddenMarkovModel> {
    if !is_real_history(bars) {
        return None;
    }
    let raw = dcore::trained::load_model_json("regime")?;
    HiddenMarkovModel::from_dict(raw.get("model")?).ok()
}

/// The trained model on the real history, otherwise a fresh fit on `x` (the observations of `bars`).
pub fn regime_model_for(bars: &[Bar], x: &[Obs], seed: u64) -> Result<HiddenMarkovModel, String> {
    match trained_regime_model(bars) {
        Some(m) => Ok(m),
        None => HiddenMarkovModel::with_seed(seed).fit(x),
    }
}

/// A fitted regime model with the days and observations it was built from.
#[derive(Clone, Debug)]
pub struct RegimeModelHit {
    pub model: HiddenMarkovModel,
    pub days: Vec<String>,
    pub x: Vec<Obs>,
}

type ModelKey = (usize, usize, String, u64, u64);
static MODEL_CACHE: Lazy<Mutex<HashMap<ModelKey, Arc<RegimeModelHit>>>> = Lazy::new(|| Mutex::new(HashMap::new()));

/// Fitted regime model (with its days and observations) reused while the same bars are passed.
pub fn regime_model_cached(bars: &[Bar], seed: u64) -> Result<Arc<RegimeModelHit>, String> {
    let key = (
        crate::util::bars_fingerprint(bars) as usize,
        bars.len(),
        bars.last().map(|b| b.day.clone()).unwrap_or_default(),
        bars.last().map(|b| b.close.to_bits()).unwrap_or(0),
        seed,
    );
    if let Some(hit) = MODEL_CACHE.lock().get(&key) {
        return Ok(hit.clone());
    }
    let (days, x) = regime_observations(bars);
    let model = regime_model_for(bars, &x, seed)?;
    let hit = Arc::new(RegimeModelHit { model, days, x });
    let mut cache = MODEL_CACHE.lock();
    if cache.len() > 16 {
        cache.clear();
    }
    cache.insert(key, hit.clone());
    Ok(hit)
}

/// Output of `regime_view`.
#[derive(Clone, Debug, PartialEq)]
pub struct RegimeView {
    pub day: String,
    pub regime: &'static str,
    pub probability: f64,
    pub probabilities: RegimeProbs,
    pub rules: Option<&'static str>,
    pub model: Value,
}

impl RegimeView {
    pub fn to_json(&self) -> Value {
        json!({"day": self.day, "regime": self.regime, "probability": fnum(self.probability),
               "probabilities": probs_json(&self.probabilities), "rules": self.rules, "model": self.model})
    }
}

/// Today's regime from the model with its probability, and the rule-based baseline (None under 60 bars).
pub fn regime_view(bars: &[Bar]) -> Result<Option<RegimeView>, String> {
    if bars.len() < 60 {
        return Ok(None);
    }
    let hit = regime_model_cached(bars, 0)?;
    let probs = hit.model.last_call(&hit.x).ok_or("no observations")?;
    let call = RegimeCall::from_probs(hit.days.last().ok_or("no observations")?, probs);
    Ok(Some(RegimeView {
        day: call.day,
        regime: call.regime,
        probability: call.probability,
        probabilities: probs,
        rules: rule_regime_last(bars),
        model: hit.model.describe(),
    }))
}
