//! Step 23: carry trade decision (BTST and swing) (carry.py).
//!
//! A BTST is bought in the last part of the session and exited the next morning; a swing trade is held for 2
//! to 5 sessions. `carry_decision` answers "carry or skip" near the close: direction from the move signal or
//! from the close and the trend; overnight gaps from `GapModel` (conditioned on regime, close strength, events
//! and long breaks); expected value of holding one night, two nights or until the target (bootstrapped paths);
//! strike, expiry, quantity, SL, target and the next-morning plan.

use crate::buyer::{event_at, is_carry, BuyerExitRules, RiskBook};
use crate::strategies::{
    build, pick_expiry, strike_style, with_holding, ExitRules, Leg, StrategyBuild, BUYING_LIBRARY, DIRECT,
};
use chrono::NaiveDate;
use dcore::calibration::{scale, widen};
use dcore::clock::{date_iso, next_operating_day, parse_date, session_bounds, total_seconds, Dt, Holidays};
use dcore::config::Settings;
use dcore::costs::CostModel;
use dcore::model::{finite, Event, Kind};
use dcore::num::{np_mean, np_std, py_floordiv, py_max};
use dcore::pyjson::{fnum, onum};
use dcore::pyrand::PyRandom;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use quant::pricing::{black_76_value, holding_decay_cost, PricedChain};
use quant::regime::AsRegime;
use quant::util::{fmt_f, fmt_pct, Bar, DayMap};
use quant::volatility::{is_real_history, rule_regime_default};
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

pub const STRENGTH_EDGES: (f64, f64) = (1.0 / 3.0, 2.0 / 3.0);

/// Where the close (or the latest price) sits between the day's low (0) and high (1).
pub fn close_strength(high: f64, low: f64, close: f64) -> f64 {
    if high > low {
        (close - low) / (high - low)
    } else {
        0.5
    }
}

/// `close_strength(bar)` for a daily bar.
pub fn bar_strength(bar: &Bar) -> f64 {
    close_strength(bar.high, bar.low, bar.close)
}

pub fn strength_bin(strength: f64) -> &'static str {
    if strength < STRENGTH_EDGES.0 {
        return "weak";
    }
    if strength > STRENGTH_EDGES.1 {
        return "strong";
    }
    "mid"
}

/// Lean of the global cues at the decision: the GIFT Nifty against the spot, else the last US market close
/// change. None when no cue is known (Python default band 0.001).
pub fn cue_lean(gift_nifty: Option<f64>, spot: f64, us_change: Option<f64>, band: f64) -> Option<&'static str> {
    if let Some(g) = gift_nifty {
        if finite(g) && spot > 0.0 {
            let markup = g / spot - 1.0;
            return Some(if markup > band {
                "up"
            } else if markup < -band {
                "down"
            } else {
                "flat"
            });
        }
    }
    if let Some(u) = us_change {
        if finite(u) {
            return Some(if u > 5.0 * band {
                "up"
            } else if u < -5.0 * band {
                "down"
            } else {
                "flat"
            });
        }
    }
    None
}

/// The opens (among `days`) a scheduled important event can move: after the close the next session's open,
/// before the open that day's open, inside the session none; without a time its own day.
pub fn gap_exposed_opens(events: &[Event], days: &[NaiveDate]) -> BTreeSet<NaiveDate> {
    let ds: Vec<NaiveDate> = days.iter().copied().collect::<BTreeSet<_>>().into_iter().collect();
    let def = dcore::default_settings();
    let mut out = BTreeSet::new();
    for e in events {
        if e.importance < 3 {
            continue;
        }
        let Some(at) = e.at else {
            out.insert(e.day);
            continue;
        };
        let j = if at >= def.market_close {
            ds.partition_point(|d| *d <= e.day)
        } else if at < def.market_open {
            ds.partition_point(|d| *d < e.day)
        } else {
            continue;
        };
        if j < ds.len() {
            out.insert(ds[j]);
        }
    }
    out
}

/// `date.fromisoformat(str(day)[:10])`.
fn day_of(day: &str) -> NaiveDate {
    parse_date(quant::util::day10(day)).unwrap_or_else(|| panic!("Invalid isoformat string: {day:?}"))
}

/// A day's regime: the trained regime calls or the rule regimes, by day.
pub trait RegimeLookup {
    fn regime_of(&self, day: &str) -> Option<&str>;
}

impl<V: AsRegime> RegimeLookup for DayMap<V> {
    fn regime_of(&self, day: &str) -> Option<&str> {
        self.get(day).map(|v| v.regime_name())
    }
}

impl RegimeLookup for HashMap<String, String> {
    fn regime_of(&self, day: &str) -> Option<&str> {
        self.get(day).map(|s| s.as_str())
    }
}

fn regime_or_calm<'a>(regimes: Option<&'a dyn RegimeLookup>, day: &str) -> &'a str {
    regimes.and_then(|r| r.regime_of(day)).unwrap_or("calm")
}

/// Global cues known at a close (`{"gift_nifty", "us_close"}`).
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Cue {
    pub gift_nifty: Option<f64>,
    pub us_close: Option<f64>,
}

/// One night: log open over the previous close, the next session's log close over open and its conditions.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GapRecord {
    /// the night's day (trained records only)
    pub day: Option<String>,
    pub gap: f64,
    pub intraday: f64,
    pub regime: String,
    pub strength: String,
    pub event: bool,
    pub long_break: bool,
    pub cue: Option<String>,
    /// closing VIX of the previous session (NaN when unknown)
    pub vix: f64,
}

impl GapRecord {
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        if let Some(d) = &self.day {
            m.insert("day".into(), json!(d));
        }
        m.insert("gap".into(), fnum(self.gap));
        m.insert("intraday".into(), fnum(self.intraday));
        m.insert("regime".into(), json!(self.regime));
        m.insert("strength".into(), json!(self.strength));
        m.insert("event".into(), json!(self.event));
        m.insert("long_break".into(), json!(self.long_break));
        m.insert("cue".into(), json!(self.cue));
        m.insert("vix".into(), fnum(self.vix));
        Value::Object(m)
    }

    pub fn from_json(r: &Value) -> GapRecord {
        GapRecord {
            day: r.get("day").and_then(|d| d.as_str()).map(|s| s.to_string()),
            gap: r.get("gap").and_then(|x| x.as_f64()).unwrap_or(f64::NAN),
            intraday: r.get("intraday").and_then(|x| x.as_f64()).unwrap_or(f64::NAN),
            regime: r.get("regime").and_then(|x| x.as_str()).unwrap_or("calm").to_string(),
            strength: r.get("strength").and_then(|x| x.as_str()).unwrap_or("mid").to_string(),
            event: r.get("event").and_then(|x| x.as_bool()).unwrap_or(false),
            long_break: r.get("long_break").and_then(|x| x.as_bool()).unwrap_or(false),
            cue: r.get("cue").and_then(|x| x.as_str()).map(|s| s.to_string()),
            vix: r.get("vix").and_then(|x| x.as_f64()).unwrap_or(f64::NAN),
        }
    }
}

/// The conditions of a gap draw (`regime`, `strength`, `event`, `long_break`, `cue`; Python defaults calm,
/// mid, False, False, None).
#[derive(Clone, Debug, PartialEq)]
pub struct GapCond {
    pub regime: String,
    pub strength: String,
    pub event: bool,
    pub long_break: bool,
    pub cue: Option<String>,
}

impl Default for GapCond {
    fn default() -> Self {
        GapCond { regime: "calm".into(), strength: "mid".into(), event: false, long_break: false, cue: None }
    }
}

/// Gap odds for a direction (`GapModel.probabilities`); mean and sd are absent when no gaps were found.
#[derive(Clone, Debug, PartialEq)]
pub struct GapOdds {
    pub favourable: f64,
    pub adverse: f64,
    pub flat: f64,
    pub mean: Option<f64>,
    pub sd: Option<f64>,
    pub n: i64,
    pub basis: String,
}

impl GapOdds {
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("favourable".into(), fnum(self.favourable));
        m.insert("adverse".into(), fnum(self.adverse));
        m.insert("flat".into(), fnum(self.flat));
        if let Some(x) = self.mean {
            m.insert("mean".into(), fnum(x));
        }
        if let Some(x) = self.sd {
            m.insert("sd".into(), fnum(x));
        }
        m.insert("n".into(), json!(self.n));
        m.insert("basis".into(), json!(self.basis));
        Value::Object(m)
    }
}

/// Overnight gaps (log open over previous close) with their conditions.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GapModel {
    pub min_count: usize,
    /// draw from the last `recent` nights only (None: all)
    pub recent: Option<usize>,
    /// condition on event nights / the global cue
    pub use_event: bool,
    pub use_cue: bool,
    pub records: Vec<GapRecord>,
}

impl Default for GapModel {
    fn default() -> Self {
        GapModel::new(15, None, true, true)
    }
}

type Keep<'a> = Box<dyn Fn(&GapRecord, bool) -> bool + 'a>;

impl GapModel {
    pub fn new(min_count: usize, recent: Option<usize>, use_event: bool, use_cue: bool) -> GapModel {
        GapModel { min_count, recent, use_event, use_cue, records: vec![] }
    }

    /// Fit on daily bars; `cues` (by day, optional) adds the cue lean at each close; the closing VIX is kept so
    /// gaps can be rescaled to today's VIX.
    pub fn fit(mut self, bars: &[Bar], regimes: Option<&dyn RegimeLookup>, events: &[Event], cues: Option<&HashMap<String, Cue>>) -> GapModel {
        let days: Vec<NaiveDate> = bars.iter().map(|b| day_of(&b.day)).collect();
        let important = gap_exposed_opens(events, &days);
        self.records = Vec::with_capacity(bars.len().saturating_sub(1));
        let mut prev_us: Option<f64> = None;
        for i in 1..bars.len() {
            let (prev, cur) = (&bars[i - 1], &bars[i]);
            let (d_prev, d_cur) = (days[i - 1], days[i]);
            let cue = cues.and_then(|c| c.get(&prev.day));
            let us = cue.and_then(|c| c.us_close);
            let us_truthy = us.filter(|u| *u != 0.0);
            let us_change = match (us_truthy, prev_us.filter(|p| *p != 0.0)) {
                (Some(u), Some(p)) => Some((u / p).ln()),
                _ => None,
            };
            prev_us = if us_truthy.is_some() { us } else { prev_us };
            let vix = prev.vix_close.filter(|v| *v != 0.0).unwrap_or(f64::NAN);
            self.records.push(GapRecord {
                day: None,
                gap: (cur.open / prev.close).ln(),
                intraday: (cur.close / cur.open).ln(),
                regime: regime_or_calm(regimes, &prev.day).to_string(),
                strength: strength_bin(bar_strength(prev)).to_string(),
                event: important.contains(&d_cur),
                long_break: (d_cur - d_prev).num_days() > 1,
                cue: cue.and_then(|c| cue_lean(c.gift_nifty, prev.close, us_change, 0.001)).map(|s| s.to_string()),
                vix,
            });
        }
        self
    }

    pub fn n(&self) -> usize {
        self.records.len()
    }

    /// Gaps for the closest bucket with at least `min_count` records, widened by the track record's calibration
    /// unless `calibrate` is false.
    pub fn conditional(&self, cond: &GapCond, calibrate: bool) -> (Vec<f64>, String) {
        let (idx, label) = self.conditional_indices(cond, false);
        let gaps: Vec<f64> = idx.iter().map(|&i| self.records[i].gap).collect();
        calibrated(gaps, label, calibrate)
    }

    /// Records of the closest bucket with at least `min_count` of them. With `regime_first` the regime is the
    /// last condition to be relaxed (the overnight decision); otherwise the close strength is. A condition the
    /// model does not use (use_event, use_cue) is ignored (and the records come back with event False).
    pub fn conditional_records(&self, cond: &GapCond, regime_first: bool) -> (Vec<GapRecord>, String) {
        let (idx, label) = self.conditional_indices(cond, regime_first);
        let recs = idx
            .iter()
            .map(|&i| {
                let mut r = self.records[i].clone();
                if !self.use_event {
                    r.event = false;
                }
                r
            })
            .collect();
        (recs, label)
    }

    /// `conditional_records` as indices into `records`.
    pub fn conditional_indices(&self, cond: &GapCond, regime_first: bool) -> (Vec<usize>, String) {
        let event = if self.use_event { cond.event } else { false };
        let cue: Option<&str> = if self.use_cue { cond.cue.as_deref() } else { None };
        let use_event = self.use_event;
        let ev = move |r: &GapRecord| (use_event && r.event) == event;
        let (regime, strength, long_break) = (cond.regime.as_str(), cond.strength.as_str(), cond.long_break);
        let mut layers: Vec<(&str, Keep)> = vec![];
        if let Some(cue) = cue {
            layers.push((
                "regime, cue, event, break",
                Box::new(move |r, _| r.regime == regime && r.cue.as_deref() == Some(cue) && ev(r) && r.long_break == long_break),
            ));
            layers.push((
                "cue, event, break",
                Box::new(move |r, _| r.cue.as_deref() == Some(cue) && ev(r) && r.long_break == long_break),
            ));
        }
        if regime_first {
            layers.push((
                "regime, close strength, event, break",
                Box::new(move |r, _| r.regime == regime && r.strength == strength && ev(r) && r.long_break == long_break),
            ));
            layers.push(("regime, event, break", Box::new(move |r, _| r.regime == regime && ev(r) && r.long_break == long_break)));
            layers.push(("regime, break", Box::new(move |r, _| r.regime == regime && r.long_break == long_break)));
            layers.push(("regime", Box::new(move |r, _| r.regime == regime)));
        }
        layers.push((
            "regime, close strength, event, break",
            Box::new(move |r, _| r.regime == regime && r.strength == strength && ev(r) && r.long_break == long_break),
        ));
        layers.push((
            "close strength, event, break",
            Box::new(move |r, _| r.strength == strength && ev(r) && r.long_break == long_break),
        ));
        layers.push(("close strength, break", Box::new(move |r, _| r.strength == strength && r.long_break == long_break)));
        layers.push(("close strength", Box::new(move |r, _| r.strength == strength)));
        layers.push(("all", Box::new(|_, _| true)));
        let start = match self.recent {
            Some(k) if k > 0 => self.records.len().saturating_sub(k),
            _ => 0,
        };
        for (label, keep) in layers {
            let recs: Vec<usize> = (start..self.records.len()).filter(|&i| keep(&self.records[i], false)).collect();
            if recs.len() >= self.min_count || label == "all" {
                return (recs, label.to_string());
            }
        }
        (vec![], "none".into())
    }

    /// Conditioned gaps, each rescaled by today's VIX over the VIX at its own close when both are known, then
    /// widened by the track record's calibration unless `calibrate` is false.
    pub fn scaled_sample(&self, vix_now: Option<f64>, calibrate: bool, cond: &GapCond, regime_first: bool) -> (Vec<f64>, String) {
        let (idx, mut label) = self.conditional_indices(cond, regime_first);
        let mut gaps: Vec<f64> = idx.iter().map(|&i| self.records[i].gap).collect();
        if let Some(v_now) = vix_now {
            if finite(v_now) && v_now > 0.0 && !idx.is_empty() {
                let ok: Vec<bool> = idx.iter().map(|&i| self.records[i].vix.is_finite() && self.records[i].vix > 0.0).collect();
                let share = ok.iter().filter(|b| **b).count() as f64 / ok.len() as f64;
                if share >= 0.8 {
                    for (k, &i) in idx.iter().enumerate() {
                        if ok[k] {
                            gaps[k] = gaps[k] * v_now / self.records[i].vix;
                        }
                    }
                    label += ", scaled to today's VIX";
                }
            }
        }
        calibrated(gaps, label, calibrate)
    }

    pub fn probabilities(&self, direction: i64, threshold: f64, cond: &GapCond) -> GapOdds {
        let (gaps, basis) = self.conditional(cond, true);
        if gaps.is_empty() {
            return GapOdds { favourable: f64::NAN, adverse: f64::NAN, flat: f64::NAN, mean: None, sd: None, n: 0, basis };
        }
        let d = if direction != 0 { direction as f64 } else { 1.0 };
        let signed: Vec<f64> = gaps.iter().map(|g| g * d).collect();
        let n = signed.len() as f64;
        let fav = signed.iter().filter(|s| **s >= threshold).count() as f64 / n;
        let adv = signed.iter().filter(|s| **s <= -threshold).count() as f64 / n;
        GapOdds {
            favourable: fav,
            adverse: adv,
            flat: 1.0 - fav - adv,
            mean: Some(np_mean(&signed)),
            sd: Some(np_std(&gaps, 0)),
            n: gaps.len() as i64,
            basis,
        }
    }

    pub fn intraday_moves(&self) -> Vec<f64> {
        self.records.iter().map(|r| r.intraday).collect()
    }

    pub fn all_gaps(&self, calibrate: bool) -> Vec<f64> {
        calibrated(self.records.iter().map(|r| r.gap).collect(), String::new(), calibrate).0
    }
}

fn calibrated(gaps: Vec<f64>, label: String, calibrate: bool) -> (Vec<f64>, String) {
    let s = if calibrate { scale("gap") } else { 1.0 };
    if s != 1.0 && !gaps.is_empty() {
        return (widen(&gaps, s), format!("{label}, range ×{} from the track record", fmt_f(s, 2, false, false)));
    }
    (gaps, label)
}

/// Nifty's index open is only a real auction price from the pre-open session NSE started in late 2010.
pub const GAP_HISTORY_START: &str = "2011-01-01";

struct TrainedGap {
    recent: Option<usize>,
    use_event: bool,
    use_cue: bool,
    records: Vec<GapRecord>,
    records_last_day: String,
}

static TRAINED_GAP: Lazy<Option<TrainedGap>> = Lazy::new(|| {
    let raw = dcore::trained::load_model_json("gap")?;
    if !dcore::pyjson::truthy(&raw) {
        return None;
    }
    let used = raw.get("conditions_used").cloned().unwrap_or(Value::Null);
    let truthy = |k: &str| used.get(k).map(dcore::pyjson::truthy).unwrap_or(false);
    let recent = raw.get("recent_nights").and_then(|x| x.as_i64()).filter(|k| *k > 0).map(|k| k as usize);
    Some(TrainedGap {
        recent,
        use_event: truthy("event"),
        use_cue: truthy("cue"),
        records: raw["records"].as_array().map(|a| a.iter().map(GapRecord::from_json).collect()).unwrap_or_default(),
        records_last_day: raw.get("records_last_day").and_then(|x| x.as_str()).unwrap_or("").to_string(),
    })
});

/// The gap records trained on the real Nifty history (optionselling/trained/gap.json), plus the nights after its
/// last day taken from `bars`; None when there is no trained file or `bars` is not real history.
pub fn trained_gap_model(
    bars: &[Bar],
    min_count: usize,
    regimes: Option<&dyn RegimeLookup>,
    events: &[Event],
    cues: Option<&HashMap<String, Cue>>,
) -> Option<GapModel> {
    if !is_real_history(bars) {
        return None;
    }
    let raw = TRAINED_GAP.as_ref()?;
    let mut model = GapModel::new(min_count, raw.recent, raw.use_event, raw.use_cue);
    // Only the nights `bars` has reached: a history cut at an earlier day must not see the gaps after it.
    let last = quant::util::day10(&bars[bars.len() - 1].day);
    model.records = raw
        .records
        .iter()
        .filter(|r| quant::util::day10(r.day.as_deref().unwrap_or("")) <= last)
        .cloned()
        .collect();
    let newer: Vec<Bar> = bars.iter().filter(|b| b.day.as_str() >= raw.records_last_day.as_str()).cloned().collect();
    if newer.len() >= 2 {
        let extra = GapModel::new(min_count, None, true, true).fit(&newer, regimes, events, cues);
        model.records.extend(extra.records);
    }
    Some(model)
}

/// The trained gap model on the real history, otherwise a fit on `bars` (from 2011 for real history).
pub fn gap_model_for(
    bars: &[Bar],
    regimes: Option<&dyn RegimeLookup>,
    events: &[Event],
    cues: Option<&HashMap<String, Cue>>,
    min_count: usize,
) -> GapModel {
    if let Some(m) = trained_gap_model(bars, min_count, regimes, events, cues) {
        return m;
    }
    if is_real_history(bars) {
        let cut: Vec<Bar> = bars.iter().filter(|b| b.day.as_str() >= GAP_HISTORY_START).cloned().collect();
        if !cut.is_empty() {
            return GapModel::new(min_count, None, true, true).fit(&cut, regimes, events, cues);
        }
    }
    GapModel::new(min_count, None, true, true).fit(bars, regimes, events, cues)
}

type GapKey = (usize, String, String, u64);
static GAP_CACHE: Lazy<Mutex<HashMap<GapKey, Arc<GapModel>>>> = Lazy::new(|| Mutex::new(HashMap::new()));

/// Gap model for a history, reused while the same history is passed again (Python keys by the list's identity;
/// here by its length, first and last day and a fingerprint of every bar's prices; the regimes are used only
/// when the model is first built, as in Python).
pub fn gap_model_cached(bars: &[Bar], regimes: Option<&dyn RegimeLookup>) -> Arc<GapModel> {
    let key: GapKey = match (bars.first(), bars.last()) {
        (Some(a), Some(b)) => (bars.len(), a.day.clone(), b.day.clone(), quant::util::bars_fingerprint(bars)),
        _ => (0, String::new(), String::new(), 0),
    };
    if let Some(m) = GAP_CACHE.lock().get(&key) {
        return m.clone();
    }
    let model = Arc::new(gap_model_for(bars, regimes, &[], None, 15));
    let mut cache = GAP_CACHE.lock();
    if cache.len() > 16 {
        cache.clear();
    }
    cache.insert(key, model.clone());
    model
}

// ------------------------------------------------------------------------------------------------
// The decision
// ------------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct CarryRules {
    /// 1 = BTST; 2 to 5 = swing trade
    pub max_sessions: i64,
    /// close strength for a bullish read (1 - this for bearish)
    pub direction_min_strength: f64,
    pub allow_event: bool,
    /// keep the last days before expiry clear
    pub min_days_after_hold: f64,
    /// decay over the hold against the expected favourable move value
    pub max_decay_share: f64,
    pub min_ev_points: f64,
    pub vix_high: f64,
    pub high_vix_size_factor: f64,
    /// favourable / adverse boundary for the next-morning plan
    pub gap_threshold_pct: f64,
    pub flat_wait_minutes: i64,
    pub premium_sl_pct: f64,
    pub target_r: f64,
    pub styles: Vec<String>,
    pub default_units: i64,
    pub paths: usize,
    pub seed: i64,
}

impl Default for CarryRules {
    fn default() -> Self {
        CarryRules {
            max_sessions: 1,
            direction_min_strength: 0.65,
            allow_event: false,
            min_days_after_hold: 2.0,
            max_decay_share: 0.5,
            min_ev_points: 0.0,
            vix_high: 18.0,
            high_vix_size_factor: 0.5,
            gap_threshold_pct: 0.25,
            flat_wait_minutes: 20,
            premium_sl_pct: 0.35,
            target_r: 1.0,
            styles: vec!["itm".into(), "atm".into()],
            default_units: 1,
            paths: 1500,
            seed: 7,
        }
    }
}

impl CarryRules {
    pub fn holding(&self) -> &'static str {
        if self.max_sessions <= 1 {
            "btst"
        } else {
            "swing"
        }
    }
}

/// Expected value per option of holding one night, two nights or until the target.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CarryEv {
    pub one_night: f64,
    pub two_nights: f64,
    pub until_target: f64,
}

impl CarryEv {
    pub fn get(&self, key: &str) -> f64 {
        match key {
            "one_night" => self.one_night,
            "two_nights" => self.two_nights,
            _ => self.until_target,
        }
    }
    pub fn to_json(&self) -> Value {
        json!({"one_night": fnum(self.one_night), "two_nights": fnum(self.two_nights), "until_target": fnum(self.until_target)})
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CarryCandidate {
    pub style: String,
    pub expiry: NaiveDate,
    pub strike: f64,
    pub premium: f64,
    pub iv: f64,
    pub cost_points: f64,
    pub decay: f64,
    pub decay_share: f64,
    pub ev: CarryEv,
    pub delta: f64,
}

impl CarryCandidate {
    pub fn to_json(&self) -> Value {
        json!({"style": self.style, "expiry": date_iso(self.expiry), "strike": fnum(self.strike), "premium": fnum(self.premium),
               "iv": fnum(self.iv), "cost_points": fnum(self.cost_points), "decay": fnum(self.decay),
               "decay_share": fnum(self.decay_share), "ev": self.ev.to_json(), "delta": fnum(self.delta)})
    }
}

/// One line of the next-morning plan.
#[derive(Clone, Debug, PartialEq)]
pub struct PlanStep {
    pub gap: String,
    pub chance: f64,
    pub action: String,
}

impl PlanStep {
    pub fn to_json(&self) -> Value {
        json!({"gap": self.gap, "chance": fnum(self.chance), "action": self.action})
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CarryDecision {
    pub carry: bool,
    pub holding: String,
    pub direction: i64,
    pub kind: Option<&'static str>,
    pub strike: Option<f64>,
    pub expiry: Option<NaiveDate>,
    pub units: i64,
    pub premium: Option<f64>,
    pub sl_gd: Option<f64>,
    pub target_gd: Option<f64>,
    /// empty (`{}`) when not worked out
    pub ev: Option<CarryEv>,
    pub gap_odds: Option<GapOdds>,
    pub morning_plan: Vec<PlanStep>,
    pub size_factor: f64,
    pub build: Option<StrategyBuild>,
    pub buyer_rules: Option<BuyerExitRules>,
    pub candidates: Vec<CarryCandidate>,
    pub reasons: Vec<String>,
}

impl CarryDecision {
    fn skip(rules: &CarryRules, reasons: Vec<String>) -> CarryDecision {
        CarryDecision {
            carry: false,
            holding: rules.holding().to_string(),
            direction: 0,
            kind: None,
            strike: None,
            expiry: None,
            units: 0,
            premium: None,
            sl_gd: None,
            target_gd: None,
            ev: None,
            gap_odds: None,
            morning_plan: vec![],
            size_factor: 1.0,
            build: None,
            buyer_rules: None,
            candidates: vec![],
            reasons,
        }
    }

    /// Every field but the build and the rules, the expiry as ISO text.
    pub fn summary(&self) -> Value {
        let mut m = Map::new();
        m.insert("carry".into(), json!(self.carry));
        m.insert("holding".into(), json!(self.holding));
        m.insert("direction".into(), json!(self.direction));
        m.insert("kind".into(), json!(self.kind));
        m.insert("strike".into(), onum(self.strike));
        m.insert("expiry".into(), self.expiry.map(|d| json!(date_iso(d))).unwrap_or(Value::Null));
        m.insert("units".into(), json!(self.units));
        m.insert("premium".into(), onum(self.premium));
        m.insert("sl_gd".into(), onum(self.sl_gd));
        m.insert("target_gd".into(), onum(self.target_gd));
        m.insert("ev".into(), self.ev.map(|e| e.to_json()).unwrap_or_else(|| json!({})));
        m.insert("gap_odds".into(), self.gap_odds.as_ref().map(|g| g.to_json()).unwrap_or_else(|| json!({})));
        m.insert("morning_plan".into(), Value::Array(self.morning_plan.iter().map(|p| p.to_json()).collect()));
        m.insert("size_factor".into(), fnum(self.size_factor));
        m.insert("candidates".into(), Value::Array(self.candidates.iter().map(|c| c.to_json()).collect()));
        m.insert("reasons".into(), json!(self.reasons));
        Value::Object(m)
    }
}

/// Expected value per option (price points, after theta and costs) of holding one night, two nights, or until
/// the target within `sessions` sessions, from bootstrapped gaps and intraday moves.
#[allow(clippy::too_many_arguments)]
pub fn carry_ev(
    kind: Kind,
    strike: f64,
    spot: f64,
    ratio: f64,
    tau: f64,
    iv: f64,
    rate: f64,
    premium: f64,
    cost_points: f64,
    first_gaps: &[f64],
    later_gaps: &[f64],
    intraday: &[f64],
    first_night_days: f64,
    sessions: i64,
    sl_pct: f64,
    target_r: f64,
    paths: usize,
    seed: i64,
) -> CarryEv {
    let need = premium + cost_points;
    let value = |s: f64, t: f64| black_76_value(s * ratio, strike, py_max(t, 0.0), iv, rate, kind);
    let t1 = tau - first_night_days / 365.0;
    let ones: Vec<f64> = first_gaps.iter().map(|g| value(spot * g.exp(), t1)).collect();
    let one = np_mean(&ones) - need;
    let mut rng = PyRandom::new(seed);
    let target_value = premium * (1.0 + sl_pct * target_r);
    let sl_value = premium * (1.0 - sl_pct);
    let mut two_vals = Vec::with_capacity(paths);
    let mut target_vals = Vec::with_capacity(paths);
    let night = 18.0 / 24.0 / 365.0;
    let day = 6.25 / 24.0 / 365.0;
    for _ in 0..paths {
        let mut s = spot * first_gaps[rng.choice_index(first_gaps.len())].exp();
        let mut t = t1;
        // two nights: first open, through the session, second open
        let a = intraday[rng.choice_index(intraday.len())].exp();
        let b = later_gaps[rng.choice_index(later_gaps.len())].exp();
        let s2 = s * a * b;
        two_vals.push(value(s2, t - 1.0 / 365.0));
        // until the target: check at each open and each close
        let mut out = f64::NAN;
        for k in 0..sessions {
            if k > 0 {
                s *= later_gaps[rng.choice_index(later_gaps.len())].exp();
                t -= night;
            }
            let v = value(s, t);
            if v >= target_value || v <= sl_value {
                out = v;
                break;
            }
            s *= intraday[rng.choice_index(intraday.len())].exp();
            t -= day;
            let v = value(s, t);
            if v >= target_value || v <= sl_value || k == sessions - 1 {
                out = v;
                break;
            }
        }
        target_vals.push(out);
    }
    CarryEv { one_night: one, two_nights: np_mean(&two_vals) - need, until_target: np_mean(&target_vals) - need }
}

/// The step 21 move signal (`{"signal": "up" | "down" | ..., "p_up", "p_down"}`).
#[derive(Clone, Debug, PartialEq)]
pub struct MoveSignal {
    pub signal: String,
    pub p_up: f64,
    pub p_down: f64,
}

impl MoveSignal {
    pub fn from_json(v: &Value) -> MoveSignal {
        MoveSignal {
            signal: v.get("signal").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            p_up: v.get("p_up").and_then(|x| x.as_f64()).unwrap_or(f64::NAN),
            p_down: v.get("p_down").and_then(|x| x.as_f64()).unwrap_or(f64::NAN),
        }
    }
}

/// Keyword arguments of `carry_decision` (Python defaults: none of them given).
#[derive(Clone, Copy, Default)]
pub struct CarryInputs<'a> {
    pub signal: Option<&'a MoveSignal>,
    pub gap_model: Option<&'a GapModel>,
    pub regimes: Option<&'a dyn RegimeLookup>,
    pub events: &'a [Event],
    pub holidays: Option<&'a Holidays>,
    pub risk: Option<&'a RiskBook>,
    pub costs: Option<&'a CostModel>,
}

/// Carry or skip near the close, with strike, expiry, quantity, SL, target and next-morning plan.
pub fn carry_decision(
    priced: &PricedChain,
    bars: &[Bar],
    today: &Bar,
    now: Dt,
    cfg: &Settings,
    rules: &CarryRules,
    inp: &CarryInputs,
) -> CarryDecision {
    let empty_holidays = Holidays::new();
    let holidays = inp.holidays.unwrap_or(&empty_holidays);
    let costs = inp.costs.copied().unwrap_or_else(|| CostModel::from_settings(cfg));
    let mut reasons: Vec<String> = vec![];
    let spot = priced.frame.spot;
    let strength = bar_strength(today);
    let skip = |reasons: Vec<String>| CarryDecision::skip(rules, reasons);

    // Direction: the step 21 signal when clear, otherwise the close and the trend.
    let direction: i64;
    if let Some(sig) = inp.signal.filter(|s| s.signal == "up" || s.signal == "down") {
        direction = if sig.signal == "up" { 1 } else { -1 };
        reasons.push(format!(
            "move signal {} (P up {}, P down {})",
            sig.signal,
            fmt_f(sig.p_up, 2, false, false),
            fmt_f(sig.p_down, 2, false, false)
        ));
    } else {
        let trend = if bars.len() >= 5 { (spot / bars[bars.len() - 5].close).ln() } else { 0.0 };
        if strength >= rules.direction_min_strength && trend >= 0.0 {
            direction = 1;
        } else if strength <= 1.0 - rules.direction_min_strength && trend <= 0.0 {
            direction = -1;
        } else {
            return skip(vec![format!(
                "no clear direction: close strength {}, 5-day trend {}%",
                fmt_f(strength, 2, false, false),
                fmt_f(trend * 100.0, 2, true, false)
            )]);
        }
        reasons.push(format!(
            "close strength {} with a 5-day trend of {}%",
            fmt_f(strength, 2, false, false),
            fmt_f(trend * 100.0, 2, true, false)
        ));
    }
    let with_dir = |mut d: CarryDecision| {
        d.direction = direction;
        d
    };

    // Event and calendar rules.
    let today_d = now.date_naive();
    let nxt = next_operating_day(today_d, holidays);
    let mut last_day = nxt;
    for _ in 0..(rules.max_sessions - 1).max(0) {
        last_day = next_operating_day(last_day, holidays);
    }
    // Events from now to the close of the last session held, by their time.
    let window_end = session_bounds(last_day, cfg).1;
    let ahead: Vec<Event> = inp
        .events
        .iter()
        .filter(|e| {
            let at = event_at(e, cfg);
            e.importance >= 3 && now < at && at <= window_end
        })
        .cloned()
        .collect();
    if !ahead.is_empty() && !rules.allow_event {
        let mut r = reasons.clone();
        r.push(format!("scheduled event ahead: {} on {}", ahead[0].title, date_iso(ahead[0].day)));
        return with_dir(skip(r));
    }
    let gap_days = (nxt - today_d).num_days();
    let long_break = gap_days > 1;
    if long_break {
        reasons.push(format!(
            "{} non-operating day(s) ahead: theta is counted in calendar days and the gap is drawn from long-break history",
            gap_days - 1
        ));
    }

    let fitted;
    let gm: &GapModel = match inp.gap_model {
        Some(g) => g,
        None => {
            fitted = gap_model_for(bars, inp.regimes, inp.events, None, 15);
            &fitted
        }
    };
    if gm.n() < 20 {
        let mut r = reasons.clone();
        r.push("not enough history for the gap model".into());
        return with_dir(skip(r));
    }
    let regime = if bars.is_empty() { "calm" } else { regime_or_calm(inp.regimes, &bars[bars.len() - 1].day) };
    let cond = GapCond {
        regime: regime.to_string(),
        strength: strength_bin(strength).to_string(),
        event: gap_exposed_opens(&ahead, &[today_d, nxt]).contains(&nxt),
        long_break,
        cue: None,
    };
    let (first_gaps, basis) = gm.conditional(&cond, true);
    let threshold = rules.gap_threshold_pct / 100.0;
    let odds = gm.probabilities(direction, threshold, &cond);
    reasons.push(format!(
        "gap odds from {} nights ({}): favourable {}%, adverse {}%, flat {}%",
        odds.n,
        basis,
        fmt_f(odds.favourable * 100.0, 0, false, false),
        fmt_f(odds.adverse * 100.0, 0, false, false),
        fmt_f(odds.flat * 100.0, 0, false, false)
    ));

    let open_next = session_bounds(nxt, cfg).0;
    let first_night_days = py_max(total_seconds(open_next - now) / 86400.0, 0.0);
    let hold_days = first_night_days + (rules.max_sessions - 1) as f64;
    let kind = if direction > 0 { Kind::Upper } else { Kind::Lower };
    let mult = cfg.unit_multiple as f64;
    let abs_gaps: Vec<f64> = first_gaps.iter().map(|g| g.abs()).collect();
    let exp_gap = np_mean(&abs_gaps) * spot;
    let all_gaps = gm.all_gaps(true);
    let intraday = gm.intraday_moves();
    let mut candidates: Vec<CarryCandidate> = vec![];
    for expiry in priced.expiries().into_iter().filter(|h| priced.taus[h] > 0.0) {
        let days_left = priced.taus[&expiry] * 365.0;
        if days_left < hold_days + rules.min_days_after_hold {
            continue;
        }
        let ratio = priced.futures[&expiry] / spot;
        for style in &rules.styles {
            let aim = strike_style(style).unwrap_or_else(|| panic!("'{style}'"));
            let Some(row) = priced.nearest_delta(expiry, kind, direction as f64 * aim) else { continue };
            let Some(sens) = row.sens else { continue };
            let premium = if finite(row.row.ask) && row.row.ask > 0.0 { row.row.ask } else { row.market_value };
            if let Some(risk) = inp.risk {
                if premium * mult > risk.limits.max_premium_per_trade {
                    continue; // a single unit would already break the per-trade premium maximum
                }
            }
            let iv = if finite(row.iv) { row.iv } else { row.curve_iv };
            let cost_points = 2.0 * costs.order_cost(premium, mult) / mult + 2.0 * costs.slippage_points;
            let decay = holding_decay_cost(kind, row.strike(), priced.futures[&expiry], priced.taus[&expiry], iv, priced.rate, hold_days, 365.0);
            let move_value = sens.delta.abs() * exp_gap;
            let share = if move_value > 0.0 { decay / move_value } else { f64::INFINITY };
            let ev = carry_ev(
                kind,
                row.strike(),
                spot,
                ratio,
                priced.taus[&expiry],
                iv,
                priced.rate,
                premium,
                cost_points,
                &first_gaps,
                &all_gaps,
                &intraday,
                first_night_days,
                rules.max_sessions,
                rules.premium_sl_pct,
                rules.target_r,
                rules.paths,
                rules.seed,
            );
            candidates.push(CarryCandidate {
                style: style.clone(),
                expiry,
                strike: row.strike(),
                premium,
                iv,
                cost_points,
                decay,
                decay_share: share,
                ev,
                delta: sens.delta,
            });
        }
    }
    if candidates.is_empty() {
        let mut why = "no expiry leaves enough days after the hold".to_string();
        if inp.risk.is_some() {
            why += ", or every candidate's premium is above the per-trade maximum";
        }
        let mut r = reasons.clone();
        r.push(why);
        return with_dir(skip(r));
    }
    let usable: Vec<&CarryCandidate> = candidates.iter().filter(|c| c.decay_share <= rules.max_decay_share).collect();
    if usable.is_empty() {
        let mut r = reasons.clone();
        r.push("theta over the hold is too large against the expected move".into());
        let mut d = with_dir(skip(r));
        d.candidates = candidates;
        return d;
    }
    let key = if rules.max_sessions <= 1 { "one_night" } else { "until_target" };
    let mut best = usable[0];
    for c in &usable[1..] {
        if c.ev.get(key) > best.ev.get(key) {
            best = c;
        }
    }
    let best = best.clone();
    if best.ev.get(key) <= rules.min_ev_points {
        let mut r = reasons.clone();
        r.push(format!("expected value after theta and costs is {} points per option", fmt_f(best.ev.get(key), 1, false, true)));
        let mut d = with_dir(skip(r));
        d.candidates = candidates;
        d.ev = Some(best.ev);
        d.gap_odds = Some(odds);
        return d;
    }

    let comp = Leg::new(kind, best.strike, best.expiry, DIRECT, 1, best.premium, best.iv);
    let holding = rules.holding();
    let title_holding = if holding == "btst" { "Btst" } else { "Swing" };
    let one = StrategyBuild {
        key: "carry_trade".into(),
        title: format!("{} futures {}", title_holding, if direction > 0 { "upper" } else { "lower" }),
        legs: vec![comp.clone()],
        multiple: cfg.unit_multiple,
        exit: ExitRules::new(rules.premium_sl_pct, rules.premium_sl_pct * rules.target_r, 15),
        defined_risk: true,
        spot_at_build: spot,
        futures_at_build: priced.futures[&best.expiry],
        built_at: Some(now),
    };
    let vix = priced.frame.vix;
    let size_factor = if finite(vix) && vix >= rules.vix_high { rules.high_vix_size_factor } else { 1.0 };
    if size_factor < 1.0 {
        reasons.push(format!(
            "VIX {} is high: premiums are expensive, size cut to {}",
            fmt_f(vix, 1, false, false),
            fmt_pct(size_factor, 0)
        ));
    }
    let units = match inp.risk {
        Some(risk) => {
            let unit_premium = best.premium * mult;
            let lim = &risk.limits;
            let a = risk.max_units(&one, holding, rules.premium_sl_pct);
            let b = py_floordiv(lim.max_premium_per_trade, unit_premium) as i64;
            let c = py_floordiv(py_max(lim.max_premium_per_day - risk.premium_used(&now, false), 0.0), unit_premium) as i64;
            let d = py_floordiv(py_max(lim.max_premium_per_week - risk.premium_used(&now, true), 0.0), unit_premium) as i64;
            a.min(b).min(c).min(d)
        }
        None => rules.default_units,
    };
    let units = (units as f64 * size_factor).trunc() as i64;
    if units < 1 {
        let mut r = reasons.clone();
        r.push("size rounds to zero under the risk cap (a gap can cost the full premium)".into());
        let mut d = with_dir(skip(r));
        d.candidates = candidates;
        d.ev = Some(best.ev);
        d.gap_odds = Some(odds);
        return d;
    }
    let b = StrategyBuild { legs: vec![Leg { units, ..comp }], ..one };
    let paid = best.premium * units as f64 * mult;
    let risk_r = rules.premium_sl_pct * paid;
    let pct = fmt_f(rules.gap_threshold_pct, 2, false, false);
    let plan = vec![
        PlanStep {
            gap: format!("favourable, {pct}% or more"),
            chance: odds.favourable,
            action: if units >= 2 {
                "book half at the open, move SL to cost and trail the rest".into()
            } else {
                "exit at the target if the open reaches it, otherwise move SL to cost and trail".into()
            },
        },
        PlanStep {
            gap: "flat".into(),
            chance: odds.flat,
            action: format!("hold {} minutes; exit if it has not moved in the expected direction", rules.flat_wait_minutes),
        },
        PlanStep {
            gap: format!("adverse, {pct}% or more"),
            chance: odds.adverse,
            action: "exit in the first 15 to 30 minutes; an SL that gapped through fills at the open".into(),
        },
    ];
    let buyer_rules = BuyerExitRules {
        premium_sl_pct: rules.premium_sl_pct,
        book_at_r: rules.target_r,
        gap_plan: if rules.max_sessions <= 1 { "exit_early".into() } else { "hold_for_target".into() },
        gap_exit_minutes: rules.flat_wait_minutes,
        time_stop_sessions: rules.max_sessions + 1,
        decay_vs_profit_fraction: 0.5,
        ..Default::default()
    };
    reasons.push(format!(
        "{} strike {} on {}: expected value {} points per option, theta {} points over the hold",
        best.style,
        fmt_f(best.strike, 0, false, true),
        date_iso(best.expiry),
        fmt_f(best.ev.get(key), 1, true, true),
        fmt_f(best.decay, 1, false, false)
    ));
    CarryDecision {
        carry: true,
        holding: holding.to_string(),
        direction,
        kind: Some(kind.value()),
        strike: Some(best.strike),
        expiry: Some(best.expiry),
        units,
        premium: Some(best.premium),
        sl_gd: Some(-risk_r),
        target_gd: Some(rules.target_r * risk_r),
        ev: Some(best.ev),
        gap_odds: Some(odds),
        morning_plan: plan,
        size_factor,
        build: Some(b),
        buyer_rules: Some(buyer_rules),
        candidates,
        reasons,
    }
}

// ------------------------------------------------------------------------------------------------
// Backtest builders (step 10 harness): the carry rule and the baseline it has to beat
// ------------------------------------------------------------------------------------------------

/// What a harness builder returns: a reason to skip, or a trade to place.
#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum BuilderOutcome {
    Skip(String),
    Trade { build: StrategyBuild, holding: String, buyer_rules: BuyerExitRules },
}

pub fn every_close_rules() -> BuyerExitRules {
    BuyerExitRules {
        gap_plan: "exit_early".into(),
        gap_exit_minutes: 20,
        time_stop_sessions: 2,
        decay_vs_profit_fraction: 0.5,
        ..Default::default()
    }
}

/// Harness builder that carries only when `carry_decision` says so (Python `carry_rule_builder`; its ctx
/// keys `_regimes`, `_gap`, `_gap_at` and `last_carry` live on this struct).
#[derive(Clone)]
pub struct CarryRuleBuilder {
    pub cfg: Settings,
    pub rules: CarryRules,
    pub warmup: usize,
    pub refit_every: i64,
    pub regimes: DayMap<&'static str>,
    pub gap: Option<GapModel>,
    pub gap_at: i64,
    pub last_carry: Option<CarryDecision>,
}

impl CarryRuleBuilder {
    /// Python defaults: rules CarryRules(paths=400), warmup 30, refit every 20 bars.
    pub fn new(cfg: &Settings, rules: Option<CarryRules>, warmup: usize, refit_every: i64) -> CarryRuleBuilder {
        CarryRuleBuilder {
            cfg: cfg.clone(),
            rules: rules.unwrap_or(CarryRules { paths: 400, ..Default::default() }),
            warmup,
            refit_every,
            regimes: DayMap::new(),
            gap: None,
            gap_at: -1_000_000,
            last_carry: None,
        }
    }

    /// One call of the builder: `signal` is what `signal_for(priced, ctx)` gave (None without it).
    #[allow(clippy::too_many_arguments)]
    pub fn call(
        &mut self,
        priced: &PricedChain,
        bars: &[Bar],
        today: &Bar,
        ts: Dt,
        events: &[Event],
        holidays: &Holidays,
        risk: Option<&RiskBook>,
        signal: Option<&MoveSignal>,
    ) -> BuilderOutcome {
        if bars.len() < self.warmup {
            return BuilderOutcome::Skip("warming up".into());
        }
        if self.gap_at + self.refit_every <= bars.len() as i64 {
            self.regimes = rule_regime_default(bars);
            self.gap = Some(gap_model_for(bars, Some(&self.regimes), events, None, 15));
            self.gap_at = bars.len() as i64;
        }
        let d = carry_decision(
            priced,
            bars,
            today,
            ts,
            &self.cfg,
            &self.rules,
            &CarryInputs {
                signal,
                gap_model: self.gap.as_ref(),
                regimes: Some(&self.regimes),
                events,
                holidays: Some(holidays),
                risk,
                costs: None,
            },
        );
        let out = if !d.carry {
            BuilderOutcome::Skip(d.reasons.last().cloned().unwrap_or_default())
        } else {
            BuilderOutcome::Trade {
                build: d.build.clone().expect("a carry decision has a build"),
                holding: d.holding.clone(),
                buyer_rules: d.buyer_rules.clone().expect("a carry decision has rules"),
            }
        };
        self.last_carry = Some(d);
        out
    }
}

/// Baseline: buy an ATM option at every close in the direction of the day's move (Python defaults: warmup 30,
/// holding "btst").
#[derive(Clone)]
pub struct EveryCloseBuilder {
    pub cfg: Settings,
    pub warmup: usize,
    pub holding: String,
}

impl EveryCloseBuilder {
    pub fn new(cfg: &Settings, warmup: usize, holding: &str) -> EveryCloseBuilder {
        EveryCloseBuilder { cfg: cfg.clone(), warmup, holding: holding.to_string() }
    }

    pub fn call(&self, priced: &PricedChain, bars: &[Bar], today: &Bar) -> Result<BuilderOutcome, String> {
        if bars.len() < self.warmup {
            return Ok(BuilderOutcome::Skip("warming up".into()));
        }
        let key = if today.close >= today.open { "long_call" } else { "long_put" };
        let template = with_holding(&BUYING_LIBRARY[key], &self.holding, None)?;
        let expiry = pick_expiry(priced, template.expiry_rule.as_ref());
        let b = build(&template, priced, expiry, 1, None, "touch", &self.cfg)?;
        Ok(BuilderOutcome::Trade { build: b, holding: self.holding.clone(), buyer_rules: every_close_rules() })
    }
}

/// Whether a holding is a carry holding (re-exported for the harness).
pub fn carry_holding(holding: &str) -> bool {
    is_carry(holding)
}
