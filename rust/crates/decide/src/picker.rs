//! Step 12: strategy picker (picker.py).
//!
//! Chooses which strategies fit the current situation. Rules first: the regime (step 8), the IV gap against
//! the volatility forecast (step 6) and the chain levels (step 4) map to ranked candidates; the evaluator
//! (step 11) can re-rank the candidates afterwards. "No trade" is always a candidate with its own score.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use chrono::NaiveDate;
use dcore::clock::{combine, date_iso, Dt};
use dcore::config::Settings;
use dcore::model::Event;
use dcore::num::{np_std, py_max, py_min, py_round, py_round_int};
use dcore::pyjson::fnum;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use quant::analyzer::density_levels;
use quant::pricing::{atm_iv, PricedChain};
use quant::regime::{regime_model_cached, regime_observations, top_regime, HiddenMarkovModel, REGIMES};
use quant::util::{fmt_f, py_min_iter, Bar};
use quant::volatility::{fit_cached, log_returns, realized, rule_regime_last, variance_risk_premium, Estimator, Forecaster};
use serde_json::{json, Map, Value};
use store::news::{news_features, NewsItem};
use strat::buyer::hours;
use strat::strategies::{build, pick_expiry, FULL_LIBRARY};

use crate::evaluator::{chars, evaluate_entry, Book, EvalInputs, EvaluatorSettings};

pub const NO_TRADE: &str = "no_trade";
pub const SIDES: [&str; 2] = ["selling", "buying"];

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PickerRules {
    /// trend measured over this many sessions ...
    pub trend_days: usize,
    /// ... has a direction when the move is this many standard moves
    pub trend_z: f64,
    /// ... and counts as a trend on its own (without a trending regime) from here
    pub strong_trend_z: f64,
    /// window for the daily standard move
    pub sd_days: usize,
    /// a session (or today so far) down this many daily moves
    pub sharp_fall_sd: f64,
    /// VIX up this many points over the last few sessions
    pub iv_spike_points: f64,
    pub spike_days: usize,
    /// IV gap within this is fair (0.01 = one point)
    pub iv_band: f64,
    pub event_hours: f64,
    pub min_event_importance: i64,
    pub forecaster: String,
}

impl Default for PickerRules {
    fn default() -> Self {
        PickerRules {
            trend_days: 5,
            trend_z: 1.0,
            strong_trend_z: 2.0,
            sd_days: 60,
            sharp_fall_sd: 2.0,
            iv_spike_points: 3.0,
            spike_days: 5,
            iv_band: 0.01,
            event_hours: 24.0,
            min_event_importance: 3,
            forecaster: "gjr_garch".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Situation {
    pub day: String,
    pub spot: f64,
    pub regime: String,
    pub regime_probability: f64,
    /// model | rules | given
    pub regime_source: &'static str,
    /// +1 up, -1 down, 0 none
    pub trend: i64,
    pub trend_z: f64,
    pub strong_trend: bool,
    pub iv: f64,
    pub forecast: f64,
    pub iv_gap: f64,
    /// rich | fair | cheap
    pub iv_verdict: String,
    pub call_wall: f64,
    pub put_wall: f64,
    pub inside_range: bool,
    pub event: Option<String>,
    pub sharp_fall: bool,
    pub iv_spiked: bool,
    pub notes: Vec<String>,
    /// latest major headline in the news window (step 15)
    pub headline: Option<String>,
}

impl Situation {
    pub fn sideways(&self) -> bool {
        self.regime == "calm" && !self.strong_trend
    }

    /// A trend worth acting on: a trending regime, or a strong move on its own.
    pub fn directional(&self) -> bool {
        self.trend != 0 && (self.regime == "trending" || self.strong_trend)
    }

    pub fn to_json(&self) -> Value {
        json!({"day": self.day, "spot": fnum(self.spot), "regime": self.regime,
               "regime_probability": fnum(self.regime_probability), "regime_source": self.regime_source,
               "trend": self.trend, "trend_z": fnum(self.trend_z), "strong_trend": self.strong_trend,
               "iv": fnum(self.iv), "forecast": fnum(self.forecast), "iv_gap": fnum(self.iv_gap),
               "iv_verdict": self.iv_verdict, "call_wall": fnum(self.call_wall), "put_wall": fnum(self.put_wall),
               "inside_range": self.inside_range, "event": self.event, "sharp_fall": self.sharp_fall,
               "iv_spiked": self.iv_spiked, "notes": self.notes, "headline": self.headline})
    }
}

/// What `rank_with_evaluator` found for one candidate.
#[derive(Clone, Debug, PartialEq)]
pub enum Evaluation {
    /// the build or the evaluation failed (Python's ValueError)
    Failed { reason: String },
    Done { take: bool, expected_value: f64, prob_profit: f64, tail_loss: f64, edge: f64, reasons: Vec<String> },
}

impl Evaluation {
    pub fn take(&self) -> bool {
        matches!(self, Evaluation::Done { take: true, .. })
    }

    pub fn to_json(&self) -> Value {
        match self {
            Evaluation::Failed { reason } => json!({"take": false, "reasons": [reason]}),
            Evaluation::Done { take, expected_value, prob_profit, tail_loss, edge, reasons } => {
                json!({"take": take, "expected_value": fnum(*expected_value), "prob_profit": fnum(*prob_profit),
                       "tail_loss": fnum(*tail_loss), "edge": fnum(*edge), "reasons": reasons})
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub key: String,
    pub title: String,
    pub side: &'static str,
    pub score: f64,
    pub reasons: Vec<String>,
    pub defined_risk: bool,
    pub evaluation: Option<Evaluation>,
}

impl Candidate {
    pub fn to_json(&self) -> Value {
        json!({"key": self.key, "title": self.title, "side": self.side, "score": fnum(self.score),
               "reasons": self.reasons, "defined_risk": self.defined_risk,
               "evaluation": self.evaluation.as_ref().map(Evaluation::to_json)})
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pick {
    pub side: &'static str,
    pub situation: Situation,
    pub candidates: Vec<Candidate>,
}

impl Pick {
    pub fn top(&self) -> &Candidate {
        &self.candidates[0]
    }

    pub fn to_dict(&self) -> Value {
        json!({"side": self.side, "situation": self.situation.to_json(),
               "candidates": self.candidates.iter().map(Candidate::to_json).collect::<Vec<_>>()})
    }
}

// --------------------------------------------------------------------------------------------
// Situation
// --------------------------------------------------------------------------------------------

/// A regime handed to the picker: a name (source "given") or a model call with its probability.
#[derive(Clone, Debug, PartialEq)]
pub enum GivenRegime {
    Name(String),
    Call { regime: String, probability: f64 },
}

pub fn regime_from(bars: &[Bar], regime: Option<&GivenRegime>, model: Option<&HiddenMarkovModel>) -> (String, f64, &'static str) {
    if let Some(r) = regime {
        return match r {
            GivenRegime::Name(n) => (n.clone(), f64::NAN, "given"),
            GivenRegime::Call { regime, probability } => (regime.clone(), *probability, "model"),
        };
    }
    if let Some(model) = model {
        let (_, x) = regime_observations(bars);
        if let Some(probs) = model.last_call(&x) {
            let top = top_regime(&probs);
            return (REGIMES[top].to_string(), probs[top], "model");
        }
    }
    if bars.len() >= 75 {
        if let Ok(hit) = regime_model_cached(bars, 0) {
            if let Some(probs) = hit.model.last_call(&hit.x) {
                let top = top_regime(&probs);
                return (REGIMES[top].to_string(), probs[top], "model");
            }
        }
    }
    let name = if bars.is_empty() { "calm" } else { rule_regime_last(bars).unwrap_or("calm") };
    (name.to_string(), f64::NAN, "rules")
}

pub fn sessions_to_expiry(priced: &PricedChain) -> i64 {
    match priced.nearest_expiry() {
        Some(h) => 1.max(py_round_int(priced.taus[&h] * 365.0 * 5.0 / 7.0)),
        None => 1,
    }
}

type FitKey = (String, u64, usize);
static FIT_CACHE: Lazy<Mutex<HashMap<FitKey, Option<Arc<Forecaster>>>>> = Lazy::new(|| Mutex::new(HashMap::new()));

fn bars_digest(bars: &[Bar]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for b in bars {
        b.day.hash(&mut h);
        for x in [b.open, b.high, b.low, b.close, b.vix_close.unwrap_or(f64::NAN)] {
            x.to_bits().hash(&mut h);
        }
        b.vix_close.is_some().hash(&mut h);
    }
    h.finish()
}

/// Python fits a fresh forecaster on every call; the fit depends on the bar values only, so the fitted
/// model is kept by a digest of every value and reused.
fn fitted(name: &str, bars: &[Bar]) -> Option<Arc<Forecaster>> {
    let key = (name.to_string(), bars_digest(bars), bars.len());
    if let Some(hit) = FIT_CACHE.lock().get(&key) {
        return hit.clone();
    }
    let out = Forecaster::by_name(name).and_then(|f| f.fit(bars)).ok().map(Arc::new);
    let mut cache = FIT_CACHE.lock();
    if cache.len() > 64 {
        cache.clear();
    }
    cache.insert(key, out.clone());
    out
}

fn forecast_of(bars: &[Bar], expiry_sessions: i64, name: &str) -> f64 {
    match fitted(name, bars) {
        Some(f) => f.forecast(expiry_sessions.max(1) as usize),
        None => {
            if bars.len() > 3 {
                realized(bars, 20usize.min((bars.len() as i64 - 1).max(2) as usize), Estimator::Close)
            } else {
                f64::NAN
            }
        }
    }
}

fn event_ahead(events: &[Event], now: &Dt, rules: &PickerRules, cfg: &Settings) -> Option<String> {
    for ev in events {
        if ev.importance < rules.min_event_importance {
            continue;
        }
        let at = combine(ev.day, ev.at.unwrap_or(cfg.market_open), cfg);
        if *now <= at && at <= *now + hours(rules.event_hours) {
            return Some(ev.title.clone());
        }
    }
    None
}

/// Optional inputs of `situation` / `pick` (Python's keyword arguments).
#[derive(Clone, Copy, Default)]
pub struct PickInputs<'a> {
    pub now: Option<Dt>,
    pub events: &'a [Event],
    pub regime: Option<&'a GivenRegime>,
    pub regime_model: Option<&'a HiddenMarkovModel>,
    pub forecast: Option<f64>,
    pub rules: Option<&'a PickerRules>,
    pub news: &'a [NewsItem],
}

/// Regime, trend, IV gap, chain levels, events and recent shocks, from completed sessions (`bars`) and the
/// current snapshot only.
pub fn situation(priced: &PricedChain, bars: &[Bar], cfg: &Settings, o: &PickInputs) -> Situation {
    let default_rules = PickerRules::default();
    let rules = o.rules.unwrap_or(&default_rules);
    let now = o.now.unwrap_or(priced.now);
    let expiry = priced.nearest_expiry();
    let spot = priced.frame.spot;
    let mut notes = vec![];
    let (regime_name, regime_p, source) = regime_from(bars, o.regime, o.regime_model);

    let closes: Vec<f64> = bars.iter().map(|b| b.close).collect();
    let rets = if bars.len() > 1 { log_returns(bars) } else { vec![] };
    let sd = if rets.len() >= 5 { np_std(&rets[rets.len().saturating_sub(rules.sd_days)..], 0) } else { f64::NAN };
    let mut trend_z = f64::NAN;
    if closes.len() > rules.trend_days && sd > 0.0 {
        let n = closes.len();
        trend_z = (closes[n - 1] / closes[n - 1 - rules.trend_days]).ln() / (sd * (rules.trend_days as f64).sqrt());
    }
    let sign = |x: f64| -> i64 {
        if x > 0.0 {
            1
        } else if x < 0.0 {
            -1
        } else {
            0
        }
    };
    let mut trend = if trend_z.is_finite() && trend_z.abs() >= rules.trend_z { sign(trend_z) } else { 0 };
    if regime_name == "trending" && trend == 0 && trend_z.is_finite() && trend_z != 0.0 {
        trend = sign(trend_z);
        notes.push("trend direction taken from a weaker move because the regime is trending".to_string());
    }

    let mut sharp_fall = false;
    if sd > 0.0 {
        if !rets.is_empty() && rets[rets.len() - 1] < -rules.sharp_fall_sd * sd {
            sharp_fall = true;
        }
        if let Some(&last) = closes.last() {
            if (spot / last).ln() < -rules.sharp_fall_sd * sd {
                sharp_fall = true;
            }
        }
    }

    let vixs: Vec<f64> = bars[bars.len().saturating_sub(rules.spike_days)..]
        .iter()
        .filter_map(|b| b.vix_close.filter(|&v| v != 0.0))
        .collect();
    let iv_spiked = !vixs.is_empty() && priced.frame.vix - py_min_iter(vixs.iter().copied()).unwrap_or(f64::NAN) >= rules.iv_spike_points;

    let iv = expiry.map(|h| atm_iv(priced, h)).unwrap_or(f64::NAN);
    let forecast = match o.forecast {
        Some(f) => f,
        None => {
            if bars.len() >= 10 {
                forecast_of(bars, sessions_to_expiry(priced), &rules.forecaster)
            } else {
                f64::NAN
            }
        }
    };
    let (iv_gap, iv_verdict) = if iv.is_finite() && forecast.is_finite() {
        let gap = variance_risk_premium(iv, forecast, rules.iv_band);
        (gap.gap, gap.verdict.to_string())
    } else {
        notes.push("IV gap unknown: no forecast yet".to_string());
        (f64::NAN, "fair".to_string())
    };

    let (wall, trough) = match expiry {
        Some(h) => density_levels(&priced.frame, Some(h)),
        None => (f64::NAN, f64::NAN),
    };
    let inside = wall.is_finite() && trough.is_finite() && trough < spot && spot < wall;
    Situation {
        day: date_iso(now.date_naive()),
        spot,
        regime: regime_name,
        regime_probability: regime_p,
        regime_source: source,
        trend,
        trend_z,
        strong_trend: trend_z.is_finite() && trend_z.abs() >= rules.strong_trend_z,
        iv,
        forecast,
        iv_gap,
        iv_verdict,
        call_wall: wall,
        put_wall: trough,
        inside_range: inside,
        event: event_ahead(o.events, &now, rules, cfg),
        sharp_fall,
        iv_spiked,
        notes,
        headline: headline(o.news, &now),
    }
}

fn headline(news: &[NewsItem], now: &Dt) -> Option<String> {
    if news.is_empty() {
        return None;
    }
    let f = news_features(news, now, None);
    f["latest_major"].get("headline").and_then(Value::as_str).map(str::to_string)
}

// --------------------------------------------------------------------------------------------
// Candidates
// --------------------------------------------------------------------------------------------

struct Board {
    side: &'static str,
    items: Vec<Candidate>,
}

impl Board {
    fn new(side: &'static str) -> Board {
        Board { side, items: vec![] }
    }

    fn find(&mut self, key: &str) -> Option<&mut Candidate> {
        self.items.iter_mut().find(|c| c.key == key)
    }

    fn add(&mut self, key: &str, score: f64, reason: String) {
        let side = self.side;
        match self.find(key) {
            None => {
                let t = FULL_LIBRARY.get(key);
                self.items.push(Candidate {
                    key: key.to_string(),
                    title: t.map(|t| t.title.clone()).unwrap_or_else(|| "No trade".into()),
                    side,
                    score,
                    reasons: vec![reason],
                    defined_risk: t.map(|t| t.defined_risk).unwrap_or(true),
                    evaluation: None,
                });
            }
            Some(c) => {
                c.score = py_max(c.score, score);
                c.reasons.push(reason);
            }
        }
    }

    fn nudge(&mut self, key: &str, change: f64, reason: String) {
        if let Some(c) = self.find(key) {
            c.score += change;
            c.reasons.push(reason);
        }
    }

    fn has(&self, key: &str) -> bool {
        self.items.iter().any(|c| c.key == key)
    }

    fn ranked(self) -> Vec<Candidate> {
        let mut out = self.items;
        out.sort_by(|a, b| {
            (-a.score)
                .partial_cmp(&-b.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then((a.key != NO_TRADE).cmp(&(b.key != NO_TRADE)))
        });
        for c in out.iter_mut() {
            c.score = py_round(py_min(py_max(c.score, 0.0), 1.0), 3);
        }
        out
    }
}

fn direction_word(trend: i64) -> &'static str {
    if trend > 0 {
        "up"
    } else {
        "down"
    }
}

fn selling(s: &Situation) -> Vec<Candidate> {
    let mut b = Board::new("selling");
    let rich = s.iv_verdict == "rich";
    let cheap = s.iv_verdict == "cheap";
    if s.regime == "stressed" {
        if cheap {
            b.add(NO_TRADE, 0.85, "stressed market and IV below its forecast: the premium does not cover the moves".into());
            b.add("iron_condor", 0.45, "stressed market: only defined risk".into());
        } else {
            b.add("iron_condor", 0.7, "stressed market: defined risk only".into());
            b.add("iron_butterfly", 0.6, "stressed market: defined risk only".into());
            b.add(NO_TRADE, 0.6, "stressed market: standing aside is a fair choice".into());
        }
    } else if s.directional() {
        let key = if s.trend > 0 { "bull_put_spread" } else { "bear_call_spread" };
        b.add(key, 0.8, format!("trending {}: credit spread set in the trend direction", direction_word(s.trend)));
        b.add("iron_condor", 0.45, "trending market: a balanced structure only with defined risk".into());
        b.add(NO_TRADE, 0.3, "trend may fade or reverse".into());
        if cheap {
            b.nudge(key, -0.2, "IV below its forecast: thin premium".into());
            b.nudge(NO_TRADE, 0.3, "IV below its forecast".into());
        }
    } else if cheap {
        b.add(NO_TRADE, 0.7, "sideways but IV below its forecast: premium too thin".into());
        b.add("iron_condor", 0.5, "sideways with defined risk".into());
    } else {
        let why = if rich { "high IV and a sideways market" } else { "sideways market, IV near its forecast" };
        b.add("short_strangle", if rich { 0.8 } else { 0.6 }, why.into());
        b.add("iron_condor", if rich { 0.75 } else { 0.6 }, format!("{why}, defined risk"));
        b.add("iron_butterfly", 0.5, format!("{why}, defined risk, tighter"));
        b.add("short_straddle", 0.45, format!("{why}, ATM strikes, open risk"));
        b.add(NO_TRADE, 0.25, "no trade is always possible".into());
    }
    // Chain levels.
    for key in ["short_strangle", "iron_condor", "iron_butterfly", "short_straddle"] {
        if s.inside_range {
            b.nudge(key, 0.05, "spot inside the put wall and wall".into());
        } else if s.call_wall.is_finite() {
            b.nudge(key, -0.1, "spot outside the put wall and wall".into());
        }
    }
    if s.put_wall.is_finite() && s.put_wall < s.spot {
        b.nudge("bull_put_spread", 0.05, format!("put wall {} below the spot backs the issued lower", fmt_f(s.put_wall, 0, false, true)));
    }
    if s.call_wall.is_finite() && s.call_wall > s.spot {
        b.nudge("bear_call_spread", 0.05, format!("call wall {} above the spot backs the issued upper", fmt_f(s.call_wall, 0, false, true)));
    }
    if rich {
        let keys: Vec<String> = b.items.iter().map(|c| c.key.clone()).collect();
        for key in keys {
            if key != NO_TRADE {
                b.nudge(&key, 0.05, format!("IV {} points over its forecast", fmt_f(s.iv_gap * 100.0, 1, true, false)));
            }
        }
    }
    // Events: prefer defined risk or nothing.
    if let Some(event) = &s.event {
        b.add(NO_TRADE, 0.7, format!("major event ahead: {event}"));
        let open: Vec<String> = b.items.iter().filter(|c| c.key != NO_TRADE && !c.defined_risk).map(|c| c.key.clone()).collect();
        for key in open {
            b.nudge(&key, -0.3, "open risk before a major event".into());
        }
    }
    news_first(&mut b, s);
    b.ranked()
}

/// News only reduces risk: a major headline puts no trade first and never adds a candidate.
fn news_first(b: &mut Board, s: &Situation) {
    if let Some(h) = s.headline.as_deref().filter(|h| !h.is_empty()) {
        b.add(NO_TRADE, 1.0, format!("major headline: {}", chars(h, 80)));
    }
}

fn buying(s: &Situation) -> Vec<Candidate> {
    let mut b = Board::new("buying");
    let rich = s.iv_verdict == "rich";
    let iv_ok = (s.iv_verdict == "cheap" || s.iv_verdict == "fair") && !(s.iv_gap.is_finite() && s.iv_gap > 0.0);
    let direction = s.trend;
    if s.sharp_fall {
        if s.iv_spiked {
            b.add(NO_TRADE, 0.75, "sharp fall but IV has already spiked: buying now pays for the fear".into());
        } else {
            b.add("long_put", 0.7, "sharp fall with IV not yet spiked".into());
        }
    }
    if s.directional() {
        let fwd = if direction > 0 { "long_call" } else { "long_put" };
        if iv_ok {
            b.add(fwd, 0.8, format!("clear trend {} with IV at or below its forecast", direction_word(direction)));
        } else {
            b.add(NO_TRADE, 0.55, "IV above its forecast".into());
            b.add(fwd, 0.45, format!("clear trend {}, IV above its forecast", direction_word(direction)));
        }
    }
    let event = s.event.as_deref().filter(|e| !e.is_empty());
    if let Some(event) = event {
        if rich {
            b.add(NO_TRADE, 0.7, format!("event ahead ({event}) with high IV: avoid buying expensive options"));
        } else if iv_ok {
            b.add("long_strangle", 0.5, format!("event ahead ({event}) with IV at or below its forecast: both directions"));
            b.add(NO_TRADE, 0.45, "event payoff unknown".into());
        }
    }
    if s.sideways() && event.is_none() && !s.sharp_fall {
        b.add(NO_TRADE, 0.85, "sideways market with no catalyst: no buy".into());
    }
    if b.items.is_empty() {
        if s.regime == "stressed" && s.iv_verdict == "cheap" {
            b.add("long_strangle", 0.55, "stressed market with IV below its forecast: both directions".into());
            b.add(NO_TRADE, 0.5, "no direction".into());
        } else {
            b.add(NO_TRADE, 0.7, "no clear trend, catalyst or shock".into());
        }
    }
    if rich {
        for key in ["long_call", "long_put", "long_strangle"] {
            if b.has(key) {
                b.nudge(key, -0.1, format!("IV {} points over its forecast", fmt_f(s.iv_gap * 100.0, 1, true, false)));
            }
        }
    }
    news_first(&mut b, s);
    b.ranked()
}

pub fn candidates_for(s: &Situation, side: &str) -> Result<Vec<Candidate>, String> {
    match side {
        "selling" => Ok(selling(s)),
        "buying" => Ok(buying(s)),
        _ => Err("side must be one of ('selling', 'buying')".into()),
    }
}

fn side_static(side: &str) -> &'static str {
    if side == "selling" {
        "selling"
    } else {
        "buying"
    }
}

pub fn pick(priced: &PricedChain, bars: &[Bar], side: &str, cfg: &Settings, o: &PickInputs) -> Result<Pick, String> {
    let s = situation(priced, bars, cfg, o);
    let candidates = candidates_for(&s, side)?;
    Ok(Pick { side: side_static(side), situation: s, candidates })
}

// --------------------------------------------------------------------------------------------
// Optional ranking by the evaluator
// --------------------------------------------------------------------------------------------

/// Re-rank the leading candidates by the step 11 evaluator: takes before skips, then the rule score weighted
/// by expected value per unit of tail loss. No trade stays where the rules put it unless every evaluated
/// candidate is a skip, in which case it moves to the top. (Python default holding "intraday", top 4,
/// settings `EvaluatorSettings(paths=400)`.)
#[allow(clippy::too_many_arguments)]
pub fn rank_with_evaluator(
    mut p: Pick,
    priced: &PricedChain,
    bars: &[Bar],
    now: Option<Dt>,
    holding: &str,
    cfg: &Settings,
    settings: Option<&EvaluatorSettings>,
    events: &[Event],
    book: Option<&Book>,
    top: usize,
) -> Pick {
    let default_settings = EvaluatorSettings::with_paths(400);
    let settings = settings.unwrap_or(&default_settings);
    let regime = p.situation.regime.clone();
    let mut evaluated = 0usize;
    let mut any_take = false;
    let n = p.candidates.len().min(top);
    for c in p.candidates[..n].iter_mut() {
        if c.key == NO_TRADE {
            continue;
        }
        let template = &FULL_LIBRARY[c.key.as_str()];
        let expiry: Option<NaiveDate> = match &template.expiry_rule {
            Some(rule) => pick_expiry(priced, Some(rule)),
            None => priced.nearest_expiry(),
        };
        let result = build(template, priced, expiry, 1, None, "mid", cfg).and_then(|b| {
            evaluate_entry(
                &b,
                priced,
                bars,
                cfg,
                &EvalInputs { now, holding: Some(holding), settings: Some(settings), regime: Some(&regime), events, book, ..Default::default() },
            )
        });
        match result {
            Err(err) => c.evaluation = Some(Evaluation::Failed { reason: err }),
            Ok(v) => {
                let n = &v.numbers;
                let edge = n.expected_value / py_max(n.tail_loss.abs(), 1.0);
                c.evaluation = Some(Evaluation::Done {
                    take: v.take,
                    expected_value: n.expected_value,
                    prob_profit: n.prob_profit,
                    tail_loss: n.tail_loss,
                    edge,
                    reasons: v.reasons.iter().take(3).cloned().collect(),
                });
                any_take |= v.take;
                evaluated += 1;
            }
        }
    }
    if evaluated == 0 {
        return p;
    }
    let rank_key = |c: &Candidate| -> (i64, f64) {
        if c.key == NO_TRADE {
            return (if !any_take { 0 } else { 1 }, -c.score);
        }
        match &c.evaluation {
            None => (2, -c.score),
            Some(Evaluation::Failed { .. }) => (2, -(c.score + 0.5 * 0.0f64.tanh())),
            Some(Evaluation::Done { take, edge, .. }) => (if *take { 0 } else { 2 }, -(c.score + 0.5 * edge.tanh())),
        }
    };
    p.candidates.sort_by(|a, b| {
        let (ka, kb) = (rank_key(a), rank_key(b));
        ka.0.cmp(&kb.0).then(ka.1.partial_cmp(&kb.1).unwrap_or(std::cmp::Ordering::Equal))
    });
    p
}

/// Picker panel for the desk: the situation and ranked candidates for one side (None under 10 bars or with
/// no live expiry). NaN is null.
#[allow(clippy::too_many_arguments)]
pub fn pick_view(
    priced: &PricedChain,
    bars: &[Bar],
    side: &str,
    now: Option<Dt>,
    events: &[Event],
    evaluate: bool,
    cfg: &Settings,
    book: Option<&Book>,
    news: &[NewsItem],
) -> Result<Option<Value>, String> {
    if bars.len() < 10 || priced.nearest_expiry().is_none() {
        return Ok(None);
    }
    let rules = PickerRules::default();
    let forecast = fit_cached(&rules.forecaster, bars).ok().map(|f| f.forecast(sessions_to_expiry(priced) as usize));
    let mut p = pick(priced, bars, side, cfg, &PickInputs { now, events, forecast, rules: Some(&rules), news, ..Default::default() })?;
    if evaluate {
        p = rank_with_evaluator(p, priced, bars, now, "intraday", cfg, None, events, book, 4);
    }
    let mut out = match p.to_dict() {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    out.insert("evaluated".into(), json!(evaluate));
    Ok(Some(Value::Object(out)))
}
