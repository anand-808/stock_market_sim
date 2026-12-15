//! Step 16: trade generator (optionselling/generator.py).
//!
//! Generates candidate trades (strategy, strikes, size) from the selling and the buying library, scores each with
//! the entry evaluator (step 11), filters them by the hard rules and the capital, ranks them and proposes the best
//! with its reasons. Stage A ("proposals") proposes; stage B ("paper") places the top proposal in the paper
//! simulator on its own, behind a kill switch, a daily loss limit and a cap on open trades. `consistency` and
//! `paper_report` compare a paper record with a backtest of the same rules over the same snapshots.
//!
//! The paper trader does not own the simulator: every method that reads or changes it takes it as an argument.
//! Inside a backtest the harness hands builders a shared simulator only, so the decisions a builder journals are
//! queued and written to the simulator journal at the next capture (`PlanBuilder::on_capture`).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

use chrono::{NaiveDate, NaiveTime};
use dcore::clock::{combine, date_iso, dt_iso, is_operating_day, localize, Dt, Holidays};
use dcore::config::Settings;
use dcore::model::{Event, Kind};
use dcore::num::{np_mean, np_std, np_sum, py_floordiv, py_max, py_min, py_sum};
use dcore::pyjson::fnum;
use decide::evaluator::{bar_of, evaluate_entry, Book, EntryVerdict, EvalInputs, EvaluatorSettings, HardRules, PremiumModel as PremiumModelTrait};
use decide::picker::{pick, regime_from, sessions_to_expiry, GivenRegime, PickInputs, PickerRules, NO_TRADE};
use indexmap::IndexMap;
use parking_lot::Mutex;
use quant::fall_response::{fall_table_cached, FallResponseTable};
use quant::pricing::{price_chain, PricedChain};
use quant::regime::{regime_model_for, regime_observations, HiddenMarkovModel};
use quant::util::{fmt_f, fmt_pct, Bar};
use quant::volatility::{rule_regime_last, BaselineForecaster, GJRGARCHForecaster};
use serde_json::{json, Map, Value};
use sim::harness::{backtest, BacktestOptions, Built, Ctx, HarnessResult, Plan, PlanBuilder};
use sim::simulator::{Position, SimError, Simulator, SimulatorOptions};
use store::news::{news_between, news_collector, NewsItem};
use store::telemetry::{Collector, Feed, TelemetryStore, CAPTURE_KINDS};
use strat::buyer::{trade_metrics, BuyerExitRules, PositionView, RiskBook, RiskLimits};
use strat::strategies::{
    build, pick_expiry, with_holding, with_strike_style, StrategyBuild, StrategyTemplate, CORE_KEYS, FULL_LIBRARY,
    STRIKE_STYLES,
};

use crate::premium_model::trained_premium_model;

pub const SIDES: [&str; 2] = ["selling", "buying"];
pub const STAGES: [&str; 2] = ["proposals", "paper"];
pub const SIZINGS: [&str; 2] = ["volatility", "fixed_fraction"];
pub const AS_BUILT: &str = "as built";
pub const JOURNAL_ACTION: &str = "generator";

fn strs(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn tuple_text(items: &[&str]) -> String {
    format!("({})", items.iter().map(|s| format!("'{s}'")).collect::<Vec<_>>().join(", "))
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GeneratorRules {
    pub sides: Vec<String>,
    /// limit the templates (None: the desk's original set of each side)
    pub keys: Option<Vec<String>>,
    pub strike_styles: Vec<String>,
    pub buying_holding_types: Vec<String>,
    /// selling: volatility | fixed_fraction
    pub sizing: String,
    /// selling by volatility: planned loss per trade over the capital
    pub risk_fraction: f64,
    /// selling by fixed fraction: margin per trade over the capital
    pub capital_fraction: f64,
    pub max_units: i64,
    /// entry prices for the builds
    pub fill: String,
    pub paths: usize,
    pub picker_weight: f64,
    pub use_picker: bool,
    pub min_score: f64,
    /// completed sessions needed before proposing
    pub warmup: usize,
    /// rules | model
    pub regime_source: String,
    pub model_bars: usize,
    pub regime_refit_every: usize,
    pub refit_every: usize,
}

impl Default for GeneratorRules {
    fn default() -> Self {
        GeneratorRules {
            sides: strs(&SIDES),
            keys: None,
            strike_styles: STRIKE_STYLES.iter().map(|(k, _)| k.to_string()).collect(),
            buying_holding_types: strs(&["intraday", "btst"]),
            sizing: "volatility".into(),
            risk_fraction: 0.01,
            capital_fraction: 0.05,
            max_units: 10,
            fill: "touch".into(),
            paths: 400,
            picker_weight: 0.5,
            use_picker: true,
            min_score: 0.0,
            warmup: 20,
            regime_source: "rules".into(),
            model_bars: 60,
            regime_refit_every: 40,
            refit_every: 20,
        }
    }
}

impl GeneratorRules {
    /// `__post_init__`'s checks.
    pub fn validated(self) -> Result<GeneratorRules, String> {
        if self.sides.is_empty() || self.sides.iter().any(|s| !SIDES.contains(&s.as_str())) {
            return Err(format!("sides must be taken from {}", tuple_text(&SIDES)));
        }
        if !SIZINGS.contains(&self.sizing.as_str()) {
            return Err(format!("sizing must be one of {}", tuple_text(&SIZINGS)));
        }
        let styles: Vec<&str> = STRIKE_STYLES.iter().map(|(k, _)| *k).collect();
        if self.strike_styles.iter().any(|s| !styles.contains(&s.as_str())) || self.strike_styles.is_empty() {
            return Err(format!("strike styles must be taken from {}", tuple_text(&styles)));
        }
        if let Some(keys) = &self.keys {
            if keys.iter().any(|k| !FULL_LIBRARY.contains_key(k)) {
                return Err("unknown strategy in keys".into());
            }
        }
        if !(0.0 < self.risk_fraction && self.risk_fraction <= 0.1) || !(0.0 < self.capital_fraction && self.capital_fraction <= 1.0) {
            return Err("risk_fraction must be in (0, 0.1] and capital_fraction in (0, 1]".into());
        }
        if self.max_units < 1 {
            return Err("max_units must be at least 1".into());
        }
        if self.regime_source != "rules" && self.regime_source != "model" {
            return Err("regime_source must be rules or model".into());
        }
        Ok(self)
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Proposal {
    pub key: String,
    pub title: String,
    pub side: String,
    pub style: String,
    pub holding: String,
    pub units: i64,
    pub legs: Vec<Value>,
    pub score: f64,
    pub edge: f64,
    pub fit: f64,
    pub take: bool,
    /// the evaluator's numbers kept for the page (NaN already null)
    pub numbers: Map<String, Value>,
    /// {"method", "per_unit", "cap", "units"} (empty when dropped before sizing)
    pub sizing: Map<String, Value>,
    pub reasons: Vec<String>,
    pub build: Option<StrategyBuild>,
    pub buyer_rules: Option<BuyerExitRules>,
}

impl Proposal {
    pub fn label(&self) -> String {
        let hold = if self.side == "buying" { format!(", {}", self.holding) } else { String::new() };
        format!("{} ({}{hold}), {} unit(s)", self.title, self.style, self.units)
    }

    pub fn summary(&self) -> Value {
        let mut m = Map::new();
        m.insert("key".into(), json!(self.key));
        m.insert("title".into(), json!(self.title));
        m.insert("side".into(), json!(self.side));
        m.insert("style".into(), json!(self.style));
        m.insert("holding".into(), json!(self.holding));
        m.insert("units".into(), json!(self.units));
        m.insert("legs".into(), Value::Array(self.legs.clone()));
        m.insert("score".into(), fnum(self.score));
        m.insert("edge".into(), fnum(self.edge));
        m.insert("fit".into(), fnum(self.fit));
        m.insert("take".into(), json!(self.take));
        m.insert("numbers".into(), Value::Object(self.numbers.clone()));
        m.insert("sizing".into(), Value::Object(self.sizing.clone()));
        m.insert("reasons".into(), json!(self.reasons));
        m.insert("label".into(), json!(self.label()));
        Value::Object(m)
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Generation {
    pub ts: Dt,
    /// passed every filter, best first
    pub proposals: Vec<Proposal>,
    /// with the reasons
    pub rejected: Vec<Proposal>,
    /// regime, forecast, spot, vix and the picker's view of each side (empty while warming up)
    pub situation: Map<String, Value>,
    pub min_score: f64,
    pub note: Option<String>,
}

impl Generation {
    pub fn best(&self) -> Option<&Proposal> {
        self.proposals.first().filter(|p| p.score > self.min_score)
    }

    pub fn no_trade_reasons(&self) -> Vec<String> {
        if let Some(n) = &self.note {
            return vec![n.clone()];
        }
        if let Some(top) = self.proposals.first() {
            return vec![format!(
                "best score {} ({}) is not above {}",
                fmt_f(top.score, 2, true, false),
                top.label(),
                fmt_f(self.min_score, 2, true, false)
            )];
        }
        let mut out = vec!["no candidate passed the evaluator, the hard rules and the risk limits".to_string()];
        if let Some(Value::Object(sides)) = self.situation.get("picker") {
            for (side, s) in sides {
                if s.get("top").and_then(Value::as_str) == Some(NO_TRADE) {
                    let reason = match s.get("reason") {
                        Some(Value::String(r)) => r.clone(),
                        _ => "None".into(),
                    };
                    out.push(format!("picker for {side}: {reason}"));
                }
            }
        }
        out
    }

    /// Python default show 8.
    pub fn summary(&self, show: usize) -> Value {
        let best = self.best();
        let mut m = Map::new();
        m.insert("ts".into(), json!(dt_iso(&self.ts)));
        m.insert("situation".into(), Value::Object(self.situation.clone()));
        m.insert("min_score".into(), fnum(self.min_score));
        m.insert("best".into(), best.map(Proposal::summary).unwrap_or(Value::Null));
        m.insert("no_trade".into(), if best.is_some() { Value::Null } else { json!(self.no_trade_reasons()) });
        m.insert("proposals".into(), Value::Array(self.proposals.iter().take(show).map(Proposal::summary).collect()));
        m.insert("rejected".into(), Value::Array(self.rejected.iter().take(show).map(Proposal::summary).collect()));
        m.insert("counts".into(), json!({"passed": self.proposals.len(), "rejected": self.rejected.len()}));
        Value::Object(m)
    }
}

/// Python's `list.sort(key=lambda p: -p.score)`: a stable binary insertion sort that compares with `<` only, as
/// CPython does for lists under 64 items (the same order for any length when no score is NaN).
fn sort_by_score_desc(items: &mut Vec<Proposal>) {
    let keys: Vec<f64> = items.iter().map(|p| -p.score).collect();
    let n = keys.len();
    if n < 2 {
        return;
    }
    let mut order: Vec<usize> = (0..n).collect();
    let lt = |a: usize, b: usize| keys[a] < keys[b];
    // count_run, then binary insertion of the rest (CPython's binarysort)
    let mut run = 2;
    if lt(1, 0) {
        while run < n && lt(run, run - 1) {
            run += 1;
        }
        order[..run].reverse();
    } else {
        while run < n && !lt(run, run - 1) {
            run += 1;
        }
    }
    for start in run..n {
        let pivot = order[start];
        let (mut l, mut r) = (0, start);
        while l < r {
            let p = l + ((r - l) >> 1);
            if lt(pivot, order[p]) {
                r = p;
            } else {
                l = p + 1;
            }
        }
        order[l..=start].rotate_right(1);
        order[l] = pivot;
    }
    let mut taken: Vec<Option<Proposal>> = items.drain(..).map(Some).collect();
    items.extend(order.into_iter().map(|i| taken[i].take().expect("each index once")));
}

/// Optional parts of a `TradeGenerator(...)` (Python keyword defaults).
#[derive(Clone, Default)]
pub struct GeneratorOptions {
    pub hard: Option<HardRules>,
    pub settings: Option<EvaluatorSettings>,
    pub risk_limits: Option<RiskLimits>,
    pub buyer_rules: Option<BuyerExitRules>,
    pub fall_table: Option<Arc<FallResponseTable>>,
    pub premium_model: Option<Arc<dyn PremiumModelTrait + Send + Sync>>,
    pub picker_rules: Option<PickerRules>,
}

/// A candidate: (key, strike style, holding, template).
pub type Variant = (String, String, String, StrategyTemplate);

/// Candidates, scores, filters, sizes and ranks. `generate` journals nothing; the trader does.
///
/// Serializes (for the desk's saved session) with its fitted models, but not the premium model, which comes back
/// empty and is put back by the owner.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct TradeGenerator {
    pub rules: GeneratorRules,
    #[serde(with = "strat::persist::SettingsDef")]
    pub cfg: Settings,
    pub hard: HardRules,
    pub settings: EvaluatorSettings,
    pub risk_limits: RiskLimits,
    pub buyer_rules: BuyerExitRules,
    #[serde(with = "strat::persist::opt_fall_table")]
    pub fall_table: Option<Arc<FallResponseTable>>,
    #[serde(skip)]
    pub premium_model: Option<Arc<dyn PremiumModelTrait + Send + Sync>>,
    pub picker_rules: PickerRules,
    #[serde(with = "strat::persist::opt_gjr")]
    fc: Option<GJRGARCHForecaster>,
    fc_at: Option<usize>,
    fc_first: Option<String>,
    #[serde(with = "strat::persist::opt_hmm")]
    model: Option<HiddenMarkovModel>,
    model_at: Option<usize>,
    model_first: Option<String>,
}

impl TradeGenerator {
    pub fn new(rules: Option<GeneratorRules>, cfg: &Settings, o: GeneratorOptions) -> Result<TradeGenerator, String> {
        let rules = rules.unwrap_or_default().validated()?;
        let hard = o.hard.unwrap_or_default();
        let settings = o.settings.unwrap_or_else(|| EvaluatorSettings::with_paths(rules.paths));
        let risk_limits = o.risk_limits.unwrap_or_else(|| RiskLimits { capital: hard.capital, ..Default::default() });
        Ok(TradeGenerator {
            rules,
            cfg: cfg.clone(),
            hard,
            settings,
            risk_limits,
            buyer_rules: o.buyer_rules.unwrap_or_default(),
            fall_table: o.fall_table,
            premium_model: o.premium_model,
            picker_rules: o.picker_rules.unwrap_or_default(),
            fc: None,
            fc_at: None,
            fc_first: None,
            model: None,
            model_at: None,
            model_first: None,
        })
    }

    /// `TradeGenerator(cfg=cfg)`.
    pub fn basic(cfg: &Settings) -> TradeGenerator {
        TradeGenerator::new(None, cfg, GeneratorOptions::default()).expect("default rules are valid")
    }

    /// Forget the fitted regime model and forecaster (a new market or history).
    pub fn reset(&mut self) {
        self.fc = None;
        self.fc_at = None;
        self.fc_first = None;
        self.model = None;
        self.model_at = None;
        self.model_first = None;
    }

    /// (key, strike style, holding, template) for every candidate.
    pub fn variants(&self) -> Result<Vec<Variant>, String> {
        let r = &self.rules;
        let mut out = vec![];
        for (key, template) in FULL_LIBRARY.iter() {
            // by default the desk's original set (CORE_KEYS); the others only when named in keys
            let listed = match &r.keys {
                Some(keys) => keys.contains(key),
                None => CORE_KEYS.contains(key),
            };
            if !r.sides.contains(&template.family) || !listed {
                continue;
            }
            let styled = template.specs.iter().any(|s| s.rule.mode == "delta");
            let styles: Vec<String> = if styled { r.strike_styles.clone() } else { vec![AS_BUILT.to_string()] };
            for style in styles {
                let t = if styled { with_strike_style(template, &style)? } else { template.clone() };
                let buying = template.family == "buying";
                let holdings: Vec<String> = if buying { r.buying_holding_types.clone() } else { vec!["intraday".into()] };
                for holding in holdings {
                    let made = if buying { with_holding(&t, &holding, None)? } else { t.clone() };
                    out.push((key.clone(), style.clone(), holding, made));
                }
            }
        }
        Ok(out)
    }

    fn stale(at: Option<usize>, first: &Option<String>, bars: &[Bar], every: usize) -> bool {
        match at {
            None => true,
            Some(at) => first.as_deref() != Some(bars[0].day.as_str()) || bars.len() < at || at + every <= bars.len(),
        }
    }

    /// Regime, its probability and source, and the forecast, from completed sessions only.
    fn inputs(&mut self, bars: &[Bar], priced: &PricedChain) -> (String, f64, &'static str, f64) {
        let r = &self.rules;
        let mut use_model = false;
        if r.regime_source == "model" && bars.len() >= r.model_bars {
            if Self::stale(self.model_at, &self.model_first, bars, r.regime_refit_every) {
                let (_, x) = regime_observations(bars);
                self.model = regime_model_for(bars, &x, 0).ok();
                self.model_at = Some(bars.len());
                self.model_first = Some(bars[0].day.clone());
            }
            use_model = self.model.is_some();
        }
        let model = if use_model { self.model.as_ref() } else { None };
        let given = if model.is_some() { None } else { Some(GivenRegime::Name(rule_regime_last(bars).unwrap_or("calm").to_string())) };
        let (regime, probability, mut source) = regime_from(bars, given.as_ref(), model);
        if model.is_none() {
            source = "rules";
        }
        let sessions = sessions_to_expiry(priced).max(0) as usize;
        let mut forecast: Option<f64> = None;
        if bars.len() > 60 {
            if Self::stale(self.fc_at, &self.fc_first, bars, self.rules.refit_every) {
                self.fc = GJRGARCHForecaster::new().fit(bars).ok();
                self.fc_at = Some(bars.len());
                self.fc_first = Some(bars[0].day.clone());
            }
            if let Some(fc) = &self.fc {
                // refilter keeps the fitted parameters and brings the variance up to date (in place, as Python)
                if let Ok(updated) = fc.clone().refilter(bars) {
                    forecast = Some(updated.forecast(sessions));
                    self.fc = Some(updated);
                }
            }
        }
        let forecast = match forecast {
            Some(f) if f.is_finite() => f,
            _ => BaselineForecaster::default().fit(bars).forecast(sessions),
        };
        (regime, probability, source, forecast)
    }

    /// One generation: every candidate built, evaluated, sized, filtered and ranked.
    #[allow(clippy::too_many_arguments)]
    pub fn generate(
        &mut self,
        priced: &PricedChain,
        bars: &[Bar],
        now: Option<Dt>,
        events: &[Event],
        news: &[NewsItem],
        risk: Option<&RiskBook>,
        open_trades: &[&Position],
        book: Option<&Book>,
    ) -> Result<Generation, String> {
        let now = localize(now.unwrap_or(priced.now), &self.cfg);
        let (warmup, min_score) = (self.rules.warmup, self.rules.min_score);
        if bars.len() < warmup {
            let note = format!("warming up: {} of {warmup} sessions", bars.len());
            return Ok(Generation { ts: now, proposals: vec![], rejected: vec![], situation: Map::new(), min_score, note: Some(note) });
        }
        if priced.nearest_expiry().is_none() {
            let note = Some("no live expiry".to_string());
            return Ok(Generation { ts: now, proposals: vec![], rejected: vec![], situation: Map::new(), min_score, note });
        }
        let (regime, probability, source, forecast) = self.inputs(bars, priced);
        let mut situation = Map::new();
        situation.insert("regime".into(), json!(regime));
        situation.insert("regime_probability".into(), fnum(probability));
        situation.insert("regime_source".into(), json!(source));
        situation.insert("forecast".into(), fnum(forecast));
        situation.insert("spot".into(), fnum(priced.frame.spot));
        situation.insert("vix".into(), fnum(priced.frame.vix));
        let mut picker = Map::new();
        let mut fits: IndexMap<String, IndexMap<String, f64>> = IndexMap::new();
        if self.rules.use_picker {
            let given = GivenRegime::Name(regime.clone());
            for side in &self.rules.sides {
                let p = pick(
                    priced,
                    bars,
                    side,
                    &self.cfg,
                    &PickInputs {
                        now: Some(now),
                        events,
                        regime: Some(&given),
                        regime_model: None,
                        forecast: Some(forecast),
                        rules: Some(&self.picker_rules),
                        news,
                    },
                )?;
                let mut scores = IndexMap::new();
                for c in &p.candidates {
                    scores.insert(c.key.clone(), c.score);
                }
                let top = p.top();
                picker.insert(
                    side.clone(),
                    json!({"top": top.key, "score": fnum(top.score), "reason": top.reasons[0],
                           "no_trade": fnum(scores.get(NO_TRADE).copied().unwrap_or(0.0)),
                           "iv_verdict": p.situation.iv_verdict, "trend": p.situation.trend}),
                );
                fits.insert(side.clone(), scores);
            }
        }
        situation.insert("picker".into(), Value::Object(picker));
        let own_risk;
        let risk = match risk {
            Some(r) => r,
            None => {
                own_risk = RiskBook::new(Some(self.risk_limits.clone()), &self.cfg, None);
                &own_risk
            }
        };
        let mut seen: HashSet<(String, Vec<(Kind, u64, i64, NaiveDate)>)> = HashSet::new();
        let mut passed: Vec<Proposal> = vec![];
        let mut rejected: Vec<Proposal> = vec![];
        let fill = self.rules.fill.clone();
        for (key, style, holding, template) in self.variants()? {
            let side = template.family.clone();
            let expiry = match &template.expiry_rule {
                Some(rule) => pick_expiry(priced, Some(rule)),
                None => priced.nearest_expiry(),
            };
            let one = match build(&template, priced, expiry, 1, None, &fill, &self.cfg) {
                Ok(b) => b,
                Err(err) => {
                    rejected.push(dropped(&key, &template, &side, &style, &holding, vec![err], None));
                    continue;
                }
            };
            let signature = (holding.clone(), one.legs.iter().map(|c| (c.kind, c.strike.to_bits(), c.side, c.expiry)).collect());
            if !seen.insert(signature) {
                continue;
            }
            let v1 = match self.evaluate(&one, priced, bars, now, &holding, &regime, events, book, news) {
                Ok(v) => v,
                Err(err) => {
                    rejected.push(dropped(&key, &template, &side, &style, &holding, vec![err], Some(one)));
                    continue;
                }
            };
            let (units, sizing) = self.size(&one, &v1, &side, &holding, risk);
            if units < 1 {
                let why = format!(
                    "size: one unit puts {} at risk, above the cap of {} ({})",
                    fmt_f(sizing.per_unit, 0, false, true),
                    fmt_f(sizing.cap, 0, false, true),
                    sizing.method
                );
                rejected.push(self.proposal(&key, &template, &side, &style, &holding, one, &v1, &sizing, &fits, vec![why], false));
                continue;
            }
            let (b, v) = if units > 1 {
                let b = build(&template, priced, expiry, units, None, &fill, &self.cfg)?;
                let v = self.evaluate(&b, priced, bars, now, &holding, &regime, events, book, news)?;
                (b, v)
            } else {
                (one, v1)
            };
            let mut reasons = v.reasons.clone();
            let mut ok = v.take;
            if side == "buying" {
                let verdict = risk.check(&b, &holding, &now, open_trades, self.buyer_rules.premium_sl_pct);
                if !verdict.allowed {
                    let mut r: Vec<String> = verdict.reasons.iter().map(|x| format!("risk limits: {x}")).collect();
                    r.extend(reasons);
                    reasons = r;
                    ok = false;
                }
            }
            let prop = self.proposal(&key, &template, &side, &style, &holding, b, &v, &sizing, &fits, reasons, ok);
            if ok {
                passed.push(prop);
            } else {
                rejected.push(prop);
            }
        }
        sort_by_score_desc(&mut passed);
        sort_by_score_desc(&mut rejected);
        Ok(Generation { ts: now, proposals: passed, rejected, situation, min_score, note: None })
    }

    /// The same models as the desk's evaluation view: the trained fall-response table and the premium model (the
    /// latter only when it passed its desk check).
    #[allow(clippy::too_many_arguments)]
    fn evaluate(
        &self,
        b: &StrategyBuild,
        priced: &PricedChain,
        bars: &[Bar],
        now: Dt,
        holding: &str,
        regime: &str,
        events: &[Event],
        book: Option<&Book>,
        news: &[NewsItem],
    ) -> Result<EntryVerdict, String> {
        let table = match &self.fall_table {
            Some(t) => Some(t.clone()),
            None => fall_table_cached(bars, 250),
        };
        let trained;
        let premium_model: Option<&dyn PremiumModelTrait> = match &self.premium_model {
            Some(m) => Some(m.as_ref() as &dyn PremiumModelTrait),
            None => {
                trained = trained_premium_model(bars);
                trained.as_deref().map(|m| m as &dyn PremiumModelTrait)
            }
        };
        evaluate_entry(
            b,
            priced,
            bars,
            &self.cfg,
            &EvalInputs {
                now: Some(now),
                holding: Some(holding),
                settings: Some(&self.settings),
                hard: Some(&self.hard),
                regime: Some(regime),
                sigma_forecast: None,
                events,
                book,
                costs: None,
                news,
                news_rules: None,
                fall_table: table.as_deref(),
                fall_rules: None,
                premium_model,
                plan: None,
            },
        )
    }

    fn size(&self, one: &StrategyBuild, v1: &EntryVerdict, side: &str, holding: &str, risk: &RiskBook) -> (i64, Sizing) {
        let r = &self.rules;
        let floor_units = |cap: f64, per_unit: f64| -> i64 {
            if per_unit > 0.0 {
                py_floordiv(cap, per_unit) as i64
            } else {
                r.max_units
            }
        };
        let (per_unit, cap, units, method) = if side == "buying" {
            let sl_pct = self.buyer_rules.premium_sl_pct;
            let per_unit = risk.risk_per_unit(one, holding, sl_pct);
            let cap = risk.limits.risk_per_trade_pct * risk.limits.capital * risk.size_factor();
            (per_unit, cap, risk.max_units(one, holding, sl_pct), "premium at risk")
        } else if r.sizing == "volatility" {
            let per_unit = v1.numbers.planned_loss;
            let cap = r.risk_fraction * self.hard.capital;
            (per_unit, cap, floor_units(cap, per_unit), "volatility")
        } else {
            let per_unit = v1.numbers.margin_used;
            let cap = r.capital_fraction * self.hard.capital;
            (per_unit, cap, floor_units(cap, per_unit), "fixed fraction of capital")
        };
        let units = units.min(r.max_units);
        (units, Sizing { method, per_unit, cap, units })
    }

    #[allow(clippy::too_many_arguments)]
    fn proposal(
        &self,
        key: &str,
        template: &StrategyTemplate,
        side: &str,
        style: &str,
        holding: &str,
        b: StrategyBuild,
        v: &EntryVerdict,
        sizing: &Sizing,
        fits: &IndexMap<String, IndexMap<String, f64>>,
        reasons: Vec<String>,
        ok: bool,
    ) -> Proposal {
        let n = &v.numbers;
        let edge = n.expected_value / py_max(n.tail_loss.abs(), 1.0);
        let empty = IndexMap::new();
        let scores = fits.get(side).unwrap_or(&empty);
        let fit = scores.get(key).copied().unwrap_or(0.0);
        let aside = scores.get(NO_TRADE).copied().unwrap_or(0.0);
        let score = edge.tanh() + if scores.is_empty() { 0.0 } else { self.rules.picker_weight * (fit - aside) };
        const KEEP: [&str; 11] = [
            "expected_value", "prob_profit", "prob_sl", "tail_loss", "planned_loss", "margin_used", "sl_gd", "target_gd",
            "costs", "premium_paid", "premium_at_risk",
        ];
        let all = n.to_json();
        let mut numbers = Map::new();
        for k in KEEP {
            if let Some(x) = all.get(k) {
                numbers.insert(k.into(), x.clone());
            }
        }
        Proposal {
            key: key.to_string(),
            title: template.title.clone(),
            side: side.to_string(),
            style: style.to_string(),
            holding: holding.to_string(),
            units: sizing.units,
            legs: b.legs.iter().map(|c| c.to_dict()).collect(),
            score,
            edge,
            fit,
            take: ok,
            numbers,
            sizing: sizing.to_map(),
            reasons,
            build: Some(b),
            buyer_rules: if side == "buying" { Some(self.buyer_rules.clone()) } else { None },
        }
    }
}

/// How a candidate was sized.
#[derive(Clone, Debug, PartialEq)]
pub struct Sizing {
    pub method: &'static str,
    pub per_unit: f64,
    pub cap: f64,
    pub units: i64,
}

impl Sizing {
    pub fn to_map(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("method".into(), json!(self.method));
        m.insert("per_unit".into(), fnum(self.per_unit));
        m.insert("cap".into(), fnum(self.cap));
        m.insert("units".into(), json!(self.units));
        m
    }
}

fn dropped(
    key: &str,
    template: &StrategyTemplate,
    side: &str,
    style: &str,
    holding: &str,
    reasons: Vec<String>,
    b: Option<StrategyBuild>,
) -> Proposal {
    Proposal {
        key: key.to_string(),
        title: template.title.clone(),
        side: side.to_string(),
        style: style.to_string(),
        holding: holding.to_string(),
        units: 0,
        legs: vec![],
        score: f64::NEG_INFINITY,
        edge: f64::NAN,
        fit: 0.0,
        take: false,
        numbers: Map::new(),
        sizing: Map::new(),
        reasons,
        build: b,
        buyer_rules: None,
    }
}

// --------------------------------------------------------------------------------------------
// Stage A and B: the paper trader
// --------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PaperRules {
    /// proposals (A) | paper (B)
    pub stage: String,
    pub entry_times: Vec<NaiveTime>,
    pub max_open: i64,
    /// realized plus open P and L for the day
    pub daily_loss_limit: f64,
    pub exit_on_loss_limit: bool,
}

impl Default for PaperRules {
    fn default() -> Self {
        PaperRules {
            stage: "proposals".into(),
            entry_times: vec![NaiveTime::from_hms_opt(10, 0, 0).unwrap()],
            max_open: 2,
            daily_loss_limit: 10_000.0,
            exit_on_loss_limit: true,
        }
    }
}

impl PaperRules {
    /// `__post_init__`'s checks.
    pub fn validated(self) -> Result<PaperRules, String> {
        if !STAGES.contains(&self.stage.as_str()) {
            return Err("stage must be proposals or paper (the live stage is not built)".into());
        }
        if self.max_open < 1 || self.daily_loss_limit <= 0.0 || self.daily_loss_limit.is_nan() {
            return Err("max_open must be at least 1 and daily_loss_limit above zero".into());
        }
        Ok(self)
    }

    pub fn paper(self) -> PaperRules {
        PaperRules { stage: "paper".into(), ..self }
    }
}

fn realized_today(sim: &Simulator, today: NaiveDate) -> f64 {
    py_sum(
        sim.closed_positions()
            .into_iter()
            .filter(|p| p.exited_at.is_some_and(|t| t.date_naive() == today))
            .map(|p| p.final_gd.unwrap_or(f64::NAN)),
    )
}

/// What the hard rules need: today's realized P and L, loss and margin on open trades.
pub fn book_of(sim: &Simulator, now: &Dt) -> Book {
    let realized = realized_today(sim, now.date_naive());
    let (mut open_loss, mut open_margin) = (0.0, 0.0);
    for p in sim.open_positions() {
        if let Some(m) = &p.last_mark {
            open_loss += py_max(-m.gd, 0.0);
            open_margin += if p.family == "selling" { m.margin_used } else { p.open_premium_paid() };
        }
    }
    Book { realized_today: realized, open_loss, open_margin }
}

/// Stage A proposes, stage B places the top proposal in the paper simulator on its own. Every decision is
/// journaled as a "generator" action; placed trades carry their trade id.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct PaperTrader {
    pub generator: TradeGenerator,
    pub rules: PaperRules,
    pub halted: Option<String>,
    pub loss_day: Option<NaiveDate>,
    pub latest: Option<Generation>,
    pub decisions: Vec<Value>,
    pub placed: Vec<String>,
    taken: HashSet<(NaiveDate, NaiveTime)>,
    /// journal records waiting for a mutable simulator (decisions made inside a backtest builder)
    pending: Vec<(Option<String>, Dt, Map<String, Value>)>,
}

/// A journal entry's extra fields, in order.
pub type Detail = Vec<(&'static str, Value)>;

impl PaperTrader {
    pub fn new(generator: TradeGenerator, rules: Option<PaperRules>) -> Result<PaperTrader, String> {
        Ok(PaperTrader {
            generator,
            rules: rules.unwrap_or_default().validated()?,
            halted: None,
            loss_day: None,
            latest: None,
            decisions: vec![],
            placed: vec![],
            taken: HashSet::new(),
            pending: vec![],
        })
    }

    /// `PaperTrader(sim)`: the default generator for the simulator's settings.
    pub fn basic(sim: &Simulator) -> PaperTrader {
        PaperTrader::new(TradeGenerator::basic(&sim.cfg), None).expect("default rules are valid")
    }

    // ---- settings ---------------------------------------------------------------------------------

    pub fn set_stage(&mut self, sim: &mut Simulator, stage: &str, now: Dt) -> Result<(), String> {
        if stage != self.rules.stage {
            self.rules = PaperRules { stage: stage.to_string(), ..self.rules.clone() }.validated()?;
            self.record(Some(sim), now, "stage", None, None, vec![("stage", json!(stage))])?;
        }
        Ok(())
    }

    pub fn set_limits(&mut self, sim: &mut Simulator, now: Dt, max_open: Option<i64>, daily_loss_limit: Option<f64>) -> Result<(), String> {
        let mut change: Detail = vec![];
        let mut rules = self.rules.clone();
        if let Some(m) = max_open.filter(|m| *m != self.rules.max_open) {
            rules.max_open = m;
            change.push(("max_open", json!(m)));
        }
        if let Some(d) = daily_loss_limit.filter(|d| *d != self.rules.daily_loss_limit) {
            rules.daily_loss_limit = d;
            change.push(("daily_loss_limit", fnum(d)));
        }
        if !change.is_empty() {
            self.rules = rules.validated()?;
            self.record(Some(sim), now, "limits", None, None, change)?;
        }
        Ok(())
    }

    // ---- safety -----------------------------------------------------------------------------------

    /// Realized P and L of trades exited today plus the open P and L of every open trade.
    pub fn day_gd(&self, sim: &Simulator, now: &Dt) -> f64 {
        let realized = realized_today(sim, now.date_naive());
        realized + py_sum(sim.open_positions().into_iter().filter_map(|p| p.last_mark.as_ref().map(|m| m.gd)))
    }

    pub fn blocked(&self, sim: &Simulator, now: &Dt) -> Option<String> {
        if let Some(h) = self.halted.as_deref().filter(|h| !h.is_empty()) {
            return Some(format!("kill switch: {h}"));
        }
        if self.loss_day == Some(now.date_naive()) {
            return Some("daily loss limit reached: no new trades today".into());
        }
        if sim.open_positions().len() as i64 >= self.rules.max_open {
            return Some("maximum open trades".into());
        }
        None
    }

    /// Daily loss limit: once the day's P and L reaches it, exit every open trade (by default) and start no new
    /// trade that day.
    pub fn check_loss(&mut self, sim: &mut Simulator, priced: &PricedChain, now: Dt) -> Result<bool, String> {
        if self.loss_day == Some(now.date_naive()) {
            return Ok(false);
        }
        let gd = self.day_gd(sim, &now);
        if gd > -self.rules.daily_loss_limit {
            return Ok(false);
        }
        self.loss_day = Some(now.date_naive());
        let mut exited = vec![];
        if self.rules.exit_on_loss_limit {
            let open: Vec<String> = sim.open_positions().iter().map(|p| p.trade_id.clone()).collect();
            for id in open {
                sim.exit(&id, "daily_loss_limit", Some(priced), Some(now)).map_err(|e| e.to_string())?;
                exited.push(id);
            }
        }
        let detail = vec![("day_gd", fnum(gd)), ("limit", fnum(self.rules.daily_loss_limit)), ("exited", json!(exited))];
        self.record(Some(sim), now, "daily_loss_limit", None, None, detail)?;
        Ok(true)
    }

    /// Kill switch: exit every open trade now and start none until resumed.
    pub fn shutdown(&mut self, sim: &mut Simulator, reason: &str, priced: &PricedChain, now: Dt) -> Result<usize, String> {
        let open: Vec<String> = sim.open_positions().iter().map(|p| p.trade_id.clone()).collect();
        let mut exited = vec![];
        for id in open {
            sim.exit(&id, "kill_switch", Some(priced), Some(now)).map_err(|e| e.to_string())?;
            exited.push(id);
        }
        let halted = if reason.is_empty() { "by hand".to_string() } else { reason.to_string() };
        self.halted = Some(halted.clone());
        let n = exited.len();
        self.record(Some(sim), now, "shutdown", None, None, vec![("reason", json!(halted)), ("exited", json!(exited))])?;
        Ok(n)
    }

    pub fn resume(&mut self, sim: &mut Simulator, now: Dt) -> Result<(), String> {
        if let Some(h) = self.halted.clone().filter(|h| !h.is_empty()) {
            self.record(Some(sim), now, "resume", None, None, vec![("after", json!(h))])?;
        }
        self.halted = None;
        Ok(())
    }

    // ---- decisions --------------------------------------------------------------------------------

    pub fn propose(
        &mut self,
        sim: &Simulator,
        priced: &PricedChain,
        bars: &[Bar],
        now: Dt,
        events: &[Event],
        news: &[NewsItem],
    ) -> Result<&Generation, String> {
        let open = sim.open_positions();
        let book = book_of(sim, &now);
        let gen = self.generator.generate(priced, bars, Some(now), events, news, sim.risk.as_ref(), &open, Some(&book))?;
        self.latest = Some(gen);
        Ok(self.latest.as_ref().expect("just set"))
    }

    /// Call after the trades are marked at each snapshot: the loss check, then (stage B) the entry decisions at
    /// their times.
    #[allow(clippy::too_many_arguments)]
    pub fn on_capture(
        &mut self,
        sim: &mut Simulator,
        priced: &PricedChain,
        now: Dt,
        bars: &[Bar],
        events: &[Event],
        news: &[NewsItem],
        pause: Option<&str>,
    ) -> Result<Option<Value>, String> {
        let now = localize(now, &sim.cfg);
        self.check_loss(sim, priced, now)?;
        if self.rules.stage != "paper" {
            return Ok(None);
        }
        let mut out = None;
        for at in self.rules.entry_times.clone() {
            let key = (now.date_naive(), at);
            if self.taken.contains(&key) || now < combine(now.date_naive(), at, &sim.cfg) {
                continue;
            }
            self.taken.insert(key);
            if !is_operating_day(now.date_naive(), &sim.holidays) {
                continue;
            }
            out = Some(self.decide(sim, priced, now, bars, events, news, pause)?);
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn decide(
        &mut self,
        sim: &mut Simulator,
        priced: &PricedChain,
        now: Dt,
        bars: &[Bar],
        events: &[Event],
        news: &[NewsItem],
        pause: Option<&str>,
    ) -> Result<Value, String> {
        let reason = pause.filter(|p| !p.is_empty()).map(str::to_string).or_else(|| self.blocked(sim, &now));
        if let Some(reason) = reason {
            return self.record(Some(sim), now, "skip", None, None, vec![("reason", json!(reason))]);
        }
        self.propose(sim, priced, bars, now, events, news)?;
        let gen = self.latest.take().expect("just proposed");
        let out = match gen.best() {
            None => {
                let mut reasons = gen.no_trade_reasons();
                reasons.truncate(3);
                self.record(Some(sim), now, "no_trade", Some(&gen), None, vec![("reasons", json!(reasons))])
            }
            Some(_) if self.rules.stage != "paper" => self.record(Some(sim), now, "proposed", Some(&gen), None, vec![]),
            Some(best) => {
                let best = best.clone();
                self.place(sim, &best, priced, now, &gen, "paper")
            }
        };
        self.latest = Some(gen);
        out
    }

    /// Stage A: you chose one proposal; it is generated again at this minute and placed if it still passes.
    #[allow(clippy::too_many_arguments)]
    pub fn approve(
        &mut self,
        sim: &mut Simulator,
        priced: &PricedChain,
        now: Dt,
        bars: &[Bar],
        key: &str,
        style: &str,
        holding: &str,
        events: &[Event],
        news: &[NewsItem],
        pause: Option<&str>,
    ) -> Result<Value, String> {
        let now = localize(now, &sim.cfg);
        let reason = pause.filter(|p| !p.is_empty()).map(str::to_string).or_else(|| self.blocked(sim, &now));
        if let Some(reason) = reason {
            return self.record(Some(sim), now, "skip", None, None, vec![("reason", json!(reason))]);
        }
        self.propose(sim, priced, bars, now, events, news)?;
        let gen = self.latest.take().expect("just proposed");
        let matches = |p: &&Proposal| p.key == key && p.style == style && p.holding == holding;
        let out = match gen.proposals.iter().find(matches).cloned() {
            Some(p) => self.place(sim, &p, priced, now, &gen, "approved"),
            None => {
                let why: Vec<String> = gen
                    .rejected
                    .iter()
                    .find(matches)
                    .map(|p| p.reasons.iter().take(2).cloned().collect())
                    .unwrap_or_else(|| vec!["not among the candidates now".to_string()]);
                let detail = vec![("key", json!(key)), ("style", json!(style)), ("holding", json!(holding)), ("reasons", json!(why))];
                self.record(Some(sim), now, "not_placed", Some(&gen), None, detail)
            }
        };
        self.latest = Some(gen);
        out
    }

    fn place(&mut self, sim: &mut Simulator, prop: &Proposal, priced: &PricedChain, now: Dt, gen: &Generation, how: &str) -> Result<Value, String> {
        let b = prop.build.as_ref().ok_or("the proposal has no build")?;
        match sim.place(b, priced, Some(now), &prop.holding, None, prop.buyer_rules.clone(), None) {
            Ok(trade_id) => {
                self.placed.push(trade_id.clone());
                let detail = vec![("how", json!(how)), ("proposal", prop.summary())];
                self.record(Some(sim), now, "placed", Some(gen), Some(&trade_id), detail)
            }
            Err(SimError::Limit(err)) => {
                let detail = vec![("reasons", json!(err.reasons)), ("proposal", prop.summary())];
                self.record(Some(sim), now, "refused", Some(gen), None, detail)
            }
            Err(e) => Err(e.to_string()),
        }
    }

    /// Journal one decision (in the simulator, or queued when it is not at hand) and keep it in `decisions`.
    pub fn record(
        &mut self,
        sim: Option<&mut Simulator>,
        now: Dt,
        payoff: &str,
        gen: Option<&Generation>,
        trade_id: Option<&str>,
        detail: Detail,
    ) -> Result<Value, String> {
        let mut d = Map::new();
        d.insert("payoff".into(), json!(payoff));
        d.insert("stage".into(), json!(self.rules.stage));
        for (k, v) in detail {
            d.insert(k.into(), v);
        }
        if let Some(gen) = gen {
            d.insert("candidates".into(), json!({"passed": gen.proposals.len(), "rejected": gen.rejected.len()}));
            let top: Vec<Value> = gen
                .proposals
                .iter()
                .take(3)
                .map(|p| {
                    json!({"label": p.label(), "score": fnum(p.score),
                           "expected_value": p.numbers.get("expected_value").cloned().unwrap_or(Value::Null)})
                })
                .collect();
            d.insert("top".into(), Value::Array(top));
        }
        match sim {
            Some(sim) => {
                self.flush(sim)?;
                sim.note(JOURNAL_ACTION, trade_id, Some(now), d.clone()).map_err(|e| e.to_string())?;
            }
            None => self.pending.push((trade_id.map(str::to_string), now, d.clone())),
        }
        let mut record = Map::new();
        record.insert("ts".into(), json!(dt_iso(&now)));
        record.insert("trade_id".into(), json!(trade_id));
        record.extend(d);
        let record = Value::Object(record);
        self.decisions.push(record.clone());
        Ok(record)
    }

    /// Write the queued journal records to the simulator.
    pub fn flush(&mut self, sim: &mut Simulator) -> Result<(), String> {
        for (trade_id, ts, d) in std::mem::take(&mut self.pending) {
            sim.note(JOURNAL_ACTION, trade_id.as_deref(), Some(ts), d).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn status(&self, sim: &Simulator, now: Dt) -> Value {
        let now = localize(now, &sim.cfg);
        let tail = |v: &[String], n: usize| v[v.len().saturating_sub(n)..].to_vec();
        let decisions: Vec<Value> = self.decisions[self.decisions.len().saturating_sub(12)..].iter().rev().cloned().collect();
        json!({
            "stage": self.rules.stage,
            "stages": STAGES,
            "halted": self.halted,
            "loss_stopped_today": self.loss_day == Some(now.date_naive()),
            "day_gd": fnum(self.day_gd(sim, &now)),
            "daily_loss_limit": fnum(self.rules.daily_loss_limit),
            "open_trades": sim.open_positions().len(),
            "max_open": self.rules.max_open,
            "entry_times": self.rules.entry_times.iter().map(|t| t.format("%H:%M").to_string()).collect::<Vec<_>>(),
            "blocked": self.blocked(sim, &now),
            "placed": tail(&self.placed, 20),
            "decisions": decisions,
            "sizing": self.generator.rules.sizing,
        })
    }
}

// --------------------------------------------------------------------------------------------
// Unattended stage B on a feed
// --------------------------------------------------------------------------------------------

/// Shared clock of the collector and the paper.
pub type ClockFn = Arc<dyn Fn() -> Dt + Send + Sync>;
/// Shared pause between polls.
pub type PauseFn = Arc<Mutex<Box<dyn FnMut(f64) + Send>>>;

/// Unattended stage B on a feed. The collector keeps every snapshot in the SQLite and the trader marks and decides
/// on that same stored snapshot, so `paper_report` can later replay exactly what the paper saw.
pub struct PaperCollector<F: Feed> {
    pub cfg: Settings,
    pub store: Arc<TelemetryStore>,
    pub collector: Collector<F>,
    pub sim: Simulator,
    pub trader: PaperTrader,
    clock: ClockFn,
    pause: PauseFn,
    today: Option<(String, f64, f64, f64, f64)>,
}

impl<F: Feed> PaperCollector<F> {
    pub fn new(
        feed: F,
        store: Arc<TelemetryStore>,
        cfg: &Settings,
        generator: Option<TradeGenerator>,
        rules: Option<PaperRules>,
        clock: Option<ClockFn>,
        pause: Option<PauseFn>,
    ) -> Result<PaperCollector<F>, String> {
        let clock_cfg = cfg.clone();
        let clock: ClockFn = clock.unwrap_or_else(|| Arc::new(move || dcore::clock::now_local(&clock_cfg)));
        let pause: PauseFn = pause.unwrap_or_else(|| {
            Arc::new(Mutex::new(Box::new(|s: f64| std::thread::sleep(std::time::Duration::from_secs_f64(s.max(0.0))))))
        });
        let (c, p) = (clock.clone(), pause.clone());
        let collector = news_collector(
            feed,
            store.clone(),
            Some(cfg),
            Some(Box::new(move || c())),
            Some(Box::new(move |s: f64| (p.lock())(s))),
        )
        .map_err(|e| e.to_string())?;
        let holidays = store.holidays().map_err(|e| e.to_string())?;
        let sim = Simulator::new(
            cfg,
            SimulatorOptions {
                store: Some(store.clone()),
                mode: Some("live".into()),
                risk: Some(RiskBook::new(None, cfg, None)),
                holidays,
                ..Default::default()
            },
        )
        .map_err(|e| e.to_string())?;
        let generator = match generator {
            Some(g) => g,
            None => TradeGenerator::basic(cfg),
        };
        let trader = PaperTrader::new(generator, Some(rules.unwrap_or_default().paper()))?;
        Ok(PaperCollector { cfg: cfg.clone(), store, collector, sim, trader, clock, pause, today: None })
    }

    pub fn step(&mut self, now: Option<Dt>) -> Result<&'static str, String> {
        let now = localize(now.unwrap_or_else(|| (self.clock)()), &self.cfg);
        let status = self.collector.step(Some(&now)).map_err(|e| e.to_string())?;
        if status != "captured" {
            return Ok(status);
        }
        let Some(found) = self.store.replay_chain(&now, None, &CAPTURE_KINDS).map_err(|e| e.to_string())? else {
            return Ok(status);
        };
        let Ok(priced) = price_chain(&found.frame, &self.cfg, Some(now), "black-76") else { return Ok(status) };
        if priced.nearest_expiry().is_none() {
            return Ok(status);
        }
        let spot = priced.frame.spot;
        let day = date_iso(now.date_naive());
        let t = match self.today.take() {
            Some(t) if t.0 == day => t,
            _ => (day, spot, spot, spot, spot),
        };
        let today = (t.0, t.1, py_max(t.2, spot), py_min(t.3, spot), spot);
        self.today = Some(today);
        let d = now.date_naive();
        let events = self
            .store
            .events_between(d - chrono::Duration::days(1), d + chrono::Duration::days(10), None)
            .map_err(|e| e.to_string())?;
        if !self.sim.open_positions().is_empty() {
            self.sim.mark(Some(&priced), Some(now), &events).map_err(|e| e.to_string())?;
        }
        let bars: Vec<Bar> = self
            .store
            .daily_bars(None, Some(d - chrono::Duration::days(1)))
            .map_err(|e| e.to_string())?
            .iter()
            .map(bar_of)
            .collect();
        let news = news_between(&self.store, &(now - chrono::Duration::days(1)), &now).map_err(|e| e.to_string())?;
        self.trader.on_capture(&mut self.sim, &priced, now, &bars, &events, &news, None)?;
        Ok(status)
    }

    pub fn run_loop(&mut self, poll_seconds: f64, max_steps: Option<usize>) -> Result<(), String> {
        let mut steps = 0;
        self.store
            .log_collector("info", "paper collector started (trade generator, stage B)", None)
            .map_err(|e| e.to_string())?;
        while max_steps.is_none_or(|m| steps < m) {
            self.step(None)?;
            steps += 1;
            (self.pause.lock())(poll_seconds);
        }
        Ok(())
    }
}

// --------------------------------------------------------------------------------------------
// Backtests with the same rules
// --------------------------------------------------------------------------------------------

/// Harness builder: the generator's best proposal at each entry, with the paper's safety rules. Its `on_capture`
/// (called by the harness after every mark) applies the daily loss limit and journals queued decisions.
pub struct GeneratorBuilder {
    pub trader: Option<PaperTrader>,
    generator: Option<TradeGenerator>,
    pub rules: PaperRules,
    pub prior: Vec<Bar>,
    /// trade id -> strategy key of the trades seen in the simulator
    pub keys: IndexMap<String, String>,
    /// (time, strategy key) of every build handed to the harness
    pub returned: Vec<(Dt, String)>,
}

impl GeneratorBuilder {
    pub fn new(generator: TradeGenerator, rules: Option<PaperRules>, prior_bars: &[Bar]) -> GeneratorBuilder {
        GeneratorBuilder {
            trader: None,
            generator: Some(generator),
            rules: rules.unwrap_or_default().paper(),
            prior: prior_bars.to_vec(),
            keys: IndexMap::new(),
            returned: vec![],
        }
    }

    fn trader(&mut self) -> &mut PaperTrader {
        if self.trader.is_none() {
            let generator = self.generator.take().expect("a generator when no trader");
            self.trader = Some(PaperTrader::new(generator, Some(self.rules.clone())).expect("paper rules were checked"));
        }
        self.trader.as_mut().expect("just made")
    }
}

impl PlanBuilder for GeneratorBuilder {
    /// A new backtest (a new simulator): a new trader with the same generator.
    fn reset(&mut self) {
        if let Some(t) = self.trader.take() {
            self.generator = Some(t.generator);
        }
        self.keys.clear();
        self.returned.clear();
    }

    fn build(&mut self, priced: &PricedChain, ctx: &Ctx) -> Result<Built, String> {
        let now = ctx.ts;
        let bars: Vec<Bar> = self.prior.iter().chain(ctx.bars.iter()).cloned().collect();
        let trader = self.trader();
        if let Some(reason) = trader.blocked(ctx.sim, &now) {
            trader.record(None, now, "skip", None, None, vec![("reason", json!(reason))])?;
            return Ok(Built::Skip(reason));
        }
        trader.propose(ctx.sim, priced, &bars, now, ctx.events, &[])?;
        let gen = trader.latest.take().expect("just proposed");
        let out = match gen.best() {
            None => {
                let mut reasons = gen.no_trade_reasons();
                let first = reasons[0].clone();
                reasons.truncate(3);
                trader.record(None, now, "no_trade", Some(&gen), None, vec![("reasons", json!(reasons))])?;
                Built::Skip(format!("no trade: {first}"))
            }
            Some(best) => {
                trader.record(None, now, "proposed", Some(&gen), None, vec![])?;
                let b = best.build.clone().ok_or("the proposal has no build")?;
                let key = b.key.clone();
                let built = Built::Trade { build: b, holding: Some(best.holding.clone()), buyer_rules: best.buyer_rules.clone() };
                self.returned.push((now, key));
                built
            }
        };
        if let Some(t) = self.trader.as_mut() {
            t.latest = Some(gen);
        }
        Ok(out)
    }

    fn has_on_capture(&self) -> bool {
        true
    }

    fn on_capture(&mut self, sim: &mut Simulator, priced: &PricedChain, ts: Dt) {
        for (id, pos) in &sim.positions {
            self.keys.entry(id.clone()).or_insert_with(|| pos.build.key.clone());
        }
        let trader = self.trader();
        if let Err(e) = trader.flush(sim).and_then(|_| trader.check_loss(sim, priced, ts).map(|_| ())) {
            log::error!("trade generator: {e}");
        }
    }
}

/// A harness plan driven by the generator, and the builder (for `trades_of_replay`).
pub fn generator_plan(
    generator: TradeGenerator,
    rules: Option<PaperRules>,
    prior_bars: &[Bar],
    touch_fills: bool,
    name: &str,
) -> (Plan, Arc<Mutex<GeneratorBuilder>>) {
    let rules = rules.unwrap_or_else(|| PaperRules::default().paper());
    let builder = Arc::new(Mutex::new(GeneratorBuilder::new(generator, Some(rules.clone()), prior_bars)));
    let mut plan = Plan::new(name, &FULL_LIBRARY["short_strangle"]);
    plan.entry_times = rules.entry_times.clone();
    plan.fill = if touch_fills { "touch" } else { "mid" }.into();
    plan.max_open = rules.max_open.max(0) as usize;
    plan.builder = Some(builder.clone());
    (plan, builder)
}

// --------------------------------------------------------------------------------------------
// Done-when: paper against replay
// --------------------------------------------------------------------------------------------

/// One closed trade of the paper or of the replay.
#[derive(Clone, Debug, PartialEq)]
pub struct TradeRow {
    pub trade_id: String,
    pub day: String,
    pub key: String,
    pub gd: f64,
    pub reason: Option<String>,
}

impl TradeRow {
    pub fn to_json(&self) -> Value {
        json!({"trade_id": self.trade_id, "day": self.day, "key": self.key, "gd": fnum(self.gd), "reason": self.reason})
    }
}

struct SideStats {
    trades: usize,
    expectancy: f64,
    se: f64,
    win_rate: f64,
    max_drawdown: f64,
    json: Value,
}

fn side_stats(trades: &[TradeRow]) -> SideStats {
    let gd: Vec<f64> = trades.iter().map(|r| r.gd).collect();
    let n = gd.len();
    let m = trade_metrics(&gd.iter().map(|&x| (x, 0.0)).collect::<Vec<_>>());
    let days: BTreeSet<&str> = trades.iter().map(|r| r.day.as_str()).collect();
    let drawdown = if n > 0 {
        let mut peak = 0.0f64;
        let mut cum = 0.0;
        let mut worst = f64::NEG_INFINITY;
        for &x in &gd {
            cum += x;
            peak = if cum > peak || cum.is_nan() { cum } else { peak };
            let d = peak - cum;
            worst = if d > worst || d.is_nan() { d } else { worst };
        }
        worst
    } else {
        0.0
    };
    let expectancy = if n > 0 { np_mean(&gd) } else { f64::NAN };
    let se = if n > 1 { np_std(&gd, 1) / (n as f64).sqrt() } else { f64::NAN };
    let win_rate = if n > 0 { gd.iter().filter(|x| **x > 0.0).count() as f64 / n as f64 } else { f64::NAN };
    let mut by_key: BTreeMap<&str, usize> = BTreeMap::new();
    for r in trades {
        *by_key.entry(r.key.as_str()).or_default() += 1;
    }
    let json = json!({
        "trades": n,
        "days_with_trades": days.len(),
        "gd_total": fnum(if n > 0 { np_sum(&gd) } else { 0.0 }),
        "expectancy": fnum(expectancy),
        "se": fnum(se),
        "win_rate": fnum(win_rate),
        "max_drawdown": fnum(drawdown),
        "by_key": by_key,
        "metrics": m.to_json(),
    });
    SideStats { trades: n, expectancy, se, win_rate, max_drawdown: drawdown, json }
}

/// Tolerances of `consistency` (Python defaults).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ConsistencyRules {
    pub min_sessions: usize,
    pub se_mult: f64,
    pub rate_tol: f64,
    pub drawdown_mult: f64,
    pub min_agreement: f64,
}

impl Default for ConsistencyRules {
    fn default() -> Self {
        ConsistencyRules { min_sessions: 60, se_mult: 2.0, rate_tol: 0.25, drawdown_mult: 1.5, min_agreement: 0.6 }
    }
}

/// Paper trades against replay trades over the same sessions: trade rate, expectancy, win rate, drawdown and
/// same-day agreement. Consistent when every check passes and the paper covered at least `min_sessions` trading
/// days.
pub fn consistency(paper: &[TradeRow], replay: &[TradeRow], sessions: usize, o: &ConsistencyRules) -> Value {
    let (s, r) = (side_stats(paper), side_stats(replay));
    let mut checks: Vec<Value> = vec![];
    let mut add = |name: &str, ok: bool, detail: String| {
        checks.push(json!({"name": name, "status": if ok { "pass" } else { "fail" }, "detail": detail}));
    };
    let per = sessions.max(1) as f64;
    let (rate_s, rate_r) = (s.trades as f64 / per, r.trades as f64 / per);
    add(
        "trade rate",
        (rate_s - rate_r).abs() <= o.rate_tol * py_max(rate_r, 1.0 / per),
        format!("{} paper trades against {} in the replay over {sessions} sessions", s.trades, r.trades),
    );
    let both = s.trades > 0 && r.trades > 0;
    if s.trades == 0 && r.trades == 0 {
        add("expectancy", true, "no trades on either side".into());
        add("win rate", true, "no trades on either side".into());
    } else {
        let se = if both { py_sum([s.se, r.se].into_iter().filter(|x| x.is_finite()).map(|x| x.powi(2))).sqrt() } else { f64::NAN };
        let diff = if both { s.expectancy - r.expectancy } else { f64::NAN };
        add(
            "expectancy",
            diff.is_finite() && diff.abs() <= o.se_mult * se + 1e-9,
            if diff.is_finite() {
                format!(
                    "{} against {} per trade (difference {}, allowed {})",
                    fmt_f(s.expectancy, 0, false, true),
                    fmt_f(r.expectancy, 0, false, true),
                    fmt_f(diff, 0, true, true),
                    fmt_f(o.se_mult * se, 0, false, true)
                )
            } else {
                "trades on one side only".into()
            },
        );
        let se_w = if both {
            (py_max(r.win_rate * (1.0 - r.win_rate), 0.05) * (1.0 / s.trades.max(1) as f64 + 1.0 / r.trades.max(1) as f64)).sqrt()
        } else {
            f64::NAN
        };
        add(
            "win rate",
            se_w.is_finite() && (s.win_rate - r.win_rate).abs() <= o.se_mult * se_w + 1e-9,
            if se_w.is_finite() {
                format!("{} against {}", fmt_pct(s.win_rate, 0), fmt_pct(r.win_rate, 0))
            } else {
                "trades on one side only".into()
            },
        );
    }
    let slack = py_max(if r.expectancy.is_finite() { r.expectancy.abs() } else { 0.0 }, 1.0);
    add(
        "drawdown",
        s.max_drawdown <= o.drawdown_mult * r.max_drawdown + slack,
        format!(
            "{} against {} in the replay",
            fmt_f(s.max_drawdown, 0, false, true),
            fmt_f(r.max_drawdown, 0, false, true)
        ),
    );
    let days_s: HashSet<(&str, &str)> = paper.iter().map(|x| (x.day.as_str(), x.key.as_str())).collect();
    let days_r: HashSet<(&str, &str)> = replay.iter().map(|x| (x.day.as_str(), x.key.as_str())).collect();
    let union = days_s.union(&days_r).count();
    let agreement = if union > 0 { days_s.intersection(&days_r).count() as f64 / union as f64 } else { 1.0 };
    add(
        "same days and strategies",
        agreement >= o.min_agreement,
        format!("{} of the (day, strategy) pairs match", fmt_pct(agreement, 0)),
    );
    let enough = sessions >= o.min_sessions;
    let ok = checks.iter().all(|c| c["status"] == "pass");
    let verdict = if ok && enough {
        "consistent"
    } else if ok {
        "consistent so far, not enough paper history yet"
    } else {
        "not consistent"
    };
    json!({
        "paper": s.json, "replay": r.json, "sessions": sessions, "min_sessions": o.min_sessions,
        "enough_history": enough, "agreement": fnum(agreement), "checks": checks, "consistent": ok && enough,
        "verdict": verdict,
    })
}

/// Trades the generator placed in the paper, read back from the SQLite journal. Trades exited by their own rules
/// only; the ids of trades still open (or closed at the end of a study) go to `still_open`.
pub fn paper_trades(
    store: &TelemetryStore,
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
    mut still_open: Option<&mut Vec<String>>,
) -> Result<Vec<TradeRow>, String> {
    let mut out = vec![];
    for a in store.sim_actions(None).map_err(|e| e.to_string())? {
        let payoff = a.get("detail").and_then(|d| d.get("payoff")).and_then(Value::as_str);
        let trade_id = a.get("trade_id").and_then(Value::as_str).filter(|t| !t.is_empty());
        let (Some(trade_id), true, Some("placed")) = (trade_id, a.get("action").and_then(Value::as_str) == Some(JOURNAL_ACTION), payoff)
        else {
            continue;
        };
        let local = a.get("ts_local").and_then(Value::as_str).unwrap_or("");
        let day: String = local.chars().take(10).collect();
        if start.is_some_and(|s| day < date_iso(s)) || end.is_some_and(|e| day > date_iso(e)) {
            continue;
        }
        let trade = store.sim_trade_journal(trade_id).map_err(|e| e.to_string())?;
        let gd = trade.get("gd").and_then(Value::as_f64);
        let reason = trade.get("exit_reason").and_then(Value::as_str);
        if trade.get("status").and_then(Value::as_str) != Some("exited") || gd.is_none() || reason == Some("end_of_history") {
            if let Some(v) = still_open.as_deref_mut() {
                v.push(trade_id.to_string());
            }
            continue;
        }
        out.push(TradeRow {
            trade_id: trade_id.to_string(),
            day,
            key: trade.get("strategy").and_then(Value::as_str).unwrap_or("").to_string(),
            gd: gd.unwrap_or(f64::NAN),
            reason: reason.map(str::to_string),
        });
    }
    Ok(out)
}

/// Replay trades with their strategy key (from the simulator the harness used).
pub fn trades_of_replay(result: &HarnessResult, builder: &GeneratorBuilder) -> Vec<TradeRow> {
    let mut used = vec![false; builder.returned.len()];
    result
        .trades
        .iter()
        .map(|r| {
            let key = builder.keys.get(&r.trade_id).cloned().or_else(|| {
                // placed after the last capture: the build handed over at the trade's opening time
                let i = (0..builder.returned.len()).find(|&i| !used[i] && builder.returned[i].0 == r.opened_at)?;
                used[i] = true;
                Some(builder.returned[i].1.clone())
            });
            TradeRow {
                trade_id: r.trade_id.clone(),
                day: date_iso(r.day),
                key: key.unwrap_or_else(|| r.plan.clone()),
                gd: r.gd,
                reason: r.reason.clone(),
            }
        })
        .collect()
}

/// Options of `paper_report` (Python keyword defaults).
#[derive(Clone, Default)]
pub struct PaperReportOptions<'a> {
    pub rules: Option<PaperRules>,
    pub prior_bars: &'a [Bar],
    pub start: Option<NaiveDate>,
    pub end: Option<NaiveDate>,
    pub risk_limits: Option<RiskLimits>,
    pub touch_fills: bool,
    /// 60 when None
    pub min_sessions: Option<usize>,
    pub events: &'a [Event],
    pub holidays: Holidays,
}

/// The paper's own trades from the SQLite against a backtest of the same rules over the snapshots of the same
/// period.
pub fn paper_report(
    store: &TelemetryStore,
    priced_history: &[(Dt, PricedChain)],
    generator: TradeGenerator,
    cfg: &Settings,
    o: PaperReportOptions,
) -> Result<Value, String> {
    if priced_history.is_empty() {
        return Err("no snapshots for that period".into());
    }
    let rules = o.rules.unwrap_or_else(|| PaperRules::default().paper());
    let (plan, builder) = generator_plan(generator, Some(rules), o.prior_bars, o.touch_fills, "trade generator");
    let result = backtest(
        &plan,
        priced_history,
        cfg,
        BacktestOptions {
            costs: None,
            risk_limits: Some(o.risk_limits.unwrap_or_default()),
            events: o.events,
            holidays: o.holidays,
            regimes: None,
            context: None,
            exit_manager: None,
            overnight: None,
            news: None,
            on_capture: None,
        },
    )?;
    let every = trades_of_replay(&result, &builder.lock());
    let replay: Vec<TradeRow> = every.iter().filter(|r| r.reason.as_deref() != Some("end_of_history")).cloned().collect();
    let first = o.start.unwrap_or_else(|| priced_history[0].0.date_naive());
    let last = o.end.unwrap_or_else(|| priced_history[priced_history.len() - 1].0.date_naive());
    let mut still_open = vec![];
    let paper = paper_trades(store, Some(first), Some(last), Some(&mut still_open))?;
    let sessions = priced_history.iter().map(|(ts, _)| ts.date_naive()).collect::<HashSet<_>>().len();
    let mut report = consistency(&paper, &replay, sessions, &ConsistencyRules { min_sessions: o.min_sessions.unwrap_or(60), ..Default::default() });
    let m = report.as_object_mut().expect("an object");
    m.insert("period".into(), json!([date_iso(first), date_iso(last)]));
    m.insert("open_at_end".into(), json!({"paper": still_open.len(), "replay": every.len() - replay.len()}));
    Ok(report)
}
