//! Step 9: premium model upgrade (premium_model.py).
//!
//! Predicts the change in each option's IV over `ahead` sessions (the premium follows through the pricing
//! engine). StagedTrees is the numpy-only sequential gradient-boosted tree ensemble; PremiumModel puts the
//! chain features and the ensemble together; `walk_forward_validation` checks it against "IV unchanged";
//! `synthetic_iv_history` is a market with learnable IV dynamics for the tests.

use std::collections::HashMap;
use std::sync::Arc;

use chrono::{Duration, NaiveDate};
use dcore::clock::{date_iso, is_operating_day, localize, session_bounds, tau_years, Dt, Holidays};
use dcore::config::Settings;
use dcore::model::{finite, strike_key, ChainFrame, ChainRow, Kind};
use dcore::num::{np_mean, np_quantiles, np_std, np_sum, py_max, py_round, py_round0, py_round_int, searchsorted};
use dcore::pyjson::fnum;
use dcore::pyrand::NpRng;
use once_cell::sync::OnceCell;
use quant::analyzer::{analyze, put_call_ratio, AnalyzeOptions};
use quant::pricing::{atm_iv, black_76_value, PricedChain, PricedRow};
use quant::util::{argsort, fmt_f, fmt_g, fmt_pct, Bar};
use quant::volatility::{daily_variances, is_real_history, rule_regime_default, HARRVForecaster};
use serde_json::{json, Map, Value};
use sim::harness::bars_from_history;
use strat::strategies::Leg;

pub const FEATURES: [&str; 23] = [
    "vix", "vix_change", "forecast_vol", "gap", "atm_gap", "iv", "curve_gap", "value_gap_pct", "regime",
    "days_to_expiry", "moneyness", "moneyness_sd", "kind", "move_1d", "move_5d", "oi_change", "pcr_oi",
    "pcr_oi_change", "wall_distance_pct", "trough_distance_pct", "extremum_distance_pct", "queue_imbalance",
    "curve_asymmetry",
];
pub const NF: usize = FEATURES.len();
pub const DAY_BUCKETS: [(f64, f64); 4] = [(0.0, 2.0), (2.0, 5.0), (5.0, 10.0), (10.0, f64::INFINITY)];

/// `REGIME_CODES.get(name, nan)`.
pub fn regime_code(name: Option<&str>) -> f64 {
    match name {
        Some("calm") => 0.0,
        Some("trending") => 1.0,
        Some("stressed") => 2.0,
        _ => f64::NAN,
    }
}

/// The day bucket label of a number of days to expiry.
pub fn bucket(days: f64) -> String {
    for (lo, hi) in DAY_BUCKETS {
        if lo <= days && days < hi {
            return if hi.is_infinite() { format!("{}+ days", fmt_g(lo)) } else { format!("{}-{} days", fmt_g(lo), fmt_g(hi)) };
        }
    }
    "n/a".into()
}

// --------------------------------------------------------------------------------------------
// Sequential gradient-boosted trees
// --------------------------------------------------------------------------------------------

/// One small regression tree (node arrays; `feat` -1 at leaves; `value` already scaled by the learning rate).
#[derive(Clone, Debug, PartialEq)]
pub struct Tree {
    pub feat: Vec<i64>,
    pub thr: Vec<f64>,
    pub nan_left: Vec<bool>,
    pub left: Vec<i64>,
    pub right: Vec<i64>,
    pub value: Vec<f64>,
}

impl Tree {
    /// The leaf value for one row of features.
    #[inline]
    pub fn predict_row(&self, x: &[f64]) -> f64 {
        let mut node = 0usize;
        loop {
            let f = self.feat[node];
            if f < 0 {
                return self.value[node];
            }
            let v = x[f as usize];
            let go_left = if v.is_finite() { v <= self.thr[node] } else { self.nan_left[node] };
            node = if go_left { self.left[node] } else { self.right[node] } as usize;
        }
    }

    pub fn to_dict(&self) -> Value {
        json!({"feat": self.feat, "thr": self.thr.iter().map(|&x| fnum(x)).collect::<Vec<_>>(),
               "nan_left": self.nan_left.iter().map(|&b| b as i64).collect::<Vec<_>>(),
               "left": self.left, "right": self.right,
               "value": self.value.iter().map(|&x| fnum(x)).collect::<Vec<_>>()})
    }

    pub fn from_dict(raw: &Value) -> Result<Tree, String> {
        let ints = |k: &str| -> Result<Vec<i64>, String> {
            raw.get(k)
                .and_then(Value::as_array)
                .ok_or_else(|| format!("tree without {k}"))?
                .iter()
                .map(|v| v.as_i64().or_else(|| v.as_f64().map(|x| x as i64)).ok_or_else(|| format!("bad {k}")))
                .collect()
        };
        let floats = |k: &str| -> Result<Vec<f64>, String> {
            Ok(raw
                .get(k)
                .and_then(Value::as_array)
                .ok_or_else(|| format!("tree without {k}"))?
                .iter()
                .map(|v| v.as_f64().unwrap_or(f64::NAN))
                .collect())
        };
        let nan_left = raw
            .get("nan_left")
            .and_then(Value::as_array)
            .ok_or("tree without nan_left")?
            .iter()
            .map(dcore::pyjson::truthy)
            .collect();
        Ok(Tree { feat: ints("feat")?, thr: floats("thr")?, nan_left, left: ints("left")?, right: ints("right")?, value: floats("value")? })
    }
}

/// The parameters of a StagedTrees (Python's keyword defaults).
#[derive(Clone, Debug, PartialEq)]
pub struct TreeParams {
    pub n_trees: usize,
    pub learning_rate: f64,
    pub max_depth: usize,
    pub min_leaf: usize,
    pub bins: usize,
    pub subsample: f64,
    pub l2: f64,
    pub early_stop: usize,
    pub valid_share: f64,
    pub clip: f64,
    pub refit_all: bool,
    pub seed: u64,
}

impl Default for TreeParams {
    fn default() -> Self {
        TreeParams {
            n_trees: 300,
            learning_rate: 0.05,
            max_depth: 3,
            min_leaf: 40,
            bins: 32,
            subsample: 0.8,
            l2: 1.0,
            early_stop: 30,
            valid_share: 0.15,
            clip: 0.005,
            refit_all: true,
            seed: 0,
        }
    }
}

impl TreeParams {
    pub fn to_json(&self) -> Value {
        json!({"n_trees": self.n_trees, "learning_rate": self.learning_rate, "max_depth": self.max_depth,
               "min_leaf": self.min_leaf, "bins": self.bins, "subsample": self.subsample, "l2": self.l2,
               "early_stop": self.early_stop, "valid_share": self.valid_share, "clip": self.clip,
               "refit_all": self.refit_all, "seed": self.seed})
    }

    pub fn from_json(raw: &Value) -> TreeParams {
        let d = TreeParams::default();
        let u = |k: &str, dv: usize| raw.get(k).and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|x| x as u64))).map(|x| x as usize).unwrap_or(dv);
        let f = |k: &str, dv: f64| raw.get(k).and_then(Value::as_f64).unwrap_or(dv);
        TreeParams {
            n_trees: u("n_trees", d.n_trees),
            learning_rate: f("learning_rate", d.learning_rate),
            max_depth: u("max_depth", d.max_depth),
            min_leaf: u("min_leaf", d.min_leaf),
            bins: u("bins", d.bins),
            subsample: f("subsample", d.subsample),
            l2: f("l2", d.l2),
            early_stop: u("early_stop", d.early_stop),
            valid_share: f("valid_share", d.valid_share),
            clip: f("clip", d.clip),
            refit_all: raw.get("refit_all").map(dcore::pyjson::truthy).unwrap_or(d.refit_all),
            seed: u("seed", d.seed as usize) as u64,
        }
    }
}

/// A row-major feature matrix (`rows` x `cols`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Matrix {
    pub data: Vec<f64>,
    pub cols: usize,
}

impl Matrix {
    pub fn new(cols: usize) -> Matrix {
        Matrix { data: vec![], cols }
    }
    pub fn from_rows(rows: &[Vec<f64>], cols: usize) -> Matrix {
        let mut data = Vec::with_capacity(rows.len() * cols);
        for r in rows {
            data.extend_from_slice(r);
        }
        Matrix { data, cols }
    }
    pub fn rows(&self) -> usize {
        if self.cols == 0 {
            0
        } else {
            self.data.len() / self.cols
        }
    }
    #[inline]
    pub fn row(&self, i: usize) -> &[f64] {
        &self.data[i * self.cols..(i + 1) * self.cols]
    }
    pub fn push(&mut self, row: &[f64]) {
        self.data.extend_from_slice(row);
    }
    pub fn col(&self, f: usize) -> Vec<f64> {
        (0..self.rows()).map(|i| self.data[i * self.cols + f]).collect()
    }
    pub fn take(&self, idx: &[usize]) -> Matrix {
        let mut data = Vec::with_capacity(idx.len() * self.cols);
        for &i in idx {
            data.extend_from_slice(self.row(i));
        }
        Matrix { data, cols: self.cols }
    }
    pub fn mask(&self, keep: &[bool]) -> Matrix {
        let idx: Vec<usize> = keep.iter().enumerate().filter(|(_, k)| **k).map(|(i, _)| i).collect();
        self.take(&idx)
    }
}

fn gather(a: &[f64], idx: &[usize]) -> Vec<f64> {
    idx.iter().map(|&i| a[i]).collect()
}

/// `np.average(a, weights=w)`.
fn np_average(a: &[f64], w: Option<&[f64]>) -> f64 {
    match w {
        None => np_mean(a),
        Some(w) => {
            let prod: Vec<f64> = a.iter().zip(w).map(|(x, y)| x * y).collect();
            np_sum(&prod) / np_sum(w)
        }
    }
}

/// Sequential gradient-boosted regression trees with squared error (Python's numpy-only "StagedTrees").
#[derive(Clone, Debug, PartialEq)]
pub struct StagedTrees {
    pub params: TreeParams,
    pub base: f64,
    pub trees: Vec<Tree>,
    pub profit: Vec<f64>,
    pub valid_curve: Vec<f64>,
}

impl Default for StagedTrees {
    fn default() -> Self {
        StagedTrees::new(TreeParams::default())
    }
}

struct Grower<'a> {
    p: &'a TreeParams,
    binned: &'a [Vec<i64>],
    edges: &'a [Vec<f64>],
    resid: &'a [f64],
    h: Option<&'a [f64]>,
    profit: &'a mut Vec<f64>,
    tree: Tree,
}

impl Grower<'_> {
    fn best_split(&self, g: &[f64], rows: &[usize], big_g: f64, n: usize) -> Option<(usize, usize, bool, f64)> {
        let l2 = self.p.l2;
        let min_leaf = self.p.min_leaf as f64;
        let big_h = match self.h {
            Some(h) => np_sum(&gather(h, rows)),
            None => n as f64,
        };
        let nf = n as f64;
        let parent = big_g * big_g / (big_h + l2);
        let mut best: Option<(usize, usize, bool, f64)> = None;
        let mut best_profit = 1e-12;
        let hrows = self.h.map(|h| gather(h, rows));
        for (f, e) in self.edges.iter().enumerate() {
            let m = e.len();
            if m == 0 {
                continue;
            }
            let col = &self.binned[f];
            let mut hg = vec![0.0; m + 2];
            let mut hn = vec![0.0; m + 2];
            let mut hh_own = vec![0.0; m + 2];
            for (k, &r) in rows.iter().enumerate() {
                let b = col[r] as usize;
                hg[b] += g[k];
                hn[b] += 1.0;
                if let Some(hr) = &hrows {
                    hh_own[b] += hr[k];
                }
            }
            let hh = if hrows.is_some() { &hh_own } else { &hn };
            let (mg, mn, mh) = (hg[m + 1], hn[m + 1], hh[m + 1]);
            let options: &[bool] = if mn > 0.0 { &[false, true] } else { &[false] };
            for &nan_left in options {
                let (mut cg, mut cn, mut ch) = (0.0, 0.0, 0.0);
                let mut best_j: Option<(usize, f64)> = None;
                let mut any_ok = false;
                for j in 0..m {
                    cg += hg[j];
                    cn += hn[j];
                    ch += hh[j];
                    let (lg, ln, lh) = if nan_left { (cg + mg, cn + mn, ch + mh) } else { (cg + 0.0, cn + 0.0, ch + 0.0) };
                    let (rg, rn, rh) = (big_g - lg, nf - ln, big_h - lh);
                    let ok = ln >= min_leaf && rn >= min_leaf;
                    any_ok |= ok;
                    let profit = if ok { lg * lg / (lh + l2) + rg * rg / (rh + l2) - parent } else { f64::NEG_INFINITY };
                    // np.argmax: the first maximum (a NaN wins at once)
                    match best_j {
                        None => best_j = Some((j, profit)),
                        Some((_, bp)) => {
                            if !bp.is_nan() && (profit > bp || profit.is_nan()) {
                                best_j = Some((j, profit));
                            }
                        }
                    }
                }
                if !any_ok {
                    continue;
                }
                let (j, pj) = best_j.expect("m > 0");
                if pj > best_profit {
                    best_profit = pj;
                    best = Some((f, j, nan_left, pj));
                }
            }
        }
        best
    }

    fn grow(&mut self, idx: Vec<usize>, depth: usize) -> i64 {
        let i = self.tree.feat.len();
        let g = gather(self.resid, &idx);
        let big_g = np_sum(&g);
        let n = idx.len();
        let big_h = match self.h {
            Some(h) => np_sum(&gather(h, &idx)),
            None => n as f64,
        };
        self.tree.feat.push(-1);
        self.tree.thr.push(0.0);
        self.tree.nan_left.push(false);
        self.tree.left.push(-1);
        self.tree.right.push(-1);
        self.tree.value.push(self.p.learning_rate * big_g / (big_h + self.p.l2));
        if depth >= self.p.max_depth || n < 2 * self.p.min_leaf {
            return i as i64;
        }
        let Some((f, j, nl, gn)) = self.best_split(&g, &idx, big_g, n) else { return i as i64 };
        let missing = self.edges[f].len() as i64 + 1;
        let col = &self.binned[f];
        let (mut li, mut ri) = (Vec::new(), Vec::new());
        for &r in &idx {
            let b = col[r];
            if b <= j as i64 || (b == missing && nl) {
                li.push(r);
            } else {
                ri.push(r);
            }
        }
        self.tree.feat[i] = f as i64;
        self.tree.thr[i] = self.edges[f][j];
        self.tree.nan_left[i] = nl;
        self.profit[f] += gn;
        let l = self.grow(li, depth + 1);
        let r = self.grow(ri, depth + 1);
        self.tree.left[i] = l;
        self.tree.right[i] = r;
        i as i64
    }
}

impl StagedTrees {
    pub fn new(params: TreeParams) -> StagedTrees {
        StagedTrees { params, base: 0.0, trees: vec![], profit: vec![], valid_curve: vec![] }
    }

    fn edges(&self, x: &Matrix) -> Vec<Vec<f64>> {
        let qs_all = dcore::num::np_linspace(0.0, 1.0, self.params.bins + 1);
        let qs = &qs_all[1..qs_all.len() - 1];
        (0..x.cols)
            .map(|f| {
                let col: Vec<f64> = x.col(f).into_iter().filter(|v| v.is_finite()).collect();
                if col.is_empty() {
                    return vec![];
                }
                let mut q = np_quantiles(&col, qs);
                q.sort_by(|a, b| a.total_cmp(b));
                q.dedup();
                q
            })
            .collect()
    }

    fn bin(x: &Matrix, edges: &[Vec<f64>]) -> Vec<Vec<i64>> {
        edges
            .iter()
            .enumerate()
            .map(|(f, e)| {
                (0..x.rows())
                    .map(|i| {
                        let v = x.data[i * x.cols + f];
                        if v.is_finite() {
                            searchsorted(e, v, false) as i64
                        } else {
                            e.len() as i64 + 1
                        }
                    })
                    .collect()
            })
            .collect()
    }

    fn predict_into(&self, tree: &Tree, x: &Matrix, out: &mut [f64]) {
        for (i, o) in out.iter_mut().enumerate() {
            *o += tree.predict_row(x.row(i));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn train(
        &mut self,
        x: &Matrix,
        y: &[f64],
        valid: Option<(&Matrix, &[f64])>,
        n_trees: Option<usize>,
        w: Option<&[f64]>,
        wv: Option<&[f64]>,
    ) -> usize {
        let n_trees = n_trees.unwrap_or(self.params.n_trees);
        let mut rng = NpRng::new(self.params.seed);
        let edges = self.edges(x);
        let binned = Self::bin(x, &edges);
        self.base = np_average(y, w);
        self.trees = vec![];
        self.profit = vec![0.0; x.cols];
        let mut pred = vec![self.base; y.len()];
        let mut pv = valid.map(|(_, yv)| vec![self.base; yv.len()]);
        let (mut best_n, mut best_err) = (0usize, f64::INFINITY);
        if let Some((_, yv)) = valid {
            let sq: Vec<f64> = yv.iter().map(|v| (v - self.base).powi(2)).collect();
            best_err = np_average(&sq, wv);
            self.valid_curve = vec![best_err];
        } else {
            self.valid_curve = vec![];
        }
        let all_rows: Vec<usize> = (0..y.len()).collect();
        let p = self.params.clone();
        for t in 0..n_trees {
            let resid: Vec<f64> = match w {
                Some(w) => y.iter().zip(&pred).zip(w).map(|((a, b), c)| (a - b) * c).collect(),
                None => y.iter().zip(&pred).map(|(a, b)| a - b).collect(),
            };
            let mut rows: Vec<usize> = if p.subsample < 1.0 {
                let r = rng.random_vec(y.len());
                all_rows.iter().copied().filter(|&i| r[i] < p.subsample).collect()
            } else {
                all_rows.clone()
            };
            if rows.len() < 2 * p.min_leaf {
                rows = all_rows.clone();
            }
            let mut profit = std::mem::take(&mut self.profit);
            let tree = {
                let mut g = Grower {
                    p: &p,
                    binned: &binned,
                    edges: &edges,
                    resid: &resid,
                    h: w,
                    profit: &mut profit,
                    tree: Tree { feat: vec![], thr: vec![], nan_left: vec![], left: vec![], right: vec![], value: vec![] },
                };
                g.grow(rows, 0);
                g.tree
            };
            self.profit = profit;
            self.predict_into(&tree, x, &mut pred);
            if let (Some((xv, yv)), Some(pv)) = (valid, pv.as_mut()) {
                self.predict_into(&tree, xv, pv);
                let sq: Vec<f64> = yv.iter().zip(pv.iter()).map(|(a, b)| (a - b).powi(2)).collect();
                let err = np_average(&sq, wv);
                self.valid_curve.push(err);
                self.trees.push(tree);
                if err < best_err - 1e-15 {
                    best_err = err;
                    best_n = t + 1;
                } else if p.early_stop > 0 && t + 1 - best_n >= p.early_stop {
                    break;
                }
            } else {
                self.trees.push(tree);
            }
        }
        if valid.is_some() {
            best_n
        } else {
            self.trees.len()
        }
    }

    /// Fit on rows sorted by time. `weights`: one per row (rows whose weight is not finite and positive are
    /// left out); None: all equal. An Err is Python's ValueError (too few rows).
    pub fn fit(mut self, x: &Matrix, y: &[f64], weights: Option<&[f64]>) -> Result<StagedTrees, String> {
        let mut keep: Vec<bool> = y.iter().map(|v| v.is_finite()).collect();
        let mut w: Option<Vec<f64>> = None;
        if let Some(wt) = weights {
            for (k, v) in keep.iter_mut().zip(wt) {
                *k = *k && v.is_finite() && *v > 0.0;
            }
            let kept: Vec<f64> = wt.iter().zip(&keep).filter(|(_, k)| **k).map(|(v, _)| *v).collect();
            let m = np_mean(&kept);
            w = Some(kept.iter().map(|v| v / m).collect());
        }
        let x = x.mask(&keep);
        let mut y: Vec<f64> = y.iter().zip(&keep).filter(|(_, k)| **k).map(|(v, _)| *v).collect();
        let p = self.params.clone();
        if y.len() < 4 * p.min_leaf {
            return Err(format!("need at least {} rows, have {}", 4 * p.min_leaf, y.len()));
        }
        if p.clip != 0.0 {
            let q = np_quantiles(&y, &[p.clip, 1.0 - p.clip]);
            let (lo, hi) = (q[0], q[1]);
            for v in y.iter_mut() {
                *v = dcore::num::np_minimum(dcore::num::np_maximum(*v, lo), hi);
            }
        }
        let n = y.len();
        let cut = (n as f64 * (1.0 - p.valid_share)) as usize;
        if p.early_stop > 0 && p.valid_share > 0.0 && cut >= 4 * p.min_leaf && n - cut >= p.min_leaf {
            let idx_t: Vec<usize> = (0..cut).collect();
            let idx_v: Vec<usize> = (cut..n).collect();
            let (xt, xv) = (x.take(&idx_t), x.take(&idx_v));
            let (wt, wv) = match &w {
                Some(w) => (Some(&w[..cut]), Some(&w[cut..])),
                None => (None, None),
            };
            let best_n = self.train(&xt, &y[..cut], Some((&xv, &y[cut..])), None, wt, wv);
            if p.refit_all {
                let curve = std::mem::take(&mut self.valid_curve);
                self.train(&x, &y, None, Some(best_n), w.as_deref(), None);
                self.valid_curve = curve;
            } else {
                self.trees.truncate(best_n);
            }
        } else {
            self.train(&x, &y, None, None, w.as_deref(), None);
        }
        Ok(self)
    }

    /// Prediction for one row.
    #[inline]
    pub fn predict_row(&self, x: &[f64]) -> f64 {
        let mut out = self.base;
        for t in &self.trees {
            out += t.predict_row(x);
        }
        out
    }

    pub fn predict(&self, x: &Matrix) -> Vec<f64> {
        let mut out = vec![self.base; x.rows()];
        for t in &self.trees {
            self.predict_into(t, x, &mut out);
        }
        out
    }

    pub fn to_dict(&self) -> Value {
        json!({"params": self.params.to_json(), "base": fnum(self.base),
               "profit": self.profit.iter().map(|&x| fnum(x)).collect::<Vec<_>>(),
               "trees": self.trees.iter().map(Tree::to_dict).collect::<Vec<_>>()})
    }

    pub fn from_dict(raw: &Value) -> Result<StagedTrees, String> {
        let mut out = StagedTrees::new(TreeParams::from_json(raw.get("params").unwrap_or(&Value::Null)));
        out.base = raw.get("base").and_then(Value::as_f64).ok_or("trees without base")?;
        out.profit = raw.get("profit").and_then(Value::as_array).map(|a| a.iter().map(|v| v.as_f64().unwrap_or(f64::NAN)).collect()).unwrap_or_default();
        out.trees = raw.get("trees").and_then(Value::as_array).ok_or("no trees")?.iter().map(Tree::from_dict).collect::<Result<_, _>>()?;
        Ok(out)
    }
}

// --------------------------------------------------------------------------------------------
// Features
// --------------------------------------------------------------------------------------------

/// The option on the outer side of the futures carries the IV of a strike.
pub fn outer_kind(strike: f64, fwd: f64) -> Kind {
    if strike >= fwd {
        Kind::Upper
    } else {
        Kind::Lower
    }
}

/// `_forecast_fn`: a HAR-RV forecaster fitted on the bars before today (None under 40 bars or when the fit fails).
pub fn forecast_fn(bars_before: &[Bar]) -> Option<HARRVForecaster> {
    if bars_before.len() < 40 {
        return None;
    }
    HARRVForecaster::default().fit(bars_before).ok()
}

/// Expiry-level features at one moment.
#[derive(Clone, Debug, PartialEq)]
pub struct ExpiryContext {
    pub vix: f64,
    pub vix_change: f64,
    pub forecast_vol: f64,
    pub atm_gap: f64,
    pub regime: f64,
    pub days: f64,
    pub tau: f64,
    pub fwd: f64,
    pub move_1d: f64,
    pub move_5d: f64,
    pub oi_change: HashMap<(i64, Kind), f64>,
    pub pcr_oi: f64,
    pub pcr_oi_change: f64,
    pub wall_distance_pct: f64,
    pub trough_distance_pct: f64,
    pub extremum_distance_pct: f64,
    pub queue_imbalance: f64,
    pub curve_asymmetry: f64,
}

/// Expiry-level features at one moment. `bars_before`: daily bars before today; `prev`: the previous session
/// close's PricedChain; `forecaster`: a fitted forecaster or None.
#[allow(clippy::too_many_arguments)]
pub fn expiry_context(
    priced: &PricedChain,
    expiry: NaiveDate,
    prev: Option<&PricedChain>,
    bars_before: &[Bar],
    spot: f64,
    regime: Option<&str>,
    forecaster: Option<&HARRVForecaster>,
    cfg: &Settings,
) -> Option<ExpiryContext> {
    let tau = *priced.taus.get(&expiry)?;
    if tau <= 0.0 {
        return None;
    }
    let days = tau * cfg.year_days;
    let fwd = priced.futures[&expiry];
    let sessions = 1i64.max(py_round0(days * 5.0 / 7.0) as i64);
    let fvar = match forecaster {
        Some(f) => f.forecast(sessions as usize),
        None => f64::NAN,
    };
    let clu = atm_iv(priced, expiry);
    let prev_frame: Option<&ChainFrame> = prev.map(|p| &*p.frame);
    let prev_has = prev_frame.map(|f| f.expiries().contains(&expiry)).unwrap_or(false);
    let an = analyze(&priced.frame, Some(expiry), if prev_has { prev_frame } else { None }, Some(priced), &AnalyzeOptions::default(), cfg).ok();
    let pcr_prev = if prev_has { put_call_ratio(&prev_frame.unwrap().rows_for(expiry, None), "oi") } else { f64::NAN };
    let mut oi_change = HashMap::new();
    if let Some(an) = &an {
        for a in &an.activity {
            for (kind, oi, chg) in [(Kind::Upper, a.upper_oi, a.upper_oi_change), (Kind::Lower, a.lower_oi, a.lower_oi_change)] {
                let before = if finite(chg) { oi - chg } else { f64::NAN };
                let v = if finite(before) && before > 0.0 { chg / before } else { f64::NAN };
                oi_change.insert((strike_key(a.strike), kind), v);
            }
        }
    }
    let pcr_oi = an.as_ref().map(|a| a.pcr_oi).unwrap_or(f64::NAN);
    let prev_vix = prev_frame.map(|f| f.vix).unwrap_or(f64::NAN);
    let n = bars_before.len();
    let last = bars_before.last().map(|b| b.close);
    Some(ExpiryContext {
        vix: priced.frame.vix,
        vix_change: if finite(prev_vix) { priced.frame.vix - prev_vix } else { f64::NAN },
        forecast_vol: fvar,
        atm_gap: if finite(clu) && finite(fvar) { clu - fvar } else { f64::NAN },
        regime: regime_code(regime),
        days,
        tau,
        fwd,
        move_1d: match last {
            Some(c) if c > 0.0 => (spot / c - 1.0) * 100.0,
            _ => f64::NAN,
        },
        move_5d: if n >= 5 && bars_before[n - 5].close > 0.0 { (spot / bars_before[n - 5].close - 1.0) * 100.0 } else { f64::NAN },
        oi_change,
        pcr_oi,
        pcr_oi_change: if finite(pcr_oi) && finite(pcr_prev) { pcr_oi - pcr_prev } else { f64::NAN },
        wall_distance_pct: an.as_ref().and_then(|a| a.call_wall).map(|w| w.distance_pct).unwrap_or(f64::NAN),
        trough_distance_pct: an.as_ref().and_then(|a| a.put_wall).map(|w| w.distance_pct).unwrap_or(f64::NAN),
        extremum_distance_pct: match &an {
            Some(a) if finite(a.max_pain_distance) && spot != 0.0 => a.max_pain_distance / spot * 100.0,
            _ => f64::NAN,
        },
        queue_imbalance: an.as_ref().map(|a| a.queue_imbalance).unwrap_or(f64::NAN),
        curve_asymmetry: an.as_ref().map(|a| a.curve_asymmetry).unwrap_or(f64::NAN),
    })
}

/// The feature vector (laid out as FEATURES) of one priced option under an expiry context.
pub fn option_features(ctx: &ExpiryContext, p: &PricedRow) -> [f64; NF] {
    let iv = if finite(p.iv) { p.iv } else { p.curve_iv };
    let sd = if finite(iv) && iv > 0.0 { iv * ctx.tau.sqrt() } else { f64::NAN };
    let fvar = ctx.forecast_vol;
    let value_gap = if finite(p.gap) && finite(p.model_value) && p.model_value > 0.0 { p.gap / p.model_value } else { f64::NAN };
    [
        ctx.vix,
        ctx.vix_change,
        fvar,
        if finite(iv) && finite(fvar) { iv - fvar } else { f64::NAN },
        ctx.atm_gap,
        iv,
        if finite(iv) && finite(p.curve_iv) { iv - p.curve_iv } else { f64::NAN },
        value_gap,
        ctx.regime,
        ctx.days,
        p.moneyness * 100.0,
        if finite(sd) && sd > 0.0 { p.moneyness / sd } else { f64::NAN },
        if p.kind() == Kind::Upper { 1.0 } else { -1.0 },
        ctx.move_1d,
        ctx.move_5d,
        ctx.oi_change.get(&(strike_key(p.strike()), p.kind())).copied().unwrap_or(f64::NAN),
        ctx.pcr_oi,
        ctx.pcr_oi_change,
        ctx.wall_distance_pct,
        ctx.trough_distance_pct,
        ctx.extremum_distance_pct,
        ctx.queue_imbalance,
        ctx.curve_asymmetry,
    ]
}

// --------------------------------------------------------------------------------------------
// Rows from history
// --------------------------------------------------------------------------------------------

/// The arrays kept for the premium error: strike, kind (+1 / -1), iv, value_next, fwd_next, tau_next.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PremiumArrays {
    pub strike: Vec<f64>,
    pub kind: Vec<f64>,
    pub iv: Vec<f64>,
    pub value_next: Vec<f64>,
    pub fwd_next: Vec<f64>,
    pub tau_next: Vec<f64>,
}

impl PremiumArrays {
    fn mask(&self, keep: &[bool]) -> PremiumArrays {
        let m = |v: &Vec<f64>| v.iter().zip(keep).filter(|(_, k)| **k).map(|(x, _)| *x).collect();
        PremiumArrays {
            strike: m(&self.strike),
            kind: m(&self.kind),
            iv: m(&self.iv),
            value_next: m(&self.value_next),
            fwd_next: m(&self.fwd_next),
            tau_next: m(&self.tau_next),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct IVChangeData {
    pub x: Matrix,
    pub y: Vec<f64>,
    pub day_index: Vec<usize>,
    pub days: Vec<String>,
    /// regime names ("" when unknown)
    pub regime: Vec<String>,
    pub days_to_expiry: Vec<f64>,
    pub premium: PremiumArrays,
    pub ahead: usize,
    pub rate: f64,
}

impl IVChangeData {
    pub fn len(&self) -> usize {
        self.y.len()
    }
    pub fn is_empty(&self) -> bool {
        self.y.is_empty()
    }
    pub fn subset(&self, keep: &[bool]) -> IVChangeData {
        let pick = |v: &Vec<f64>| v.iter().zip(keep).filter(|(_, k)| **k).map(|(x, _)| *x).collect::<Vec<f64>>();
        IVChangeData {
            x: self.x.mask(keep),
            y: pick(&self.y),
            day_index: self.day_index.iter().zip(keep).filter(|(_, k)| **k).map(|(x, _)| *x).collect(),
            days: self.days.clone(),
            regime: self.regime.iter().zip(keep).filter(|(_, k)| **k).map(|(x, _)| x.clone()).collect(),
            days_to_expiry: pick(&self.days_to_expiry),
            premium: self.premium.mask(keep),
            ahead: self.ahead,
            rate: self.rate,
        }
    }
}

/// The last priced snapshot of each day, sorted by day.
pub fn session_closes(priced_history: &[(Dt, PricedChain)]) -> Vec<(NaiveDate, &PricedChain)> {
    let mut by_day: std::collections::BTreeMap<NaiveDate, &PricedChain> = std::collections::BTreeMap::new();
    for (ts, p) in priced_history {
        by_day.insert(ts.date_naive(), p);
    }
    by_day.into_iter().collect()
}

/// An option whose IV carries information: priced above `min_value` with at least `min_days` left.
pub fn usable(p: Option<&PricedRow>, min_value: f64, min_days: f64, year_days: f64) -> bool {
    match p {
        None => false,
        Some(p) => finite(p.iv) && p.iv > 0.0 && finite(p.market_value) && p.market_value >= min_value && p.tau * year_days >= min_days,
    }
}

/// Options of `iv_change_rows` (Python keyword defaults).
#[derive(Clone, Debug)]
pub struct RowOptions<'a> {
    pub ahead: usize,
    pub regimes: Option<&'a HashMap<String, String>>,
    pub max_moneyness_sd: f64,
    pub expiries: usize,
    pub min_days_to_expiry: f64,
    pub min_value: f64,
    pub max_abs_change: f64,
    pub warmup: usize,
    pub refit_every: usize,
    pub bars: Option<&'a [Bar]>,
}

impl Default for RowOptions<'_> {
    fn default() -> Self {
        RowOptions {
            ahead: 1,
            regimes: None,
            max_moneyness_sd: 2.0,
            expiries: 2,
            min_days_to_expiry: 1.0,
            min_value: 2.0,
            max_abs_change: 0.5,
            warmup: 40,
            refit_every: 20,
            bars: None,
        }
    }
}

/// Training rows from a priced history (one per session close, expiry and outer strike within the moneyness
/// band; the aim is the IV change to the close `ahead` sessions later). An Err is Python's ValueError.
pub fn iv_change_rows(priced_history: &[(Dt, PricedChain)], o: &RowOptions, cfg: &Settings) -> Result<IVChangeData, String> {
    let closes = session_closes(priced_history);
    let own_bars;
    let bars: &[Bar] = match o.bars {
        Some(b) => b,
        None => {
            own_bars = bars_from_history(priced_history);
            &own_bars
        }
    };
    let mut day_pos: HashMap<&str, usize> = HashMap::new();
    for (i, b) in bars.iter().enumerate() {
        day_pos.insert(quant::util::day10(&b.day), i);
    }
    let own_regimes: HashMap<String, String>;
    let regimes = match o.regimes {
        Some(r) => r,
        None => {
            own_regimes = rule_regime_default(bars).into_iter().map(|(k, v)| (k, v.to_string())).collect();
            &own_regimes
        }
    };
    let mut x = Matrix::new(NF);
    let (mut y, mut day_idx, mut regime_of, mut dth) = (vec![], vec![], vec![], vec![]);
    let mut pay = PremiumArrays::default();
    let mut forecaster: Option<HARRVForecaster> = None;
    let mut fitted_at: Option<usize> = None;
    let rate = closes.first().map(|c| c.1.rate).unwrap_or(cfg.carry_rate);
    let end = closes.len().saturating_sub(o.ahead);
    for i in o.warmup..end {
        let (day, priced) = closes[i];
        let Some(&b_at) = day_pos.get(date_iso(day).as_str()) else { continue };
        let before = &bars[..b_at];
        if forecaster.is_none() || fitted_at.is_none() || b_at - fitted_at.unwrap() >= o.refit_every {
            forecaster = forecast_fn(before);
            fitted_at = Some(b_at);
        } else if before.len() >= 2 {
            let f = forecaster.as_mut().expect("forecaster");
            let v = daily_variances(&before[before.len() - 2..], f.estimator);
            f.history.push(v[v.len() - 1]);
            let n = f.history.len();
            if n > 22 {
                f.history.drain(..n - 22);
            }
        }
        let nxt = closes[i + o.ahead].1;
        let mut nxt_index: HashMap<(NaiveDate, i64, Kind), &PricedRow> = HashMap::new();
        for rows in nxt.rows.values() {
            for p in rows {
                nxt_index.insert((p.expiry(), strike_key(p.strike()), p.kind()), p);
            }
        }
        let prev = closes[i - 1].1;
        let regime = regimes.get(&date_iso(day)).map(String::as_str);
        let live: Vec<NaiveDate> = priced.expiries().into_iter().filter(|h| priced.taus[h] * cfg.year_days >= o.min_days_to_expiry).collect();
        for &h in live.iter().take(o.expiries) {
            if nxt.taus.get(&h).copied().unwrap_or(0.0) <= 0.0 {
                continue;
            }
            let Some(ctx) = expiry_context(priced, h, Some(prev), before, priced.frame.spot, regime, forecaster.as_ref(), cfg) else {
                continue;
            };
            let fwd = ctx.fwd;
            for p in &priced.rows[&h] {
                if p.kind() != outer_kind(p.strike(), fwd) || !usable(Some(p), o.min_value, o.min_days_to_expiry, cfg.year_days) {
                    continue;
                }
                if p.moneyness.abs() / (p.iv * ctx.tau.sqrt()) > o.max_moneyness_sd {
                    continue;
                }
                let q = nxt_index.get(&(h, strike_key(p.strike()), p.kind())).copied();
                if !usable(q, o.min_value, 0.5 * o.min_days_to_expiry, cfg.year_days) {
                    continue;
                }
                let q = q.unwrap();
                if (q.iv - p.iv).abs() > o.max_abs_change {
                    continue;
                }
                x.push(&option_features(&ctx, p));
                y.push(q.iv - p.iv);
                day_idx.push(i);
                regime_of.push(regime.unwrap_or("").to_string());
                dth.push(ctx.days);
                pay.strike.push(p.strike());
                pay.kind.push(if p.kind() == Kind::Upper { 1.0 } else { -1.0 });
                pay.iv.push(p.iv);
                pay.value_next.push(q.market_value);
                pay.fwd_next.push(nxt.futures[&h]);
                pay.tau_next.push(nxt.taus[&h]);
            }
        }
    }
    if y.is_empty() {
        return Err("no rows: the history is too short or has no matching options on consecutive sessions".into());
    }
    Ok(IVChangeData {
        x,
        y,
        day_index: day_idx,
        days: closes.iter().map(|(d, _)| date_iso(*d)).collect(),
        regime: regime_of,
        days_to_expiry: dth,
        premium: pay,
        ahead: o.ahead,
        rate,
    })
}

// --------------------------------------------------------------------------------------------
// Model
// --------------------------------------------------------------------------------------------

pub const WEIGHTINGS: [&str; 3] = ["none", "vega", "vega2"];

/// Training weights from each row's Black-76 vega at the next close ("vega" or "vega2"); None for "none".
pub fn row_weights(data: &IVChangeData, weighting: &str) -> Option<Vec<f64>> {
    if weighting == "none" {
        return None;
    }
    let pay = &data.premium;
    let root_2pi = (2.0 * std::f64::consts::PI).sqrt();
    let vega: Vec<f64> = (0..pay.strike.len())
        .map(|i| {
            let (fwd, strike, tau, iv) = (pay.fwd_next[i], pay.strike[i], pay.tau_next[i], pay.iv[i]);
            let sd = iv * tau.sqrt();
            let d1 = ((fwd / strike).ln() + 0.5 * sd * sd) / sd;
            let v = fwd * (-data.rate * tau).exp() * (-0.5 * d1 * d1).exp() / root_2pi * tau.sqrt();
            let v = if v.is_finite() && v > 0.0 { v } else { f64::NAN };
            if weighting == "vega" {
                v
            } else {
                v * v
            }
        })
        .collect();
    Some(vega)
}

/// The IV change model: features from the chain, a StagedTrees ensemble, and the step in sessions.
#[derive(Clone, Debug, PartialEq)]
pub struct PremiumModel {
    pub ahead: usize,
    pub weighting: String,
    pub trees: StagedTrees,
    pub warn_share: f64,
    pub fail_share: f64,
    pub max_moneyness_sd: f64,
    pub min_value: f64,
    pub min_days_to_expiry: f64,
    pub meta: Map<String, Value>,
}

/// One row of `predict_chain`.
#[derive(Clone, Debug, PartialEq)]
pub struct ChainPrediction {
    pub expiry: NaiveDate,
    pub strike: f64,
    pub kind: Kind,
    pub iv: f64,
    pub iv_change: f64,
    pub iv_next: f64,
}

impl ChainPrediction {
    pub fn to_json(&self) -> Value {
        json!({"expiry": date_iso(self.expiry), "strike": fnum(self.strike), "kind": self.kind.value(),
               "iv": fnum(self.iv), "iv_change": fnum(self.iv_change), "iv_next": fnum(self.iv_next)})
    }
}

impl PremiumModel {
    pub fn new(ahead: usize, trees: Option<StagedTrees>) -> PremiumModel {
        PremiumModel {
            ahead,
            weighting: "none".into(),
            trees: trees.unwrap_or_default(),
            warn_share: 0.03,
            fail_share: 0.08,
            max_moneyness_sd: 2.0,
            min_value: 2.0,
            min_days_to_expiry: 1.0,
            meta: Map::new(),
        }
    }

    pub fn with_weighting(mut self, weighting: &str) -> Result<PremiumModel, String> {
        if !WEIGHTINGS.contains(&weighting) {
            return Err("weighting must be one of ('none', 'vega', 'vega2')".into());
        }
        self.weighting = weighting.to_string();
        Ok(self)
    }

    pub fn fit(mut self, data: &IVChangeData) -> Result<PremiumModel, String> {
        if data.ahead != self.ahead {
            return Err(format!("rows step {} sessions, the model steps {}", data.ahead, self.ahead));
        }
        let w = row_weights(data, &self.weighting);
        self.trees = std::mem::take(&mut self.trees).fit(&data.x, &data.y, w.as_deref())?;
        let first = *data.day_index.iter().min().unwrap_or(&0);
        let last = *data.day_index.iter().max().unwrap_or(&0);
        self.meta.insert("weighting".into(), json!(self.weighting));
        self.meta.insert("rows".into(), json!(data.len()));
        self.meta.insert("first".into(), json!(data.days[first]));
        self.meta.insert("last".into(), json!(data.days[last]));
        self.meta.insert("trees".into(), json!(self.trees.trees.len()));
        Ok(self)
    }

    pub fn predict(&self, x: &Matrix) -> Vec<f64> {
        self.trees.predict(x)
    }

    /// (feature, share of the total split gain), largest first; `top` limits the list.
    pub fn importance(&self, top: Option<usize>) -> Vec<(String, f64)> {
        let g = &self.trees.profit;
        let total = if g.is_empty() { 0.0 } else { np_sum(g) };
        let mut pairs: Vec<(String, f64)> = FEATURES
            .iter()
            .zip(g)
            .map(|(name, v)| (name.to_string(), if total > 0.0 { v / total } else { 0.0 }))
            .collect();
        pairs.sort_by(|a, b| (-a.1).partial_cmp(&-b.1).unwrap_or(std::cmp::Ordering::Equal));
        match top {
            Some(t) if t > 0 => pairs.into_iter().take(t).collect(),
            _ => pairs,
        }
    }

    fn bars_before(bars: &[Bar], now: &Dt) -> Vec<Bar> {
        let day = date_iso(now.date_naive());
        bars.iter().filter(|b| quant::util::day10(&b.day) < day.as_str()).cloned().collect()
    }

    #[allow(clippy::too_many_arguments)]
    fn contexts(
        &self,
        priced: &PricedChain,
        bars: &[Bar],
        regime: Option<&str>,
        prev: Option<&PricedChain>,
        now: Option<Dt>,
        cfg: &Settings,
        expiries: &[NaiveDate],
    ) -> Vec<(NaiveDate, ExpiryContext)> {
        let now = localize(now.unwrap_or(priced.now), cfg);
        let before = Self::bars_before(bars, &now);
        let forecaster = forecast_fn(&before);
        let mut out = vec![];
        for &h in expiries {
            if let Some(ctx) = expiry_context(priced, h, prev, &before, priced.frame.spot, regime, forecaster.as_ref(), cfg) {
                out.push((h, ctx));
            }
        }
        out
    }

    /// Predicted IV change for every outer option within the moneyness band of the nearest expiries
    /// (Python default `expiries=2`).
    #[allow(clippy::too_many_arguments)]
    pub fn predict_chain(
        &self,
        priced: &PricedChain,
        bars: &[Bar],
        regime: Option<&str>,
        prev: Option<&PricedChain>,
        now: Option<Dt>,
        expiries: usize,
        cfg: &Settings,
    ) -> Vec<ChainPrediction> {
        let live: Vec<NaiveDate> = priced
            .expiries()
            .into_iter()
            .filter(|h| priced.taus[h] * cfg.year_days >= self.min_days_to_expiry)
            .take(expiries)
            .collect();
        let ctxs = self.contexts(priced, bars, regime, prev, now, cfg, &live);
        let mut keys: Vec<&PricedRow> = vec![];
        let mut x = Matrix::new(NF);
        for (h, ctx) in &ctxs {
            for p in &priced.rows[h] {
                if p.kind() != outer_kind(p.strike(), ctx.fwd) || !usable(Some(p), self.min_value, self.min_days_to_expiry, cfg.year_days) {
                    continue;
                }
                if p.moneyness.abs() / (p.iv * ctx.tau.sqrt()) > self.max_moneyness_sd {
                    continue;
                }
                keys.push(p);
                x.push(&option_features(ctx, p));
            }
        }
        if keys.is_empty() {
            return vec![];
        }
        let pred = self.predict(&x);
        keys.iter()
            .zip(pred)
            .map(|(p, d)| ChainPrediction { expiry: p.expiry(), strike: p.strike(), kind: p.kind(), iv: p.iv, iv_change: d, iv_next: p.iv + d })
            .collect()
    }

    /// Predicted IV change for each leg's strike (read on the outer side of its expiry's futures); None where
    /// the chain has no such option.
    #[allow(clippy::too_many_arguments)]
    pub fn predict_legs_with(
        &self,
        legs: &[Leg],
        priced: &PricedChain,
        bars: &[Bar],
        regime: Option<&str>,
        now: Option<Dt>,
        cfg: &Settings,
        prev: Option<&PricedChain>,
    ) -> Vec<Option<f64>> {
        let mut expiries: Vec<NaiveDate> = legs.iter().map(|c| c.expiry).collect();
        expiries.sort();
        expiries.dedup();
        let ctxs = self.contexts(priced, bars, regime, prev, now, cfg, &expiries);
        let mut out: Vec<Option<f64>> = vec![];
        let mut x = Matrix::new(NF);
        let mut at = vec![];
        for (i, c) in legs.iter().enumerate() {
            let Some((_, ctx)) = ctxs.iter().find(|(h, _)| *h == c.expiry) else {
                out.push(None);
                continue;
            };
            let p = priced.row(c.expiry, c.strike, outer_kind(c.strike, ctx.fwd)).or_else(|| priced.row(c.expiry, c.strike, c.kind));
            match p {
                Some(p) if finite(p.iv) || finite(p.curve_iv) => {
                    out.push(Some(f64::NAN));
                    x.push(&option_features(ctx, p));
                    at.push(i);
                }
                _ => out.push(None),
            }
        }
        if !at.is_empty() {
            for (i, d) in at.into_iter().zip(self.predict(&x)) {
                out[i] = Some(d);
            }
        }
        out
    }

    pub fn to_dict(&self) -> Value {
        json!({"kind": "premium_model", "version": 1, "ahead": self.ahead, "features": FEATURES,
               "warn_share": self.warn_share, "fail_share": self.fail_share, "max_moneyness_sd": self.max_moneyness_sd,
               "min_value": self.min_value, "min_days_to_expiry": self.min_days_to_expiry, "weighting": self.weighting,
               "meta": Value::Object(self.meta.clone()), "trees": self.trees.to_dict()})
    }

    pub fn from_dict(raw: &Value) -> Result<PremiumModel, String> {
        if raw.get("kind").and_then(Value::as_str) != Some("premium_model") {
            return Err("not a premium model".into());
        }
        let feats: Vec<&str> = raw.get("features").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        if feats.len() != NF || feats.iter().zip(FEATURES).any(|(a, b)| *a != b) {
            return Err("the stored model was built on a different feature list".into());
        }
        let f = |k: &str, d: f64| raw.get(k).and_then(Value::as_f64).unwrap_or(d);
        let ahead = raw.get("ahead").and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|x| x as i64))).ok_or("model without ahead")?;
        let m = PremiumModel {
            ahead: ahead as usize,
            weighting: "none".into(),
            trees: StagedTrees::from_dict(raw.get("trees").ok_or("model without trees")?)?,
            warn_share: f("warn_share", 0.03),
            fail_share: f("fail_share", 0.08),
            max_moneyness_sd: f("max_moneyness_sd", 2.0),
            min_value: f("min_value", 2.0),
            min_days_to_expiry: f("min_days_to_expiry", 1.0),
            meta: raw.get("meta").and_then(Value::as_object).cloned().unwrap_or_default(),
        };
        m.with_weighting(raw.get("weighting").and_then(Value::as_str).unwrap_or("none"))
    }

    pub fn save(&self, path: &std::path::Path) -> std::io::Result<()> {
        std::fs::write(path, dcore::pyjson::py_dumps(&self.to_dict(), None))
    }

    pub fn load(path: &std::path::Path) -> Result<PremiumModel, String> {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let raw: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        PremiumModel::from_dict(&raw)
    }
}

impl decide::evaluator::PremiumModel for PremiumModel {
    fn predict_legs(
        &self,
        legs: &[Leg],
        priced: &PricedChain,
        bars: &[Bar],
        regime: Option<&str>,
        now: &Dt,
        cfg: &Settings,
    ) -> Result<Vec<Option<f64>>, String> {
        Ok(self.predict_legs_with(legs, priced, bars, regime, Some(*now), cfg, None))
    }
    fn ahead(&self) -> i64 {
        self.ahead as i64
    }
    fn warn_share(&self) -> f64 {
        self.warn_share
    }
    fn fail_share(&self) -> f64 {
        self.fail_share
    }
}

/// Walk-forward results good enough for the evaluator: IV change beats "IV unchanged" consistently, and the
/// premium at the next close comes out closer too.
pub fn usable_for_desk(validation: &Value) -> bool {
    let gain = validation.get("premium").and_then(|p| p.get("improvement_pct")).and_then(Value::as_f64);
    dcore::pyjson::truthy(validation.get("beats_baseline").unwrap_or(&Value::Null)) && matches!(gain, Some(g) if g.is_finite() && g > 0.0)
}

static TRAINED: OnceCell<Option<Arc<PremiumModel>>> = OnceCell::new();

/// The model trained on real Nifty chains (trained/premium.json), for the stored Nifty history only, and only
/// when its walk-forward validation beat "IV unchanged" on both the IV change and the premium. Loaded once.
pub fn trained_premium_model(bars: &[Bar]) -> Option<Arc<PremiumModel>> {
    if bars.is_empty() || !is_real_history(bars) {
        return None;
    }
    TRAINED
        .get_or_init(|| {
            let raw = dcore::trained::load_model_json("premium")?;
            if !usable_for_desk(raw.get("validation").unwrap_or(&Value::Null)) {
                return None;
            }
            PremiumModel::from_dict(&raw).ok().map(Arc::new)
        })
        .clone()
}

// --------------------------------------------------------------------------------------------
// Walk-forward validation
// --------------------------------------------------------------------------------------------

/// A model the walk-forward validation can refit (PremiumModel, or a test's wrapper around it).
pub trait IvModel {
    fn fit_data(&mut self, data: &IVChangeData) -> Result<(), String>;
    fn predict_x(&self, x: &Matrix) -> Vec<f64>;
}

impl IvModel for PremiumModel {
    fn fit_data(&mut self, data: &IVChangeData) -> Result<(), String> {
        let me = std::mem::replace(self, PremiumModel::new(0, None));
        *self = me.fit(data)?;
        Ok(())
    }
    fn predict_x(&self, x: &Matrix) -> Vec<f64> {
        self.predict(x)
    }
}

fn err_json(y: &[f64], pred: &[f64]) -> Value {
    if y.is_empty() {
        return json!({"rows": 0});
    }
    let model: Vec<f64> = y.iter().zip(pred).map(|(a, b)| (a - b).powi(2)).collect();
    let refr: Vec<f64> = y.iter().map(|a| a.powi(2)).collect();
    let (mse_m, mse_r) = (np_mean(&model), np_mean(&refr));
    let mae_m = np_mean(&y.iter().zip(pred).map(|(a, b)| (a - b).abs()).collect::<Vec<_>>());
    let mae_r = np_mean(&y.iter().map(|a| a.abs()).collect::<Vec<_>>());
    let mut m = Map::new();
    m.insert("rows".into(), json!(y.len()));
    m.insert("mse_model".into(), fnum(mse_m));
    m.insert("mse_baseline".into(), fnum(mse_r));
    m.insert("mae_model".into(), fnum(mae_m));
    m.insert("mae_baseline".into(), fnum(mae_r));
    m.insert("improvement_pct".into(), fnum(if mse_r > 0.0 { (mse_r - mse_m) / mse_r * 100.0 } else { f64::NAN }));
    m.insert("beats".into(), json!(mse_m < mse_r));
    Value::Object(m)
}

fn improvement(v: &Value) -> f64 {
    v.get("improvement_pct").and_then(Value::as_f64).unwrap_or(f64::NAN)
}

fn b76(fwd: f64, strike: f64, tau: f64, iv: f64, rate: f64, kind: Kind) -> f64 {
    let disc = (-rate * dcore::num::np_maximum(tau, 0.0)).exp();
    if tau > 0.0 && iv > 0.0 {
        let root = iv * dcore::num::np_maximum(tau, 1e-300).sqrt();
        let d1 = ((fwd / strike).ln() + 0.5 * root * root) / root;
        let d2 = d1 - root;
        match kind {
            Kind::Upper => disc * (fwd * dcore::num::ndtr(d1) - strike * dcore::num::ndtr(d2)),
            Kind::Lower => disc * (strike * dcore::num::ndtr(-d2) - fwd * dcore::num::ndtr(-d1)),
        }
    } else {
        match kind {
            Kind::Upper => disc * dcore::num::np_maximum(fwd - strike, 0.0),
            Kind::Lower => disc * dcore::num::np_maximum(strike - fwd, 0.0),
        }
    }
}

fn premium_errors(data: &IVChangeData, rows: &[usize], pred: &[f64]) -> Value {
    let pay = &data.premium;
    let mut ref_err = vec![f64::NAN; pred.len()];
    let mut mod_err = vec![f64::NAN; pred.len()];
    for (k, &r) in rows.iter().enumerate() {
        let kind = if pay.kind[r] == 1.0 { Kind::Upper } else if pay.kind[r] == -1.0 { Kind::Lower } else { continue };
        let (strike, fwd, tau, iv, actual) = (pay.strike[r], pay.fwd_next[r], pay.tau_next[r], pay.iv[r], pay.value_next[r]);
        ref_err[k] = (b76(fwd, strike, tau, iv, data.rate, kind) - actual).abs();
        mod_err[k] = (b76(fwd, strike, tau, dcore::num::np_maximum(iv + pred[k], 1e-4), data.rate, kind) - actual).abs();
    }
    let ok: Vec<usize> = (0..pred.len()).filter(|&k| ref_err[k].is_finite() && mod_err[k].is_finite()).collect();
    let r = np_mean(&gather(&ref_err, &ok));
    let mo = np_mean(&gather(&mod_err, &ok));
    json!({"mae_baseline": fnum(r), "mae_model": fnum(mo),
           "improvement_pct": fnum(if r > 0.0 { (r - mo) / r * 100.0 } else { f64::NAN })})
}

/// Options of `walk_forward_validation` (Python keyword defaults).
#[derive(Clone, Debug)]
pub struct WalkOptions {
    pub min_train_sessions: usize,
    pub block_sessions: usize,
    pub refit_every: usize,
    pub drop_best: f64,
    pub min_win_share: f64,
    pub min_t: f64,
}

impl Default for WalkOptions {
    fn default() -> Self {
        WalkOptions { min_train_sessions: 120, block_sessions: 20, refit_every: 60, drop_best: 0.2, min_win_share: 0.65, min_t: 2.0 }
    }
}

/// Expanding-window refits along time; every block of `block_sessions` sessions is predicted by a model fitted
/// only on rows whose aim was known before the block started. `make_model`: None makes `PremiumModel(ahead)`.
pub fn walk_forward_validation(
    data: &IVChangeData,
    make_model: Option<&dyn Fn() -> Box<dyn IvModel>>,
    o: &WalkOptions,
) -> Result<Value, String> {
    let ahead = data.ahead;
    let default_make = move || -> Box<dyn IvModel> { Box::new(PremiumModel::new(ahead, None)) };
    let make: &dyn Fn() -> Box<dyn IvModel> = match make_model {
        Some(m) => m,
        None => &default_make,
    };
    let mut sessions: Vec<usize> = data.day_index.clone();
    sessions.sort();
    sessions.dedup();
    if sessions.len() < o.min_train_sessions + o.block_sessions {
        return Err(format!(
            "need at least {} sessions of rows, have {}",
            o.min_train_sessions + o.block_sessions,
            sessions.len()
        ));
    }
    let first = sessions[0] + o.min_train_sessions;
    let test: Vec<usize> = sessions.iter().copied().filter(|&s| s >= first).collect();
    let mut blocks: Vec<Vec<usize>> = test.chunks(o.block_sessions.max(1)).map(|c| c.to_vec()).collect();
    if blocks.len() > 1 && blocks[blocks.len() - 1].len() < o.block_sessions / 2 {
        let last = blocks.pop().unwrap();
        let n = blocks.len();
        blocks[n - 1].extend(last);
    }
    let n = data.len();
    let mut pred = vec![f64::NAN; n];
    let mut model: Option<Box<dyn IvModel>> = None;
    let (mut fitted_at, mut fits) = (0usize, 0usize);
    let mut block_rows: Vec<Vec<bool>> = vec![];
    for block in &blocks {
        let start = block[0];
        if model.is_none() || start - fitted_at >= o.refit_every {
            let train: Vec<bool> = data.day_index.iter().map(|&d| d + data.ahead <= start).collect();
            let mut m = make();
            m.fit_data(&data.subset(&train))?;
            model = Some(m);
            fitted_at = start;
            fits += 1;
        }
        let rows: Vec<bool> = data.day_index.iter().map(|d| block.contains(d)).collect();
        if rows.iter().any(|&r| r) {
            let p = model.as_ref().unwrap().predict_x(&data.x.mask(&rows));
            let mut it = p.into_iter();
            for (k, &r) in rows.iter().enumerate() {
                if r {
                    pred[k] = it.next().unwrap();
                }
            }
        }
        block_rows.push(rows);
    }
    let tested_idx: Vec<usize> = (0..n).filter(|&k| pred[k].is_finite()).collect();
    let y = gather(&data.y, &tested_idx);
    let p = gather(&pred, &tested_idx);
    let overall = err_json(&y, &p);
    let mut by_regime = Map::new();
    let regs: Vec<&str> = tested_idx.iter().map(|&k| data.regime[k].as_str()).collect();
    let mut names: Vec<&str> = regs.clone();
    names.sort();
    names.dedup();
    for sc in names {
        let sel: Vec<usize> = (0..regs.len()).filter(|&i| regs[i] == sc).collect();
        by_regime.insert(if sc.is_empty() { "unknown".into() } else { sc.to_string() }, err_json(&gather(&y, &sel), &gather(&p, &sel)));
    }
    let mut by_days = Map::new();
    let buckets: Vec<String> = tested_idx.iter().map(|&k| bucket(data.days_to_expiry[k])).collect();
    for (lo, _) in DAY_BUCKETS {
        let label = bucket(lo);
        let sel: Vec<usize> = (0..buckets.len()).filter(|&i| buckets[i] == label).collect();
        if !sel.is_empty() {
            by_days.insert(label, err_json(&gather(&y, &sel), &gather(&p, &sel)));
        }
    }
    let mut per_block: Vec<Value> = vec![];
    let mut per_rows: Vec<&Vec<bool>> = vec![];
    for (block, rows) in blocks.iter().zip(&block_rows) {
        if !rows.iter().any(|&r| r) {
            continue;
        }
        let sel: Vec<usize> = (0..n).filter(|&k| rows[k]).collect();
        let mut e = err_json(&gather(&data.y, &sel), &gather(&pred, &sel));
        if let Value::Object(m) = &mut e {
            m.insert("first".into(), json!(data.days[block[0]]));
            m.insert("last".into(), json!(data.days[block[block.len() - 1]]));
        }
        per_block.push(e);
        per_rows.push(rows);
    }
    let rel_all: Vec<f64> = per_block.iter().map(improvement).collect();
    let ok: Vec<bool> = rel_all.iter().map(|v| v.is_finite()).collect();
    let rel: Vec<f64> = rel_all.iter().copied().filter(|v| v.is_finite()).collect();
    let wins = if rel.is_empty() { f64::NAN } else { rel.iter().filter(|&&v| v > 0.0).count() as f64 / rel.len() as f64 };
    let sd1 = if rel.len() > 1 { np_std(&rel, 1) } else { f64::NAN };
    let t_stat = if rel.len() > 2 && sd1 > 0.0 { np_mean(&rel) / (sd1 / (rel.len() as f64).sqrt()) } else { f64::NAN };
    let n_ok = ok.iter().filter(|&&k| k).count();
    let keep = 1i64.max(py_round_int(n_ok as f64 * (1.0 - o.drop_best))) as usize;
    let keyed: Vec<f64> = rel_all.iter().zip(&ok).map(|(v, k)| if *k { *v } else { f64::INFINITY }).collect();
    let mut kept_rows = vec![false; n];
    for k in argsort(&keyed).into_iter().take(keep) {
        for (dst, src) in kept_rows.iter_mut().zip(per_rows[k].iter()) {
            *dst |= *src;
        }
    }
    let without_best = if kept_rows.iter().any(|&k| k) {
        let sel: Vec<usize> = (0..n).filter(|&k| kept_rows[k]).collect();
        err_json(&gather(&data.y, &sel), &gather(&pred, &sel))
    } else {
        json!({"improvement_pct": fnum(f64::NAN)})
    };
    let premium = premium_errors(data, &tested_idx, &p);
    let over = improvement(&overall);
    let wb = improvement(&without_best);
    let consistent = over > 0.0 && wins.is_finite() && wins >= o.min_win_share && t_stat.is_finite() && t_stat >= o.min_t && wb.is_finite() && wb > 0.0;
    let mut reasons: Vec<String> = vec![];
    if !(over > 0.0) {
        reasons.push(format!("error {}% against no change", fmt_f(over, 1, true, false)));
    }
    if !(wins.is_finite() && wins >= o.min_win_share) {
        reasons.push(format!("ahead in {} of blocks (need {})", fmt_pct(wins, 0), fmt_pct(o.min_win_share, 0)));
    }
    if !(t_stat.is_finite() && t_stat >= o.min_t) {
        reasons.push(format!("t-statistic over blocks {} (need {})", fmt_f(t_stat, 2, false, false), fmt_g(o.min_t)));
    }
    if !(wb.is_finite() && wb > 0.0) {
        reasons.push("not ahead once the best blocks are left out".into());
    }
    let mut out = Map::new();
    out.insert("rows".into(), json!(tested_idx.len()));
    out.insert("sessions".into(), json!(test.len()));
    out.insert("blocks".into(), json!(per_block.len()));
    out.insert("fits".into(), json!(fits));
    out.insert("overall".into(), overall);
    out.insert("by_regime".into(), Value::Object(by_regime));
    out.insert("by_days_to_expiry".into(), Value::Object(by_days));
    out.insert("per_block".into(), Value::Array(per_block));
    out.insert("block_win_share".into(), fnum(wins));
    out.insert("t_stat".into(), fnum(t_stat));
    out.insert("without_best".into(), without_best);
    out.insert("premium".into(), premium);
    out.insert("beats_baseline".into(), json!(consistent));
    out.insert("reasons".into(), json!(reasons));
    Ok(Value::Object(out))
}

// --------------------------------------------------------------------------------------------
// Synthetic market with learnable IV dynamics
// --------------------------------------------------------------------------------------------

fn weekly_expiries(day: NaiveDate, count: usize, weekday: u32) -> Vec<NaiveDate> {
    let none = Holidays::new();
    let (mut out, mut d) = (vec![], day);
    while out.len() < count {
        while dcore::clock::weekday(d) != weekday {
            d += Duration::days(1);
        }
        let mut h = d;
        while !is_operating_day(h, &none) {
            h -= Duration::days(1);
        }
        if h >= day {
            out.push(h);
        }
        d += Duration::days(1);
    }
    out
}

/// Options of `synthetic_iv_history` (Python keyword defaults).
#[derive(Clone, Debug)]
pub struct SyntheticIvOptions {
    pub seed: u64,
    pub spot: f64,
    pub long_trade: f64,
    pub expiries: usize,
    pub strikes_each_side: i64,
    pub strike_step: f64,
    pub markup: f64,
    pub markup_persistence: f64,
    pub markup_noise: f64,
    pub option_persistence: f64,
    pub option_noise: f64,
    pub expiry_slope: f64,
    pub priced_in: f64,
    pub slope: f64,
    pub curvature: f64,
    pub learnable: bool,
}

impl Default for SyntheticIvOptions {
    fn default() -> Self {
        SyntheticIvOptions {
            seed: 5,
            spot: 24000.0,
            long_trade: 0.14,
            expiries: 2,
            strikes_each_side: 10,
            strike_step: 50.0,
            markup: 0.015,
            markup_persistence: 0.8,
            markup_noise: 0.006,
            option_persistence: 0.5,
            option_noise: 0.004,
            expiry_slope: 0.01,
            priced_in: 0.5,
            slope: -0.6,
            curvature: 3.0,
            learnable: true,
        }
    }
}

/// One snapshot five minutes before each session close of a synthetic market whose IV has learnable dynamics
/// (or, with `learnable` false, nothing to learn).
pub fn synthetic_iv_history(start: NaiveDate, days: usize, o: &SyntheticIvOptions, cfg: &Settings) -> Vec<(Dt, ChainFrame)> {
    let none = Holidays::new();
    let mut rng = NpRng::new(o.seed);
    let daily_long = o.long_trade.powi(2) / 252.0;
    let (alpha, lean, beta) = (0.04, 0.12, 0.85);
    let persistence = alpha + 0.5 * lean + beta;
    let omega = daily_long * (1.0 - persistence);
    let (mut vol, mut prev_r, mut close) = (daily_long, 0.0f64, o.spot);
    let mut m = 0.0;
    let mut dev: HashMap<(NaiveDate, i64), f64> = HashMap::new();
    let mut oi_state: HashMap<(NaiveDate, i64, Kind), f64> = HashMap::new();
    let rate = cfg.carry_rate;
    let unit = cfg.unit_multiple as f64;
    let stationary = o.option_noise / py_max(1.0 - o.option_persistence.powi(2), 1e-6).sqrt();
    let mut out = vec![];
    let (mut day, mut taken) = (start, 0usize);
    while taken < days {
        if !is_operating_day(day, &none) {
            day += Duration::days(1);
            continue;
        }
        vol = omega + (alpha + if prev_r < 0.0 { lean } else { 0.0 }) * prev_r * prev_r + beta * vol;
        let r = vol.sqrt() * rng.standard_normal();
        close *= r.exp();
        prev_r = r;
        let vol_next = omega + (alpha + if r < 0.0 { lean } else { 0.0 }) * r * r + beta * vol;
        let seen = vol + o.priced_in * (vol_next - vol);
        if o.learnable {
            m = o.markup_persistence * m + o.markup_noise * rng.standard_normal();
        } else {
            m += o.markup_noise * rng.standard_normal();
        }
        let ts = localize(session_bounds(day, cfg).1 - Duration::minutes(5), cfg);
        let forecast = |sessions: i64| -> f64 {
            let k = sessions.max(1);
            let path: Vec<f64> = (1..=k).map(|j| daily_long + persistence.powf(j as f64) * (seen - daily_long)).collect();
            (py_max(np_mean(&path), 1e-12) * 252.0).sqrt()
        };
        let mut rows = vec![];
        let mut first_fwd = close;
        let mut base = 0.0;
        for (h_index, h) in weekly_expiries(day, o.expiries, 3).into_iter().enumerate() {
            let tau = tau_years(&ts, h, cfg);
            if tau <= 0.0 {
                continue;
            }
            let fwd = close * (rate * tau).exp();
            if h_index == 0 {
                first_fwd = fwd;
            }
            let cal_days = tau * cfg.year_days;
            base = if o.learnable {
                let stretch = if seen < 1.3 * daily_long { 1.0 } else { -0.5 };
                forecast(1i64.max(py_round0(cal_days * 5.0 / 7.0) as i64)) + o.markup + m + stretch * o.expiry_slope * (cal_days - 7.0) / 7.0
            } else {
                o.long_trade + o.markup + m
            };
            let central = py_round0(close / o.strike_step) * o.strike_step;
            for i in -o.strikes_each_side..=o.strikes_each_side {
                let strike = central + i as f64 * o.strike_step;
                let key = (h, strike_key(strike));
                let u = if o.learnable {
                    let u = match dev.get(&key) {
                        None => rng.normal(0.0, stationary),
                        Some(&u) => o.option_persistence * u + o.option_noise * rng.standard_normal(),
                    };
                    dev.insert(key, u);
                    u
                } else {
                    0.0
                };
                let k = (strike / fwd).ln();
                let iv = py_max(0.03, base + o.slope * k + o.curvature * k * k + u);
                for kind in [Kind::Upper, Kind::Lower] {
                    let fair = black_76_value(fwd, strike, tau, iv, rate, kind);
                    let ltp = py_max(0.05, py_round0(fair / 0.05) * 0.05);
                    let half = py_max(0.05, py_round0(0.004 * fair / 0.05) * 0.05);
                    let level = 1_000_000.0 * (0.3 + (-0.5 * (i as f64 / 8.0).powi(2)).exp()) * if h_index == 0 { 1.0 } else { 0.5 };
                    let skey = (h, strike_key(strike), kind);
                    let oi = match oi_state.get(&skey) {
                        None => level * (1.0 + 0.05 * rng.uniform(-1.0, 1.0)),
                        Some(&p) => p * (1.0 + 0.03 * rng.uniform(-1.0, 1.0)),
                    };
                    oi_state.insert(skey, oi);
                    let bid_qty = unit * rng.integers(1, 40) as f64;
                    let ask_qty = unit * rng.integers(1, 40) as f64;
                    let volume = py_round0(oi * rng.uniform(0.5, 1.5) * (-(strike - fwd).abs() / (6.0 * o.strike_step)).exp());
                    let mut row = ChainRow::new(h, strike, kind);
                    row.ltp = ltp;
                    row.bid = py_max(0.05, ltp - half);
                    row.ask = ltp + half;
                    row.bid_qty = bid_qty;
                    row.ask_qty = ask_qty;
                    row.volume = volume;
                    row.oi = py_round0(oi / unit) * unit;
                    row.iv = iv;
                    rows.push(row.normalized());
                }
            }
        }
        let vix = 100.0 * if o.learnable { forecast(21) + o.markup + m } else { base };
        let mut frame = ChainFrame::new(ts, py_round(close, 2));
        frame.rows = rows;
        frame.futures = py_round(first_fwd, 2);
        frame.vix = vix;
        frame.source = "synthetic".into();
        out.push((ts, frame));
        taken += 1;
        day += Duration::days(1);
        if dev.len() > 4000 {
            dev.retain(|k, _| k.0 >= day);
            oi_state.retain(|k, _| k.0 >= day);
        }
    }
    out
}
