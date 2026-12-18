//! Step 11: entry evaluator: "should I take this order?" (evaluator.py).
//!
//! For a proposed order (a built strategy, selling or buying) a Monte Carlo move simulator draws spot paths
//! over the holding period, from bootstrapped daily returns or from the GJR-GARCH recursion. Each path is
//! revalued step by step, exited at the SL or the target when touched, and gives the probability of profit,
//! of the SL and of the target, the expected value after costs, the tail loss, the margin and risk-reward.
//! Buy mode adds the breakeven odds, the premium at risk, the scenario grid and the implied and forecast
//! moves. Checks: IV vs forecast, regime fit, chain walls, the event calendar and the time to expiry, plus
//! the optional news, fall-response and premium-model checks. Hard rules are always applied.

use chrono::{Duration, NaiveDate};
use dcore::clock::{combine, date_iso, localize, parse_dt, session_bounds, total_seconds, trading_days, Dt, Holidays};
use dcore::config::Settings;
use dcore::costs::CostModel;
use dcore::model::{finite, Event, Kind};
use dcore::num::{ndtr, np_maximum, np_mean, np_median, py_max, py_min, py_round_int};
use dcore::pyjson::{fnum, Get};
use dcore::pyrand::NpRng;
use quant::analyzer::density_levels;
use quant::fall_response::{band_of, session_move_pct, FallResponse, FallResponseTable, FallRules};
use quant::pricing::{atm_iv, implied_move, price_chain, PricedChain, IV_POINT};
use quant::util::{fmt_f, fmt_g, fmt_pct, Bar};
use quant::volatility::{fit_cached, log_returns, TRADING_DAYS_PER_YEAR};
use serde_json::{json, Map, Value};
use store::news::{news_features, NewsItem, NewsRules};
use strat::buyer::{days, hours};
use strat::edge::forecast_move_points;
use crate::levels::HoldPlan;
use strat::strategies::{
    exit_levels, extremes, margin_estimate, payoff_today, side_of, ExitRules, Leg, PayoffOpts, StrategyBuild, DIRECT,
    INVERSE,
};

pub const SESSION_HOURS: f64 = 6.25;
/// Steps a session when an order is judged on its own SL and target.
const PLAN_STEPS: usize = 25;
/// Holdings kept overnight ("expiry": the order gateway's "until expiry").
pub const CARRY: [&str; 3] = ["btst", "swing", "expiry"];

fn is_carry(holding: &str) -> bool {
    CARRY.contains(&holding)
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct HardRules {
    pub capital: f64,
    pub max_loss_per_trade: f64,
    pub max_loss_per_day: f64,
    /// share of capital tied up as margin, open trades plus this one
    pub max_margin_use: f64,
    /// no new trades this long before a configured major event
    pub event_blackout_hours: f64,
    pub min_event_importance: i64,
}

impl Default for HardRules {
    fn default() -> Self {
        HardRules {
            capital: 1_000_000.0,
            max_loss_per_trade: 20_000.0,
            max_loss_per_day: 30_000.0,
            max_margin_use: 0.5,
            event_blackout_hours: 24.0,
            min_event_importance: 3,
        }
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct EvaluatorSettings {
    pub paths: usize,
    pub steps_per_session: usize,
    /// "bootstrap" or "garch"
    pub method: String,
    /// days of returns to bootstrap from
    pub return_window: usize,
    /// selling only
    pub max_prob_sl: f64,
    pub min_ev: f64,
    pub tail: f64,
    pub premium_sl_pct: f64,
    pub target_r: f64,
    pub require_profit_ge_loss: bool,
    pub seed: u64,
}

impl Default for EvaluatorSettings {
    fn default() -> Self {
        EvaluatorSettings {
            paths: 2000,
            steps_per_session: 4,
            method: "bootstrap".into(),
            return_window: 60,
            max_prob_sl: 0.4,
            min_ev: 0.0,
            tail: 0.95,
            premium_sl_pct: 0.35,
            target_r: 1.0,
            require_profit_ge_loss: true,
            seed: 11,
        }
    }
}

impl EvaluatorSettings {
    /// `EvaluatorSettings(paths=n)`.
    pub fn with_paths(paths: usize) -> Self {
        EvaluatorSettings { paths, ..Default::default() }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub name: String,
    /// pass | warn | fail
    pub status: &'static str,
    pub detail: String,
}

impl Check {
    pub fn new(name: &str, status: &'static str, detail: String) -> Check {
        Check { name: name.to_string(), status, detail }
    }

    pub fn to_json(&self) -> Value {
        json!({"name": self.name, "status": self.status, "detail": self.detail})
    }
}

/// The buy-mode extras of the numbers.
#[derive(Clone, Debug, PartialEq)]
pub struct BuyNumbers {
    pub prob_past_balance_in_window: f64,
    pub premium_paid: f64,
    pub premium_at_risk: f64,
    pub scenario_best: f64,
    pub scenario_worst: f64,
    pub implied_move: f64,
    pub forecast_move: f64,
}

/// One leg the premium model priced.
#[derive(Clone, Debug, PartialEq)]
pub struct PremiumLeg {
    pub strike: f64,
    pub kind: Kind,
    pub side: i64,
    pub iv_change: f64,
}

/// `numbers["premium_model"]`.
#[derive(Clone, Debug, PartialEq)]
pub struct PremiumNumbers {
    pub legs: Vec<PremiumLeg>,
    pub value_change: f64,
    pub step_sessions: i64,
    pub mean_iv_change: f64,
    pub direct_iv_change: f64,
}

impl PremiumNumbers {
    pub fn to_json(&self) -> Value {
        let legs: Vec<Value> = self
            .legs
            .iter()
            .map(|u| json!({"strike": fnum(u.strike), "kind": u.kind.value(), "side": u.side, "iv_change": fnum(u.iv_change)}))
            .collect();
        json!({"legs": legs, "value_change": fnum(self.value_change), "step_sessions": self.step_sessions,
               "mean_iv_change": fnum(self.mean_iv_change), "direct_iv_change": fnum(self.direct_iv_change)})
    }
}

/// The verdict's numbers (Python's `numbers` dict, in its key order).
#[derive(Clone, Debug, PartialEq)]
pub struct EvalNumbers {
    pub paths: usize,
    pub sessions: f64,
    pub method: String,
    pub prob_profit: f64,
    pub prob_sl: f64,
    pub prob_target: f64,
    pub expected_value: f64,
    pub median: f64,
    pub best_case: f64,
    pub worst_case: f64,
    pub tail_loss: f64,
    pub margin_used: f64,
    pub max_profit: Option<f64>,
    pub max_loss: Option<f64>,
    pub sl_gd: f64,
    pub target_gd: f64,
    pub planned_risk_reward: f64,
    pub win_loss_ratio: f64,
    pub costs: f64,
    pub buy: Option<BuyNumbers>,
    /// `dict(fall.summary(), sessions=k, path_scale=s)`.
    pub fall_response: Option<Value>,
    pub premium_model: Option<PremiumNumbers>,
    pub planned_loss: f64,
}

impl EvalNumbers {
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("paths".into(), json!(self.paths));
        m.insert("sessions".into(), fnum(self.sessions));
        m.insert("method".into(), json!(self.method));
        m.insert("prob_profit".into(), fnum(self.prob_profit));
        m.insert("prob_sl".into(), fnum(self.prob_sl));
        m.insert("prob_target".into(), fnum(self.prob_target));
        m.insert("expected_value".into(), fnum(self.expected_value));
        m.insert("median".into(), fnum(self.median));
        m.insert("best_case".into(), fnum(self.best_case));
        m.insert("worst_case".into(), fnum(self.worst_case));
        m.insert("tail_loss".into(), fnum(self.tail_loss));
        m.insert("margin_used".into(), fnum(self.margin_used));
        m.insert("max_profit".into(), self.max_profit.map(fnum).unwrap_or(Value::Null));
        m.insert("max_loss".into(), self.max_loss.map(fnum).unwrap_or(Value::Null));
        m.insert("sl_gd".into(), fnum(self.sl_gd));
        m.insert("target_gd".into(), fnum(self.target_gd));
        m.insert("planned_risk_reward".into(), fnum(self.planned_risk_reward));
        m.insert("win_loss_ratio".into(), fnum(self.win_loss_ratio));
        m.insert("costs".into(), fnum(self.costs));
        if let Some(b) = &self.buy {
            m.insert("prob_past_balance_in_window".into(), fnum(b.prob_past_balance_in_window));
            m.insert("premium_paid".into(), fnum(b.premium_paid));
            m.insert("premium_at_risk".into(), fnum(b.premium_at_risk));
            m.insert("scenario_best".into(), fnum(b.scenario_best));
            m.insert("scenario_worst".into(), fnum(b.scenario_worst));
            m.insert("implied_move".into(), fnum(b.implied_move));
            m.insert("forecast_move".into(), fnum(b.forecast_move));
        }
        if let Some(f) = &self.fall_response {
            m.insert("fall_response".into(), f.clone());
        }
        if let Some(p) = &self.premium_model {
            m.insert("premium_model".into(), p.to_json());
        }
        m.insert("planned_loss".into(), fnum(self.planned_loss));
        Value::Object(m)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct EntryVerdict {
    pub take: bool,
    pub side: &'static str,
    pub holding: String,
    pub numbers: EvalNumbers,
    pub checks: Vec<Check>,
    pub breaches: Vec<String>,
    pub reasons: Vec<String>,
}

impl EntryVerdict {
    pub fn summary(&self) -> Value {
        json!({"take": self.take, "side": self.side, "holding": self.holding, "numbers": self.numbers.to_json(),
               "checks": self.checks.iter().map(Check::to_json).collect::<Vec<_>>(), "breaches": self.breaches,
               "reasons": self.reasons})
    }
}

/// The book the hard rules read (`{"realized_today", "open_loss", "open_margin"}`, each 0 when absent).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Book {
    /// P and L realized today
    pub realized_today: f64,
    /// loss on open trades (positive)
    pub open_loss: f64,
    /// margin tied up by open trades
    pub open_margin: f64,
}

/// A step 9 premium model (Python's `PremiumModel`): the predicted IV change of each leg over `ahead` sessions.
pub trait PremiumModel {
    /// `predict_legs(legs, priced, bars, regime=, now=, cfg=)`; an Err is Python's ValueError.
    fn predict_legs(
        &self,
        legs: &[Leg],
        priced: &PricedChain,
        bars: &[Bar],
        regime: Option<&str>,
        now: &Dt,
        cfg: &Settings,
    ) -> Result<Vec<Option<f64>>, String>;
    fn ahead(&self) -> i64;
    fn warn_share(&self) -> f64;
    fn fail_share(&self) -> f64;
}

// --------------------------------------------------------------------------------------------
// Monte Carlo move simulator
// --------------------------------------------------------------------------------------------

/// Sessions to simulate: selling trades to expiry; buying intraday to today's close; BTST to the next
/// morning; swing for three more sessions.
pub fn holding_sessions(b: &StrategyBuild, now: &Dt, holding: &str, cfg: &Settings) -> Result<f64, String> {
    let today = now.date_naive();
    let (_, close_dt) = session_bounds(today, cfg);
    let rest = py_min(py_max(total_seconds(close_dt - *now) / 3600.0 / SESSION_HOURS, 0.0), 1.0);
    let to_expiry = || -> Result<f64, String> {
        let expiry = b.expiry()?;
        let later = if expiry > today { trading_days(today + Duration::days(1), expiry, &Holidays::new()).len() } else { 0 };
        Ok(rest + later as f64)
    };
    if side_of(b) == "buying" {
        return Ok(match holding {
            "btst" => rest + 0.25,
            "swing" => rest + 3.0,
            "expiry" => py_max(to_expiry()?, 0.05),
            _ => py_max(rest, 0.05),
        });
    }
    to_expiry()
}

fn returns_pool(bars: &[Bar], window: usize) -> Vec<f64> {
    let r = if bars.len() > 2 { log_returns(&bars[bars.len().saturating_sub(window + 1)..]) } else { vec![] };
    if r.is_empty() {
        return r;
    }
    let m = np_mean(&r);
    r.into_iter().map(|x| x - m).collect()
}

/// Simulated spot paths: `levels` (row-major paths x steps) and the calendar time each step uses.
#[derive(Clone, Debug, PartialEq)]
pub struct SpotPaths {
    pub levels: Vec<f64>,
    pub paths: usize,
    pub steps: usize,
    pub step_years: Vec<f64>,
}

/// (levels, step_years): spot levels per path and step, and the calendar time each step uses. `scale` widens
/// bootstrapped moves (a fall-response multiple); the recursion already reacts to falls.
pub fn simulate_spot(
    spot: f64,
    sessions: f64,
    bars: &[Bar],
    settings: &EvaluatorSettings,
    rng: &mut NpRng,
    scale: f64,
) -> Result<SpotPaths, String> {
    let steps = (1i64).max((sessions * settings.steps_per_session as f64).ceil() as i64) as usize;
    let frac = sessions / steps as f64; // fraction of a session per step
    let day_years = 1.0 / 365.0;
    let step_years = vec![frac * day_years; steps]; // a session plus its night is about one calendar day
    let n = settings.paths;
    let mut moves = vec![0.0; n * steps];
    if settings.method == "garch" {
        let model = fit_cached("gjr_garch", bars)?;
        let g = model.as_garch().ok_or("gjr_garch expected")?;
        let p = g.params.ok_or("fit first")?;
        let mut vol = vec![g.next_vol; n];
        let mut day_ret = vec![0.0; n];
        let mut filled = 0.0;
        for j in 0..steps {
            let z = rng.standard_normal_vec(n);
            for i in 0..n {
                let m = z[i] * (vol[i] * frac).sqrt();
                moves[i * steps + j] = m;
                day_ret[i] += m;
            }
            filled += frac;
            if filled >= 1.0 - 1e-9 {
                for i in 0..n {
                    let d = day_ret[i];
                    let lean = p.lean * if d < 0.0 { 1.0 } else { 0.0 };
                    vol[i] = p.omega + (p.alpha + lean) * (d * d) + p.beta * vol[i];
                    day_ret[i] = 0.0;
                }
                filled = 0.0;
            }
        }
    } else {
        let pool = returns_pool(bars, settings.return_window);
        if pool.len() < 5 {
            return Err("need at least 5 daily returns to bootstrap".into());
        }
        let idx = rng.choice_indices(pool.len(), n * steps);
        let root = frac.sqrt();
        let s = py_max(scale, 1.0);
        for (m, k) in moves.iter_mut().zip(idx) {
            *m = pool[k] * root * s;
        }
    }
    // spot * exp(cumsum(moves, axis=1))
    for row in moves.chunks_mut(steps) {
        let mut c = 0.0;
        for x in row.iter_mut() {
            c += *x;
            *x = spot * c.exp();
        }
    }
    Ok(SpotPaths { levels: moves, paths: n, steps, step_years })
}

/// P and L of the legs on every path and step (row-major), before costs.
fn path_values(b: &StrategyBuild, paths: &SpotPaths, taus: &[f64], ratio: f64, rate: f64, ivs: &[f64]) -> Vec<f64> {
    let steps = paths.steps;
    let mut total = vec![0.0; paths.levels.len()];
    let disc: Vec<f64> = taus.iter().map(|&t| (-rate * np_maximum(t, 0.0)).exp()).collect();
    let root_t: Vec<f64> = taus.iter().map(|&t| np_maximum(t, 1e-300).sqrt()).collect();
    for (c, &iv) in b.legs.iter().zip(ivs) {
        let qty = (c.side * c.units * b.multiple) as f64;
        let (strike, upper) = (c.strike, c.kind == Kind::Upper);
        for (row_l, row_t) in paths.levels.chunks(steps).zip(total.chunks_mut(steps)) {
            for j in 0..steps {
                let f = row_l[j] * ratio;
                let t = taus[j];
                let live = t > 0.0 && iv > 0.0;
                let value = if live {
                    let root = iv * root_t[j];
                    let d1 = ((f / strike).ln() + 0.5 * root * root) / root;
                    let d2 = d1 - root;
                    if upper {
                        disc[j] * (f * ndtr(d1) - strike * ndtr(d2))
                    } else {
                        disc[j] * (strike * ndtr(-d2) - f * ndtr(-d1))
                    }
                } else if upper {
                    disc[j] * np_maximum(f - strike, 0.0)
                } else {
                    disc[j] * np_maximum(strike - f, 0.0)
                };
                row_t[j] += qty * (value - c.entry);
            }
        }
    }
    total
}

// --------------------------------------------------------------------------------------------
// Evaluation
// --------------------------------------------------------------------------------------------

/// When an event happens: its day at its time (the market open when it has none).
fn event_time(ev: &Event, cfg: &Settings) -> Dt {
    combine(ev.day, ev.at.unwrap_or(cfg.market_open), cfg)
}

fn events_within<'a>(events: &'a [Event], now: &Dt, hours_ahead: f64, min_importance: i64, cfg: &Settings) -> Option<(&'a Event, f64)> {
    let end = *now + hours(hours_ahead);
    for ev in events {
        let at = event_time(ev, cfg);
        if ev.importance >= min_importance && *now < at && at <= end {
            return Some((ev, total_seconds(at - *now) / 3600.0));
        }
    }
    None
}

/// Optional inputs of `evaluate_entry` (Python's keyword arguments and their defaults).
#[derive(Clone, Copy, Default)]
pub struct EvalInputs<'a> {
    pub now: Option<Dt>,
    /// "intraday" when None
    pub holding: Option<&'a str>,
    pub settings: Option<&'a EvaluatorSettings>,
    pub hard: Option<&'a HardRules>,
    pub regime: Option<&'a str>,
    pub sigma_forecast: Option<f64>,
    pub events: &'a [Event],
    pub book: Option<&'a Book>,
    pub costs: Option<&'a CostModel>,
    pub news: &'a [NewsItem],
    pub news_rules: Option<&'a NewsRules>,
    pub fall_table: Option<&'a FallResponseTable>,
    pub fall_rules: Option<&'a FallRules>,
    pub premium_model: Option<&'a dyn PremiumModel>,
    /// The order's own SL (negative) and target in rupees, and how long it is held: judged on these instead of the
    /// strategy's exit rules and, for a sold option, the hold to expiry.
    pub plan: Option<(f64, f64, HoldPlan)>,
}

/// Take or skip for one proposed order, with the numbers, the checks, any hard-rule breaches and the reasons.
/// An Err stands for the exceptions Python raises (legs on several expiries, an expiry the chain does not
/// have, too few returns to bootstrap).
pub fn evaluate_entry(
    b: &StrategyBuild,
    priced: &PricedChain,
    bars: &[Bar],
    cfg: &Settings,
    o: &EvalInputs,
) -> Result<EntryVerdict, String> {
    let default_settings;
    let settings = match o.settings {
        Some(s) => s,
        None => {
            default_settings = EvaluatorSettings::default();
            &default_settings
        }
    };
    let default_hard = HardRules::default();
    let hard = o.hard.unwrap_or(&default_hard);
    let default_costs;
    let costs = match o.costs {
        Some(c) => c,
        None => {
            default_costs = CostModel::from_settings(cfg);
            &default_costs
        }
    };
    let book = o.book.copied().unwrap_or_default();
    let holding = o.holding.unwrap_or("intraday");
    let now = localize(o.now.unwrap_or(priced.now), cfg);
    let side = side_of(b);
    let expiry = b.expiry()?;
    let spot = priced.frame.spot;
    let tau = *priced.taus.get(&expiry).ok_or_else(|| format!("{} not in the chain", date_iso(expiry)))?;
    let ratio = priced.futures[&expiry] / spot;
    let rate = priced.rate;
    let ivs: Vec<f64> = b
        .legs
        .iter()
        .map(|c| {
            let iv = priced.current_iv(c.expiry, c.strike, c.kind);
            if finite(iv) {
                iv
            } else {
                c.entry_iv
            }
        })
        .collect();
    let trip = costs.round_trip(&b.legs, b.multiple);
    let premium_paid = py_max(-b.net_premium(), 0.0);

    let mut risk_r = 0.0;
    let (sl, target) = if let Some((sl, target, _)) = o.plan {
        risk_r = sl.abs();
        (-sl.abs(), target)
    } else if side == "buying" {
        risk_r = settings.premium_sl_pct * premium_paid;
        (-risk_r, settings.target_r * risk_r)
    } else {
        let levels = exit_levels(b, cfg)?;
        (levels.sl_gd, levels.target_gd)
    };

    let sessions = match &o.plan {
        Some((_, _, p)) => p.variance_days(),
        None => holding_sessions(b, &now, holding, cfg)?,
    };
    let fine;
    let settings = match &o.plan {
        // an SL close to the price needs a closer look than four steps a session
        Some(_) => {
            fine = EvaluatorSettings { steps_per_session: settings.steps_per_session.max(PLAN_STEPS), ..settings.clone() };
            &fine
        }
        None => settings,
    };
    let default_fall_rules = FallRules::default();
    let fall_rules = o.fall_rules.unwrap_or(&default_fall_rules);
    let mut fall: Option<FallResponse> = None;
    let (mut fall_k, mut fall_scale) = (1i64, 1.0);
    if let Some(table) = o.fall_table {
        let mv = session_move_pct(bars, spot, &date_iso(now.date_naive()));
        if band_of(mv).is_some() {
            fall_k = (sessions.ceil() as i64).clamp(1, 5);
            let f = table.lookup(mv, o.regime);
            let mult = f.vol_median(fall_k);
            if fall_rules.scale_paths && settings.method == "bootstrap" && finite(mult) && mult > 1.0 {
                fall_scale = mult;
            }
            fall = Some(f);
        }
    }
    let mut rng = NpRng::new(settings.seed);
    let paths = simulate_spot(spot, sessions, bars, settings, &mut rng, fall_scale)?;
    let steps = paths.steps;
    let mut taus = Vec::with_capacity(steps);
    let mut acc = 0.0;
    for &y in &paths.step_years {
        acc += match &o.plan {
            Some((_, _, p)) => p.years() / steps as f64,
            None => y,
        };
        taus.push(np_maximum(tau - acc, 0.0));
    }
    let mut gd = path_values(b, &paths, &taus, ratio, rate, &ivs);
    for x in gd.iter_mut() {
        *x -= trip;
    }

    let n = paths.paths;
    let mut fin = Vec::with_capacity(n);
    let (mut n_sl, mut n_target, mut n_balance) = (0usize, 0usize, 0usize);
    for row in gd.chunks(steps) {
        let first_sl = row.iter().position(|&x| x <= sl).unwrap_or(steps);
        let first_target = row.iter().position(|&x| x >= target).unwrap_or(steps);
        let stop_at = first_sl.min(first_target).min(steps - 1);
        fin.push(row[stop_at]);
        n_sl += (first_sl < first_target) as usize;
        n_target += (first_target < first_sl) as usize;
        n_balance += row.iter().any(|&x| x >= 0.0) as usize;
    }
    let nf = n as f64;
    let worst_k = 1i64.max(py_round_int(n as f64 * (1.0 - settings.tail))) as usize;
    let mut sorted = fin.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let tail_loss = np_mean(&sorted[..worst_k.min(sorted.len())]);
    let wins: Vec<f64> = fin.iter().copied().filter(|&x| x > 0.0).collect();
    let losses: Vec<f64> = fin.iter().copied().filter(|&x| x <= 0.0).collect();

    let margin_used = if side == "selling" { margin_estimate(b, spot, tau, rate, cfg, None).total } else { premium_paid };
    let (mp, ml) = extremes(b)?;
    let window_days = sessions; // Python: sessions * (24.0 / 24.0)
    let loss_mean = if losses.is_empty() { f64::NAN } else { np_mean(&losses) };
    let mut numbers = EvalNumbers {
        paths: n,
        sessions,
        method: settings.method.clone(),
        prob_profit: fin.iter().filter(|&&x| x > 0.0).count() as f64 / nf,
        prob_sl: n_sl as f64 / nf,
        prob_target: n_target as f64 / nf,
        expected_value: np_mean(&fin),
        median: np_median(&fin),
        best_case: sorted.last().copied().unwrap_or(f64::NAN),
        worst_case: sorted.first().copied().unwrap_or(f64::NAN),
        tail_loss,
        margin_used,
        max_profit: if finite(mp) { Some(mp) } else { None },
        max_loss: if finite(ml) { Some(ml) } else { None },
        sl_gd: sl,
        target_gd: target,
        planned_risk_reward: if sl != 0.0 { target / sl.abs() } else { f64::NAN },
        win_loss_ratio: if !wins.is_empty() && !losses.is_empty() && loss_mean != 0.0 {
            np_mean(&wins) / loss_mean.abs()
        } else {
            f64::NAN
        },
        costs: trip,
        buy: None,
        fall_response: None,
        premium_model: None,
        planned_loss: f64::NAN,
    };
    if fin.iter().any(|x| x.is_nan()) {
        // numpy's max/min propagate NaN
        numbers.best_case = f64::NAN;
        numbers.worst_case = f64::NAN;
    }

    let sigma = match o.sigma_forecast {
        Some(s) => s,
        None => recent_sigma(bars, 20),
    };
    // Buy mode extras.
    if side == "buying" {
        let iv_for = |c: &Leg| -> f64 {
            let i = b.legs.iter().position(|x| std::ptr::eq(x, c)).expect("leg of the build");
            ivs[i]
        };
        let prices: Vec<f64> = [-3.0, -2.0, -1.0, 0.0, 1.0, 2.0, 3.0].iter().map(|m| spot * (1.0 + m / 100.0)).collect();
        let mut grid = Vec::with_capacity(42);
        for d in [0.0, window_days] {
            for shift in [-0.02, 0.0, 0.02] {
                let opts = PayoffOpts { iv_for: Some(&iv_for), iv_shift: shift, futures_ratio: Some(ratio), days_ahead: d, ..Default::default() };
                grid.extend(payoff_today(b, &prices, tau, rate, &opts));
            }
        }
        let gmax = quant::util::py_max_iter(grid.iter().copied()).unwrap_or(f64::NAN);
        let gmin = quant::util::py_min_iter(grid.iter().copied()).unwrap_or(f64::NAN);
        numbers.buy = Some(BuyNumbers {
            prob_past_balance_in_window: n_balance as f64 / nf,
            premium_paid,
            premium_at_risk: if is_carry(holding) { premium_paid } else { risk_r },
            scenario_best: gmax - trip,
            scenario_worst: gmin - trip,
            implied_move: implied_move(priced, expiry, Some(window_days)).points,
            forecast_move: if finite(sigma) { forecast_move_points(spot, sigma, window_days) } else { f64::NAN },
        });
    }

    let mut checks = checks(b, priced, side, holding, o.regime, sigma, o.events, &now, sessions, cfg, hard)?;
    if !o.news.is_empty() {
        checks.push(news_check(o.news, &now, o.news_rules));
    }
    if let Some(f) = &fall {
        let mut s = match f.summary() {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        s.insert("sessions".into(), json!(fall_k));
        s.insert("path_scale".into(), fnum(fall_scale));
        numbers.fall_response = Some(Value::Object(s));
        checks.push(fall_check(f, side, b.defined_risk, fall_k, fall_rules));
    }
    if let Some(model) = o.premium_model {
        if let Some(iv_change) = premium_model_numbers(model, b, priced, bars, o.regime, &now, cfg) {
            checks.push(premium_model_check(&iv_change, side, premium_paid, model));
            numbers.premium_model = Some(iv_change);
        }
    }
    let breaches = hard_rules(side, holding, &mut numbers, &book, o.events, &now, cfg, hard, premium_paid, trip);

    let mut reasons = breaches.clone();
    let loss_mag = if ml == f64::NEG_INFINITY { f64::INFINITY } else { ml.abs() };
    if settings.require_profit_ge_loss && loss_mag > mp {
        let loss_str = if !finite(ml) { "unbounded".to_string() } else { fmt_f(loss_mag, 0, false, true) };
        let profit_str = if !finite(mp) { "unbounded".to_string() } else { fmt_f(mp, 0, false, true) };
        reasons.push(format!("max loss ({loss_str}) is greater than max profit ({profit_str})"));
    }
    if numbers.expected_value <= settings.min_ev {
        reasons.push(format!("expected value after costs is {}", fmt_f(numbers.expected_value, 0, false, true)));
    }
    // Buyers lose often and win big: judge them by expectancy, not by how often the SL is touched.
    if side == "selling" && numbers.prob_sl > settings.max_prob_sl {
        reasons.push(format!("chance of hitting the SL is {}", fmt_pct(numbers.prob_sl, 0)));
    }
    reasons.extend(checks.iter().filter(|c| c.status == "fail").map(|c| format!("{}: {}", c.name, c.detail)));
    let take = reasons.is_empty();
    if take {
        reasons.push(format!(
            "expected value {} after costs, {} chance of profit, {} of the SL, tail loss {}",
            fmt_f(numbers.expected_value, 0, false, true),
            fmt_pct(numbers.prob_profit, 0),
            fmt_pct(numbers.prob_sl, 0),
            fmt_f(numbers.tail_loss, 0, false, true)
        ));
        reasons.extend(checks.iter().filter(|c| c.status == "warn").map(|c| format!("{}: {}", c.name, c.detail)));
    }
    Ok(EntryVerdict { take, side, holding: holding.to_string(), numbers, checks, breaches, reasons })
}

/// Annualized root mean square of the last `window` daily returns (Python default 20).
pub fn recent_sigma(bars: &[Bar], window: usize) -> f64 {
    let r = if bars.len() > 2 { log_returns(&bars[bars.len().saturating_sub(window + 1)..]) } else { vec![] };
    if r.is_empty() {
        return f64::NAN;
    }
    let sq: Vec<f64> = r.iter().map(|x| x * x).collect();
    (np_mean(&sq) * TRADING_DAYS_PER_YEAR).sqrt()
}

#[allow(clippy::too_many_arguments)]
fn checks(
    b: &StrategyBuild,
    priced: &PricedChain,
    side: &str,
    holding: &str,
    regime: Option<&str>,
    sigma: f64,
    events: &[Event],
    now: &Dt,
    sessions: f64,
    cfg: &Settings,
    hard: &HardRules,
) -> Result<Vec<Check>, String> {
    let expiry = b.expiry()?;
    let mut out = vec![];
    let iv = atm_iv(priced, expiry);
    if finite(iv) && finite(sigma) {
        let gap = iv - sigma;
        let rich = gap > 0.005;
        let cheap = gap < -0.005;
        let (status, detail) = if side == "selling" {
            (
                if rich { "pass" } else { "warn" },
                format!("IV {} vs forecast {} ({})", fmt_pct(iv, 1), fmt_pct(sigma, 1), if rich { "rich: suits sellers" } else { "not rich" }),
            )
        } else {
            let word = if cheap {
                "cheap: suits buyers"
            } else if rich {
                "rich: premium priced in"
            } else {
                "fair"
            };
            (if !rich { "pass" } else { "warn" }, format!("IV {} vs forecast {} ({})", fmt_pct(iv, 1), fmt_pct(sigma, 1), word))
        };
        out.push(Check::new("IV vs forecast", status, detail));
    }
    if let Some(regime) = regime.filter(|r| !r.is_empty()) {
        let (status, detail) = if side == "selling" {
            match regime {
                "calm" => ("pass", "calm regime suits selling".to_string()),
                "trending" => ("warn", "trending regime: prefer a credit spread in the trend".to_string()),
                _ if b.defined_risk => ("warn", "stressed regime: defined risk only".to_string()),
                _ => ("fail", "stressed regime: no open-risk selling".to_string()),
            }
        } else if regime == "calm" {
            ("warn", "calm regime: a sideways market with no catalyst suggests no buy".to_string())
        } else {
            ("pass", format!("{regime} regime suits buying"))
        };
        out.push(Check::new("Regime fit", status, detail));
    }
    let (wall, trough) = density_levels(&priced.frame, Some(expiry));
    if finite(wall) && finite(trough) {
        if side == "selling" {
            let inside = b.legs.iter().any(|c| {
                c.side == INVERSE && ((c.kind == Kind::Upper && c.strike < wall) || (c.kind == Kind::Lower && c.strike > trough))
            });
            out.push(Check::new(
                "Chain walls",
                if inside { "warn" } else { "pass" },
                if inside {
                    "issued strikes inside the call wall and trough".into()
                } else {
                    "issued strikes at or beyond the call wall and trough".into()
                },
            ));
        } else {
            let ups: Vec<&Leg> = b.legs.iter().filter(|c| c.side == DIRECT && c.kind == Kind::Upper).collect();
            let downs: Vec<&Leg> = b.legs.iter().filter(|c| c.side == DIRECT && c.kind == Kind::Lower).collect();
            let mx = |v: &[&Leg], f: fn(&Leg) -> f64| quant::util::py_max_iter(v.iter().map(|c| f(c))).unwrap_or(f64::NAN);
            let mn = |v: &[&Leg], f: fn(&Leg) -> f64| quant::util::py_min_iter(v.iter().map(|c| f(c))).unwrap_or(f64::NAN);
            let spot = priced.frame.spot;
            let blocked = (!ups.is_empty() && spot < wall && wall < mx(&ups, |c| c.strike) + mx(&ups, |c| c.entry))
                || (!downs.is_empty() && mn(&downs, |c| c.strike) - mx(&downs, |c| c.entry) < trough && trough < spot);
            out.push(Check::new(
                "Chain walls",
                if blocked { "warn" } else { "pass" },
                if blocked {
                    "a call wall or trough stands before the breakeven".into()
                } else {
                    "no call wall or trough before the breakeven".into()
                },
            ));
        }
    }
    let window_end = *now + days(sessions);
    let ev = events_within(events, now, total_seconds(window_end - *now) / 3600.0, hard.min_event_importance, cfg);
    out.push(match ev {
        Some((ev, _)) => Check::new("Event calendar", "warn", format!("{} on {} falls inside the holding window", ev.title, date_iso(ev.day))),
        None => Check::new("Event calendar", "pass", "no major event in the window".into()),
    });
    let days_left = priced.taus[&expiry] * 365.0;
    let (status, detail) = if side == "selling" {
        let status = if days_left < 0.5 { "warn" } else { "pass" };
        (status, format!("{} days to expiry{}", fmt_f(days_left, 1, false, false), if status == "warn" { ": gamma risk is high" } else { "" }))
    } else {
        let need = sessions + if is_carry(holding) { 2.0 } else { 0.0 };
        let status = if days_left < need { "warn" } else { "pass" };
        (status, format!("{} days to expiry{}", fmt_f(days_left, 1, false, false), if status == "warn" { " is too close for this hold" } else { "" }))
    };
    out.push(Check::new("Time to expiry", status, detail));
    Ok(out)
}

/// Python's `headline[:n]` (characters, not bytes).
pub fn chars(text: &str, n: usize) -> &str {
    match text.char_indices().nth(n) {
        Some((i, _)) => &text[..i],
        None => text,
    }
}

/// Step 15: news can only turn a take into a skip. A major headline in the window fails the check.
pub fn news_check(news: &[NewsItem], now: &Dt, rules: Option<&NewsRules>) -> Check {
    let default = NewsRules::default();
    let rules = rules.unwrap_or(&default);
    let f = news_features(news, now, Some(rules));
    let latest = &f["latest_major"];
    if latest.is_object() {
        let ts = parse_dt(latest.s("ts").unwrap_or(""), dcore::default_settings()).unwrap_or(*now);
        let ago = total_seconds(*now - ts) / 60.0;
        return Check::new(
            "News",
            "fail",
            format!(
                "major headline {} min ago ({}, sentiment {}): {}; no new trades on news",
                fmt_f(ago, 0, false, false),
                latest.s("topic").unwrap_or(""),
                fmt_f(latest.f("sentiment").unwrap_or(f64::NAN), 2, true, false),
                chars(latest.s("headline").unwrap_or(""), 90)
            ),
        );
    }
    let count = f.i("count").unwrap_or(0);
    let min_s = f.f("min_sentiment").unwrap_or(0.0);
    if count != 0 && min_s <= -rules.min_sentiment {
        return Check::new(
            "News",
            "warn",
            format!("{count} headlines in the last {} h, the most adverse at {}", fmt_g(rules.window_hours), fmt_f(min_s, 2, true, false)),
        );
    }
    Check::new("News", "pass", format!("{count} headlines in the last {} h, none major", fmt_g(rules.window_hours)))
}

/// Step 7: what usually follows a fall like today's. Selling is warned (open risk can fail); buyers are told
/// when the usual reaction suits them or works against them.
pub fn fall_check(fall: &FallResponse, side: &str, defined_risk: bool, sessions: i64, rules: &FallRules) -> Check {
    let (mult, vix) = (fall.vol_median(sessions), fall.vix_median());
    let text = fall.text(sessions);
    if !(finite(mult) || finite(vix)) {
        return Check::new("Fall response", "pass", text);
    }
    let rising = (finite(mult) && mult >= rules.warn_multiple) || (finite(vix) && vix >= rules.vix_warn_points);
    if side == "selling" {
        if finite(mult) && mult >= rules.fail_multiple && !defined_risk {
            return Check::new("Fall response", "fail", text + ": no open-risk selling");
        }
        if rising {
            return Check::new("Fall response", "warn", text + if !defined_risk { ": defined risk only" } else { "" });
        }
        return Check::new("Fall response", "pass", text + ": no strong reaction expected");
    }
    if finite(vix) && vix <= -rules.vix_warn_points {
        return Check::new("Fall response", "warn", text + ": IV usually eases, the premium may fall");
    }
    Check::new("Fall response", "pass", text + if rising { ": volatility usually rises, suits buyers" } else { "" })
}

/// Step 9: predicted IV change of each leg over the model's step, and what it does to the trade's value with
/// the spot unchanged (vega times the change).
pub fn premium_model_numbers(
    model: &dyn PremiumModel,
    b: &StrategyBuild,
    priced: &PricedChain,
    bars: &[Bar],
    regime: Option<&str>,
    now: &Dt,
    cfg: &Settings,
) -> Option<PremiumNumbers> {
    let preds = model.predict_legs(&b.legs, priced, bars, regime, now, cfg).ok()?;
    if preds.is_empty() {
        return None;
    }
    let mut value_change = 0.0;
    let mut used = vec![];
    for (c, pred) in b.legs.iter().zip(&preds) {
        let Some(pred) = *pred else { continue };
        let sens = priced.row(c.expiry, c.strike, c.kind).and_then(|p| p.sens);
        let Some(sens) = sens else { continue };
        if !finite(pred) {
            continue;
        }
        // vega is per IV point; the prediction is in IV units.
        value_change += ((c.side * c.units * b.multiple) as f64) * sens.vega * pred / IV_POINT;
        used.push(PremiumLeg { strike: c.strike, kind: c.kind, side: c.side, iv_change: pred });
    }
    if used.is_empty() {
        return None;
    }
    let all: Vec<f64> = used.iter().map(|u| u.iv_change).collect();
    let direct: Vec<f64> = used.iter().filter(|u| u.side == DIRECT).map(|u| u.iv_change).collect();
    Some(PremiumNumbers {
        legs: used,
        value_change,
        step_sessions: model.ahead(),
        mean_iv_change: np_mean(&all),
        direct_iv_change: if direct.is_empty() { f64::NAN } else { np_mean(&direct) },
    })
}

pub fn premium_model_check(numbers: &PremiumNumbers, side: &str, premium_paid: f64, model: &dyn PremiumModel) -> Check {
    let change = numbers.value_change;
    let iv_pts = numbers.mean_iv_change / IV_POINT;
    let step = model.ahead();
    let span = format!("next {step} session{}", if step > 1 { "s" } else { "" });
    if side == "buying" {
        let share = if premium_paid > 0.0 { change / premium_paid } else { f64::NAN };
        let text = format!(
            "IV {} pts over the {span}: premium {} with the spot unchanged",
            fmt_f(iv_pts, 2, true, false),
            fmt_f(change, 0, true, true)
        );
        if finite(share) && share <= -model.fail_share() {
            return Check::new("Premium model", "fail", text + &format!(" ({} of the premium paid): premium expected to fall", fmt_pct(share, 1)));
        }
        if finite(share) && share <= -model.warn_share() {
            return Check::new("Premium model", "warn", text + &format!(" ({} of the premium paid)", fmt_pct(share, 1)));
        }
        return Check::new("Premium model", "pass", text);
    }
    let text = format!(
        "IV {} pts over the {span}: trade value {} with the spot unchanged",
        fmt_f(iv_pts, 2, true, false),
        fmt_f(change, 0, true, true)
    );
    Check::new("Premium model", if change < 0.0 { "warn" } else { "pass" }, text)
}

#[allow(clippy::too_many_arguments)]
fn hard_rules(
    side: &str,
    holding: &str,
    numbers: &mut EvalNumbers,
    book: &Book,
    events: &[Event],
    now: &Dt,
    cfg: &Settings,
    hard: &HardRules,
    premium_paid: f64,
    trip: f64,
) -> Vec<String> {
    let mut breaches = vec![];
    let planned = if side == "buying" && is_carry(holding) {
        premium_paid + trip // a gap can skip the SL
    } else {
        py_max(numbers.sl_gd.abs(), py_min(numbers.tail_loss, 0.0).abs())
    };
    numbers.planned_loss = planned;
    if planned > hard.max_loss_per_trade {
        breaches.push(format!(
            "maximum loss per trade: planned {} is above {}",
            fmt_f(planned, 0, false, true),
            fmt_f(hard.max_loss_per_trade, 0, false, true)
        ));
    }
    let day_loss = py_max(-book.realized_today, 0.0) + py_max(book.open_loss, 0.0) + planned;
    if day_loss > hard.max_loss_per_day {
        breaches.push(format!(
            "maximum loss per day: {} with this trade is above {}",
            fmt_f(day_loss, 0, false, true),
            fmt_f(hard.max_loss_per_day, 0, false, true)
        ));
    }
    let used = (book.open_margin + numbers.margin_used) / hard.capital;
    if used > hard.max_margin_use {
        breaches.push(format!("maximum margin use: {} of capital is above {}", fmt_pct(used, 0), fmt_pct(hard.max_margin_use, 0)));
    }
    if let Some((ev, hrs)) = events_within(events, now, hard.event_blackout_hours, hard.min_event_importance, cfg) {
        breaches.push(format!("no new trades before {} on {} ({} hours away)", ev.title, date_iso(ev.day), fmt_f(hrs, 0, false, false)));
    }
    breaches
}

// --------------------------------------------------------------------------------------------
// Review against how trades ended
// --------------------------------------------------------------------------------------------

fn verdict_stats(xs: &[f64]) -> Value {
    if xs.is_empty() {
        return json!({"trades": 0, "expectancy": Value::Null, "win_rate": Value::Null});
    }
    let wins: Vec<f64> = xs.iter().map(|&x| if x > 0.0 { 1.0 } else { 0.0 }).collect();
    json!({"trades": xs.len(), "expectancy": fnum(np_mean(xs)), "win_rate": fnum(np_mean(&wins))})
}

/// pairs of (took, final P and L). Do the verdicts line up with how the trades ended? (NaN is null.)
pub fn review_verdicts(pairs: &[(bool, f64)]) -> Value {
    let take: Vec<f64> = pairs.iter().filter(|p| p.0).map(|p| p.1).collect();
    let skip: Vec<f64> = pairs.iter().filter(|p| !p.0).map(|p| p.1).collect();
    let agree: Vec<f64> = pairs.iter().map(|&(t, gd)| if (t && gd > 0.0) || (!t && gd <= 0.0) { 1.0 } else { 0.0 }).collect();
    json!({"take": verdict_stats(&take), "skip": verdict_stats(&skip),
           "agreement": if agree.is_empty() { Value::Null } else { fnum(np_mean(&agree)) }, "trades": pairs.len()})
}

/// A build from stored legs (`[{"kind", "strike", "expiry", "side", "units", "entry", "entry_iv"}]`; Python
/// defaults key "stored", title "Stored trade", spot and futures NaN).
pub fn build_from_legs(legs: &[Value], multiple: i64, key: &str, title: &str, spot: f64, futures: f64) -> Result<StrategyBuild, String> {
    let mut comps = Vec::with_capacity(legs.len());
    for c in legs {
        let kind = Kind::from_value(&c["kind"])?;
        let strike = dcore::model::as_float(&c["strike"]);
        let expiry_text = match &c["expiry"] {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        let expiry = NaiveDate::parse_from_str(chars(&expiry_text, 10), "%Y-%m-%d").map_err(|e| e.to_string())?;
        let side = match &c["side"] {
            Value::String(s) if s == "direct" || s == "1" => DIRECT,
            Value::Number(n) if n.as_f64() == Some(1.0) => DIRECT,
            Value::Bool(true) => DIRECT,
            _ => INVERSE,
        };
        let units = match &c["units"] {
            Value::Number(n) => n.as_i64().unwrap_or_else(|| n.as_f64().unwrap_or(0.0) as i64),
            Value::String(s) => s.trim().parse().map_err(|_| format!("invalid units {s:?}"))?,
            _ => return Err("units missing".into()),
        };
        let entry = dcore::model::as_float(&c["entry"]);
        let entry_iv = match c.get("entry_iv") {
            Some(v) if dcore::pyjson::truthy(v) => dcore::model::as_float(v),
            _ => f64::NAN,
        };
        comps.push(Leg::new(kind, strike, expiry, side, units, entry, entry_iv));
    }
    Ok(StrategyBuild {
        key: key.to_string(),
        title: title.to_string(),
        legs: comps,
        multiple,
        exit: ExitRules::new(0.5, 0.5, 30),
        defined_risk: false,
        spot_at_build: spot,
        futures_at_build: futures,
        built_at: None,
    })
}

/// A stored daily bar as the bar the models read.
pub fn bar_of(d: &store::telemetry::DailyBar) -> Bar {
    Bar {
        day: d.day.clone(),
        open: d.open.unwrap_or(f64::NAN),
        high: d.high.unwrap_or(f64::NAN),
        low: d.low.unwrap_or(f64::NAN),
        close: d.close.unwrap_or(f64::NAN),
        vix_close: d.vix_close,
        source: d.source.clone().unwrap_or_default(),
    }
}

/// Re-evaluate every exited simulator trade in the store at its entry and compare with how it ended.
pub fn review_simulator_trades(
    store: &store::telemetry::TelemetryStore,
    bars: &[Bar],
    cfg: &Settings,
    settings: Option<&EvaluatorSettings>,
    hard: Option<&HardRules>,
) -> Result<Value, String> {
    let rows: Vec<(String, Option<String>, String, String, f64, String)> = {
        let conn = store.conn();
        let mut st = conn
            .prepare("SELECT opened_local, market_state, legs, strategy, gd, trade_id FROM sim_trades WHERE status = 'exited'")
            .map_err(|e| e.to_string())?;
        let out = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get::<_, Option<f64>>(4)?.unwrap_or(f64::NAN), r.get(5)?)))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        out
    };
    let mut pairs = vec![];
    let mut details = vec![];
    for (opened_local, market_state, legs_text, strategy, gd, trade_id) in rows {
        let opened = parse_dt(&opened_local, cfg).ok_or_else(|| format!("bad time {opened_local:?}"))?;
        let Some(hit) = store.replay_chain(&opened, None, &store::telemetry::CAPTURE_KINDS).map_err(|e| e.to_string())? else {
            continue;
        };
        let priced = price_chain(&hit.frame, cfg, Some(opened), "black-76")?;
        let state: Value = serde_json::from_str(market_state.as_deref().filter(|s| !s.is_empty()).unwrap_or("{}")).map_err(|e| e.to_string())?;
        let legs: Vec<Value> = serde_json::from_str(&legs_text).map_err(|e| e.to_string())?;
        let first_expiry = legs
            .first()
            .and_then(|c| c["expiry"].as_str())
            .and_then(|s| NaiveDate::parse_from_str(chars(s, 10), "%Y-%m-%d").ok());
        let futures = first_expiry.and_then(|h| priced.futures.get(&h).copied()).unwrap_or(f64::NAN);
        let b = build_from_legs(&legs, cfg.unit_multiple, &strategy, &strategy, hit.frame.spot, futures)?;
        if !b.expiry().map(|h| priced.taus.contains_key(&h)).unwrap_or(false) {
            continue;
        }
        let day = date_iso(opened.date_naive());
        let past: Vec<Bar> = bars.iter().filter(|x| x.day.as_str() < day.as_str()).cloned().collect();
        if past.len() < 10 {
            continue;
        }
        let holding = state.s("holding").unwrap_or("intraday").to_string();
        let v = evaluate_entry(
            &b,
            &priced,
            &past,
            cfg,
            &EvalInputs { now: Some(opened), holding: Some(&holding), settings, hard, ..Default::default() },
        )?;
        pairs.push((v.take, gd));
        details.push(json!({"trade_id": trade_id, "take": v.take, "gd": fnum(gd), "expected_value": fnum(v.numbers.expected_value)}));
    }
    let mut out = review_verdicts(&pairs);
    out["details"] = Value::Array(details);
    Ok(out)
}
