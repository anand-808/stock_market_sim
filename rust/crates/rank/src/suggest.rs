//! Suggest the best strategies now: all of the library, ranked for this minute's market (suggest.py).
//!
//! 1. Profile: each strategy's exposure to direction, volatility, a big move and time decay.
//! 2. Fit: those exposures scored against the picker's situation, every point with its reason.
//! 3. Evaluate: the front-runners go through the entry evaluator; tanh of its edge moves the rank.
//! 4. No trade: the picker's no-trade case, a major headline, or nothing that pays says stand aside.
//! 5. Trained ranker: when trained/ranker.json passed its check, the core credit trades it likes lead.

use std::sync::Arc;

use dcore::clock::{localize, session_bounds, total_seconds, Dt};
use dcore::config::Settings;
use dcore::model::{finite, Event};
use dcore::num::{np_linspace, py_max, py_min, py_round, py_round_int};
use dcore::pyjson::fnum;
use decide::evaluator::{evaluate_entry, Book, EvalInputs, EvaluatorSettings, PremiumModel as PremiumModelTrait};
use decide::picker::{candidates_for, sessions_to_expiry, situation, GivenRegime, PickInputs, PickerRules, Situation, NO_TRADE};
use indexmap::IndexMap;
use quant::fall_response::{fall_table_cached, FallResponseTable};
use quant::pricing::PricedChain;
use quant::util::{fmt_f, Bar};
use quant::volatility::is_real_history;
use serde_json::{json, Map, Value};
use store::news::NewsItem;
use strat::strategies::{
    build, extremes, payoff_at_expiry, payoff_today, pick_expiry, strategy_info, Leg, PayoffOpts, StrategyBuild,
    StrategyTemplate, FULL_LIBRARY,
};

use crate::premium_model::trained_premium_model;
use crate::ranker::{capital_of, live_features, model_info, strategy_features, trained_ranker, FeatureRow, RankModel, TodayBar};

pub const TOP: usize = 3;
pub const EVALUATE: usize = 10;
pub const LATE_MINUTES: f64 = 45.0;
pub const EVALUATOR_WEIGHT: f64 = 1.0;

/// Rupees, per the built units, for a typical move over the time the trade is held.
#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub delta: f64,
    pub vega: f64,
    pub gamma: f64,
    pub theta: f64,
    pub defined_risk: bool,
    pub net_premium: f64,
    pub max_loss: Option<f64>,
}

impl Profile {
    pub fn scale(&self) -> f64 {
        self.delta.abs() + self.vega.abs() + self.gamma.abs() + 1e-9
    }
    /// -1 (short Nifty) .. +1 (long Nifty).
    pub fn direction(&self) -> f64 {
        py_max(py_min(1.4 * self.delta / self.scale(), 1.0), -1.0)
    }
    /// -1 (short volatility) .. +1 (long volatility).
    pub fn volatility(&self) -> f64 {
        py_max(py_min((self.vega + self.gamma) / self.scale(), 1.0), -1.0)
    }
    /// -1 (loses on a big move either way) .. +1 (gains on one).
    pub fn big_move(&self) -> f64 {
        self.gamma / self.scale()
    }
}

/// (typical move as a fraction, calendar days) over the time a trade is held.
pub fn holding_view(family: &str, sessions_left: i64, sigma: f64) -> (f64, f64) {
    let sessions = if family == "buying" { 1.0 } else { sessions_left.clamp(1, 5) as f64 };
    let sigma = if finite(sigma) && sigma > 0.0 { sigma } else { 0.15 };
    (py_max(sigma * (sessions / 252.0).sqrt(), 0.004), if family == "buying" { 0.25 } else { sessions * 7.0 / 5.0 })
}

/// A strategy's exposures (Python's `profile(b, priced, move, days)`); an Err is Python's ValueError/KeyError.
pub fn profile(b: &StrategyBuild, priced: &PricedChain, mv: f64, days: f64) -> Result<Profile, String> {
    let expiry = b.expiry()?;
    let spot = priced.frame.spot;
    let tau = *priced.taus.get(&expiry).ok_or_else(|| dcore::clock::date_iso(expiry))?;
    let ratio = priced.futures[&expiry] / spot;
    let iv_for = |c: &Leg| {
        let iv = priced.current_iv(c.expiry, c.strike, c.kind);
        if finite(iv) {
            iv
        } else {
            c.entry_iv
        }
    };
    let left = tau * 365.0;
    let grid = [spot * (1.0 - 2.0 * mv), spot * (1.0 - mv), spot, spot * (1.0 + mv), spot * (1.0 + 2.0 * mv)];
    let base = PayoffOpts { iv_for: Some(&iv_for), futures_ratio: Some(ratio), ..Default::default() };
    let x = payoff_today(b, &grid, tau, priced.rate, &PayoffOpts { days_ahead: py_min(days, left), ..base });
    let now = payoff_today(b, &[spot], tau, priced.rate, &base);
    let up_iv = payoff_today(b, &[spot], tau, priced.rate, &PayoffOpts { iv_shift: 0.01, ..base });
    let later = payoff_today(b, &[spot], tau, priced.rate, &PayoffOpts { days_ahead: py_min(1.0, left), ..base });
    let (_, ml) = extremes(b)?;
    let delta = ((x[3] - x[1]) / 2.0 + (x[4] - x[0]) / 4.0) / 2.0;
    let gamma = ((x[3] + x[1] - 2.0 * x[2]) / 2.0 + (x[4] + x[0] - 2.0 * x[2]) / 8.0) / 2.0;
    Ok(Profile {
        delta,
        vega: up_iv[0] - now[0],
        gamma,
        theta: later[0] - now[0],
        defined_risk: ml.is_finite() && ml > -1e6,
        net_premium: b.net_premium(),
        max_loss: if ml.is_finite() { Some(ml) } else { None },
    })
}

/// A fit score with its reasons (points, text), largest first.
#[derive(Clone, Debug, PartialEq)]
pub struct Fit {
    pub score: f64,
    pub reasons: Vec<(f64, String)>,
}

impl Fit {
    pub fn add(&mut self, points: f64, text: String) {
        if points.abs() >= 0.005 {
            self.score += points;
            self.reasons.push((py_round(points, 3), text));
        }
    }
}

/// Minutes left in today's session (0 when closed).
pub fn session_left(now: &Dt, cfg: &Settings) -> f64 {
    let (open_dt, close_dt) = session_bounds(now.date_naive(), cfg);
    if *now < open_dt {
        return total_seconds(close_dt - open_dt) / 60.0;
    }
    py_max(total_seconds(close_dt - *now) / 60.0, 0.0)
}

/// How well a strategy's exposures suit the situation: 0.5 is neutral, each reason moves it.
pub fn fit(p: &Profile, s: &Situation, family: &str, sessions_left: i64, minutes_left: f64) -> Fit {
    let mut f = Fit { score: 0.5, reasons: vec![] };
    let (d, v, g) = (p.direction(), p.volatility(), p.big_move());
    if s.directional() {
        let k = if finite(s.trend_z) { py_min(s.trend_z.abs() / 2.0, 1.0) } else { 0.5 };
        let word = if s.trend > 0 { "up" } else { "down" };
        let pts = 0.35 * k * s.trend as f64 * d;
        if pts > 0.0 {
            f.add(pts, format!("leans with the trend {word}"));
        } else {
            f.add(pts, format!("leans against the trend {word}"));
        }
        if d.abs() < 0.3 && (g < 0.0 || v < 0.0) {
            f.add(-0.2 * k, "a trending market can run through a range trade".into());
        }
    } else {
        f.add(-0.2 * d.abs(), "no clear trend for a directional bet".into());
        if s.regime == "calm" && g < 0.0 {
            f.add(-0.1 * g, "sideways, calm market suits a range trade".into());
        }
    }
    if finite(s.iv_gap) {
        let gap = py_max(py_min(s.iv_gap / 0.03, 1.0), -1.0);
        let pts = -0.3 * gap * v;
        let pct = fmt_f(s.iv_gap * 100.0, 1, true, false);
        if s.iv_verdict == "rich" {
            let tail = if v < 0.0 { "favours selling volatility" } else { "makes options dear to buy" };
            f.add(pts, format!("IV {pct} points over its forecast {tail}"));
        } else if s.iv_verdict == "cheap" {
            let tail = if v > 0.0 { "favours buying volatility" } else { "pays little to sell" };
            f.add(pts, format!("IV {pct} points under its forecast {tail}"));
        }
    }
    if s.regime == "stressed" {
        if !p.defined_risk {
            f.add(-0.25, "stressed market: open risk".into());
        }
        if v > 0.0 {
            f.add(0.1 * v, "stressed market: long volatility".into());
        }
    } else if s.regime == "calm" && g > 0.0 {
        f.add(-0.1 * g, "calm market: moves may be too small to pay for a long-gamma trade".into());
    }
    if g < 0.0 && d.abs() < 0.3 && finite(s.call_wall) {
        if s.inside_range {
            f.add(
                0.05,
                format!(
                    "spot inside the put wall {} and wall {}",
                    fmt_f(s.put_wall, 0, false, true),
                    fmt_f(s.call_wall, 0, false, true)
                ),
            );
        } else {
            f.add(-0.1, "spot outside the put wall and wall".into());
        }
    }
    if let Some(ev) = s.event.as_deref().filter(|e| !e.is_empty()) {
        if !p.defined_risk {
            f.add(-0.3, format!("open risk before {ev}"));
        }
        if v > 0.0 {
            if s.iv_verdict == "rich" {
                f.add(-0.15, format!("{ev} ahead with IV already high: the IV crush after it hurts"));
            } else {
                f.add(0.1, format!("{ev} ahead with IV not yet high: a move either way can pay"));
            }
        }
    }
    if s.sharp_fall {
        if s.iv_spiked {
            if v > 0.0 {
                f.add(-0.15, "after a sharp fall IV has already spiked: buying pays for the fear".into());
            }
        } else if d < 0.0 {
            f.add(0.15 * -d, "sharp fall with IV not yet spiked".into());
        }
        if d > 0.0 && !p.defined_risk {
            f.add(-0.15, "open risk on the long side after a sharp fall".into());
        }
    }
    if sessions_left <= 1 {
        if g < 0.0 && !p.defined_risk {
            f.add(-0.15, "expiry is close: open short gamma swings hard".into());
        }
        if p.theta < 0.0 && p.net_premium < 0.0 {
            f.add(-0.1, "expiry is close: bought time value melts fast".into());
        }
    } else if sessions_left >= 4 && p.theta > 0.0 && g < 0.0 {
        f.add(-0.03, "several sessions to expiry: time decay is slow yet".into());
    }
    if family == "buying" && minutes_left < LATE_MINUTES {
        f.add(-0.3, format!("only {} minutes of the session left for an intraday buy", fmt_f(minutes_left, 0, false, false)));
    }
    if !p.defined_risk {
        f.add(-0.1, "open risk: the loss is not capped".into());
    }
    f.score = py_min(py_max(f.score, 0.0), 1.0);
    f.reasons.sort_by(|a, b| sort_f(-a.0.abs(), -b.0.abs()));
    f
}

/// Ascending float order for keys (NaN after everything, as a stable fallback).
pub(crate) fn sort_f(a: f64, b: f64) -> std::cmp::Ordering {
    a.partial_cmp(&b).unwrap_or_else(|| a.is_nan().cmp(&b.is_nan()))
}

/// One shown strategy (Python's `Suggestion`).
#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    pub key: String,
    pub title: String,
    pub family: String,
    pub outlook: String,
    pub about: String,
    pub fit: f64,
    pub score: f64,
    pub take: Option<bool>,
    /// {"points", "text"} dicts
    pub reasons: Vec<Value>,
    pub numbers: Map<String, Value>,
    pub exposure: Value,
    pub same_as: Vec<String>,
    pub blocked: Vec<String>,
    pub evaluated: bool,
    pub expected_pct: Option<f64>,
}

impl Suggestion {
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("key".into(), json!(self.key));
        m.insert("title".into(), json!(self.title));
        m.insert("family".into(), json!(self.family));
        m.insert("outlook".into(), json!(self.outlook));
        m.insert("about".into(), json!(self.about));
        m.insert("fit".into(), fnum(self.fit));
        m.insert("score".into(), fnum(self.score));
        m.insert("take".into(), json!(self.take));
        m.insert("reasons".into(), Value::Array(self.reasons.clone()));
        m.insert("numbers".into(), Value::Object(self.numbers.clone()));
        m.insert("exposure".into(), self.exposure.clone());
        m.insert("same_as".into(), json!(self.same_as));
        m.insert("blocked".into(), json!(self.blocked));
        m.insert("evaluated".into(), json!(self.evaluated));
        m.insert("expected_pct".into(), self.expected_pct.map(fnum).unwrap_or(Value::Null));
        Value::Object(m)
    }
}

/// Two builds with the same payoff at expiry over +-15% of spot (2% of the larger swing).
pub fn same_payoff(b1: &StrategyBuild, b2: &StrategyBuild, spot: f64) -> bool {
    let grid = np_linspace(spot * 0.85, spot * 1.15, 61);
    let (a, c) = (payoff_at_expiry(b1, &grid), payoff_at_expiry(b2, &grid));
    let (amax, cmax) = (abs_max(&a), abs_max(&c));
    let tol = 0.02 * py_max(py_max(amax, cmax), 1.0);
    let diff = quant::util::np_max(&a.iter().zip(&c).map(|(x, y)| (x - y).abs()).collect::<Vec<_>>());
    diff <= tol
}

/// `float(np.max(np.abs(a)))`.
fn abs_max(a: &[f64]) -> f64 {
    quant::util::np_max(&a.iter().map(|x| x.abs()).collect::<Vec<_>>())
}

/// Which ranker `suggest` uses (Python: None loads the trained one, False turns it off, or a Ranker).
#[derive(Clone, Copy)]
pub enum RankerChoice<'a> {
    Trained,
    Off,
    Given(&'a dyn RankModel),
}

/// Keyword arguments of `suggest` (Python's defaults).
#[derive(Clone, Copy)]
pub struct SuggestOptions<'a> {
    pub now: Option<Dt>,
    pub events: &'a [Event],
    pub news: &'a [NewsItem],
    /// {key: (template, units)}
    pub templates: Option<&'a IndexMap<String, (StrategyTemplate, i64)>>,
    pub book: Option<&'a Book>,
    pub top: usize,
    pub evaluate: usize,
    pub paths: usize,
    pub forecast: Option<f64>,
    pub regime: Option<&'a GivenRegime>,
    pub rules: Option<&'a PickerRules>,
    /// None: the cached table for the bars
    pub fall_table: Option<&'a FallResponseTable>,
    /// None: the trained model (when usable)
    pub premium_model: Option<&'a dyn PremiumModelTrait>,
    pub ranker: RankerChoice<'a>,
    pub today: Option<&'a TodayBar>,
}

impl Default for SuggestOptions<'_> {
    fn default() -> Self {
        SuggestOptions {
            now: None,
            events: &[],
            news: &[],
            templates: None,
            book: None,
            top: TOP,
            evaluate: EVALUATE,
            paths: 400,
            forecast: None,
            regime: None,
            rules: None,
            fall_table: None,
            premium_model: None,
            ranker: RankerChoice::Trained,
            today: None,
        }
    }
}

struct Row<'t> {
    key: String,
    template: &'t StrategyTemplate,
    build: StrategyBuild,
    profile: Profile,
    fit: Fit,
}

/// `now.isoformat(timespec="minutes")`.
pub fn iso_minutes(now: &Dt) -> String {
    now.format("%Y-%m-%dT%H:%M%:z").to_string()
}

/// Model expectations: the ranked keys in the model's order with their expected result, and the minimum edge.
pub struct Expectations {
    pub order: Vec<(String, f64)>,
    pub min_edge: f64,
}

impl Expectations {
    pub fn get(&self, key: &str) -> Option<f64> {
        self.order.iter().find(|(k, _)| k == key).map(|(_, v)| *v)
    }
    fn index(&self, key: &str) -> usize {
        self.order.iter().position(|(k, _)| k == key).unwrap_or(99)
    }
}

/// The best `top` strategies now across the whole library, both sides, with the no-trade verdict.
/// An Err is an exception Python would let through (none of the caught ValueError/KeyError cases).
pub fn suggest(priced: &PricedChain, bars: &[Bar], cfg: &Settings, o: &SuggestOptions) -> Result<Value, String> {
    let now = localize(o.now.unwrap_or(priced.now), cfg);
    let s = situation(
        priced,
        bars,
        cfg,
        &PickInputs {
            now: Some(now),
            events: o.events,
            regime: o.regime,
            regime_model: None,
            forecast: o.forecast,
            rules: o.rules,
            news: o.news,
        },
    );
    let sessions_left = sessions_to_expiry(priced);
    let minutes_left = session_left(&now, cfg);

    let mut rows: Vec<Row> = vec![];
    for (key, default) in FULL_LIBRARY.iter() {
        let (template, units) = match o.templates.and_then(|t| t.get(key)) {
            Some((t, u)) => (t, *u),
            None => (default, 1),
        };
        let expiry = if template.expiry_rule.is_some() { pick_expiry(priced, template.expiry_rule.as_ref()) } else { priced.nearest_expiry() };
        let made = build(template, priced, expiry.or_else(|| priced.nearest_expiry()), units, None, "mid", cfg).and_then(|b| {
            let (mv, days) = holding_view(&template.family, sessions_left, s.forecast);
            let p = profile(&b, priced, mv, days)?;
            Ok((b, p))
        });
        let Ok((b, p)) = made else { continue };
        let f = fit(&p, &s, &template.family, sessions_left, minutes_left);
        rows.push(Row { key: key.clone(), template, build: b, profile: p, fit: f });
    }
    rows.sort_by(|a, b| sort_f(-a.fit.score, -b.fit.score));

    // One of each payoff: the best-fitting name keeps the place, the others are listed with it.
    // (same_payoff with each row's payoff on the grid worked out once)
    let grid = np_linspace(priced.frame.spot * 0.85, priced.frame.spot * 1.15, 61);
    let ends: Vec<(Vec<f64>, f64)> = rows
        .iter()
        .map(|r| {
            let a = payoff_at_expiry(&r.build, &grid);
            let amax = abs_max(&a);
            (a, amax)
        })
        .collect();
    let same_end = |i: usize, j: usize| {
        let ((a, amax), (c, cmax)) = (&ends[i], &ends[j]);
        let tol = 0.02 * py_max(py_max(*amax, *cmax), 1.0);
        let diff = quant::util::np_max(&a.iter().zip(c).map(|(x, y)| (x - y).abs()).collect::<Vec<_>>());
        diff <= tol
    };
    let mut kept: Vec<usize> = vec![];
    let mut same: IndexMap<String, Vec<String>> = IndexMap::new();
    for (i, r) in rows.iter().enumerate() {
        match kept.iter().find(|&&k| same_end(k, i)) {
            None => {
                kept.push(i);
                same.insert(r.key.clone(), vec![]);
            }
            Some(&twin) => same[&rows[twin].key].push(r.template.title.clone()),
        }
    }

    let expected = model_expectations(&rows, priced, bars, &now, o.events, sessions_left, cfg, o.ranker, o.today)?;
    if let Some(ex) = &expected {
        kept.sort_by(|&a, &b| {
            let key = |i: usize| {
                let k = &rows[i].key;
                let v = ex.get(k);
                (v.is_none_or(|v| v <= ex.min_edge), -py_round(v.unwrap_or(0.0), 6), ex.index(k))
            };
            let (ka, kb) = (key(a), key(b));
            ka.0.cmp(&kb.0).then(sort_f(ka.1, kb.1)).then(ka.2.cmp(&kb.2))
        });
    }

    let mut own_fall: Option<Arc<FallResponseTable>> = None;
    let mut own_premium: Option<Arc<crate::premium_model::PremiumModel>> = None;
    let (mut fall_table, mut premium_model) = (o.fall_table, o.premium_model);
    if !bars.is_empty() && o.evaluate > 0 {
        if fall_table.is_none() {
            own_fall = fall_table_cached(bars, 250);
        }
        if premium_model.is_none() {
            own_premium = trained_premium_model(bars);
        }
    }
    if fall_table.is_none() {
        fall_table = own_fall.as_deref();
    }
    if premium_model.is_none() {
        premium_model = own_premium.as_deref().map(|m| m as &dyn PremiumModelTrait);
    }
    let eval_settings = EvaluatorSettings::with_paths(o.paths);
    let mut out: Vec<Suggestion> = vec![];
    for (i, &ri) in kept.iter().enumerate() {
        let r = &rows[ri];
        let (mut numbers, mut take, mut blocked, mut notes) = (Map::new(), None, vec![], vec![]);
        let mut score = r.fit.score;
        if i < o.evaluate && !bars.is_empty() {
            let v = evaluate_entry(
                &r.build,
                priced,
                bars,
                cfg,
                &EvalInputs {
                    now: Some(now),
                    holding: Some("intraday"),
                    settings: Some(&eval_settings),
                    hard: None,
                    regime: Some(&s.regime),
                    sigma_forecast: None,
                    events: o.events,
                    book: o.book,
                    costs: None,
                    news: o.news,
                    news_rules: None,
                    fall_table,
                    fall_rules: None,
                    premium_model,
                    plan: None,
                },
            );
            match v {
                Err(err) => blocked = vec![err],
                Ok(v) => {
                    let n = &v.numbers;
                    let edge = n.expected_value / py_max(n.tail_loss.abs(), 1.0);
                    take = Some(v.take);
                    blocked = v.breaches.clone();
                    let nj = n.to_json();
                    for k in ["prob_profit", "expected_value", "tail_loss", "margin_used", "max_profit", "max_loss", "costs"] {
                        numbers.insert(k.into(), nj.get(k).cloned().unwrap_or(Value::Null));
                    }
                    numbers.insert("edge".into(), fnum(edge));
                    score = r.fit.score + EVALUATOR_WEIGHT * edge.tanh();
                    let ev = n.expected_value;
                    notes.push(json!({
                        "points": fnum(py_round(EVALUATOR_WEIGHT * edge.tanh(), 3)),
                        "text": format!("simulated: {}% chance of profit, expected {}\u{2060}₹{} after costs",
                                        fmt_f(n.prob_profit * 100.0, 0, false, false),
                                        if ev >= 0.0 { "+" } else { "−" },
                                        fmt_f(ev.abs(), 0, false, true)),
                    }));
                }
            }
        }
        let (outlook, about) = strategy_info(&r.key).unwrap_or(("neutral", ""));
        let mut reasons: Vec<Value> =
            r.fit.reasons.iter().take(5).map(|(pts, text)| json!({"points": fnum(*pts), "text": text})).collect();
        reasons.extend(notes);
        let model_pct = expected.as_ref().and_then(|e| e.get(&r.key)).map(|v| v * 100.0);
        reasons.extend(blocked.iter().map(|x| json!({"points": null, "text": format!("blocked: {x}")})));
        let p = &r.profile;
        out.push(Suggestion {
            key: r.key.clone(),
            title: r.template.title.clone(),
            family: r.template.family.clone(),
            outlook: outlook.into(),
            about: about.into(),
            fit: py_round(r.fit.score, 3),
            score: py_round(score, 3),
            take,
            reasons,
            exposure: json!({"direction": fnum(py_round(p.direction(), 2)), "volatility": fnum(py_round(p.volatility(), 2)),
                             "big_move": fnum(py_round(p.big_move(), 2)), "theta": fnum(py_round(p.theta, 0)),
                             "defined_risk": p.defined_risk, "net_premium": fnum(py_round(p.net_premium, 0))}),
            evaluated: !numbers.is_empty(),
            numbers,
            same_as: same.get(&r.key).cloned().unwrap_or_default(),
            blocked,
            expected_pct: model_pct.map(|v| py_round(v, 2)),
        });
    }

    if let Some(ex) = &expected {
        let edge = ex.min_edge * 100.0;
        out.sort_by(|a, b| {
            let key = |x: &Suggestion| {
                (
                    !x.blocked.is_empty(),
                    !matches!(x.expected_pct, Some(v) if v > edge),
                    -py_round(ex.get(&x.key).unwrap_or(0.0), 6),
                    ex.index(&x.key),
                    !x.evaluated,
                    -x.score,
                )
            };
            let (ka, kb) = (key(a), key(b));
            ka.0.cmp(&kb.0)
                .then(ka.1.cmp(&kb.1))
                .then(sort_f(ka.2, kb.2))
                .then(ka.3.cmp(&kb.3))
                .then(ka.4.cmp(&kb.4))
                .then(sort_f(ka.5, kb.5))
        });
    } else {
        out.sort_by(|a, b| {
            (!a.blocked.is_empty()).cmp(&!b.blocked.is_empty()).then((!a.evaluated).cmp(&!b.evaluated)).then(sort_f(-a.score, -b.score))
        });
    }

    // Standing aside.
    let mut aside: Vec<String> = vec![];
    let mut side_scores: Vec<f64> = vec![];
    for side in ["selling", "buying"] {
        let cands = candidates_for(&s, side)?;
        let nt = cands.iter().find(|c| c.key == NO_TRADE);
        side_scores.push(nt.map(|c| c.score).unwrap_or(0.0));
        if let Some(nt) = nt {
            if nt.score >= 0.7 {
                aside.push(format!("{side}: {}", nt.reasons[0]));
            }
        }
    }
    let mut no_trade_score = py_min(side_scores[0], side_scores[1]);
    let headline = s.headline.as_deref().filter(|h| !h.is_empty());
    if let Some(h) = headline {
        no_trade_score = 1.0;
        aside.insert(0, format!("major headline: {}", h.chars().take(80).collect::<String>()));
    }
    let usable: Vec<&Suggestion> = out.iter().filter(|x| x.evaluated && x.blocked.is_empty()).collect();
    let mut nothing_pays = false;
    if let Some(ex) = &expected {
        let edge = ex.min_edge * 100.0;
        let liked: Vec<&Suggestion> = out.iter().filter(|x| matches!(x.expected_pct, Some(v) if v > edge)).collect();
        if liked.is_empty() {
            nothing_pays = true;
            aside.push("the history-trained model expects none of the six core credit trades to make money now".into());
        } else if liked.iter().all(|x| !x.blocked.is_empty()) {
            nothing_pays = true;
            aside.push("every trade the history-trained model likes breaks a hard rule".into());
        }
    } else if !out.is_empty() && usable.is_empty() {
        nothing_pays = true;
        aside.push("every front-runner breaks a hard rule".into());
    } else if !usable.is_empty()
        // `(ev or 0) <= 0`: the evaluator always gives a float, so null here is a NaN, which is not <= 0
        && usable.iter().all(|x| x.numbers.get("expected_value").and_then(Value::as_f64).is_some_and(|v| v <= 0.0))
    {
        nothing_pays = true;
        aside.push("no front-runner has a positive expected value after costs".into());
    }
    if nothing_pays {
        no_trade_score = py_max(no_trade_score, 0.9);
    }
    let best = out.first();
    let stand_aside = if expected.is_some() {
        best.is_none() || nothing_pays || headline.is_some()
    } else {
        best.is_none() || nothing_pays || headline.is_some() || no_trade_score >= best.map(|b| b.score).unwrap_or(0.0)
    };

    let mut res = Map::new();
    res.insert("at".into(), json!(iso_minutes(&now)));
    res.insert("situation".into(), s.to_json());
    res.insert("time".into(), json!({"sessions_to_expiry": sessions_left, "minutes_left": py_round_int(minutes_left)}));
    res.insert("no_trade".into(), json!({"best": stand_aside, "score": fnum(py_round(no_trade_score, 3)), "reasons": aside}));
    res.insert("top".into(), Value::Array(out.iter().take(o.top).map(Suggestion::to_json).collect()));
    res.insert(
        "next".into(),
        Value::Array(
            out.iter()
                .skip(o.top)
                .take(5)
                .map(|x| json!({"key": x.key, "title": x.title, "family": x.family, "score": fnum(x.score)}))
                .collect(),
        ),
    );
    res.insert("considered".into(), json!(rows.len()));
    res.insert("shown_once".into(), json!(same.values().map(Vec::len).sum::<usize>()));
    res.insert("evaluated".into(), json!(out.iter().filter(|x| x.evaluated).count()));
    res.insert("ranked_by".into(), json!(if expected.is_some() { "model" } else { "rules" }));
    res.insert("model".into(), if expected.is_some() { model_info() } else { Value::Null });
    Ok(Value::Object(res))
}

#[allow(clippy::too_many_arguments)]
fn model_expectations(
    rows: &[Row],
    priced: &PricedChain,
    bars: &[Bar],
    now: &Dt,
    events: &[Event],
    sessions_left: i64,
    cfg: &Settings,
    ranker: RankerChoice,
    today: Option<&TodayBar>,
) -> Result<Option<Expectations>, String> {
    let owned;
    let ranker: &dyn RankModel = match ranker {
        RankerChoice::Off => return Ok(None),
        _ if bars.is_empty() => return Ok(None),
        RankerChoice::Given(r) => r,
        RankerChoice::Trained => {
            if !is_real_history(bars) {
                return Ok(None);
            }
            match trained_ranker() {
                Some(r) => {
                    owned = r;
                    &*owned
                }
                None => return Ok(None),
            }
        }
    };
    let Some(expiry) = priced.nearest_expiry() else { return Ok(None) };
    if expiry <= now.date_naive() {
        return Ok(None);
    }
    let Some(feats) = live_features(bars, priced.frame.spot, priced.frame.vix, now, expiry, sessions_left, events, today)
    else {
        return Ok(None);
    };
    let pos = |k: &str| ranker.keys().iter().position(|x| x == k).unwrap_or(99);
    let mut order: Vec<&Row> = rows.iter().collect();
    order.sort_by_key(|r| pos(&r.key));
    let mut model_rows: Vec<FeatureRow> = vec![];
    for r in order {
        if !ranker.keys().contains(&r.key) || r.build.expiry()? != expiry {
            continue;
        }
        let (mv, days) = holding_view(&r.template.family, sessions_left, feats.get("rv20"));
        let p = profile(&r.build, priced, mv, days)?;
        let capital = capital_of(&r.build, priced.frame.spot, priced.taus[&expiry], priced.rate, cfg);
        let mut row = FeatureRow::new(&r.key);
        row.day_from(&feats);
        row.strategy_from(&strategy_features(&r.build, &p, capital, &r.template.family, priced.frame.spot)?);
        model_rows.push(row);
    }
    if model_rows.is_empty() {
        return Ok(None);
    }
    let pred = ranker.predict(&model_rows);
    let out: Vec<(String, f64)> =
        model_rows.iter().zip(pred).filter(|(_, v)| finite(*v)).map(|(r, v)| (r.key.clone(), v)).collect();
    if out.is_empty() {
        return Ok(None);
    }
    Ok(Some(Expectations { order: out, min_edge: ranker.min_edge() }))
}
