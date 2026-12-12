//! The starter rules' signals on the numpy-style panel (nprules.py): the same signals as
//! `rules.starter_rules()`, computed from [`npcore::feature_panel`]. Each rule gives (long, short) boolean
//! arrays on the 1-minute grid.

use crate::npcore::{ffill, rolling_quantile, sma, Bars, Panel};
use dcore::num::py_mod;

const NAN: f64 = f64::NAN;

/// `_prev` of a float array: shifted one bar later, NaN first.
pub fn prev(a: &[f64]) -> Vec<f64> {
    let mut out = Vec::with_capacity(a.len());
    if !a.is_empty() {
        out.push(NAN);
        out.extend_from_slice(&a[..a.len() - 1]);
    }
    out
}

/// `_prev(a, False)` of a boolean array.
pub fn prev_bool(a: &[bool]) -> Vec<bool> {
    let mut out = Vec::with_capacity(a.len());
    if !a.is_empty() {
        out.push(false);
        out.extend_from_slice(&a[..a.len() - 1]);
    }
    out
}

/// The second operand of a cross: another series or a level.
#[derive(Clone, Copy, Debug)]
pub enum Operand<'a> {
    Series(&'a [f64]),
    Level(f64),
}

fn at(b: &Operand, i: usize) -> f64 {
    match b {
        Operand::Series(s) => s[i],
        Operand::Level(x) => *x,
    }
}

fn at_prev(b: &Operand, i: usize) -> f64 {
    match b {
        Operand::Series(s) => {
            if i == 0 {
                NAN
            } else {
                s[i - 1]
            }
        }
        Operand::Level(x) => *x,
    }
}

/// `a` crosses above `b` at this bar.
pub fn cross_up(a: &[f64], b: Operand) -> Vec<bool> {
    (0..a.len()).map(|i| a[i] > at(&b, i) && (if i == 0 { NAN } else { a[i - 1] }) <= at_prev(&b, i)).collect()
}

/// `a` crosses below `b` at this bar.
pub fn cross_down(a: &[f64], b: Operand) -> Vec<bool> {
    (0..a.len()).map(|i| a[i] < at(&b, i) && (if i == 0 { NAN } else { a[i - 1] }) >= at_prev(&b, i)).collect()
}

/// Only the first true bar of each day.
pub fn first_in_day(cond: &[bool], bars: &Bars) -> Vec<bool> {
    let mut out = vec![false; cond.len()];
    let mut seen_day: Option<usize> = None;
    let mut count = 0i64;
    for i in 0..cond.len() {
        if seen_day != Some(bars.day_id[i]) {
            seen_day = Some(bars.day_id[i]);
            count = 0;
        }
        if cond[i] {
            count += 1;
        }
        out[i] = cond[i] && count == 1;
    }
    out
}

fn gt(a: &[f64], b: &[f64]) -> Vec<bool> {
    a.iter().zip(b).map(|(x, y)| x > y).collect()
}

fn lt(a: &[f64], b: &[f64]) -> Vec<bool> {
    a.iter().zip(b).map(|(x, y)| x < y).collect()
}

fn gt_level(a: &[f64], b: f64) -> Vec<bool> {
    a.iter().map(|x| *x > b).collect()
}

fn and(a: &[bool], b: &[bool]) -> Vec<bool> {
    a.iter().zip(b).map(|(x, y)| *x && *y).collect()
}

fn as_float(a: &[bool]) -> Vec<f64> {
    a.iter().map(|&x| if x { 1.0 } else { 0.0 }).collect()
}

/// One starter rule with its parameters.
#[derive(Clone, Debug, PartialEq)]
pub enum Rule {
    RsiReversal { lo: f64, hi: f64, tf: String, trend_tf: String },
    EmaCross { tf: String },
    VwapPullback { tf: String },
    SupertrendFlip { tf: String, min_adx: f64 },
    OpeningRangeBreakout { minutes: i64 },
    BollingerSqueeze { tf: String, lookback: usize, quantile: f64 },
    DailyEmaCross,
    DailySqueeze,
}

pub type Signals = (Vec<bool>, Vec<bool>);

impl Rule {
    /// (long, short) on the 1-minute grid.
    pub fn signal(&self, p: &Panel, b: &Bars) -> Signals {
        match self {
            Rule::RsiReversal { lo, hi, tf, trend_tf } => {
                let (e21, e50) = (p.col(&format!("ema21_{trend_tf}")), p.col(&format!("ema50_{trend_tf}")));
                let r = p.col(&format!("rsi14_{tf}"));
                (and(&cross_up(r, Operand::Level(*lo)), &gt(e21, e50)), and(&cross_down(r, Operand::Level(*hi)), &lt(e21, e50)))
            }
            Rule::EmaCross { tf } => {
                let (e9, e21) = (p.col(&format!("ema9_{tf}")), p.col(&format!("ema21_{tf}")));
                let (c, v) = (p.col("close"), p.col("vwap"));
                (and(&cross_up(e9, Operand::Series(e21)), &gt(c, v)), and(&cross_down(e9, Operand::Series(e21)), &lt(c, v)))
            }
            Rule::VwapPullback { tf } => {
                let (c, v, low, high) = (p.col("close"), p.col("vwap"), p.col("low"), p.col("high"));
                let above = prev_bool(&gt_level(&sma(&as_float(&gt(c, v)), 30), 0.8));
                let below = prev_bool(&gt_level(&sma(&as_float(&lt(c, v)), 30), 0.8));
                let (e9, e21) = (p.col(&format!("ema9_{tf}")), p.col(&format!("ema21_{tf}")));
                let n = c.len();
                let long = (0..n).map(|i| low[i] <= v[i] && c[i] > v[i] && above[i] && e9[i] > e21[i]).collect();
                let short = (0..n).map(|i| high[i] >= v[i] && c[i] < v[i] && below[i] && e9[i] < e21[i]).collect();
                (long, short)
            }
            Rule::SupertrendFlip { tf, min_adx } => {
                let d = p.col(&format!("st_dir_{tf}"));
                let strong = gt_level(p.col(&format!("adx_{tf}")), *min_adx);
                let pd = prev(d);
                let n = d.len();
                let long = (0..n).map(|i| d[i] > 0.0 && pd[i] < 0.0 && strong[i]).collect();
                let short = (0..n).map(|i| d[i] < 0.0 && pd[i] > 0.0 && strong[i]).collect();
                (long, short)
            }
            Rule::OpeningRangeBreakout { minutes } => {
                let c = p.col("close");
                (
                    first_in_day(&gt(c, p.col(&format!("or{minutes}_hi"))), b),
                    first_in_day(&lt(c, p.col(&format!("or{minutes}_lo"))), b),
                )
            }
            Rule::BollingerSqueeze { tf, lookback, quantile } => {
                let m: f64 = tf[..tf.len() - 1].parse().expect("a timeframe like 15m");
                let w = p.col(&format!("bb_width_{tf}"));
                let minute = p.col("minute");
                let at_idx: Vec<usize> = (0..w.len()).filter(|&i| py_mod(minute[i], m) == m - 1.0).collect();
                let sampled: Vec<f64> = at_idx.iter().map(|&i| w[i]).collect();
                let q_s = prev(&rolling_quantile(&sampled, *lookback, lookback / 2, *quantile)); // shift(1)
                let mut q = vec![NAN; w.len()];
                for (k, &i) in at_idx.iter().enumerate() {
                    q[i] = q_s[k];
                }
                let q = ffill(&q);
                let squeeze: Vec<bool> = (0..w.len()).map(|i| w[i] <= q[i] * 1.15).collect();
                let sq = prev_bool(&squeeze);
                let c = p.col(&format!("close_{tf}"));
                (
                    and(&cross_up(c, Operand::Series(p.col(&format!("bb_up_{tf}")))), &sq),
                    and(&cross_down(c, Operand::Series(p.col(&format!("bb_lo_{tf}")))), &sq),
                )
            }
            Rule::DailyEmaCross => {
                let (e9, e21) = (p.col("ema9_d"), p.col("ema21_d"));
                (cross_up(e9, Operand::Series(e21)), cross_down(e9, Operand::Series(e21)))
            }
            Rule::DailySqueeze => {
                let w = p.col("bb_width_d");
                let n_days = b.day_id.iter().max().map(|m| m + 1).unwrap_or(0);
                let mut first = vec![NAN; n_days];
                for (i, &d) in b.day_id.iter().enumerate() {
                    // groupby(day).first(): the first value that is not NaN
                    if first[d].is_nan() && !w[i].is_nan() {
                        first[d] = w[i];
                    }
                }
                let q = prev(&rolling_quantile(&first, 100, 50, 0.2));
                let sq: Vec<bool> = (0..w.len()).map(|i| w[i] <= q[b.day_id[i]] * 1.15).collect();
                let c = p.col("close_d");
                (
                    and(&cross_up(c, Operand::Series(p.col("bb_up_d"))), &sq),
                    and(&cross_down(c, Operand::Series(p.col("bb_lo_d"))), &sq),
                )
            }
        }
    }
}

/// `SIGNALS`: the starter rules by name, in the Python order.
pub fn signals() -> Vec<(&'static str, Rule)> {
    let s = |x: &str| x.to_string();
    vec![
        ("rsi_reversal_5m", Rule::RsiReversal { lo: 35.0, hi: 65.0, tf: s("5m"), trend_tf: s("15m") }),
        ("ema_cross_5m", Rule::EmaCross { tf: s("5m") }),
        ("vwap_pullback", Rule::VwapPullback { tf: s("5m") }),
        ("supertrend_15m", Rule::SupertrendFlip { tf: s("15m"), min_adx: 20.0 }),
        ("orb_15m", Rule::OpeningRangeBreakout { minutes: 15 }),
        ("bb_squeeze_15m", Rule::BollingerSqueeze { tf: s("15m"), lookback: 100, quantile: 0.2 }),
        ("rsi_reversal_d", Rule::RsiReversal { lo: 40.0, hi: 60.0, tf: s("d"), trend_tf: s("d") }),
        ("ema_cross_d", Rule::DailyEmaCross),
        ("supertrend_d", Rule::SupertrendFlip { tf: s("d"), min_adx: 20.0 }),
        ("bb_squeeze_d", Rule::DailySqueeze),
    ]
}

/// The signals of the rule called `name`, if there is one.
pub fn signal(name: &str, p: &Panel, b: &Bars) -> Option<Signals> {
    signals().into_iter().find(|(n, _)| *n == name).map(|(_, r)| r.signal(p, b))
}
