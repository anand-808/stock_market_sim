//! The stock forecaster as the desk runs it (python/optionselling/stock_forecaster.py, picker_rank.py and
//! index_rollup.py): after the close, which F&O stocks can move big in the next five sessions, up and down as two
//! lists ranked by confidence; the picker's learned ranking on top of them; and the forecasts added up by index weight.
//!
//! Everything comes from daily candles: about 420 sessions of every F&O stock, Nifty and the India VIX. No order is
//! placed and no trade is opened here. The models are LightGBM trees written by tools/export_stock_models.py into
//! trained/stocks/ and read by `misc::live_models`. Inputs match pandas (golden_stock_forecaster.rs).

use std::collections::{BTreeMap, HashMap};

use chrono::{Datelike, NaiveDate};
use misc::live_models::{from_parts, LiveModel};
use quant::stock_picker::DailyBar;
use serde::Serialize;

/// Sessions of history the inputs need to match training (a 250-session rank of a 20-session measure, and the last
/// results-like day up to 130 sessions back measured against a 250-session volatility).
pub const SESSIONS: usize = 420;
pub const MIN_BARS: usize = 121;
/// "Big" is a close this many normal days away within this many sessions (stock_forecaster.BIG, HORIZON).
pub const BIG: f64 = 3.0;
pub const HORIZON: usize = 5;
pub const MIN_TURNOVER: f64 = 5e7;
pub const HEADS: [&str; 5] = ["p_up", "p_dn", "up5", "dn5", "ret1"];
const NAN: f64 = f64::NAN;

// ---- rolling measures with pandas' rules (missing values skipped, a least number of them needed) ----------------------

/// The `n` values ending at `end` (fewer at the start of the series).
fn win(x: &[f64], end: usize, n: usize) -> &[f64] {
    &x[(end + 1).saturating_sub(n)..=end]
}

fn known(w: &[f64], least: usize) -> Option<Vec<f64>> {
    let v: Vec<f64> = w.iter().copied().filter(|a| !a.is_nan()).collect();
    (v.len() >= least.max(1)).then_some(v)
}

fn mean(w: &[f64], least: usize) -> f64 {
    known(w, least).map_or(NAN, |v| v.iter().sum::<f64>() / v.len() as f64)
}

fn sum(w: &[f64], least: usize) -> f64 {
    known(w, least).map_or(NAN, |v| v.iter().sum())
}

fn max(w: &[f64], least: usize) -> f64 {
    known(w, least).map_or(NAN, |v| v.into_iter().fold(f64::NEG_INFINITY, f64::max))
}

fn min(w: &[f64], least: usize) -> f64 {
    known(w, least).map_or(NAN, |v| v.into_iter().fold(f64::INFINITY, f64::min))
}

fn std(w: &[f64], least: usize) -> f64 {
    match known(w, least) {
        Some(v) if v.len() > 1 => {
            let m = v.iter().sum::<f64>() / v.len() as f64;
            (v.iter().map(|a| (a - m).powi(2)).sum::<f64>() / (v.len() - 1) as f64).sqrt()
        }
        _ => NAN,
    }
}

fn skew(w: &[f64], least: usize) -> f64 {
    let Some(v) = known(w, least).filter(|v| v.len() > 2) else { return NAN };
    let n = v.len() as f64;
    let m = v.iter().sum::<f64>() / n;
    let m2 = v.iter().map(|a| (a - m).powi(2)).sum::<f64>() / n;
    let m3 = v.iter().map(|a| (a - m).powi(3)).sum::<f64>() / n;
    (n * (n - 1.0)).sqrt() / (n - 2.0) * m3 / m2.powf(1.5)
}

/// Sample covariance over the days both are known.
fn cov(a: &[f64], b: &[f64], least: usize) -> f64 {
    let v: Vec<(f64, f64)> = a.iter().zip(b).filter(|(x, y)| !x.is_nan() && !y.is_nan()).map(|(x, y)| (*x, *y)).collect();
    if v.len() < least.max(2) {
        return NAN;
    }
    let n = v.len() as f64;
    let (ma, mb) = (v.iter().map(|p| p.0).sum::<f64>() / n, v.iter().map(|p| p.1).sum::<f64>() / n);
    v.iter().map(|(x, y)| (x - ma) * (y - mb)).sum::<f64>() / (n - 1.0)
}

/// The last value's rank among the known ones, as a share, ties averaged.
fn last_rank(w: &[f64], least: usize) -> f64 {
    let x = *w.last().expect("a window has a last value");
    match known(w, least) {
        Some(v) if !x.is_nan() => rank_of(x, &v),
        _ => NAN,
    }
}

fn rank_of(x: f64, v: &[f64]) -> f64 {
    let below = v.iter().filter(|a| **a < x).count() as f64;
    let same = v.iter().filter(|a| **a == x).count() as f64;
    (below + (same + 1.0) / 2.0) / v.len() as f64
}

/// Wilder's RSI at the last bar (pandas ewm, adjust=False, from the first change on).
fn rsi(close: &[f64], n: usize) -> f64 {
    let a = 1.0 / n as f64;
    let (mut up, mut dn) = (NAN, NAN);
    for w in close.windows(2) {
        let d = w[1] - w[0];
        let (u, v) = (d.max(0.0), (-d).max(0.0));
        if up.is_nan() {
            (up, dn) = (u, v);
        } else {
            up = up * (1.0 - a) + u * a;
            dn = dn * (1.0 - a) + v * a;
        }
    }
    if dn == 0.0 {
        NAN
    } else {
        100.0 - 100.0 / (1.0 + up / dn)
    }
}

/// A stock's normal daily move at `t`: the root mean square of its 20-day and 250-day volatility.
fn normal_day(r: &[f64], t: usize) -> f64 {
    let s20 = std(win(r, t, 20), 15);
    let s250 = std(win(r, t, 250), 60);
    let long = if s250.is_nan() { s20 } else { s250 };
    ((s20 * s20 + long * long) / 2.0).sqrt()
}

fn sign(x: f64) -> f64 {
    if x > 0.0 {
        1.0
    } else if x < 0.0 {
        -1.0
    } else {
        x * 0.0
    }
}

/// Older prices rescaled where a split, bonus or demerger was left in: an open more than 30% (log) from the last close.
pub fn join_breaks(bars: &[DailyBar]) -> Vec<DailyBar> {
    let mut out: Vec<DailyBar> = bars.iter().filter(|b| b.open > 0.0 && b.high > 0.0 && b.low > 0.0 && b.close > 0.0 && b.volume > 0.0).cloned().collect();
    let gaps: Vec<(usize, f64)> = (1..out.len()).map(|i| (i, (out[i].open / out[i - 1].close).ln())).filter(|(_, g)| g.abs() > 0.3).collect();
    for (at, g) in gaps {
        let f = g.exp();
        for b in &mut out[..at] {
            b.open *= f;
            b.high *= f;
            b.low *= f;
            b.close *= f;
            b.volume /= f;
        }
    }
    out
}

/// What one stock says about itself on its last bar.
#[derive(Clone, Debug)]
pub struct StockDay {
    pub symbol: String,
    pub sector: String,
    pub day: NaiveDate,
    pub close: f64,
    pub normal_day: f64,
    pub atr: f64,
    pub atr_prev: f64,
    pub turnover20: f64,
    pub high20: f64,
    pub low20: f64,
    /// the inputs by name, "f_..." as in Python
    pub f: HashMap<&'static str, f64>,
}

/// Nifty's closes and the VIX, prepared once for all stocks.
pub struct Market {
    days: Vec<NaiveDate>,
    log_close: Vec<f64>,
    ret: HashMap<NaiveDate, f64>,
    vix: BTreeMap<NaiveDate, f64>,
}

impl Market {
    pub fn new(nifty: &[(NaiveDate, f64)], vix: &[(NaiveDate, f64)]) -> Market {
        let log_close: Vec<f64> = nifty.iter().map(|x| x.1.ln()).collect();
        let ret = (1..nifty.len()).map(|i| (nifty[i].0, log_close[i] - log_close[i - 1])).collect();
        Market { days: nifty.iter().map(|x| x.0).collect(), log_close, ret, vix: vix.iter().copied().collect() }
    }

    /// Nifty's move over `k` sessions in its own normal days, at `day` or up to 3 of the stock's sessions before.
    fn moves(&self, stock_days: &[NaiveDate], ks: [usize; 4]) -> [f64; 4] {
        for d in stock_days.iter().rev().take(4) {
            if let Ok(t) = self.days.binary_search(d) {
                let r: Vec<f64> = (0..=t).map(|i| if i == 0 { NAN } else { self.log_close[i] - self.log_close[i - 1] }).collect();
                let nd = normal_day(&r, t);
                let got = ks.map(|k| if t >= k { (self.log_close[t] - self.log_close[t - k]) / (nd * (k as f64).sqrt()) } else { NAN });
                if !got.iter().all(|x| x.is_nan()) {
                    return got;
                }
            }
        }
        [NAN; 4]
    }

    /// The VIX close on `day`, or from up to 3 days on file before it.
    fn vix_at(&self, day: NaiveDate, stock_days: &[NaiveDate]) -> f64 {
        // the calendar pandas fills along: VIX days and the stock's own days together
        let mut steps = 0;
        let mut d = day;
        loop {
            if let Some(v) = self.vix.get(&d) {
                return *v;
            }
            steps += 1;
            if steps > 3 {
                return NAN;
            }
            let a = self.vix.range(..d).next_back().map(|x| *x.0);
            let at = stock_days.partition_point(|x| *x < d);
            let b = (at > 0).then(|| stock_days[at - 1]);
            match a.max(b) {
                Some(p) => d = p,
                None => return NAN,
            }
        }
    }
}

/// One stock's own inputs on its last bar; None with too little history.
pub fn stock_day(symbol: &str, sector: &str, raw: &[DailyBar], m: &Market) -> Option<StockDay> {
    let b = join_breaks(raw);
    if b.len() < MIN_BARS {
        return None;
    }
    let t = b.len() - 1;
    let col = |g: fn(&DailyBar) -> f64| -> Vec<f64> { b.iter().map(g).collect() };
    let (o, h, lo, c, v) = (col(|x| x.open), col(|x| x.high), col(|x| x.low), col(|x| x.close), col(|x| x.volume));
    let days: Vec<NaiveDate> = b.iter().map(|x| x.day).collect();
    let lc: Vec<f64> = c.iter().map(|x| x.ln()).collect();
    let r: Vec<f64> = (0..=t).map(|i| if i == 0 { NAN } else { lc[i] - lc[i - 1] }).collect();
    let tr: Vec<f64> = (0..=t).map(|i| if i == 0 { h[0] - lo[0] } else { (h[i] - lo[i]).max((h[i] - c[i - 1]).abs()).max((lo[i] - c[i - 1]).abs()) }).collect();
    let nd = normal_day(&r, t);
    let turnover = mean(win(&(0..=t).map(|i| c[i] * v[i]).collect::<Vec<_>>(), t, 20), 10);
    let mut f: HashMap<&'static str, f64> = HashMap::with_capacity(90);

    for (k, name) in [(1, "f_ret1"), (2, "f_ret2"), (3, "f_ret3"), (5, "f_ret5"), (10, "f_ret10"), (20, "f_ret20"), (60, "f_ret60"), (120, "f_ret120"), (250, "f_ret250")] {
        f.insert(name, if t >= k { (lc[t] - lc[t - k]) / (nd * (k as f64).sqrt()) } else { NAN });
    }
    for (n, name, slope) in [(10, "f_ma10", ""), (20, "f_ma20", "f_slope20"), (50, "f_ma50", "f_slope50"), (100, "f_ma100", ""), (200, "f_ma200", "f_slope200")] {
        let ma = mean(win(&c, t, n), n / 2).ln();
        f.insert(name, (lc[t] - ma) / nd);
        if !slope.is_empty() {
            f.insert(slope, (ma - mean(win(&c, t - 5, n), n / 2).ln()) / nd);
        }
    }
    f.insert("f_rsi14", rsi(&c, 14));
    f.insert("f_rsi3", rsi(&c, 3));
    let atr = mean(win(&tr, t, 14), 10);
    let atr_prev = mean(win(&tr, t - 1, 14), 10);
    f.insert("f_range", (h[t] - lo[t]) / atr_prev);
    f.insert("f_gap", (o[t] - c[t - 1]) / atr_prev);
    f.insert("f_body", (c[t] - o[t]) / atr_prev);
    let cloc: Vec<f64> = (0..=t).map(|i| if h[i] > lo[i] { (c[i] - lo[i]) / (h[i] - lo[i]) } else { 0.5 }).collect();
    f.insert("f_cloc", cloc[t]);
    f.insert("f_cloc5", mean(win(&cloc, t, 5), 5));
    let (mut high20, mut low20) = (NAN, NAN);
    for (n, hi, low) in [(20, "f_hi20", "f_lo20"), (55, "f_hi55", "f_lo55"), (250, "f_hi250", "f_lo250")] {
        let (hh, ll) = (max(win(&h, t - 1, n), n / 2), min(win(&lo, t - 1, n), n / 2));
        f.insert(hi, (lc[t] - hh.ln()) / nd);
        f.insert(low, (lc[t] - ll.ln()) / nd);
        if n == 20 {
            (high20, low20) = (hh, ll);
        }
    }
    f.insert("f_width20", (max(win(&h, t, 20), 20) / min(win(&lo, t, 20), 20)).ln() / nd);
    // the first of equal highs or lows, as numpy's argmax
    let since = |w: &[f64], better: fn(f64, f64) -> bool| -> f64 {
        let mut at = 0;
        for i in 1..w.len() {
            if better(w[i], w[at]) {
                at = i;
            }
        }
        (w.len() - 1 - at) as f64
    };
    f.insert("f_days_hi", since(win(&h, t, 250), |a, b| a > b));
    f.insert("f_days_lo", since(win(&lo, t, 250), |a, b| a < b));
    let from = t.saturating_sub(249);
    let bw: Vec<f64> = (from..=t).map(|i| std(win(&c, i, 20), 20) / mean(win(&c, i, 20), 20)).collect();
    f.insert("f_squeeze", last_rank(&bw, 60));
    f.insert("f_tight5", mean(win(&tr, t, 5), 5) / mean(win(&tr, t, 50), 25));
    let (s5, s20, s60, s250) = (std(win(&r, t, 5), 4), std(win(&r, t, 20), 10), std(win(&r, t, 60), 30), std(win(&r, t, 250), 60));
    f.insert("f_vol5_20", (s5 / s20).ln());
    f.insert("f_vol20_60", (s20 / s60).ln());
    f.insert("f_vol20_250", (s20 / s250).ln());
    f.insert("f_vol_level", nd.ln());
    f.insert("f_max20", max(win(&r, t, 20), 20) / nd);
    f.insert("f_min20", min(win(&r, t, 20), 20) / nd);
    f.insert("f_skew60", skew(win(&r, t, 60), 40));
    let av = |i: usize| mean(win(&v, i, 20), 10);
    let volx = (v[t] / av(t - 1)).clamp(0.05, 50.0).ln();
    f.insert("f_volx", volx);
    f.insert("f_vol3", (mean(win(&v, t, 3), 3) / av(t - 3)).clamp(0.05, 50.0).ln());
    f.insert("f_vol20_120", (av(t) / mean(win(&v, t, 120), 60)).ln());
    let up: Vec<f64> = (0..=t).map(|i| if r[i] > 0.0 { v[i] } else { 0.0 }).collect();
    f.insert("f_upvol20", sum(win(&up, t, 20), 20) / sum(win(&v, t, 20), 20));
    f.insert("f_volx_dir", volx.max(0.0) * sign(r[t]));
    f.insert("f_turnover", turnover.log10());
    // the last results-like day: a big move on heavy volume
    let mut since_jump = 130.0;
    let mut jump_dir = 0.0;
    for i in (t.saturating_sub(130).max(1)..=t).rev() {
        let n1 = normal_day(&r, i - 1);
        if r[i].abs() > 2.0 * n1 && v[i] > 2.0 * av(i - 1) {
            since_jump = ((t - i) as f64).min(130.0);
            if t - i <= 60 {
                jump_dir = (sign(r[i]) * r[i].abs() / n1).clamp(-6.0, 6.0);
            }
            break;
        }
    }
    f.insert("f_since_jump", since_jump);
    f.insert("f_jump_dir", jump_dir);
    // against the market
    let nr: Vec<f64> = days.iter().map(|d| m.ret.get(d).copied().unwrap_or(NAN)).collect();
    let beta = |i: usize| -> f64 {
        let s = std(win(&nr, i, 120), 60);
        (cov(win(&r, i, 120), win(&nr, i, 120), 60) / (s * s)).clamp(-1.0, 4.0)
    };
    f.insert("f_beta", beta(t));
    let own: Vec<f64> = (0..60)
        .map(|j| {
            let i = t - 59 + j;
            let b0 = beta(i - 1);
            r[i] - if b0.is_nan() { 1.0 } else { b0 } * if nr[i].is_nan() { 0.0 } else { nr[i] }
        })
        .collect();
    for (k, name) in [(1, "f_own1"), (5, "f_own5"), (20, "f_own20"), (60, "f_own60")] {
        f.insert(name, sum(win(&own, 59, k), k) / (nd * (k as f64).sqrt()));
    }
    f.insert("f_own_share", std(&own, 40) / std(win(&r, t, 60), 40));
    let mk = m.moves(&days, [1, 5, 20, 60]);
    for (name, x) in ["f_mkt1", "f_mkt5", "f_mkt20", "f_mkt60"].into_iter().zip(mk) {
        f.insert(name, x);
    }
    let (vx, vx5) = (m.vix_at(days[t], &days), m.vix_at(days[t - 5], &days));
    f.insert("f_vix", vx.ln());
    f.insert("f_vix_chg5", (vx / vx5).ln());
    let day = days[t];
    f.insert("f_day", day.weekday().num_days_from_monday() as f64);
    let q0 = NaiveDate::from_ymd_opt(day.year(), (day.month0() / 3) * 3 + 1, 1).expect("a quarter's first day");
    f.insert("f_quarter_day", (day - q0).num_days() as f64);
    if nd.is_nan() || nd <= 0.0 || f["f_ret60"].is_nan() {
        return None;
    }
    Some(StockDay { symbol: symbol.into(), sector: sector.into(), day, close: c[t], normal_day: nd, atr, atr_prev, turnover20: turnover, high20, low20, f })
}

/// The inputs that need the day's other stocks: the sector's average, market breadth, and each stock's rank.
pub fn add_peers(rows: &mut [StockDay]) {
    for (src, name) in [("f_own1", "f_sector1"), ("f_own5", "f_sector5"), ("f_own20", "f_sector20")] {
        let mut by: HashMap<String, (usize, f64)> = HashMap::new();
        for r in rows.iter() {
            if !r.f[src].is_nan() {
                let e = by.entry(r.sector.clone()).or_default();
                *e = (e.0 + 1, e.1 + r.f[src]);
            }
        }
        for r in rows.iter_mut() {
            let (n, tot) = by.get(&r.sector).copied().unwrap_or_default();
            let x = if n > 2 && r.sector != "Unmapped" { (tot - r.f[src]) / (n as f64 - 1.0) } else { NAN };
            r.f.insert(name, x);
        }
    }
    let n = rows.len() as f64;
    let share = |test: &dyn Fn(&StockDay) -> bool| rows.iter().filter(|r| test(r)).count() as f64 / n;
    let breadth = share(&|r| r.f["f_ma50"] > 0.0);
    let hi = share(&|r| r.f["f_hi20"] > 0.0);
    let low = share(&|r| r.f["f_lo20"] < 0.0);
    let mut vx: Vec<f64> = rows.iter().map(|r| r.f["f_volx"]).filter(|x| !x.is_nan()).collect();
    vx.sort_by(f64::total_cmp);
    let med = if vx.is_empty() { NAN } else { (vx[(vx.len() - 1) / 2] + vx[vx.len() / 2]) / 2.0 };
    for (src, name) in [("f_ret5", "f_rk_ret5"), ("f_ret20", "f_rk_ret20"), ("f_ret120", "f_rk_ret120"), ("f_volx", "f_rk_volx"), ("f_vol_level", "f_rk_vol_level"), ("f_vol20_250", "f_rk_vol20_250"), ("f_own20", "f_rk_own20")] {
        let all: Vec<f64> = rows.iter().map(|r| r.f[src]).filter(|x| !x.is_nan()).collect();
        for r in rows.iter_mut() {
            let x = r.f[src];
            r.f.insert(name, if x.is_nan() { NAN } else { rank_of(x, &all) });
        }
    }
    for r in rows.iter_mut() {
        r.f.insert("f_breadth50", breadth);
        r.f.insert("f_breadth_hi", hi);
        r.f.insert("f_breadth_lo", low);
        r.f.insert("f_mkt_volx", med);
    }
}

// ---- models ----------------------------------------------------------------------------------------------------------------

pub struct Models {
    heads: Vec<LiveModel>,
    rank: Option<LiveModel>,
    /// the usual share of stocks that break out, up and down: a stock is listed when its chance is above it
    pub base_up: f64,
    pub base_dn: f64,
    /// the last day they were trained on
    pub version: String,
}

macro_rules! model_file {
    ($name:literal) => {
        (
            include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../python/optionselling/trained/stocks/", $name, ".json")),
            include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../python/optionselling/trained/stocks/", $name, ".npz")).as_slice(),
        )
    };
}

impl Models {
    /// The models built into the binary.
    pub fn built_in() -> Result<Models, String> {
        let read = |(meta, npz): (&str, &[u8])| from_parts(meta, npz);
        let up = read(model_file!("forecast_p_up"))?;
        let dn = read(model_file!("forecast_p_dn"))?;
        let base = |m: &LiveModel| m.meta()["base"].as_f64().ok_or("stock model: no base rate");
        let (base_up, base_dn) = (base(&up)?, base(&dn)?);
        let version = up.meta()["trained_to"].as_str().unwrap_or("").to_string();
        let heads = vec![up, dn, read(model_file!("forecast_up5"))?, read(model_file!("forecast_dn5"))?, read(model_file!("forecast_ret1"))?];
        Ok(Models { heads, rank: Some(read(model_file!("picker_rank"))?), base_up, base_dn, version })
    }
}

fn row_of(names: &[String], get: impl Fn(&str) -> f64) -> Vec<f64> {
    // training reads the inputs as 32-bit numbers, and a tree's threshold can fall between the two
    names.iter().map(|n| get(n) as f32 as f64).collect()
}

fn sigmoid(x: f64) -> f64 {
    1.0 / (1.0 + (-x).exp())
}

#[derive(Clone, Debug)]
pub struct Forecast {
    pub row: StockDay,
    pub p_up: f64,
    pub p_dn: f64,
    pub up5: f64,
    pub dn5: f64,
    pub ret1: f64,
}

/// Every stock's forecast for the newest day most stocks have. `stocks`: daily candles by symbol, oldest first.
pub fn forecast(stocks: &BTreeMap<String, Vec<DailyBar>>, market: &Market, sectors: &HashMap<String, String>, m: &Models) -> Vec<Forecast> {
    let mut count: BTreeMap<NaiveDate, usize> = BTreeMap::new();
    for b in stocks.values().filter_map(|b| b.last()) {
        *count.entry(b.day).or_default() += 1;
    }
    let Some(day) = count.iter().max_by_key(|x| (*x.1, *x.0)).map(|x| *x.0) else { return vec![] };
    let mut rows: Vec<StockDay> = stocks
        .iter()
        .filter(|(_, b)| b.last().is_some_and(|x| x.day == day))
        .filter_map(|(s, b)| stock_day(s, sectors.get(s).map_or("Unmapped", |x| x), b, market))
        .collect();
    add_peers(&mut rows);
    rows.retain(|r| r.turnover20 >= MIN_TURNOVER);
    rows.into_iter()
        .map(|row| {
            let p: Vec<f64> = m.heads.iter().map(|h| h.predict_one(&row_of(h.features(), |n| row.f.get(n).copied().unwrap_or(NAN)))).collect();
            Forecast { p_up: sigmoid(p[0]), p_dn: sigmoid(p[1]), up5: p[2], dn5: p[3], ret1: p[4], row }
        })
        .collect()
}

// ---- the two lists ------------------------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize)]
pub struct Listed {
    pub rank: usize,
    pub symbol: String,
    pub sector: String,
    /// the chance of a big move this way in 5 sessions, and the other way
    pub confidence: f64,
    pub against: f64,
    pub close: f64,
    pub expected_move_pct: f64,
    pub breakout_level: f64,
    pub already_broken: bool,
    pub volume_x: f64,
    pub atr: f64,
    pub tradable: bool,
    /// a down breakout on a stock without F&O: nothing to trade, shown for watching
    pub watch_only: bool,
}

/// The up list and the down list, each ranked by confidence, with no limit on how many.
pub fn lists(all: &[Forecast], m: &Models, has_fo: impl Fn(&str) -> bool) -> (Vec<Listed>, Vec<Listed>) {
    let side = |up: bool| -> Vec<Listed> {
        let chance = |x: &Forecast| if up { x.p_up } else { x.p_dn };
        let usual = if up { m.base_up } else { m.base_dn };
        let mut on: Vec<&Forecast> = all.iter().filter(|x| chance(x) > usual).collect();
        on.sort_by(|a, b| chance(b).total_cmp(&chance(a)).then_with(|| a.row.symbol.cmp(&b.row.symbol)));
        on.iter()
            .enumerate()
            .map(|(i, x)| {
                let level = if up { x.row.high20 } else { x.row.low20 };
                let fo = has_fo(&x.row.symbol);
                Listed {
                    rank: i + 1,
                    symbol: x.row.symbol.clone(),
                    sector: x.row.sector.clone(),
                    confidence: chance(x),
                    against: if up { x.p_dn } else { x.p_up },
                    close: x.row.close,
                    expected_move_pct: (((if up { x.up5 } else { x.dn5 }) * x.row.normal_day).exp() - 1.0) * 100.0,
                    breakout_level: level,
                    already_broken: if up { x.row.close > level } else { x.row.close < level },
                    volume_x: x.row.f["f_volx"].exp(),
                    atr: x.row.atr,
                    tradable: fo,
                    watch_only: !up && !fo,
                }
            })
            .collect()
    };
    (side(true), side(false))
}

// ---- the picker's learned ranking ------------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize)]
pub struct Ranked {
    pub symbol: String,
    /// +1 up (calls), -1 down (puts)
    pub side: i32,
    pub score: f64,
}

/// Today's moving stocks, both sides, best first, one side a stock (picker_rank.candidates and top).
pub fn rank(all: &[Forecast], m: &Models) -> Vec<Ranked> {
    let Some(model) = &m.rank else { return vec![] };
    let s = quant::stock_picker::PickerSettings::default();
    let mut out: Vec<Ranked> = vec![];
    for x in all {
        let (r, f) = (&x.row, &x.row.f);
        let vol_ratio = f["f_volx"].exp();
        let mv = f["f_gap"] + f["f_body"];
        let ret5 = (1.0 - (-f["f_ret5"] * 5f64.sqrt() * r.normal_day).exp()) * r.close / r.atr_prev;
        let brk = |hi: &str, lo: &str| (f[hi] > 0.0) as i32 as f64 - (f[lo] < 0.0) as i32 as f64;
        let (b20, b55, loc) = (brk("f_hi20", "f_lo20"), brk("f_hi55", "f_lo55"), f["f_cloc"]);
        let moving = r.turnover20 >= s.min_turnover
            && (vol_ratio >= s.vol_ratio || f["f_range"] >= s.range_atr || f["f_gap"].abs() >= s.gap_atr || mv.abs() >= s.move_atr || b20 != 0.0);
        if !moving {
            continue;
        }
        let trend = mv + 0.25 * ret5 + 0.75 * b20 + 0.75 * b55 + loc - 0.5;
        let way = sign(trend);
        let (w20, w55) = ((b20 == way) as i32 as f64, (b55 == way) as i32 as f64);
        let em = (0.5 + 0.5 * mv.abs() + 0.5 * w20 + 0.5 * w55).min(3.0);
        let conf = (0.35 * ((vol_ratio - 1.0) / 2.0).clamp(0.0, 1.0) + 0.25 * if way > 0.0 { loc } else { 1.0 - loc } + 0.2 * w20 + 0.2 * (ret5 * way > 0.0) as i32 as f64).clamp(0.0, 1.0);
        let v0 = em * conf * way;
        let best = [1.0, -1.0].map(|side| {
            let up = side > 0.0;
            let (p, q) = if up { (x.p_up, x.p_dn) } else { (x.p_dn, x.p_up) };
            let (go, back) = if up { (x.up5, x.dn5) } else { (x.dn5, x.up5) };
            let score = model.predict_one(&row_of(model.features(), |n| match n {
                "for_side" => p,
                "against_side" => q,
                "lean" => p - q,
                "exp_move" => side * go,
                "exp_against" => -side * back,
                "own1" => side * x.ret1,
                "vol_ratio" => vol_ratio,
                "range_atr" => f["f_range"],
                "side_gap" => side * f["f_gap"],
                "side_move" => side * mv,
                "side_ret5" => side * ret5,
                "side_loc" => if up { loc } else { 1.0 - loc },
                "side_break20" => side * b20,
                "side_break55" => side * b55,
                "side" => side,
                "v0_side_score" => side * v0,
                "turnover_log" => r.turnover20.log10(),
                "side_mkt5" => side * f["f_mkt5"],
                "side_mkt20" => side * f["f_mkt20"],
                "side_breadth50" => side * (f["f_breadth50"] - 0.5),
                // the standard trade's cost in its own risk: 0.1% of the price over one ATR
                "cost_r" => 0.001 * r.close / r.atr,
                other => f.get(other).copied().unwrap_or(NAN),
            }));
            Ranked { symbol: r.symbol.clone(), side: side as i32, score }
        });
        let [a, b] = best;
        out.push(if b.score > a.score { b } else { a });
    }
    out.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.symbol.cmp(&b.symbol)));
    out
}

// ---- weights and the roll-up ------------------------------------------------------------------------------------------------------

/// The sector of every stock (trained/stocks/sectors.csv).
pub fn sectors() -> HashMap<String, String> {
    include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../python/optionselling/trained/stocks/sectors.csv"))
        .lines()
        .skip(1)
        .filter_map(|l| l.split_once(','))
        .map(|(a, b)| (a.to_string(), b.trim().to_string()))
        .collect()
}

/// The newest full weight list of an index: its day and each stock's weight in %.
pub fn last_list(index: &str) -> Option<(NaiveDate, BTreeMap<String, f64>)> {
    let text = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../python/optionselling/trained/stocks/index_weights.csv"));
    let mut out: BTreeMap<NaiveDate, BTreeMap<String, f64>> = BTreeMap::new();
    for l in text.lines().skip(1) {
        let p: Vec<&str> = l.splitn(5, ',').collect();
        if p.len() < 4 || p[1] != index {
            continue;
        }
        let (Ok(d), Ok(w)) = (p[0].parse::<NaiveDate>(), p[3].parse::<f64>()) else { continue };
        out.entry(d).or_default().insert(p[2].to_string(), w);
    }
    out.pop_last()
}

/// Today's weights (shares of 1): the last list moved with each stock's own price since its day.
pub fn weights_now(list: &(NaiveDate, BTreeMap<String, f64>), stocks: &BTreeMap<String, Vec<DailyBar>>) -> BTreeMap<String, f64> {
    let raw: BTreeMap<String, f64> = list
        .1
        .iter()
        .filter_map(|(s, w)| {
            let b = join_breaks(stocks.get(s)?);
            let then = b.iter().rev().find(|x| x.day <= list.0)?.close;
            Some((s.clone(), w * b.last()?.close / then))
        })
        .collect();
    let total: f64 = raw.values().sum();
    raw.into_iter().map(|(s, w)| (s, w / total)).collect()
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Rollup {
    /// the share of index weight with a forecast today
    pub cover: f64,
    pub lean: f64,
    pub big: f64,
    pub up5: f64,
    pub dn5: f64,
    pub own1: f64,
    pub top5: f64,
    pub share_up: f64,
    pub spread: f64,
    pub break_up: f64,
    pub break_dn: f64,
}

/// The forecasts added up by weight (index_rollup.columns); None when under 60% of the weight has one.
pub fn rollup(all: &[Forecast], weights: &BTreeMap<String, f64>) -> Option<Rollup> {
    let mut on: Vec<(f64, &Forecast)> = all.iter().filter_map(|x| weights.get(&x.row.symbol).map(|w| (*w, x))).collect();
    let cover: f64 = on.iter().map(|x| x.0).sum();
    if cover < 0.6 {
        return None;
    }
    on.sort_by(|a, b| b.0.total_cmp(&a.0));
    let s = |g: &dyn Fn(&Forecast) -> f64| on.iter().map(|(w, x)| w / cover * g(x)).sum::<f64>();
    let lean = |x: &Forecast| x.p_up - x.p_dn;
    let top = &on[..on.len().min(5)];
    let l = s(&lean);
    Some(Rollup {
        cover,
        lean: l,
        big: s(&|x| x.p_up + x.p_dn),
        up5: s(&|x| x.up5),
        dn5: s(&|x| x.dn5),
        own1: s(&|x| x.ret1),
        top5: top.iter().map(|(w, x)| w * lean(x)).sum::<f64>() / top.iter().map(|x| x.0).sum::<f64>(),
        share_up: s(&|x| (lean(x) > 0.0) as i32 as f64),
        spread: (s(&|x| lean(x).powi(2)) - l * l).max(0.0).sqrt(),
        break_up: s(&|x| (x.row.f["f_hi20"] > 0.0) as i32 as f64),
        break_dn: s(&|x| (x.row.f["f_lo20"] < 0.0) as i32 as f64),
    })
}

// ---- results nights ----------------------------------------------------------------------------------------------------------------

/// The size multiplier for a trade held over tonight (results_nights.rule): `keep` when the share of index weight
/// reporting before the next open passes the threshold, else 1. It only ever cuts.
pub fn results_night_size(load_tonight: f64, threshold: f64, keep: f64) -> f64 {
    if load_tonight >= threshold {
        keep.min(1.0)
    } else {
        1.0
    }
}
