//! Step 21: move signals (move.py).
//!
//! For a buyer the question is whether Nifty will move, which way and by how much within the holding window.
//! `build_samples` makes one decision sample per operating day at a set time with features known at that
//! moment only and the move over the holding window as the label; `BaselineSignal` is the simple rule
//! (follow the previous day's direction); `walk_forward_validate` scores a model against it fold by fold.
//!
//! Left out: the gradient-boosting `MoveModel.fit/predict` (scikit-learn, lightgbm or xgboost) and its
//! calibration. `MoveModel` here keeps the parts that need no learner (signal rule, expected absolute move),
//! and any learner can be plugged into `walk_forward_validate` through `MoveSignalModel`.

use crate::analyzer::{analyze, put_call_ratio, AnalyzeOptions};
use crate::pricing::{atm_iv, norm_cdf, price_chain_arc, PricedChain};
use crate::regime::AsRegime;
use crate::util::{bar, day10, np_nansum, py_max_iter, py_min_iter, Bar, DayMap};
use crate::volatility::rule_regime_default;
use chrono::{Datelike, Duration, NaiveDate, NaiveTime};
use dcore::clock::{date_iso, Dt};
use dcore::config::Settings;
use dcore::model::{finite, ChainFrame, Event};
use dcore::num::{np_mean, py_max, py_min};
use dcore::pyjson::fnum;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

pub const FEATURES: [&str; 28] = [
    "ret_1d", "ret_5d", "ret_20d", "ma_gap_5", "ma_gap_20", "atr_14", "dist_high_20", "dist_low_20",
    "close_strength", "intraday_ret", "wall_dist", "trough_dist", "pcr_oi", "pcr_change", "net_buildup",
    "oi_change_upper", "oi_change_lower", "iv", "iv_change", "vix", "vix_change", "regime", "remote_gap",
    "us_ret", "day_of_week", "days_to_expiry", "event_next", "event_in_window",
];
pub const SIGNALS: [&str; 3] = ["up", "down", "no_signal"];

/// `REGIME_CODES.get(name, 0)`.
pub fn regime_code(name: &str) -> f64 {
    match name {
        "trending" => 1.0,
        "stressed" => 2.0,
        _ => 0.0,
    }
}

/// Index of a feature in `FEATURES`.
pub fn feature_index(name: &str) -> Option<usize> {
    FEATURES.iter().position(|f| *f == name)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Sample {
    pub ts: Dt,
    pub day: NaiveDate,
    pub spot: f64,
    /// In `FEATURES` order (`Sample.vector()` in Python).
    pub features: [f64; 28],
    /// log move over the holding window
    pub move_: f64,
    pub move_points: f64,
    pub regime: String,
    pub weekday: u32,
}

impl Sample {
    pub fn feature(&self, name: &str) -> f64 {
        feature_index(name).map(|i| self.features[i]).unwrap_or(f64::NAN)
    }

    pub fn vector(&self) -> &[f64; 28] {
        &self.features
    }

    pub fn to_json(&self) -> Value {
        let feats: Map<String, Value> = FEATURES.iter().zip(self.features).map(|(n, v)| ((*n).to_string(), fnum(v))).collect();
        json!({"ts": dcore::clock::dt_iso(&self.ts), "day": date_iso(self.day), "spot": fnum(self.spot), "features": feats,
               "move": fnum(self.move_), "move_points": fnum(self.move_points), "regime": self.regime,
               "weekday": self.weekday})
    }
}

/// A snapshot in a history: a raw frame or one already priced.
#[derive(Clone, Debug)]
pub enum Snapshot {
    Raw(Arc<ChainFrame>),
    Priced(Arc<PricedChain>),
}

impl Snapshot {
    pub fn frame(&self) -> &ChainFrame {
        match self {
            Snapshot::Raw(f) => f,
            Snapshot::Priced(p) => &p.frame,
        }
    }
}

/// Global cues for one day (`{"gift_nifty": ..., "us_close": ...}` in Python).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Cue {
    pub gift_nifty: Option<f64>,
    pub us_close: Option<f64>,
}

/// Python truthiness of an optional float.
fn truthy(x: Option<f64>) -> Option<f64> {
    x.filter(|v| *v != 0.0)
}

/// Options of `build_samples` (Python defaults).
#[derive(Clone, Debug)]
pub struct BuildOptions {
    pub decision_time: NaiveTime,
    pub window_sessions: usize,
    pub window_minutes: Option<i64>,
    pub lookback_days: usize,
    /// "same_time" or "open".
    pub window_end: String,
}

impl Default for BuildOptions {
    fn default() -> Self {
        BuildOptions {
            decision_time: NaiveTime::from_hms_opt(15, 10, 0).unwrap(),
            window_sessions: 1,
            window_minutes: None,
            lookback_days: 20,
            window_end: "same_time".into(),
        }
    }
}

fn pick_at(rows: &[&(Dt, Snapshot)], when: NaiveTime) -> Option<usize> {
    rows.iter().position(|(ts, _)| ts.time() >= when)
}

/// (event_next, event_in_window) flags for a day.
pub fn event_flags(events: &[Event], day: NaiveDate, window_end: NaiveDate) -> (f64, f64) {
    let first_next = events
        .iter()
        .filter(|e| e.importance >= 3 && day < e.day && e.day <= day + Duration::days(4))
        .map(|e| e.day)
        .min();
    let inside = events.iter().any(|e| e.importance >= 3 && day < e.day && e.day <= window_end);
    (
        if matches!(first_next, Some(d) if (d - day).num_days() <= 3) { 1.0 } else { 0.0 },
        if inside { 1.0 } else { 0.0 },
    )
}

/// Decision samples from snapshots (raw or priced), one per day once `lookback_days` exist.
///
/// window_end: "same_time" ends the window `window_sessions` later at the decision time; "open" ends it at
/// that session's first snapshot. As in the Python code, `window_end` is rebound to a date after the first
/// sample, so "open" only applies to the first sample; later samples end at the decision time.
/// daily_bars: real daily bars for end-of-day histories. regimes: {day: regime}, rule-based when None.
pub fn build_samples<V: AsRegime>(
    history: &[(Dt, Snapshot)],
    opts: &BuildOptions,
    cfg: &Settings,
    cues: Option<&HashMap<String, Cue>>,
    events: &[Event],
    daily_bars: Option<&[Bar]>,
    regimes: Option<&DayMap<V>>,
) -> Result<Vec<Sample>, String> {
    let mut grouped: BTreeMap<NaiveDate, Vec<&(Dt, Snapshot)>> = BTreeMap::new();
    for item in history {
        grouped.entry(item.0.date_naive()).or_default().push(item);
    }
    let days: Vec<(NaiveDate, Vec<&(Dt, Snapshot)>)> = grouped.into_iter().collect();
    let real: HashMap<&str, &Bar> = daily_bars.unwrap_or(&[]).iter().map(|b| (day10(&b.day), b)).collect();
    let mut bars: Vec<Bar> = Vec::with_capacity(days.len());
    for (day, rows) in &days {
        let iso = date_iso(*day);
        let spots: Vec<f64> = rows.iter().map(|(_, s)| s.frame().spot).collect();
        let close = spots[spots.len() - 1];
        let b = match real.get(iso.as_str()) {
            Some(r) if rows.len() == 1 => bar(&iso, r.open, r.high, r.low, close, None),
            _ => bar(&iso, spots[0], py_max_iter(spots.iter().copied()).unwrap(), py_min_iter(spots.iter().copied()).unwrap(), close, None),
        };
        bars.push(b);
    }
    let rules = if regimes.is_none() { Some(rule_regime_default(&bars)) } else { None };
    let regime_at = |d: &str| -> String {
        match (&rules, regimes) {
            (Some(r), _) => r.get(d).copied().unwrap_or("calm").to_string(),
            (None, Some(m)) => m.get(d).map(|v| v.regime_name().to_string()).unwrap_or_else(|| "calm".into()),
            (None, None) => "calm".into(),
        }
    };

    let analyze_opts = AnalyzeOptions::default();
    let mut open_mode = opts.window_end == "open";
    let mut samples = vec![];
    let (mut prev_iv, mut prev_vix): (Option<f64>, Option<f64>) = (None, None);
    let mut so_far: Vec<f64> = vec![];
    let mut trs: Vec<f64> = vec![];
    for (i, (day, rows)) in days.iter().enumerate() {
        let Some(at) = pick_at(rows, opts.decision_time) else {
            prev_iv = None;
            prev_vix = None;
            continue;
        };
        let (ts, item) = rows[at];
        let frame = item.frame();
        let priced_owned;
        let priced: &PricedChain = match item {
            Snapshot::Priced(p) => p,
            Snapshot::Raw(f) => {
                priced_owned = price_chain_arc(f.clone(), cfg, Some(*ts), "black-76")?;
                &priced_owned
            }
        };
        let Some(expiry) = priced.nearest_expiry() else { continue };
        let iv = atm_iv(priced, expiry);
        if i < opts.lookback_days {
            prev_iv = Some(iv);
            prev_vix = Some(frame.vix);
            continue;
        }
        // label: the move to the end of the holding window
        let (end_spot, window_end) = if let Some(minutes) = opts.window_minutes {
            let limit = *ts + Duration::minutes(minutes);
            let Some(end) = rows[at..].iter().find(|r| r.0 >= limit) else { continue };
            open_mode = false;
            (end.1.frame().spot, *day)
        } else {
            let j = i + opts.window_sessions;
            if j >= days.len() {
                break;
            }
            let (end_day, end_rows) = &days[j];
            let k = if open_mode { Some(0) } else { pick_at(end_rows, opts.decision_time) };
            open_mode = false;
            let row = match k {
                Some(k) => end_rows[k],
                None => end_rows[end_rows.len() - 1],
            };
            (row.1.frame().spot, *end_day)
        };
        let past = &bars[..i];
        let closes: Vec<f64> = past.iter().map(|b| b.close).collect();
        let n = closes.len();
        if n < 20 {
            return Err("need at least 20 past days (lookback_days below 20)".into());
        }
        let spot = frame.spot;
        so_far.clear();
        so_far.extend(rows[..at + 1].iter().map(|r| r.1.frame().spot));
        let (mut hi, mut lo) = (py_max_iter(so_far.iter().copied()).unwrap(), py_min_iter(so_far.iter().copied()).unwrap());
        if rows.len() == 1 && real.contains_key(date_iso(*day).as_str()) {
            // end-of-day history: the day's real range
            hi = py_max(bars[i].high, spot);
            lo = py_min(bars[i].low, spot);
            so_far.insert(0, bars[i].open);
        }
        trs.clear();
        let tr_bars = &past[n.saturating_sub(14)..];
        let tr_closes = &closes[n.saturating_sub(15)..n.saturating_sub(1)];
        trs.extend(tr_bars.iter().zip(tr_closes).map(|(b, &c)| py_max(b.high, c) - py_min(b.low, c)));
        let mut prev_frame: Option<&ChainFrame> = if at > 0 { Some(rows[at - 1].1.frame()) } else { None };
        if prev_frame.is_none() && rows.len() == 1 && i > 0 {
            // end-of-day history: the previous close
            let prev_rows = &days[i - 1].1;
            prev_frame = Some(prev_rows[prev_rows.len() - 1].1.frame());
        }
        let feats = analyze(frame, Some(expiry), prev_frame, Some(priced), &analyze_opts, cfg)?;
        let mut pcr_prev = f64::NAN;
        if let Some(pf) = prev_frame {
            // analyze(prev_frame, expiry).pcr_oi
            // the expiry had no traded rows the session before (a new contract): no previous PCR
            let prow = pf.rows_for(expiry, None);
            if !prow.is_empty() {
                pcr_prev = put_call_ratio(&prow, "oi");
            }
        }
        let iso = date_iso(*day);
        let last_past = &past[n - 1].day;
        let cue = cues.and_then(|c| c.get(&iso)).copied().unwrap_or_default();
        let prev_cue = if n > 0 { cues.and_then(|c| c.get(last_past)).copied().unwrap_or_default() } else { Cue::default() };
        let (event_next, event_in) = event_flags(events, *day, window_end);
        let regime = regime_at(last_past);
        let max_high = py_max_iter(past[n.saturating_sub(20)..].iter().map(|b| b.high)).unwrap();
        let min_low = py_min_iter(past[n.saturating_sub(20)..].iter().map(|b| b.low)).unwrap();
        let ups: Vec<f64> = feats.activity.iter().map(|a| a.upper_oi_change).collect();
        let lows: Vec<f64> = feats.activity.iter().map(|a| a.lower_oi_change).collect();
        let f: [f64; 28] = [
            (spot / closes[n - 1]).ln(),
            (spot / closes[n - 5]).ln(),
            (spot / closes[n - 20]).ln(),
            spot / np_mean(&closes[n.saturating_sub(5)..]) - 1.0,
            spot / np_mean(&closes[n.saturating_sub(20)..]) - 1.0,
            if trs.is_empty() { f64::NAN } else { np_mean(&trs) / spot },
            spot / max_high - 1.0,
            spot / min_low - 1.0,
            if hi > lo { (spot - lo) / (hi - lo) } else { 0.5 },
            (spot / so_far[0]).ln(),
            feats.call_wall.map(|w| w.distance_pct / 100.0).unwrap_or(f64::NAN),
            feats.put_wall.map(|w| w.distance_pct / 100.0).unwrap_or(f64::NAN),
            feats.pcr_oi,
            if finite(pcr_prev) { feats.pcr_oi - pcr_prev } else { f64::NAN },
            (feats.count("long build-up") + feats.count("short covering") - feats.count("short build-up") - feats.count("long unwinding")) as f64,
            np_nansum(&ups),
            np_nansum(&lows),
            iv,
            match prev_iv {
                Some(p) if finite(p) => iv - p,
                _ => f64::NAN,
            },
            frame.vix,
            match prev_vix {
                Some(p) if finite(p) => frame.vix - p,
                _ => f64::NAN,
            },
            regime_code(&regime),
            match truthy(cue.gift_nifty) {
                Some(g) => g / spot - 1.0,
                None => f64::NAN,
            },
            match (truthy(cue.us_close), truthy(prev_cue.us_close)) {
                (Some(a), Some(b)) => (a / b).ln(),
                _ => f64::NAN,
            },
            day.weekday().num_days_from_monday() as f64,
            priced.taus[&expiry] * 365.0,
            event_next,
            event_in,
        ];
        samples.push(Sample {
            ts: *ts,
            day: *day,
            spot,
            features: f,
            move_: (end_spot / spot).ln(),
            move_points: end_spot - spot,
            regime,
            weekday: day.weekday().num_days_from_monday(),
        });
        prev_iv = Some(iv);
        prev_vix = Some(frame.vix);
    }
    Ok(samples)
}

/// `build_samples(history)` with the defaults and the rule-based regimes.
pub fn build_samples_default(history: &[(Dt, Snapshot)], cfg: &Settings) -> Result<Vec<Sample>, String> {
    build_samples::<&str>(history, &BuildOptions::default(), cfg, None, &[], None, None)
}

// ------------------------------------------------------------------------------------------------
// Models
// ------------------------------------------------------------------------------------------------

/// One prediction: probabilities, the signal and (for models that give them) the move quantiles.
#[derive(Clone, Debug, PartialEq)]
pub struct MovePrediction {
    pub p_up: f64,
    pub p_down: f64,
    /// q10, q50, q90 of the log move.
    pub quantiles: Option<(f64, f64, f64)>,
    pub signal: &'static str,
}

impl MovePrediction {
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("p_up".into(), fnum(self.p_up));
        m.insert("p_down".into(), fnum(self.p_down));
        if let Some((a, b, c)) = self.quantiles {
            m.insert("q10".into(), fnum(a));
            m.insert("q50".into(), fnum(b));
            m.insert("q90".into(), fnum(c));
        }
        m.insert("signal".into(), json!(self.signal));
        Value::Object(m)
    }
}

/// A model that `walk_forward_validate` can fit and score.
pub trait MoveSignalModel {
    fn fit(&mut self, samples: &[Sample]) -> Result<(), String>;
    fn predict(&self, samples: &[Sample]) -> Vec<MovePrediction>;
    /// Learner backend name, None for a custom model.
    fn backend(&self) -> Option<String> {
        None
    }
}

/// The learner-free parts of MoveModel: the signal rule and the expected absolute move from quantiles.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MoveModel {
    pub threshold: f64,
    pub calib_fraction: f64,
    pub p_min: f64,
    pub lead_min: f64,
}

impl Default for MoveModel {
    fn default() -> Self {
        MoveModel { threshold: 0.003, calib_fraction: 0.25, p_min: 0.5, lead_min: 0.15 }
    }
}

impl MoveModel {
    pub fn signal(&self, p_up: f64, p_down: f64) -> &'static str {
        if p_up >= self.p_min && p_up - p_down >= self.lead_min {
            return "up";
        }
        if p_down >= self.p_min && p_down - p_up >= self.lead_min {
            return "down";
        }
        "no_signal"
    }

    /// Expected absolute move in points from the quantiles (normal fit through 10, 50 and 90).
    pub fn expected_abs_move(q10: f64, q50: f64, q90: f64, spot: f64) -> f64 {
        let sd = py_max((q90 - q10) / 2.563, 1e-9);
        let mu = q50;
        let e_abs = sd * (2.0 / std::f64::consts::PI).sqrt() * (-mu * mu / (2.0 * sd * sd)).exp() + mu * (1.0 - 2.0 * norm_cdf(-mu / sd));
        spot * e_abs
    }
}

/// Simple rules: follow the previous day's direction, with base rates as probabilities.
#[derive(Clone, Debug, PartialEq)]
pub struct BaselineSignal {
    pub threshold: f64,
    /// (p_up, p_down) after an up day and after a down day; None before fit.
    pub rates: Option<[(f64, f64); 2]>,
}

impl BaselineSignal {
    pub fn new(threshold: f64) -> Self {
        BaselineSignal { threshold, rates: None }
    }
}

impl Default for BaselineSignal {
    fn default() -> Self {
        BaselineSignal::new(0.003)
    }
}

fn frac<I: Iterator<Item = bool>>(it: I) -> f64 {
    let (mut hits, mut n) = (0usize, 0usize);
    for b in it {
        n += 1;
        hits += b as usize;
    }
    hits as f64 / n as f64
}

impl MoveSignalModel for BaselineSignal {
    fn fit(&mut self, samples: &[Sample]) -> Result<(), String> {
        let mut rates = [(0.0, 0.0); 2];
        for (slot, up) in [(0usize, true), (1, false)] {
            let mut group: Vec<&Sample> = samples.iter().filter(|s| (s.features[0] >= 0.0) == up).collect();
            if group.is_empty() {
                group = samples.iter().collect();
            }
            rates[slot] = (
                frac(group.iter().map(|s| s.move_ >= self.threshold)),
                frac(group.iter().map(|s| s.move_ <= -self.threshold)),
            );
        }
        self.rates = Some(rates);
        Ok(())
    }

    fn predict(&self, samples: &[Sample]) -> Vec<MovePrediction> {
        let rates = self.rates.expect("BaselineSignal is not fitted");
        samples
            .iter()
            .map(|s| {
                let up = s.features[0] >= 0.0;
                let (p_up, p_down) = rates[if up { 0 } else { 1 }];
                MovePrediction { p_up, p_down, quantiles: None, signal: if up { "up" } else { "down" } }
            })
            .collect()
    }
}

// ------------------------------------------------------------------------------------------------
// Walk-forward validation
// ------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Score {
    pub samples: usize,
    pub brier: f64,
    pub calls: usize,
    pub hit_rate: f64,
    pub avg_move_after_costs: f64,
}

impl Score {
    pub fn to_json(&self) -> Value {
        json!({"samples": self.samples, "brier": fnum(self.brier), "calls": self.calls,
               "hit_rate": fnum(self.hit_rate), "avg_move_after_costs": fnum(self.avg_move_after_costs)})
    }
}

pub fn score(samples: &[&Sample], preds: &[&MovePrediction], threshold: f64, cost_points: f64) -> Score {
    let up_err: Vec<f64> = samples
        .iter()
        .zip(preds)
        .map(|(s, p)| {
            let y = if s.move_ >= threshold { 1.0 } else { 0.0 };
            let d = p.p_up - y;
            d * d
        })
        .collect();
    let down_err: Vec<f64> = samples
        .iter()
        .zip(preds)
        .map(|(s, p)| {
            let y = if s.move_ <= -threshold { 1.0 } else { 0.0 };
            let d = p.p_down - y;
            d * d
        })
        .collect();
    let signed: Vec<f64> = samples
        .iter()
        .zip(preds)
        .filter(|(_, p)| p.signal == "up" || p.signal == "down")
        .map(|(s, p)| if p.signal == "up" { s.move_points } else { -s.move_points })
        .collect();
    let calls = signed.len();
    Score {
        samples: samples.len(),
        brier: (np_mean(&up_err) + np_mean(&down_err)) / 2.0,
        calls,
        hit_rate: if calls > 0 { frac(signed.iter().map(|m| *m > 0.0)) } else { f64::NAN },
        avg_move_after_costs: if calls > 0 { np_mean(&signed) - cost_points } else { f64::NAN },
    }
}

/// Expanding-window walk-forward folds; the model must beat the baseline consistently, after costs
/// (Python defaults: folds 4, min_train 80, threshold 0.003, cost_points 2.0). The Python default model is the
/// gradient-boosting MoveModel, which is not ported: pass a model factory.
pub fn walk_forward_validate<M: MoveSignalModel, F: Fn() -> M>(
    samples: &[Sample],
    folds: usize,
    min_train: usize,
    threshold: f64,
    cost_points: f64,
    make_model: F,
) -> Result<Value, String> {
    if samples.len() < min_train + folds * 10 {
        return Err("not enough samples for walk-forward validation".into());
    }
    let size = (samples.len() - min_train) / folds;
    let mut fold_rows = vec![];
    let mut all_test: Vec<&Sample> = vec![];
    let mut all_model: Vec<MovePrediction> = vec![];
    let mut all_ref: Vec<MovePrediction> = vec![];
    let mut wins = 0;
    for k in 0..folds {
        let start = min_train + k * size;
        let end = if k == folds - 1 { samples.len() } else { start + size };
        let (train, test) = (&samples[..start], &samples[start..end]);
        let mut model = make_model();
        model.fit(train)?;
        let mut reference = BaselineSignal::new(threshold);
        reference.fit(train)?;
        let (pm, pr) = (model.predict(test), reference.predict(test));
        let test_refs: Vec<&Sample> = test.iter().collect();
        let m = score(&test_refs, &pm.iter().collect::<Vec<_>>(), threshold, cost_points);
        let r = score(&test_refs, &pr.iter().collect::<Vec<_>>(), threshold, cost_points);
        let better_after_costs = (m.calls == 0 && (!finite(r.avg_move_after_costs) || r.avg_move_after_costs <= 0.0))
            || (finite(m.avg_move_after_costs)
                && m.avg_move_after_costs > if finite(r.avg_move_after_costs) { r.avg_move_after_costs } else { f64::NEG_INFINITY });
        let beats = m.brier < r.brier && better_after_costs;
        wins += beats as usize;
        fold_rows.push(json!({"fold": k + 1, "model": m.to_json(), "baseline": r.to_json(), "beats": beats}));
        all_test.extend(test_refs);
        all_model.extend(pm);
        all_ref.extend(pr);
    }
    let overall_m = score(&all_test, &all_model.iter().collect::<Vec<_>>(), threshold, cost_points);
    let overall_r = score(&all_test, &all_ref.iter().collect::<Vec<_>>(), threshold, cost_points);
    let bucket = |key: &dyn Fn(&Sample) -> String| -> Value {
        let mut groups: indexmap::IndexMap<String, (Vec<&Sample>, Vec<&MovePrediction>, Vec<&MovePrediction>)> = indexmap::IndexMap::new();
        for ((s, pm), pr) in all_test.iter().zip(&all_model).zip(&all_ref) {
            let g = groups.entry(key(s)).or_default();
            g.0.push(s);
            g.1.push(pm);
            g.2.push(pr);
        }
        let mut out = Map::new();
        for (label, (ss, mm, rr)) in groups {
            out.insert(label, json!({"model": score(&ss, &mm, threshold, cost_points).to_json(),
                                     "baseline": score(&ss, &rr, threshold, cost_points).to_json()}));
        }
        Value::Object(out)
    };
    let by_regime = bucket(&|s: &Sample| s.regime.clone());
    let by_day_type = bucket(&|s: &Sample| if s.weekday == 4 { "pre-weekend".into() } else { "weekday".into() });
    let consistent = wins + 1 >= folds
        && overall_m.brier < overall_r.brier
        && overall_m.calls > 0
        && finite(overall_m.avg_move_after_costs)
        && overall_m.avg_move_after_costs > 0.0
        && overall_m.avg_move_after_costs > overall_r.avg_move_after_costs;
    let backend = make_model().backend().unwrap_or_else(|| "custom".into());
    Ok(json!({"backend": backend, "folds": fold_rows,
              "overall": {"model": overall_m.to_json(), "baseline": overall_r.to_json()},
              "by_regime": by_regime, "by_day_type": by_day_type, "folds_won": wins,
              "verdict": if consistent { "model" } else { "rules" }}))
}
