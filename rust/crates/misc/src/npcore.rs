//! The indicator panel and model inputs (npcore.py): the same columns and rules as
//! `indicators.feature_frame` and `features.model_inputs`, here as plain loops over `Vec<f64>` with the same
//! per-element formulas and numpy's summation order (pairwise sums in window means and deviations).
//!
//! Input: 1-minute bars ([`Bars`]): naive IST bar starts as minutes since 1970-01-01, open, high, low,
//! close, and optionally India VIX 5-minute bars. Output: a [`Panel`] (column -> values on the 1-minute grid).

use chrono::{NaiveDate, NaiveDateTime};
use dcore::num::{np_maximum, np_mean, np_minimum, np_quantile, np_sum};
use std::collections::HashMap;

pub const OPEN_MIN: i64 = 9 * 60 + 15;
const NAN: f64 = f64::NAN;

fn epoch() -> NaiveDate {
    NaiveDate::from_ymd_opt(1970, 1, 1).unwrap()
}

/// Minutes since 1970-01-01 of a naive datetime (`datetime64[m]`, seconds dropped).
pub fn to_minutes(dt: &NaiveDateTime) -> i64 {
    let days = (dt.date() - epoch()).num_days();
    days * 1440 + (dt.time() - chrono::NaiveTime::MIN).num_minutes()
}

/// Days since 1970-01-01 (`datetime64[D]`).
pub fn to_days(d: NaiveDate) -> i64 {
    (d - epoch()).num_days()
}

pub fn from_minutes(m: i64) -> NaiveDateTime {
    epoch().and_hms_opt(0, 0, 0).unwrap() + chrono::Duration::minutes(m)
}

/// 1-minute bars: start times (minutes since the epoch, naive IST, sorted) and prices, with the session day,
/// the day's index and the minute from 09:15.
#[derive(Clone, Debug, PartialEq)]
pub struct Bars {
    pub ts: Vec<i64>,
    pub o: Vec<f64>,
    pub h: Vec<f64>,
    pub l: Vec<f64>,
    pub c: Vec<f64>,
    /// days since the epoch
    pub day: Vec<i64>,
    pub day_id: Vec<usize>,
    pub minute: Vec<i64>,
}

impl Bars {
    pub fn new(ts: Vec<i64>, o: Vec<f64>, h: Vec<f64>, l: Vec<f64>, c: Vec<f64>) -> Self {
        let day: Vec<i64> = ts.iter().map(|t| t.div_euclid(1440)).collect();
        let mut uniq = day.clone();
        uniq.sort_unstable();
        uniq.dedup();
        let day_id = day.iter().map(|d| uniq.binary_search(d).unwrap()).collect();
        let minute = ts.iter().zip(&day).map(|(t, d)| t - d * 1440 - OPEN_MIN).collect();
        Bars { ts, o, h, l, c, day, day_id, minute }
    }

    pub fn from_naive(ts: &[NaiveDateTime], o: Vec<f64>, h: Vec<f64>, l: Vec<f64>, c: Vec<f64>) -> Self {
        Self::new(ts.iter().map(to_minutes).collect(), o, h, l, c)
    }

    pub fn len(&self) -> usize {
        self.ts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ts.is_empty()
    }
}

/// Columns in insertion order (a Python dict of arrays).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Panel {
    names: Vec<String>,
    cols: Vec<Vec<f64>>,
    index: HashMap<String, usize>,
}

impl Panel {
    pub fn new() -> Self {
        Self::default()
    }

    /// `p[name] = values` (an existing column keeps its place).
    pub fn insert(&mut self, name: impl Into<String>, values: Vec<f64>) {
        let name = name.into();
        match self.index.get(&name) {
            Some(&i) => self.cols[i] = values,
            None => {
                self.index.insert(name.clone(), self.names.len());
                self.names.push(name);
                self.cols.push(values);
            }
        }
    }

    pub fn extend(&mut self, other: Vec<(String, Vec<f64>)>) {
        for (k, v) in other {
            self.insert(k, v);
        }
    }

    pub fn get(&self, name: &str) -> Option<&[f64]> {
        self.index.get(name).map(|&i| self.cols[i].as_slice())
    }

    /// `p[name]`; panics for a missing column (a KeyError in Python).
    pub fn col(&self, name: &str) -> &[f64] {
        self.get(name).unwrap_or_else(|| panic!("no column {name:?} in the panel"))
    }

    pub fn contains(&self, name: &str) -> bool {
        self.index.contains_key(name)
    }

    pub fn names(&self) -> &[String] {
        &self.names
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &[f64])> {
        self.names.iter().map(|s| s.as_str()).zip(self.cols.iter().map(|c| c.as_slice()))
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
}

// ---- moving averages ----------------------------------------------------------------------------

/// pandas `ewm(span=n, adjust=False, min_periods=n).mean()`.
pub fn ema(x: &[f64], n: usize) -> Vec<f64> {
    ewm_alpha(x, 2.0 / (n as f64 + 1.0), n)
}

/// pandas `rolling(n, min_periods=n).mean()` (each window summed pairwise, as numpy).
pub fn sma(x: &[f64], n: usize) -> Vec<f64> {
    let mut out = vec![NAN; x.len()];
    if n >= 1 && x.len() >= n {
        for i in n - 1..x.len() {
            out[i] = np_sum(&x[i + 1 - n..=i]) / n as f64;
        }
    }
    out
}

/// pandas `rolling(n, min_periods=n).std(ddof=0)` (numpy's two-pass std per window).
pub fn rolling_std(x: &[f64], n: usize) -> Vec<f64> {
    let mut out = vec![NAN; x.len()];
    if n >= 1 && x.len() >= n {
        let mut dev = vec![0.0; n];
        for i in n - 1..x.len() {
            let w = &x[i + 1 - n..=i];
            let mean = np_sum(w) / n as f64;
            for (d, &v) in dev.iter_mut().zip(w) {
                let e = v - mean;
                *d = e * e;
            }
            out[i] = (np_sum(&dev) / n as f64).sqrt();
        }
    }
    out
}

/// NaN replaced by the last value before it that is not NaN (pandas ffill).
pub fn ffill(v: &[f64]) -> Vec<f64> {
    let mut last = NAN;
    v.iter()
        .map(|&x| {
            if !x.is_nan() {
                last = x;
            }
            last
        })
        .collect()
}

/// Wilder's smoothing seeded with the mean of the first n values (same as indicators.wilder).
pub fn wilder(x: &[f64], n: usize) -> Vec<f64> {
    let mut out = vec![NAN; x.len()];
    let valid = x.iter().filter(|v| !v.is_nan()).count();
    if valid < n || n == 0 {
        return out;
    }
    let start = x.iter().position(|v| !v.is_nan()).unwrap();
    let end = start + n;
    if end > x.len() || x[start..end].iter().any(|v| v.is_nan()) {
        return ewm_alpha(x, 1.0 / n as f64, n);
    }
    let mut prev = np_mean(&x[start..end]);
    out[end - 1] = prev;
    let a = 1.0 / n as f64;
    for i in end..x.len() {
        let v = x[i];
        if !v.is_nan() {
            prev = prev + a * (v - prev);
        }
        out[i] = prev;
    }
    out
}

/// pandas `ewm(alpha=alpha, adjust=False, min_periods=min_periods).mean()` with ignore_na=False: a gap of
/// missing values ages the old average, as pandas does.
pub fn ewm_alpha(x: &[f64], alpha: f64, min_periods: usize) -> Vec<f64> {
    let mut out = vec![NAN; x.len()];
    let keep = 1.0 - alpha;
    let mut y = NAN;
    let mut seen = 0usize;
    let mut old = 1.0;
    for (i, &v) in x.iter().enumerate() {
        if v.is_nan() {
            if seen > 0 {
                old *= keep;
                if seen >= min_periods {
                    out[i] = y;
                }
            }
            continue;
        }
        if seen == 0 {
            y = v;
        } else {
            old *= keep;
            if y != v {
                y = (old * y + alpha * v) / (old + alpha);
            }
        }
        old = 1.0;
        seen += 1;
        if seen >= min_periods {
            out[i] = y;
        }
    }
    out
}

/// `np.r_[np.nan, np.diff(a)]`.
fn diff_nan(a: &[f64]) -> Vec<f64> {
    let mut out = Vec::with_capacity(a.len());
    if !a.is_empty() {
        out.push(NAN);
    }
    out.extend(a.windows(2).map(|w| w[1] - w[0]));
    out
}

pub fn rsi(c: &[f64], n: usize) -> Vec<f64> {
    let diff = diff_nan(c);
    let gain = wilder(&diff.iter().map(|&d| if d.is_nan() { NAN } else { np_maximum(d, 0.0) }).collect::<Vec<_>>(), n);
    let loss = wilder(&diff.iter().map(|&d| if d.is_nan() { NAN } else { np_maximum(-d, 0.0) }).collect::<Vec<_>>(), n);
    gain.iter()
        .zip(&loss)
        .map(|(&g, &l)| {
            if g.is_nan() {
                NAN
            } else if l == 0.0 {
                100.0
            } else {
                let rs = g / l;
                100.0 - 100.0 / (1.0 + rs)
            }
        })
        .collect()
}

/// (macd, macd_signal, macd_hist).
pub fn macd(c: &[f64], fast: usize, slow: usize, signal: usize) -> Vec<(String, Vec<f64>)> {
    let (f, s) = (ema(c, fast), ema(c, slow));
    let line: Vec<f64> = f.iter().zip(&s).map(|(a, b)| a - b).collect();
    let sig = ema(&line, signal);
    let hist = line.iter().zip(&sig).map(|(a, b)| a - b).collect();
    vec![("macd".into(), line), ("macd_signal".into(), sig), ("macd_hist".into(), hist)]
}

/// `np.nanmax` of (h - l, |h - prev close|, |l - prev close|).
pub fn true_range(h: &[f64], l: &[f64], c: &[f64]) -> Vec<f64> {
    (0..c.len())
        .map(|i| {
            let prev = if i == 0 { NAN } else { c[i - 1] };
            let vals = [h[i] - l[i], (h[i] - prev).abs(), (l[i] - prev).abs()];
            // np.fmax.reduce over the three rows: NaN only when all are NaN
            let fmax = |a: f64, b: f64| if a.is_nan() { b } else if b.is_nan() || a >= b { a } else { b };
            fmax(fmax(vals[0], vals[1]), vals[2])
        })
        .collect()
}

pub fn atr(h: &[f64], l: &[f64], c: &[f64], n: usize) -> Vec<f64> {
    wilder(&true_range(h, l, c), n)
}

/// (bb_mid, bb_up, bb_lo, bb_width, bb_pctb).
pub fn bollinger(c: &[f64], n: usize, k: f64) -> Vec<(String, Vec<f64>)> {
    let mid = sma(c, n);
    let sd = rolling_std(c, n);
    let up: Vec<f64> = mid.iter().zip(&sd).map(|(m, s)| m + k * s).collect();
    let lo: Vec<f64> = mid.iter().zip(&sd).map(|(m, s)| m - k * s).collect();
    let width = (0..c.len()).map(|i| (up[i] - lo[i]) / mid[i]).collect();
    let pctb = (0..c.len()).map(|i| (c[i] - lo[i]) / (up[i] - lo[i])).collect();
    vec![("bb_mid".into(), mid), ("bb_up".into(), up), ("bb_lo".into(), lo), ("bb_width".into(), width), ("bb_pctb".into(), pctb)]
}

/// (st_line, st_dir).
pub fn supertrend(h: &[f64], l: &[f64], c: &[f64], n: usize, mult: f64) -> Vec<(String, Vec<f64>)> {
    let a = atr(h, l, c, n);
    let len = c.len();
    let hl2: Vec<f64> = (0..len).map(|i| (h[i] + l[i]) / 2.0).collect();
    let upper: Vec<f64> = (0..len).map(|i| hl2[i] + mult * a[i]).collect();
    let lower: Vec<f64> = (0..len).map(|i| hl2[i] - mult * a[i]).collect();
    let (mut fu, mut fl) = (vec![NAN; len], vec![NAN; len]);
    let (mut line, mut direction) = (vec![NAN; len], vec![0.0; len]);
    for i in 0..len {
        if a[i].is_nan() {
            continue;
        }
        if i == 0 || fu[i - 1].is_nan() {
            fu[i] = upper[i];
            fl[i] = lower[i];
            direction[i] = 1.0;
            line[i] = fl[i];
            continue;
        }
        fu[i] = if upper[i] < fu[i - 1] || c[i - 1] > fu[i - 1] { upper[i] } else { fu[i - 1] };
        fl[i] = if lower[i] > fl[i - 1] || c[i - 1] < fl[i - 1] { lower[i] } else { fl[i - 1] };
        if direction[i - 1] > 0.0 {
            direction[i] = if c[i] < fl[i] { -1.0 } else { 1.0 };
        } else {
            direction[i] = if c[i] > fu[i] { 1.0 } else { -1.0 };
        }
        line[i] = if direction[i] > 0.0 { fl[i] } else { fu[i] };
    }
    for i in 0..len {
        if line[i].is_nan() {
            direction[i] = NAN;
        }
    }
    vec![("st_line".into(), line), ("st_dir".into(), direction)]
}

/// (plus_di, minus_di, adx).
pub fn adx(h: &[f64], l: &[f64], c: &[f64], n: usize) -> Vec<(String, Vec<f64>)> {
    let len = c.len();
    let up = diff_nan(h);
    let down: Vec<f64> = (0..len).map(|i| if i == 0 { NAN } else { -(l[i] - l[i - 1]) }).collect();
    let plus_dm: Vec<f64> = (0..len).map(|i| if up[i] > down[i] && up[i] > 0.0 { up[i] } else { 0.0 }).collect();
    let minus_dm: Vec<f64> = (0..len).map(|i| if down[i] > up[i] && down[i] > 0.0 { down[i] } else { 0.0 }).collect();
    let tr = wilder(&true_range(h, l, c), n);
    let wp = wilder(&plus_dm, n);
    let wm = wilder(&minus_dm, n);
    let plus_di: Vec<f64> = (0..len).map(|i| 100.0 * wp[i] / tr[i]).collect();
    let minus_di: Vec<f64> = (0..len).map(|i| 100.0 * wm[i] / tr[i]).collect();
    let dx: Vec<f64> = (0..len)
        .map(|i| {
            let s = plus_di[i] + minus_di[i];
            let s = if s == 0.0 { NAN } else { s };
            100.0 * (plus_di[i] - minus_di[i]).abs() / s
        })
        .collect();
    let a = wilder(&dx, n);
    vec![("plus_di".into(), plus_di), ("minus_di".into(), minus_di), ("adx".into(), a)]
}

// ---- sessions and timeframes --------------------------------------------------------------------

/// (start, end) index of each day id.
pub fn day_bounds(day_id: &[usize]) -> Vec<(usize, usize)> {
    let Some(&max) = day_id.iter().max() else { return vec![] };
    (0..=max)
        .map(|k| (day_id.partition_point(|&d| d < k), day_id.partition_point(|&d| d <= k)))
        .collect()
}

pub fn vwap(b: &Bars) -> Vec<f64> {
    let tp: Vec<f64> = (0..b.len()).map(|i| (b.h[i] + b.l[i] + b.c[i]) / 3.0).collect();
    let mut out = vec![0.0; b.len()];
    for (s, e) in day_bounds(&b.day_id) {
        let mut acc = 0.0;
        for i in s..e {
            acc += tp[i];
            out[i] = acc / (i - s + 1) as f64;
        }
    }
    out
}

fn shift1(a: &[f64]) -> Vec<f64> {
    let mut out = Vec::with_capacity(a.len());
    if !a.is_empty() {
        out.push(NAN);
        out.extend_from_slice(&a[..a.len() - 1]);
    }
    out
}

fn np_max_slice(a: &[f64]) -> f64 {
    a.iter().copied().reduce(np_maximum).unwrap_or(NAN)
}

fn np_min_slice(a: &[f64]) -> f64 {
    a.iter().copied().reduce(np_minimum).unwrap_or(NAN)
}

/// Previous-day levels, pivots and CPR, the day's open and gap, and the running day high and low.
pub fn day_levels(b: &Bars) -> Vec<(String, Vec<f64>)> {
    let bounds = day_bounds(&b.day_id);
    let o: Vec<f64> = bounds.iter().map(|&(s, _)| b.o[s]).collect();
    let hi: Vec<f64> = bounds.iter().map(|&(s, e)| np_max_slice(&b.h[s..e])).collect();
    let lo: Vec<f64> = bounds.iter().map(|&(s, e)| np_min_slice(&b.l[s..e])).collect();
    let cl: Vec<f64> = bounds.iter().map(|&(_, e)| b.c[e - 1]).collect();
    let (ph, pl, pc) = (shift1(&hi), shift1(&lo), shift1(&cl));
    let nd = bounds.len();
    let p: Vec<f64> = (0..nd).map(|i| (ph[i] + pl[i] + pc[i]) / 3.0).collect();
    let bc: Vec<f64> = (0..nd).map(|i| (ph[i] + pl[i]) / 2.0).collect();
    let tc: Vec<f64> = (0..nd).map(|i| 2.0 * p[i] - bc[i]).collect();
    let m = |f: &dyn Fn(usize) -> f64| (0..nd).map(f).collect::<Vec<f64>>();
    let per_day: Vec<(&str, Vec<f64>)> = vec![
        ("pdh", ph.clone()),
        ("pdl", pl.clone()),
        ("pdc", pc.clone()),
        ("pivot", p.clone()),
        ("r1", m(&|i| 2.0 * p[i] - pl[i])),
        ("s1", m(&|i| 2.0 * p[i] - ph[i])),
        ("r2", m(&|i| p[i] + (ph[i] - pl[i]))),
        ("s2", m(&|i| p[i] - (ph[i] - pl[i]))),
        ("cpr_lo", m(&|i| np_minimum(bc[i], tc[i]))),
        ("cpr_hi", m(&|i| np_maximum(bc[i], tc[i]))),
        ("day_open", o.clone()),
        ("gap_pct", m(&|i| 100.0 * (o[i] / pc[i] - 1.0))),
    ];
    let mut out: Vec<(String, Vec<f64>)> =
        per_day.into_iter().map(|(k, v)| (k.to_string(), b.day_id.iter().map(|&d| v[d]).collect())).collect();
    let (mut dh, mut dl) = (vec![0.0; b.len()], vec![0.0; b.len()]);
    for &(s, e) in &bounds {
        let (mut mh, mut ml) = (b.h[s], b.l[s]);
        for i in s..e {
            if i > s {
                mh = np_maximum(mh, b.h[i]);
                ml = np_minimum(ml, b.l[i]);
            }
            dh[i] = mh;
            dl[i] = ml;
        }
    }
    out.push(("day_high".into(), dh));
    out.push(("day_low".into(), dl));
    out
}

/// High and low of the first `minutes` minutes, shown from the minute they are complete.
pub fn opening_range(b: &Bars, minutes: i64) -> Vec<(String, Vec<f64>)> {
    let (mut hi, mut lo) = (vec![NAN; b.len()], vec![NAN; b.len()]);
    for (s, e) in day_bounds(&b.day_id) {
        let inside: Vec<usize> = (s..e).filter(|&i| b.minute[i] >= 0 && b.minute[i] < minutes).collect();
        if inside.is_empty() {
            continue;
        }
        let h = inside.iter().map(|&i| b.h[i]).reduce(np_maximum).unwrap();
        let l = inside.iter().map(|&i| b.l[i]).reduce(np_minimum).unwrap();
        for i in s..e {
            if b.minute[i] >= minutes - 1 {
                hi[i] = h;
                lo[i] = l;
            }
        }
    }
    vec![(format!("or{minutes}_hi"), hi), (format!("or{minutes}_lo"), lo)]
}

/// Bars of another timeframe: prices, label (bar start, minutes since the epoch) and the first 1-minute bar
/// start at which the value is known.
#[derive(Clone, Debug, PartialEq)]
pub struct Resampled {
    pub o: Vec<f64>,
    pub h: Vec<f64>,
    pub l: Vec<f64>,
    pub c: Vec<f64>,
    pub label: Vec<i64>,
    pub shown_from: Vec<i64>,
}

fn reduce_segments(v: &[f64], first: &[usize], f: fn(f64, f64) -> f64) -> Vec<f64> {
    (0..first.len())
        .map(|k| {
            let end = if k + 1 < first.len() { first[k + 1] } else { v.len() };
            v[first[k]..end].iter().copied().reduce(f).unwrap_or(v[first[k]])
        })
        .collect()
}

/// Bars of `minutes` anchored at 09:15 (minute_store.resample), labelled by their start.
pub fn resample(b: &Bars, minutes: i64) -> Resampled {
    let bucket: Vec<i64> = b.minute.iter().map(|m| m.div_euclid(minutes)).collect();
    let key: Vec<i64> = (0..b.len()).map(|i| b.day_id[i] as i64 * 100_000 + bucket[i]).collect();
    let first: Vec<usize> = (0..b.len()).filter(|&i| i == 0 || key[i] != key[i - 1]).collect();
    let last: Vec<usize> = (0..first.len()).map(|k| if k + 1 < first.len() { first[k + 1] - 1 } else { b.len() - 1 }).collect();
    let label: Vec<i64> = first.iter().map(|&i| b.day[i] * 1440 + OPEN_MIN + bucket[i] * minutes).collect();
    Resampled {
        o: first.iter().map(|&i| b.o[i]).collect(),
        h: reduce_segments(&b.h, &first, np_maximum),
        l: reduce_segments(&b.l, &first, np_minimum),
        c: last.iter().map(|&i| b.c[i]).collect(),
        shown_from: label.iter().map(|x| x + minutes - 1).collect(),
        label,
    }
}

/// One bar a day from the minutes.
pub fn day_bars(b: &Bars) -> Resampled {
    let bounds = day_bounds(&b.day_id);
    let starts: Vec<usize> = bounds.iter().map(|x| x.0).collect();
    let label: Vec<i64> = starts.iter().map(|&s| b.day[s] * 1440).collect();
    Resampled {
        o: starts.iter().map(|&s| b.o[s]).collect(),
        h: reduce_segments(&b.h, &starts, np_maximum),
        l: reduce_segments(&b.l, &starts, np_minimum),
        c: bounds.iter().map(|&(_, e)| b.c[e - 1]).collect(),
        shown_from: label.clone(),
        label,
    }
}

/// Each grid minute gets the last value (not NaN) whose `shown_from` is at or before it.
pub fn align(values: &[f64], shown_from: &[i64], grid: &[i64]) -> Vec<f64> {
    let vals = ffill(values);
    grid.iter()
        .map(|g| {
            let idx = shown_from.partition_point(|s| s <= g);
            if idx >= 1 {
                vals[idx - 1]
            } else {
                NAN
            }
        })
        .collect()
}

/// A daily value shown from the next session on: the last value (not NaN) of a day before this one.
pub fn align_daily(values: &[f64], day_labels: &[i64], b: &Bars) -> Vec<f64> {
    let days: Vec<i64> = day_labels.iter().map(|m| m.div_euclid(1440)).collect();
    let vals = ffill(values);
    b.day
        .iter()
        .map(|d| {
            let pos = days.partition_point(|x| x < d);
            if pos >= 1 {
                vals[pos - 1]
            } else {
                NAN
            }
        })
        .collect()
}

/// Day bars from another source (a longer daily history), for `feature_panel(daily=...)`.
pub fn daily_bars(days: &[NaiveDate], o: Vec<f64>, h: Vec<f64>, l: Vec<f64>, c: Vec<f64>) -> Resampled {
    let label: Vec<i64> = days.iter().map(|&d| to_days(d) * 1440).collect();
    Resampled { o, h, l, c, shown_from: label.clone(), label }
}

/// The indicators of one timeframe, suffixed `_<suffix>`.
pub fn indicator_set(r: &Resampled, suffix: &str) -> Vec<(String, Vec<f64>)> {
    let c = &r.c;
    let mut out: Vec<(String, Vec<f64>)> = vec![
        ("ema9".into(), ema(c, 9)),
        ("ema21".into(), ema(c, 21)),
        ("ema50".into(), ema(c, 50)),
        ("sma20".into(), sma(c, 20)),
        ("sma200".into(), sma(c, 200)),
        ("rsi14".into(), rsi(c, 14)),
        ("atr14".into(), atr(&r.h, &r.l, c, 14)),
        ("close".into(), c.clone()),
    ];
    out.extend(macd(c, 12, 26, 9));
    out.extend(bollinger(c, 20, 2.0));
    out.extend(supertrend(&r.h, &r.l, c, 10, 3.0));
    out.extend(adx(&r.h, &r.l, c, 14));
    out.into_iter().map(|(k, v)| (format!("{k}_{suffix}"), v)).collect()
}

/// (key, panel) of the last [`shared_feature_panel`] call.
static SHARED: parking_lot::Mutex<Option<([u8; 16], std::sync::Arc<Panel>)>> = parking_lot::Mutex::new(None);

fn hash_part<T: Copy>(h: &mut sha2::Sha256, tag: &[u8], v: &[T], bytes: impl Fn(T) -> [u8; 8]) {
    use sha2::Digest;
    h.update(tag);
    h.update((v.len() as u64).to_le_bytes());
    for &x in v {
        h.update(bytes(x));
    }
}

/// A fingerprint of the panel's inputs (their values, not where they live in memory).
fn fingerprint(b: &Bars, vix: Option<&Bars>, daily: Option<&Resampled>) -> [u8; 16] {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    let bars = |h: &mut sha2::Sha256, x: &Bars| {
        hash_part(h, b"ts", &x.ts, i64::to_le_bytes);
        for v in [&x.o, &x.h, &x.l, &x.c] {
            hash_part(h, b"f", v, f64::to_le_bytes);
        }
    };
    bars(&mut h, b);
    match vix {
        Some(v) => bars(&mut h, v),
        None => h.update(b"-"),
    }
    match daily {
        Some(d) => {
            for v in [&d.o, &d.h, &d.l, &d.c] {
                hash_part(&mut h, b"f", v, f64::to_le_bytes);
            }
            hash_part(&mut h, b"label", &d.label, i64::to_le_bytes);
            hash_part(&mut h, b"shown", &d.shown_from, i64::to_le_bytes);
        }
        None => h.update(b"-"),
    }
    let full = h.finalize();
    let mut key = [0u8; 16];
    key.copy_from_slice(&full[..16]);
    key
}

/// `feature_panel` (timeframes 5 and 15), computed once for the same bars: the paper book and the profile
/// simulators read the same minute, so the second call takes the first one's panel.
pub fn shared_feature_panel(b: &Bars, vix: Option<&Bars>, daily: Option<&Resampled>) -> std::sync::Arc<Panel> {
    let key = fingerprint(b, vix, daily);
    if let Some((k, p)) = SHARED.lock().as_ref() {
        if *k == key {
            return p.clone();
        }
    }
    let panel = std::sync::Arc::new(feature_panel(b, vix, &[5, 15], daily));
    *SHARED.lock() = Some((key, panel.clone()));
    panel
}

/// The same columns as indicators.feature_frame (`daily` as its `daily_bars`). Python's default timeframes
/// are (5, 15).
pub fn feature_panel(b: &Bars, vix: Option<&Bars>, timeframes: &[i64], daily: Option<&Resampled>) -> Panel {
    let mut p = Panel::new();
    p.insert("open", b.o.clone());
    p.insert("high", b.h.clone());
    p.insert("low", b.l.clone());
    p.insert("close", b.c.clone());
    p.extend(day_levels(b));
    p.extend(opening_range(b, 15));
    p.extend(opening_range(b, 30));
    p.insert("vwap", vwap(b));
    p.insert("rsi14_1m", rsi(&b.c, 14));
    p.insert("ema9_1m", ema(&b.c, 9));
    p.insert("ema21_1m", ema(&b.c, 21));
    for &tf in timeframes {
        let r = resample(b, tf);
        for (k, v) in indicator_set(&r, &format!("{tf}m")) {
            p.insert(k, align(&v, &r.shown_from, &b.ts));
        }
    }
    let own;
    let d = match daily {
        Some(d) => d,
        None => {
            own = day_bars(b);
            &own
        }
    };
    for (k, v) in indicator_set(d, "d") {
        p.insert(k, align_daily(&v, &d.label, b));
    }
    if let Some(vix) = vix.filter(|v| v.len() > 1) {
        // the most common step (the smallest of equally common ones), as feature_frame
        let mut steps: Vec<i64> = vix.ts.windows(2).map(|w| w[1] - w[0]).collect();
        steps.sort_unstable();
        let (mut best, mut best_n, mut i) = (steps[0], 0usize, 0usize);
        while i < steps.len() {
            let j = steps[i..].iter().position(|&s| s != steps[i]).map(|k| i + k).unwrap_or(steps.len());
            if j - i > best_n {
                best = steps[i];
                best_n = j - i;
            }
            i = j;
        }
        let shown: Vec<i64> = vix.ts.iter().map(|t| t + best - 1).collect();
        p.insert("vix", align(&vix.c, &shown, &b.ts));
    }
    p.insert("minute", b.minute.iter().map(|&m| m as f64).collect());
    p
}

// ---- model inputs -------------------------------------------------------------------------------

/// pandas `groupby(day).rolling(n, min_periods).std()` (ddof 1, missing values not counted), with numpy's
/// `nanstd` arithmetic per window.
#[allow(clippy::needless_range_loop)]
fn rolling_std_by_day(r: &[f64], bounds: &[(usize, usize)], n: usize, min_periods: usize) -> Vec<f64> {
    let mut out = vec![NAN; r.len()];
    let mut win = vec![0.0; n];
    for &(s, e) in bounds {
        for i in s..e {
            // window: the n values ending at i, padded with NaN before the day's start
            let mut cnt = 0usize;
            for (k, w) in win.iter_mut().enumerate() {
                let pos = i as isize - (n as isize - 1) + k as isize;
                let v = if pos < s as isize { NAN } else { r[pos as usize] };
                if v.is_nan() {
                    *w = 0.0;
                } else {
                    *w = v;
                    cnt += 1;
                }
            }
            if cnt < min_periods {
                continue;
            }
            let avg = np_sum(&win) / cnt as f64;
            let mut sq = win.clone();
            for (k, x) in sq.iter_mut().enumerate() {
                let pos = i as isize - (n as isize - 1) + k as isize;
                let missing = pos < s as isize || r[pos as usize].is_nan();
                let d = if missing { 0.0 } else { win[k] - avg };
                *x = d * d;
            }
            let dof = cnt as f64 - 1.0;
            let var = if dof <= 0.0 { NAN } else { np_sum(&sq) / dof };
            out[i] = var.sqrt();
        }
    }
    out
}

/// pandas `groupby(day).transform("first")`: the day's first value that is not NaN.
fn first_valid_by_day(v: &[f64], bounds: &[(usize, usize)]) -> Vec<f64> {
    bounds.iter().map(|&(s, e)| v[s..e].iter().copied().find(|x| !x.is_nan()).unwrap_or(NAN)).collect()
}

/// The same columns as features.model_inputs (float32, non-finite as NaN).
pub fn model_inputs(p: &Panel, b: &Bars, days_left: Option<&[f64]>) -> Vec<(String, Vec<f32>)> {
    let n = b.len();
    let c = p.col("close");
    let nz = |name: &str| p.col(name).iter().map(|&x| if x == 0.0 { NAN } else { x }).collect::<Vec<f64>>();
    let (a5, a15, ad) = (nz("atr14_5m"), nz("atr14_15m"), nz("atr14_d"));
    let mut x: Vec<(String, Vec<f64>)> = vec![];
    let logc: Vec<f64> = c.iter().map(|v| v.ln()).collect();
    let bounds = day_bounds(&b.day_id);
    let pos_in_day: Vec<usize> = (0..n).map(|i| i - bounds[b.day_id[i]].0).collect();
    for k in [1usize, 5, 15, 30, 60] {
        let col = (0..n)
            .map(|i| {
                let prev = if n > k && i >= k && pos_in_day[i] >= k { logc[i - k] } else { NAN };
                (logc[i] - prev) / (a5[i] / c[i])
            })
            .collect();
        x.push((format!("ret_{k}m"), col));
    }
    let day_open = p.col("day_open");
    x.push(("ret_open".into(), (0..n).map(|i| (c[i] - day_open[i]) / a5[i]).collect()));
    x.push(("gap".into(), p.col("gap_pct").to_vec()));
    let pdc = p.col("pdc");
    x.push(("ret_prev_close".into(), (0..n).map(|i| (c[i] - pdc[i]) / ad[i]).collect()));
    let to_cols: [(&str, &Vec<f64>); 28] = [
        ("vwap", &a5), ("ema9_5m", &a5), ("ema21_5m", &a5), ("ema50_5m", &a5), ("sma200_5m", &a5),
        ("ema9_15m", &a15), ("ema21_15m", &a15), ("ema50_15m", &a15), ("bb_mid_5m", &a5),
        ("st_line_5m", &a5), ("st_line_15m", &a15), ("or15_hi", &a5), ("or15_lo", &a5),
        ("or30_hi", &a5), ("or30_lo", &a5), ("pdh", &ad), ("pdl", &ad), ("pivot", &ad), ("r1", &ad),
        ("s1", &ad), ("cpr_lo", &ad), ("cpr_hi", &ad), ("day_high", &a5), ("day_low", &a5),
        ("ema9_d", &ad), ("ema21_d", &ad), ("ema50_d", &ad), ("sma200_d", &ad),
    ];
    for (col, atr_) in to_cols {
        let v = p.col(col);
        x.push((format!("to_{col}"), (0..n).map(|i| (c[i] - v[i]) / atr_[i]).collect()));
    }
    for col in ["rsi14_1m", "rsi14_5m", "rsi14_15m", "rsi14_d", "bb_pctb_5m", "bb_pctb_15m", "bb_pctb_d", "bb_width_5m",
        "bb_width_15m", "bb_width_d", "adx_5m", "adx_15m", "adx_d", "st_dir_5m", "st_dir_15m", "st_dir_d", "vix"] {
        if let Some(v) = p.get(col) {
            x.push((col.into(), v.to_vec()));
        }
    }
    let ratio = |a: &str, d: &Vec<f64>| {
        let v = p.col(a);
        (0..n).map(|i| v[i] / d[i]).collect::<Vec<f64>>()
    };
    x.push(("macd_5m".into(), ratio("macd_hist_5m", &a5)));
    x.push(("macd_15m".into(), ratio("macd_hist_15m", &a15)));
    x.push(("macd_d".into(), ratio("macd_hist_d", &ad)));
    let minus = |a: &str, b2: &str| {
        let (u, v) = (p.col(a), p.col(b2));
        (0..n).map(|i| u[i] - v[i]).collect::<Vec<f64>>()
    };
    x.push(("di_5m".into(), minus("plus_di_5m", "minus_di_5m")));
    x.push(("di_15m".into(), minus("plus_di_15m", "minus_di_15m")));
    x.push(("di_d".into(), minus("plus_di_d", "minus_di_d")));
    x.push(("atr_5m_pct".into(), (0..n).map(|i| 100.0 * a5[i] / c[i]).collect()));
    x.push(("atr_d_pct".into(), (0..n).map(|i| 100.0 * ad[i] / c[i]).collect()));
    let (dh, dl) = (p.col("day_high"), p.col("day_low"));
    x.push(("day_range_atr".into(), (0..n).map(|i| (dh[i] - dl[i]) / ad[i]).collect()));
    let r1: Vec<f64> = (0..n).map(|i| if i >= 1 && pos_in_day[i] >= 1 { logc[i] - logc[i - 1] } else { NAN }).collect();
    let sqrt375 = 375f64.sqrt();
    x.push(("rv_30m".into(), rolling_std_by_day(&r1, &bounds, 30, 10).iter().map(|s| s * sqrt375 * 100.0).collect()));
    if let Some(vix) = p.get("vix") {
        let first = first_valid_by_day(vix, &bounds);
        x.push(("vix_change".into(), (0..n).map(|i| vix[i] - first[b.day_id[i]]).collect()));
    }
    x.push(("minute".into(), p.col("minute").to_vec()));
    x.push(("weekday".into(), b.day.iter().map(|d| (d + 3).rem_euclid(7) as f64).collect())); // 1970-01-01 was a Thursday
    if let Some(dl) = days_left {
        x.push(("days_left".into(), dl.to_vec()));
    }
    x.into_iter()
        .map(|(k, v)| (k, v.into_iter().map(|e| if e.is_finite() { e as f32 } else { f32::NAN }).collect()))
        .collect()
}

/// pandas `rolling(n, min_periods).quantile(q)` (linear), missing values not counted (nprules helper).
pub fn rolling_quantile(x: &[f64], n: usize, min_periods: usize, q: f64) -> Vec<f64> {
    let mut out = vec![NAN; x.len()];
    let mut buf: Vec<f64> = Vec::with_capacity(n);
    for i in 0..x.len() {
        buf.clear();
        let lo = (i + 1).saturating_sub(n);
        buf.extend(x[lo..=i].iter().copied().filter(|v| !v.is_nan()));
        if buf.len() >= min_periods && !buf.is_empty() {
            out[i] = np_quantile(&buf, q);
        }
    }
    out
}
