//! The chart model as the desk runs it (python/optionselling/chart_live.py): Profile 6's trade filter and the
//! advice logged beside every profile's trades.
//!
//! The chart model (step 3, chart_model.py and chart_net.py) reads the index's last 60 daily bars and 29 summary
//! inputs and predicts the next days' risk: quantiles of the next close, gap, lows and highs (in daily sigmas) and
//! the chances of the standard trade's stop and target. Here the exported network (GRU 8 -> 64, a layer over the
//! summary inputs, two trunk layers, the index's heads) runs in plain loops, 5 seeds averaged.
//!
//! The filter (tools/run_chart_model.py, thresholds fixed on 2024 by tools/export_chart_live.py):
//! * a directional trade is skipped when the predicted chance of the standard trade's stop on its side is above
//!   the trend book's threshold (the run's 60% skip share);
//! * a non-directional sold position (iron condors, butterflies, sold strangles and straddles) is skipped when
//!   the widest predicted 5-day close is above the short_vol book's threshold (30% skip share);
//! * a non-directional bought position has no rule: the model only judged the two books.
//!
//! The reviewer failed this filter on both books (20 Dec 2026). The user's choice of 21 Dec 2026: Profile 6
//! trades with it anyway; on Profiles 1 to 5 it only advises and never changes a trade.
//!
//! Files: `chart.json` and `chart.npz` beside the other algo models (trained/algo_models for Nifty,
//! trained/banknifty/algo_models for Bank Nifty). Other indices have none, so no Profile 6 runs there.
//!
//! The index's own volume is not in the desk's daily history, so the two volume channels read "no volume"
//! (as for the markets trained without one); on 2025-26 that keeps 90-94% of the filter's decisions the same.

use chrono::{Datelike, NaiveDate};
use misc::live_models::{read_npz, NpyArray};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;

pub const SEQ_LEN: usize = 60;
pub const N_CH: usize = 8;
pub const QUANTS: [&str; 8] = ["ret1", "dn5", "up5", "gap", "lo1", "hi1", "lo5", "hi5"];
pub const PROBS: [&str; 7] = ["big1", "long_stop", "long_target", "long_tail", "short_stop", "short_target", "short_tail"];
pub const NQ: usize = 3;
pub const PROB0: usize = QUANTS.len() * NQ;
pub const N_OUT: usize = PROB0 + PROBS.len();

/// One daily bar the model reads (a missing VIX close is None).
#[derive(Clone, Debug, PartialEq)]
pub struct DayBar {
    pub day: NaiveDate,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub vix: Option<f64>,
}

// ---- the network ---------------------------------------------------------------------------------------------

struct Mat {
    rows: usize,
    cols: usize,
    v: Vec<f64>,
}

impl Mat {
    fn of(a: &NpyArray) -> Result<Mat, String> {
        let (rows, cols) = match a.shape.as_slice() {
            [r, c] => (*r, *c),
            [r] => (*r, 1),
            s => return Err(format!("chart model: unexpected shape {s:?}")),
        };
        Ok(Mat { rows, cols, v: a.f64s() })
    }

    /// `W @ x + b` for one input vector.
    fn affine(&self, x: &[f64], b: &[f64]) -> Vec<f64> {
        (0..self.rows)
            .map(|r| {
                let row = &self.v[r * self.cols..(r + 1) * self.cols];
                row.iter().zip(x).map(|(w, x)| w * x).sum::<f64>() + b[r]
            })
            .collect()
    }
}

struct Net {
    wih: Mat,
    whh: Mat,
    bih: Vec<f64>,
    bhh: Vec<f64>,
    xin_w: Mat,
    xin_b: Vec<f64>,
    t0_w: Mat,
    t0_b: Vec<f64>,
    t3_w: Mat,
    t3_b: Vec<f64>,
    head_w: Mat,
    head_b: Vec<f64>,
    mu: Vec<f64>,
    sd: Vec<f64>,
}

fn sigmoid(x: f64) -> f64 {
    1.0 / (1.0 + (-x).exp())
}

/// torch's exact GELU, 0.5 x (1 + erf(x / sqrt 2)).
fn gelu(x: f64) -> f64 {
    0.5 * x * (1.0 + erf(x / std::f64::consts::SQRT_2))
}

/// erf to double precision (W. J. Cody's rational approximations, as in most C libraries).
pub fn erf(x: f64) -> f64 {
    if x.is_nan() {
        return f64::NAN;
    }
    let ax = x.abs();
    let r = if ax < 0.5 {
        const P: [f64; 5] = [3.16112374387056560e00, 1.13864154151050156e02, 3.77485237685302021e02, 3.20937758913846947e03, 1.85777706184603153e-1];
        const Q: [f64; 4] = [2.36012909523441209e01, 2.44024637934444173e02, 1.28261652607737228e03, 2.84423683343917062e03];
        let y = ax * ax;
        let mut num = P[4] * y;
        let mut den = y;
        for i in 0..3 {
            num = (num + P[i]) * y;
            den = (den + Q[i]) * y;
        }
        return x * (num + P[3]) / (den + Q[3]);
    } else if ax < 4.0 {
        const P: [f64; 9] = [
            5.64188496988670089e-1, 8.88314979438837594e00, 6.61191906371416295e01, 2.98635138197400131e02, 8.81952221241769090e02,
            1.71204761263407058e03, 2.05107837782607147e03, 1.23033935479799725e03, 2.15311535474403846e-8,
        ];
        const Q: [f64; 8] = [
            1.57449261107098347e01, 1.17693950891312499e02, 5.37181101862009858e02, 1.62138957456669019e03, 3.29079923573345963e03,
            4.36261909014324716e03, 3.43936767414372164e03, 1.23033935480374942e03,
        ];
        let mut num = P[8] * ax;
        let mut den = ax;
        for i in 0..7 {
            num = (num + P[i]) * ax;
            den = (den + Q[i]) * ax;
        }
        let res = (num + P[7]) / (den + Q[7]);
        let z = (ax * 16.0).trunc() / 16.0;
        let del = (ax - z) * (ax + z);
        (-z * z).exp() * (-del).exp() * res
    } else {
        const P: [f64; 6] = [3.05326634961232344e-1, 3.60344899949804439e-1, 1.25781726111229246e-1, 1.60837851487422766e-2, 6.58749161529837803e-4, 1.63153871373020978e-2];
        const Q: [f64; 5] = [2.56852019228982242e00, 1.87295284992346725e00, 5.27905102951428412e-1, 6.05183413124413191e-2, 2.33520497626869185e-3];
        let y = 1.0 / (ax * ax);
        let mut num = P[5] * y;
        let mut den = y;
        for i in 0..4 {
            num = (num + P[i]) * y;
            den = (den + Q[i]) * y;
        }
        let res = y * (num + P[4]) / (den + Q[4]);
        let res = (1.0 / std::f64::consts::PI.sqrt() - res) / ax;
        let z = (ax * 16.0).trunc() / 16.0;
        let del = (ax - z) * (ax + z);
        (-z * z).exp() * (-del).exp() * res
    };
    // r is erfc(|x|) here
    if x >= 0.0 {
        1.0 - r
    } else {
        r - 1.0
    }
}

impl Net {
    fn of(arrays: &HashMap<String, NpyArray>, prefix: &str) -> Result<Net, String> {
        let get = |k: &str| arrays.get(&format!("{prefix}{k}")).ok_or_else(|| format!("chart model: {prefix}{k} missing"));
        let vec = |k: &str| get(k).map(|a| a.f64s());
        Ok(Net {
            wih: Mat::of(get("gru__weight_ih_l0")?)?,
            whh: Mat::of(get("gru__weight_hh_l0")?)?,
            bih: vec("gru__bias_ih_l0")?,
            bhh: vec("gru__bias_hh_l0")?,
            xin_w: Mat::of(get("xin__0__weight")?)?,
            xin_b: vec("xin__0__bias")?,
            t0_w: Mat::of(get("trunk__0__weight")?)?,
            t0_b: vec("trunk__0__bias")?,
            t3_w: Mat::of(get("trunk__3__weight")?)?,
            t3_b: vec("trunk__3__bias")?,
            head_w: Mat::of(get("head__weight")?)?,
            head_b: vec("head__bias")?,
            mu: vec("scaler_mu")?,
            sd: vec("scaler_sd")?,
        })
    }

    /// Raw outputs: quantile values, then chance logits.
    fn forward(&self, seq: &[[f64; N_CH]], x: &[f64]) -> Vec<f64> {
        let hn = self.whh.cols;
        let mut h = vec![0.0; hn];
        for step in seq {
            let gi = self.wih.affine(step, &self.bih);
            let gh = self.whh.affine(&h, &self.bhh);
            let mut nh = vec![0.0; hn];
            for j in 0..hn {
                let r = sigmoid(gi[j] + gh[j]);
                let u = sigmoid(gi[hn + j] + gh[hn + j]);
                let n = (gi[2 * hn + j] + r * gh[2 * hn + j]).tanh();
                nh[j] = (1.0 - u) * n + u * h[j];
            }
            h = nh;
        }
        let mut xs: Vec<f64> = x
            .iter()
            .zip(self.mu.iter().zip(&self.sd))
            .map(|(&v, (&m, &s))| if v.is_finite() { ((v - m) / s).clamp(-6.0, 6.0) } else { 0.0 })
            .collect();
        xs.extend(x.iter().map(|v| if v.is_finite() { 1.0 } else { 0.0 }));
        let xi: Vec<f64> = self.xin_w.affine(&xs, &self.xin_b).into_iter().map(gelu).collect();
        let mut cat = h;
        cat.extend(xi);
        let t1: Vec<f64> = self.t0_w.affine(&cat, &self.t0_b).into_iter().map(gelu).collect();
        let emb: Vec<f64> = self.t3_w.affine(&t1, &self.t3_b).into_iter().map(f64::tanh).collect();
        self.head_w.affine(&emb, &self.head_b)
    }
}

fn sort_quantiles(p: &mut [f64]) {
    for i in 0..QUANTS.len() {
        let s = &mut p[i * NQ..(i + 1) * NQ];
        s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    }
}

/// The exported chart model of one index.
pub struct ChartModel {
    nets: Vec<Net>,
    pub x_cols: Vec<String>,
    pub thr_trend: f64,
    pub thr_short_vol: f64,
    pub meta: Value,
}

impl ChartModel {
    pub fn from_parts(meta_text: &str, npz: &[u8]) -> Result<ChartModel, String> {
        let meta: Value = serde_json::from_str(meta_text).map_err(|e| format!("chart.json: {e}"))?;
        let arrays: HashMap<String, NpyArray> = read_npz(npz)?.into_iter().collect();
        let seeds = meta.get("seeds").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        if seeds == 0 {
            return Err("chart.json: no seeds".into());
        }
        let nets = (0..seeds).map(|i| Net::of(&arrays, &format!("s{i}_"))).collect::<Result<Vec<_>, _>>()?;
        let x_cols: Vec<String> = meta
            .get("x_cols")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        if x_cols.len() != nets[0].mu.len() {
            return Err(format!("chart.json: {} inputs named, the network has {}", x_cols.len(), nets[0].mu.len()));
        }
        let thr = |k: &str| meta.get("thresholds").and_then(|t| t.get(k)).and_then(|v| v.as_f64()).ok_or(format!("chart.json: no {k} threshold"));
        Ok(ChartModel { thr_trend: thr("trend")?, thr_short_vol: thr("short_vol")?, nets, x_cols, meta })
    }

    /// The seeds' predictions averaged (chances as probabilities), each target's quantiles sorted.
    pub fn predict(&self, seq: &[[f64; N_CH]], x: &[f64]) -> Vec<f64> {
        let mut acc = vec![0.0; N_OUT];
        for net in &self.nets {
            let mut out = net.forward(seq, x);
            for v in out[PROB0..].iter_mut() {
                *v = sigmoid(*v);
            }
            sort_quantiles(&mut out);
            for (a, o) in acc.iter_mut().zip(out) {
                *a += o;
            }
        }
        let n = self.nets.len() as f64;
        for a in acc.iter_mut() {
            *a /= n;
        }
        sort_quantiles(&mut acc);
        acc
    }
}

/// The chart model of the process's index, loaded once (None where the index has none: only Nifty and Bank Nifty).
pub fn cached() -> Option<Arc<ChartModel>> {
    static CACHE: Lazy<Mutex<HashMap<String, Option<Arc<ChartModel>>>>> = Lazy::new(|| Mutex::new(HashMap::new()));
    let key = dcore::underlyings::active().key.to_string();
    let mut c = CACHE.lock();
    c.entry(key)
        .or_insert_with(|| match misc::live_models::raw_parts("chart") {
            Some((meta, npz)) => match ChartModel::from_parts(&meta, &npz) {
                Ok(m) => Some(Arc::new(m)),
                Err(e) => {
                    log::error!("chart model: {e}");
                    None
                }
            },
            None => None,
        })
        .clone()
}

// ---- inputs (chart_model.market_frame, for the last day) -----------------------------------------------------

/// pandas rolling(n, min_periods) over finite values: f of the window's finite values, NaN when fewer than minp.
fn rolling(x: &[f64], n: usize, minp: usize, f: impl Fn(&[f64]) -> f64) -> Vec<f64> {
    let mut out = vec![f64::NAN; x.len()];
    let mut buf = Vec::with_capacity(n);
    for k in 0..x.len() {
        buf.clear();
        let lo = (k + 1).saturating_sub(n);
        buf.extend(x[lo..=k].iter().copied().filter(|v| v.is_finite()));
        if buf.len() >= minp.max(1) {
            out[k] = f(&buf);
        }
    }
    out
}

fn std1(w: &[f64]) -> f64 {
    if w.len() < 2 {
        return f64::NAN;
    }
    let m = w.iter().sum::<f64>() / w.len() as f64;
    (w.iter().map(|v| (v - m) * (v - m)).sum::<f64>() / (w.len() - 1) as f64).sqrt()
}

fn mean(w: &[f64]) -> f64 {
    w.iter().sum::<f64>() / w.len() as f64
}

fn median(w: &[f64]) -> f64 {
    let mut v = w.to_vec();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

fn maxf(w: &[f64]) -> f64 {
    w.iter().copied().fold(f64::NEG_INFINITY, f64::max)
}

fn minf(w: &[f64]) -> f64 {
    w.iter().copied().fold(f64::INFINITY, f64::min)
}

/// chart_model.sigma: the n-day standard deviation of daily log returns, floored at a quarter of its 252-day median.
pub fn sigma(close: &[f64], n: usize) -> Vec<f64> {
    let mut r = vec![f64::NAN; close.len()];
    for k in 1..close.len() {
        r[k] = close[k].ln() - close[k - 1].ln();
    }
    let s = rolling(&r, n, n.min(10), std1);
    let floor = rolling(&s, 252, 60, median);
    s.iter()
        .zip(&floor)
        .map(|(&s, &f)| {
            let f = if f.is_finite() { f * 0.25 } else { 0.0 };
            let v = if s.is_nan() { s } else { s.max(f) };
            if v == 0.0 {
                f64::NAN
            } else {
                v
            }
        })
        .collect()
}

/// The model's inputs for the last bar of `bars` (oldest first): the 60 x 8 sequence and the named summary inputs.
/// `next_day` is the next session's date (the calendar is known). None when the bars cannot give a full window.
pub fn inputs(bars: &[DayBar], next_day: NaiveDate) -> Option<(Vec<[f64; N_CH]>, HashMap<&'static str, f64>)> {
    let n = bars.len();
    if n < SEQ_LEN + 21 {
        return None;
    }
    let c: Vec<f64> = bars.iter().map(|b| b.close).collect();
    let fin = |v: f64| v.is_finite() && v > 0.0;
    let ohlc: Vec<bool> = bars.iter().map(|b| fin(b.high) && fin(b.low)).collect();
    let lc: Vec<f64> = c.iter().map(|v| v.ln()).collect();
    let sig = sigma(&c, 20);
    // reliable opens: present, and not mostly within 0.05% of the previous close over 60 days
    let near: Vec<f64> = (0..n)
        .map(|k| {
            if k == 0 || !fin(bars[k].open) {
                return 0.0;
            }
            ((bars[k].open / c[k - 1] - 1.0).abs() < 5e-4) as i64 as f64
        })
        .collect();
    let share = rolling(&near, 60, 10, mean);
    let oko: Vec<bool> = (0..n).map(|k| fin(bars[k].open) && share[k].is_finite().then_some(share[k]).unwrap_or(1.0) < 0.35 && ohlc[k]).collect();
    let t = n - 1;
    let s_t = sig[t];
    if !s_t.is_finite() {
        return None;
    }
    let mut x: HashMap<&'static str, f64> = HashMap::new();
    for (k, name) in [(1usize, "x_ret1"), (2, "x_ret2"), (5, "x_ret5"), (10, "x_ret10"), (20, "x_ret20"), (60, "x_ret60")] {
        x.insert(name, (lc[t] - lc[t - k]) / (s_t * (k as f64).sqrt()));
    }
    for (w, name) in [(20usize, "x_ma20"), (50, "x_ma50"), (200, "x_ma200")] {
        let m = rolling(&c, w, w / 2, mean);
        x.insert(name, (lc[t] - m[t].ln()) / s_t);
    }
    for (w, hi, lo) in [(20usize, "x_hi20", "x_lo20"), (55, "x_hi55", "x_lo55"), (252, "x_hi252", "x_lo252")] {
        let mx = rolling(&c, w, w / 2, maxf);
        let mn = rolling(&c, w, w / 2, minf);
        x.insert(hi, (lc[t] - mx[t].ln()) / s_t);
        x.insert(lo, (lc[t] - mn[t].ln()) / s_t);
    }
    let s5 = sigma(&c, 5);
    x.insert("x_vol5_20", (s5[t] / s_t).ln());
    let sig_med = rolling(&sig, 252, 60, median);
    x.insert("x_vol20_252", (s_t / sig_med[t]).ln());
    // RSI 14 (Wilder's smoothing as pandas ewm(alpha=1/14, adjust=False))
    let d: Vec<f64> = (0..n).map(|k| if k == 0 { f64::NAN } else { c[k] - c[k - 1] }).collect();
    let up = crate::algo_live::ewm(&d.iter().map(|v| if v.is_nan() { *v } else { v.max(0.0) }).collect::<Vec<_>>(), 1.0 / 14.0);
    let dn = crate::algo_live::ewm(&d.iter().map(|v| if v.is_nan() { *v } else { (-v).max(0.0) }).collect::<Vec<_>>(), 1.0 / 14.0);
    let rsi = if dn[t] == 0.0 { f64::NAN } else { 100.0 - 100.0 / (1.0 + up[t] / dn[t]) };
    x.insert("x_rsi", rsi / 100.0 - 0.5);
    x.insert("x_dow", bars[t].day.weekday().num_days_from_monday() as f64 / 4.0);
    x.insert("x_break", ((next_day - bars[t].day).num_days().min(5)) as f64);
    let rng: Vec<f64> = bars.iter().map(|b| b.high.ln() - b.low.ln()).zip(&sig).map(|(r, s)| r / s).collect();
    let rng_ok: Vec<f64> = rng.iter().zip(&ohlc).map(|(r, ok)| if *ok { *r } else { f64::NAN }).collect();
    let rng5 = rolling(&rng_ok, 5, 3, mean);
    x.insert("x_gap_last", if oko[t] { (bars[t].open.ln() - lc[t - 1]) / s_t } else { f64::NAN });
    x.insert("x_range_last", if ohlc[t] { rng[t] } else { f64::NAN });
    x.insert("x_range5", if ohlc[t] { rng5[t] } else { f64::NAN });
    let hl = bars[t].high - bars[t].low;
    x.insert("x_cloc", if ohlc[t] && hl != 0.0 { (c[t] - bars[t].low) / hl - 0.5 } else { f64::NAN });
    x.insert("x_ohlc", ohlc[t] as i64 as f64);
    // India VIX, carried forward up to 3 days
    let mut v = vec![f64::NAN; n];
    let mut last = f64::NAN;
    let mut age = usize::MAX;
    for k in 0..n {
        match bars[k].vix.filter(|v| v.is_finite() && *v > 0.0) {
            Some(val) => {
                last = val;
                age = 0;
                v[k] = val;
            }
            None => {
                age = age.saturating_add(1);
                if age <= 3 {
                    v[k] = last;
                }
            }
        }
    }
    let vmed = rolling(&v, 252, 60, median);
    x.insert("x_vix", (v[t] / vmed[t]).ln());
    x.insert("x_vix_chg1", (v[t] / v[t - 1]).ln());
    x.insert("x_vix_chg5", (v[t] / v[t - 5]).ln());
    x.insert("x_vix_vs_rv", ((v[t] / 100.0 / 252f64.sqrt()) / s_t).ln());
    for val in x.values_mut() {
        if !val.is_finite() {
            *val = f64::NAN;
        }
    }
    // the sequence: moves in the decision day's sigma, the volatility path relative to now, no volume
    let mut seq = Vec::with_capacity(SEQ_LEN);
    for k in n - SEQ_LEN..n {
        let prev = if k > 0 { lc[k - 1] } else { f64::NAN };
        let raw = [
            lc[k] - prev,
            if oko[k] { bars[k].open.ln() - prev } else { 0.0 },
            if ohlc[k] { bars[k].high.ln() - prev } else { 0.0 },
            if ohlc[k] { bars[k].low.ln() - prev } else { 0.0 },
            ohlc[k] as i64 as f64,
            sig[k].ln(),
            0.0,
            0.0,
        ];
        let mut row = [0.0; N_CH];
        for (j, r) in raw.iter().enumerate() {
            let v = match j {
                0..=3 => r / s_t,
                5 => r - s_t.ln(),
                _ => *r,
            };
            row[j] = if v.is_nan() { 0.0 } else { v.clamp(-10.0, 10.0) };
        }
        seq.push(row);
    }
    Some((seq, x))
}

/// The prediction for the last bar of `bars`: (outputs, the summary inputs in the model's order).
pub fn predict_bars(model: &ChartModel, bars: &[DayBar], next_day: NaiveDate) -> Option<(Vec<f64>, Vec<f64>)> {
    let (seq, xm) = inputs(bars, next_day)?;
    let x: Vec<f64> = model.x_cols.iter().map(|k| xm.get(k.as_str()).copied().unwrap_or(f64::NAN)).collect();
    Some((model.predict(&seq, &x), x))
}

/// The two scores the filter reads.
pub fn stop_chance(pred: &[f64], side: i64) -> f64 {
    let k = if side > 0 { "long_stop" } else { "short_stop" };
    pred[PROB0 + PROBS.iter().position(|p| *p == k).expect("a chance")]
}

pub fn widest_range(pred: &[f64]) -> f64 {
    let up = QUANTS.iter().position(|q| *q == "up5").expect("up5") * NQ + NQ - 1;
    let dn = QUANTS.iter().position(|q| *q == "dn5").expect("dn5") * NQ;
    pred[up].max(-pred[dn])
}

// ---- the advice --------------------------------------------------------------------------------------------

/// What the chart model says about one trade.
#[derive(Clone, Debug, PartialEq)]
pub struct Advice {
    /// "take", "skip" or "none" (no rule for this kind of trade, or no prediction)
    pub verdict: &'static str,
    /// "trend" (the stop chance), "short_vol" (the widest 5-day close) or ""
    pub rule: &'static str,
    pub score: f64,
    pub threshold: f64,
    /// the bar the prediction comes from
    pub as_of: Option<NaiveDate>,
    pub text: String,
}

impl Advice {
    pub fn none(text: &str) -> Advice {
        Advice { verdict: "none", rule: "", score: f64::NAN, threshold: f64::NAN, as_of: None, text: text.to_string() }
    }
}

/// The reviewer's verdict on the filter, shown with every piece of advice.
pub const REVIEWER_NOTE: &str = "reviewer: the chart filter failed on both books (20 Dec 2026)";

/// The advice for a trade on `side` (0: non-directional), `selling` when a non-directional position is net sold.
pub fn advise(model: &ChartModel, pred: &[f64], as_of: NaiveDate, side: i64, selling: bool) -> Advice {
    if side != 0 {
        let score = stop_chance(pred, side);
        let th = model.thr_trend;
        let skip = score > th;
        let text = format!(
            "chart model: {} chance of the {} stop {:.0}% against the {:.0}% skip line (as of {})",
            if skip { "skip," } else { "take," },
            if side > 0 { "long" } else { "short" },
            score * 100.0,
            th * 100.0,
            as_of.format("%d %b")
        );
        return Advice { verdict: if skip { "skip" } else { "take" }, rule: "trend", score, threshold: th, as_of: Some(as_of), text };
    }
    if !selling {
        return Advice { as_of: Some(as_of), ..Advice::none("chart model: no rule for a bought non-directional position") };
    }
    let score = widest_range(pred);
    let th = model.thr_short_vol;
    let skip = score > th;
    let text = format!(
        "chart model: {} widest 5-day move {:.2} sigma against the {:.2} skip line (as of {})",
        if skip { "skip," } else { "take," },
        score,
        th,
        as_of.format("%d %b")
    );
    Advice { verdict: if skip { "skip" } else { "take" }, rule: "short_vol", score, threshold: th, as_of: Some(as_of), text }
}
