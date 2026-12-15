//! Step 14: overnight (BTST) decision (overnight.py).
//!
//! Shortly before the close, every trade that would be held overnight gets a plan for the night: sold trades
//! hold, hedge (add a protective leg beyond an issued strike) or exit; bought trades hold, book part or exit.
//! The trade is revalued at the next open for every gap in the conditioned sample of the gap model
//! (regime, close strength, an event next session, a long break and the cues), rescaled to today's VIX.

use std::collections::HashMap;

use chrono::{Duration, NaiveTime};
use dcore::clock::{combine, next_operating_day, session_bounds, tau_years, total_seconds, Dt, Holidays};
use dcore::config::Settings;
use dcore::costs::CostModel;
use dcore::model::{finite, Event, Kind};
use dcore::num::{np_maximum, np_mean, np_std, py_max, py_round, py_round_int};
use dcore::pyjson::fnum;
use quant::pricing::{black_76_value, black_76_value_array, PricedChain, PricedRow};
use quant::regime::{regime_model_for, regime_observations, top_regime, HiddenMarkovModel, REGIMES};
use quant::util::{fmt_f, fmt_pct, Bar, DayMap};
use quant::volatility::rule_regime_default;
use serde_json::{json, Map, Value};
use strat::buyer::CARRY_HOLDINGS;
use strat::carry::{close_strength, cue_lean, gap_model_for, strength_bin, Cue, GapCond, GapModel};
use strat::strategies::{Leg, StrategyBuild, DIRECT, INVERSE};

use crate::evaluator::Book;

pub fn actions(side: &str) -> [&'static str; 3] {
    if side == "selling" {
        ["hold", "hedge", "exit"]
    } else {
        ["hold", "book_part", "exit"]
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct OvernightRules {
    /// decision time, before the pre-close
    pub decide_at: NaiveTime,
    /// tail loss = mean of the worst 5 percent of gaps
    pub tail_q: f64,
    // Sellers
    /// chance of a gap straight through the SL
    pub max_through_sl: f64,
    /// tail loss allowed, in units of the planned loss at SL
    pub tail_sl_multiple: f64,
    /// premium kept by holding (mean change) must reach this
    pub min_hold_ev: f64,
    /// a major event next session: hedge or exit
    pub no_naked_hold_into_event: bool,
    /// protective leg this many strikes beyond the issued strike
    pub hedge_steps: i64,
    /// VIX up this much today halves the SL-gap allowance
    pub vix_jump_points: f64,
    /// open margin over capital above this: no naked hold
    pub max_margin_share: f64,
    // Buyers
    pub buyer_min_ev: f64,
    pub book_fraction: f64,
    pub min_fav_prob: f64,
    /// a gap counts as favourable beyond this many percent
    pub favourable_pct: f64,
    // Revaluation
    /// IV up half a point for each percent the spot gaps down
    pub iv_rise_per_pct_fall: f64,
    /// IV lost on an ordinary night
    pub night_iv_drop: f64,
    /// IV lost after a major event that has passed
    pub event_iv_drop: f64,
    pub cue_band: f64,
    pub min_records: usize,
}

impl Default for OvernightRules {
    fn default() -> Self {
        OvernightRules {
            decide_at: NaiveTime::from_hms_opt(15, 10, 0).expect("time"),
            tail_q: 0.05,
            max_through_sl: 0.20,
            tail_sl_multiple: 2.0,
            min_hold_ev: 0.0,
            no_naked_hold_into_event: true,
            hedge_steps: 4,
            vix_jump_points: 3.0,
            max_margin_share: 0.5,
            buyer_min_ev: 0.0,
            book_fraction: 0.5,
            min_fav_prob: 0.35,
            favourable_pct: 0.25,
            iv_rise_per_pct_fall: 0.005,
            night_iv_drop: 0.002,
            event_iv_drop: 0.02,
            cue_band: 0.001,
            min_records: 15,
        }
    }
}

impl OvernightRules {
    /// Python's `__post_init__` checks.
    pub fn validate(self) -> Result<OvernightRules, String> {
        if !(0.0 < self.tail_q && self.tail_q < 0.5) {
            return Err("tail_q must be between 0 and 0.5".into());
        }
        if !(0.0 < self.book_fraction && self.book_fraction < 1.0) {
            return Err("book_fraction must be between 0 and 1".into());
        }
        Ok(self)
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct OvernightDecision {
    pub trade_id: String,
    pub side: String,
    pub action: &'static str,
    pub reasons: Vec<String>,
    pub numbers: Map<String, Value>,
    /// legs to add for an hedge
    pub hedge: Vec<Leg>,
    pub book_fraction: f64,
}

/// [`OvernightDecision`] as saved.
#[derive(serde::Deserialize)]
struct DecisionS {
    trade_id: String,
    side: String,
    action: String,
    reasons: Vec<String>,
    numbers: Map<String, Value>,
    hedge: Vec<Leg>,
    book_fraction: f64,
}

impl<'de> serde::Deserialize<'de> for OvernightDecision {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        let d = DecisionS::deserialize(de)?;
        let action = ["hold", "hedge", "exit", "book_part"]
            .into_iter()
            .find(|a| *a == d.action)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown overnight action {:?}", d.action)))?;
        Ok(OvernightDecision { trade_id: d.trade_id, side: d.side, action, reasons: d.reasons, numbers: d.numbers, hedge: d.hedge, book_fraction: d.book_fraction })
    }
}

impl OvernightDecision {
    fn new(trade_id: &str, side: &str, action: &'static str, reasons: Vec<String>, numbers: Map<String, Value>) -> Self {
        OvernightDecision { trade_id: trade_id.into(), side: side.into(), action, reasons, numbers, hedge: vec![], book_fraction: 0.0 }
    }

    pub fn summary(&self) -> Value {
        json!({"trade_id": self.trade_id, "side": self.side, "action": self.action, "reasons": self.reasons,
               "numbers": Value::Object(self.numbers.clone()),
               "hedge": self.hedge.iter().map(Leg::to_dict).collect::<Vec<_>>(), "book_fraction": fnum(self.book_fraction)})
    }
}

/// The fields of the simulator's `Position` the overnight plan reads.
pub trait NightPosition {
    fn trade_id(&self) -> &str;
    /// "selling" or "buying"
    fn family(&self) -> &str;
    fn holding(&self) -> &str;
    fn build(&self) -> &StrategyBuild;
    fn units_open(&self) -> &[i64];
    /// `pos.last_mark.gd` (None without a mark)
    fn last_gd(&self) -> Option<f64>;
    /// +1, -1 or 0 (`pos.direction or 0`)
    fn direction(&self) -> i64;
    fn sl_gd(&self) -> f64;
    fn original_sl_gd(&self) -> f64;
    fn status(&self) -> &str;
}

/// A plain position state (what the plan reads, without the simulator).
#[derive(Clone, Debug, PartialEq)]
pub struct NightPositionState {
    pub trade_id: String,
    pub family: String,
    pub holding: String,
    pub build: StrategyBuild,
    pub units_open: Vec<i64>,
    pub last_gd: Option<f64>,
    pub direction: i64,
    pub sl_gd: f64,
    pub original_sl_gd: f64,
    pub status: String,
}

impl NightPosition for NightPositionState {
    fn trade_id(&self) -> &str {
        &self.trade_id
    }
    fn family(&self) -> &str {
        &self.family
    }
    fn holding(&self) -> &str {
        &self.holding
    }
    fn build(&self) -> &StrategyBuild {
        &self.build
    }
    fn units_open(&self) -> &[i64] {
        &self.units_open
    }
    fn last_gd(&self) -> Option<f64> {
        self.last_gd
    }
    fn direction(&self) -> i64 {
        self.direction
    }
    fn sl_gd(&self) -> f64 {
        self.sl_gd
    }
    fn original_sl_gd(&self) -> f64 {
        self.original_sl_gd
    }
    fn status(&self) -> &str {
        &self.status
    }
}

// --------------------------------------------------------------------------------------------
// Revaluation at the next open
// --------------------------------------------------------------------------------------------

pub fn next_open(now: &Dt, cfg: &Settings, holidays: &Holidays) -> Dt {
    let day = next_operating_day(now.date_naive(), holidays);
    session_bounds(day, cfg).0 + Duration::minutes(cfg.post_open_minutes)
}

fn tau_of(c: &Leg, priced: &PricedChain, now: &Dt, cfg: &Settings) -> f64 {
    match priced.taus.get(&c.expiry) {
        Some(&t) => t,
        None => tau_years(now, c.expiry, cfg),
    }
}

fn iv_of(c: &Leg, priced: &PricedChain) -> f64 {
    let iv = priced.current_iv(c.expiry, c.strike, c.kind);
    if finite(iv) {
        iv
    } else {
        c.entry_iv
    }
}

/// Change in value (currency) of the open legs from now to the next open, one per gap. `iv_shift` has one
/// value per gap or a single value for all.
#[allow(clippy::too_many_arguments)]
pub fn overnight_change(
    legs: &[Leg],
    units: &[i64],
    multiple: i64,
    priced: &PricedChain,
    now: &Dt,
    gaps: &[f64],
    night_days: f64,
    iv_shift: &[f64],
    cfg: &Settings,
) -> Vec<f64> {
    let (spot, rate) = (priced.frame.spot, priced.rate);
    let mut out = vec![0.0; gaps.len()];
    let a1: Vec<f64> = gaps.iter().map(|g| spot * g.exp()).collect();
    for (c, &u) in legs.iter().zip(units) {
        if u <= 0 {
            continue;
        }
        let tau0 = tau_of(c, priced, now, cfg);
        let tau1 = tau0 - night_days / cfg.year_days;
        let iv0 = iv_of(c, priced);
        let v0 = black_76_value(spot * (rate * tau0).exp(), c.strike, tau0, iv0, rate, c.kind);
        let t1 = py_max(tau1, 0.0);
        let grow = (rate * t1).exp();
        let fwd: Vec<f64> = a1.iter().map(|a| a * grow).collect();
        let ivs: Vec<f64> = (0..gaps.len())
            .map(|i| np_maximum(iv0 + if iv_shift.len() == 1 { iv_shift[0] } else { iv_shift[i] }, 0.03))
            .collect();
        let v1 = black_76_value_array(&fwd, c.strike, t1, &ivs, rate, c.kind);
        let qty = (c.side * u * multiple) as f64;
        for (o, v) in out.iter_mut().zip(v1) {
            *o += qty * (v - v0);
        }
    }
    out
}

fn tail(x: &[f64], q: f64) -> f64 {
    let k = 1i64.max(py_round_int(x.len() as f64 * q)) as usize;
    let mut s = x.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    np_mean(&s[..k.min(s.len())])
}

fn exit_cost<P: NightPosition + ?Sized>(pos: &P, priced: &PricedChain, now: &Dt, costs: &CostModel, cfg: &Settings) -> f64 {
    let mut total = 0.0;
    let b = pos.build();
    for (c, &u) in b.legs.iter().zip(pos.units_open()) {
        if u <= 0 {
            continue;
        }
        let px = match priced.row(c.expiry, c.strike, c.kind) {
            Some(row) if finite(row.market_value) => row.market_value,
            _ => {
                let t = tau_of(c, priced, now, cfg);
                black_76_value(priced.frame.spot * (priced.rate * t).exp(), c.strike, t, iv_of(c, priced), priced.rate, c.kind)
            }
        };
        let options = (u * b.multiple) as f64;
        total += costs.order_cost(px, options) + (costs.fill(px, c.side == INVERSE) - px).abs() * options;
    }
    total
}

fn iv_row(row: &PricedRow) -> f64 {
    if finite(row.iv) {
        row.iv
    } else {
        row.curve_iv
    }
}

/// A bought leg `steps` strikes beyond each issued strike that has no protection yet, priced at the ask (the
/// touch) for the same units.
pub fn protective_legs<P: NightPosition + ?Sized>(pos: &P, priced: &PricedChain, steps: i64) -> Result<Vec<Leg>, String> {
    let mut out = vec![];
    let b = pos.build();
    let expiry = b.expiry()?;
    let comps: Vec<(&Leg, i64)> = b.legs.iter().zip(pos.units_open()).filter(|(_, u)| **u > 0).map(|(c, u)| (c, *u)).collect();
    let mut strikes: Vec<f64> = priced.rows_of(expiry, None).iter().map(|r| r.row.strike).collect();
    strikes.sort_by(|a, b| a.total_cmp(b));
    strikes.dedup();
    if strikes.len() < 2 {
        return Ok(out);
    }
    let step = strikes.windows(2).map(|w| w[1] - w[0]).fold(f64::INFINITY, |a, d| if d < a { d } else { a });
    for &(c, u) in &comps {
        if c.side != INVERSE {
            continue;
        }
        let beyond = |n: f64| if c.kind == Kind::Upper { n > c.strike } else { n < c.strike };
        if comps.iter().any(|(d, du)| *du > 0 && d.side == DIRECT && d.kind == c.kind && beyond(d.strike)) {
            continue;
        }
        let aim = c.strike + (if c.kind == Kind::Upper { steps } else { -steps }) as f64 * step;
        let mut strike = strikes[0];
        for &n in &strikes[1..] {
            if (n - aim).abs() < (strike - aim).abs() {
                strike = n;
            }
        }
        if !beyond(strike) {
            continue;
        }
        let Some(row) = priced.row(expiry, strike, c.kind) else { continue };
        let price = if finite(row.row.ask) && row.row.ask > 0.0 { row.row.ask } else { row.market_value };
        if !(finite(price) && price > 0.0) {
            continue;
        }
        out.push(Leg::new(c.kind, strike, expiry, DIRECT, u, price, iv_row(row)));
    }
    Ok(out)
}

// --------------------------------------------------------------------------------------------
// Decision
// --------------------------------------------------------------------------------------------

fn event_in<'a>(events: &'a [Event], start: &Dt, end: &Dt, cfg: &Settings, min_importance: i64) -> Option<&'a Event> {
    for ev in events {
        if ev.importance < min_importance {
            continue;
        }
        let at = combine(ev.day, ev.at.unwrap_or(cfg.market_open), cfg);
        if *start < at && at <= *end {
            return Some(ev);
        }
    }
    None
}

/// Optional inputs of `overnight_decision` (Python's keyword arguments).
#[derive(Clone, Copy, Default)]
pub struct NightInputs<'a> {
    /// today's bar so far (high, low, close are read)
    pub today: Option<&'a Bar>,
    pub events: &'a [Event],
    pub holidays: Option<&'a Holidays>,
    /// today's cues
    pub cues: Option<&'a Cue>,
    /// `bars[-1]["us_close"]`: the US close stored with the last bar, when the bars carry one
    pub last_us_close: Option<f64>,
    pub regime: Option<&'a str>,
    pub rules: Option<&'a OvernightRules>,
    pub costs: Option<&'a CostModel>,
    pub book: Option<&'a Book>,
    pub capital: Option<f64>,
    /// the title of a major headline today (step 15), treated like an event
    pub news_alert: Option<&'a str>,
}

/// Plan for one trade for the coming night. An Err stands for Python's exceptions (legs on several expiries).
pub fn overnight_decision<P: NightPosition + ?Sized>(
    pos: &P,
    priced: &PricedChain,
    now: &Dt,
    gap_model: &GapModel,
    bars: &[Bar],
    cfg: &Settings,
    o: &NightInputs,
) -> Result<OvernightDecision, String> {
    let default_rules = OvernightRules::default();
    let rules = o.rules.unwrap_or(&default_rules);
    let default_costs = CostModel::from_settings(cfg);
    let costs = o.costs.unwrap_or(&default_costs);
    let no_holidays = Holidays::new();
    let holidays = o.holidays.unwrap_or(&no_holidays);
    let side = pos.family();
    let expiry = pos.build().expiry()?;
    let nxt_open = next_open(now, cfg, holidays);
    let night_days = total_seconds(nxt_open - *now) / 86400.0;
    if session_bounds(expiry, cfg).1 <= nxt_open {
        return Ok(OvernightDecision::new(pos.trade_id(), side, "none", vec!["the expiry is today: no night to plan".into()], Map::new()));
    }
    if side == "buying" && !CARRY_HOLDINGS.contains(&pos.holding()) {
        return Ok(OvernightDecision::new(pos.trade_id(), side, "none", vec!["intraday trade: exited by the session close".into()], Map::new()));
    }

    // Gap risk, conditioned on regime, the close, events, the break and the cues.
    let strength = match o.today {
        Some(t) => strength_bin(close_strength(t.high, t.low, t.close)),
        None => "mid",
    };
    let event_next = event_in(o.events, now, &session_bounds(nxt_open.date_naive(), cfg).1, cfg, 3);
    let event_passed = event_in(o.events, &(session_bounds(now.date_naive(), cfg).0 - Duration::seconds(1)), now, cfg, 3);
    let long_break = (nxt_open.date_naive() - now.date_naive()).num_days() > 1;
    let mut us_change = None;
    if let Some(cues) = o.cues {
        if let (Some(us), Some(prev)) = (cues.us_close.filter(|&x| x != 0.0), o.last_us_close.filter(|&x| x != 0.0)) {
            if !bars.is_empty() {
                us_change = Some((us / prev).ln());
            }
        }
    }
    let lean = o.cues.and_then(|c| cue_lean(c.gift_nifty, priced.frame.spot, us_change, rules.cue_band));
    let vix_now = priced.frame.vix;
    let vix_prev = bars.iter().rev().find_map(|b| b.vix_close.filter(|&v| v != 0.0)).unwrap_or(f64::NAN);
    let vix_change = if finite(vix_prev) { vix_now - vix_prev } else { f64::NAN };
    let cond = GapCond {
        regime: o.regime.filter(|r| !r.is_empty()).unwrap_or("calm").to_string(),
        strength: strength.to_string(),
        event: event_next.is_some(),
        long_break,
        cue: lean.map(str::to_string),
    };
    let (gaps, basis) = gap_model.scaled_sample(Some(vix_now), true, &cond, true);
    if gaps.len() < rules.min_records {
        let mut numbers = Map::new();
        numbers.insert("gaps".into(), json!(gaps.len()));
        numbers.insert("basis".into(), json!(basis));
        return Ok(OvernightDecision::new(
            pos.trade_id(),
            side,
            "hold",
            vec![format!("only {} past gaps: no basis to change the trade", gaps.len())],
            numbers,
        ));
    }

    let drop = if event_passed.is_some() { rules.event_iv_drop } else { rules.night_iv_drop };
    let iv_shift: Vec<f64> = gaps.iter().map(|g| rules.iv_rise_per_pct_fall * np_maximum(-g * 100.0, 0.0) - drop).collect();
    let b = pos.build();
    let (comps, units): (Vec<Leg>, Vec<i64>) =
        b.legs.iter().zip(pos.units_open()).filter(|(_, u)| **u > 0).map(|(c, u)| (c.clone(), *u)).unzip();
    let mult = b.multiple;
    let dv = overnight_change(&comps, &units, mult, priced, now, &gaps, night_days, &iv_shift, cfg);
    let flat = overnight_change(&comps, &units, mult, priced, now, &[0.0], night_days, &[-drop], cfg)[0];
    let gd = pos.last_gd().unwrap_or(0.0);
    let direction = pos.direction();
    let signed: Vec<f64> = gaps.iter().map(|g| g * (if direction != 0 { direction } else { 1 }) as f64).collect();
    let fav = rules.favourable_pct / 100.0;
    let share = |flags: Vec<bool>| -> f64 { flags.iter().filter(|x| **x).count() as f64 / flags.len() as f64 };
    let ev = np_mean(&dv);
    let tl = tail(&dv, rules.tail_q);
    let through_sl = share(dv.iter().map(|d| gd + d <= pos.sl_gd()).collect());
    let prob_favourable = if direction == 0 {
        share(gaps.iter().map(|g| g.abs() >= fav).collect())
    } else {
        share(signed.iter().map(|g| *g >= fav).collect())
    };
    let nan_max = |xs: &[f64], max: bool| -> f64 {
        if xs.iter().any(|x| x.is_nan()) {
            return f64::NAN;
        }
        xs.iter().copied().fold(if max { f64::NEG_INFINITY } else { f64::INFINITY }, |a, x| if max { a.max(x) } else { a.min(x) })
    };
    let mut numbers = Map::new();
    numbers.insert("gaps".into(), json!(gaps.len()));
    numbers.insert("basis".into(), json!(basis));
    numbers.insert("night_hours".into(), fnum(py_round(night_days * 24.0, 2)));
    numbers.insert("regime".into(), json!(o.regime));
    numbers.insert("close_strength".into(), json!(strength));
    numbers.insert("event_next".into(), json!(event_next.map(|e| e.title.clone())));
    numbers.insert("event_passed".into(), json!(event_passed.map(|e| e.title.clone())));
    numbers.insert("long_break".into(), json!(long_break));
    numbers.insert("cue".into(), json!(lean));
    numbers.insert("vix".into(), fnum(vix_now));
    numbers.insert("vix_change".into(), fnum(vix_change));
    numbers.insert("gd".into(), fnum(gd));
    numbers.insert("sl_gd".into(), fnum(pos.sl_gd()));
    numbers.insert("ev".into(), fnum(ev));
    numbers.insert("decay_night".into(), fnum(flat));
    numbers.insert("tail".into(), fnum(tl));
    numbers.insert("best".into(), fnum(nan_max(&dv, true)));
    numbers.insert("worst".into(), fnum(nan_max(&dv, false)));
    numbers.insert("through_sl".into(), fnum(through_sl));
    numbers.insert("prob_favourable".into(), fnum(prob_favourable));
    numbers.insert(
        "prob_adverse".into(),
        fnum(if direction != 0 { share(signed.iter().map(|g| *g <= -fav).collect()) } else { f64::NAN }),
    );
    numbers.insert("gap_sd_pct".into(), fnum(np_std(&gaps, 0) * 100.0));
    numbers.insert(
        "days_to_expiry".into(),
        fnum(if comps.is_empty() { f64::NAN } else { py_round(tau_of(&comps[0], priced, now, cfg) * cfg.year_days, 2) }),
    );
    let night = Night { ev, tail: tl, through_sl, prob_favourable, decay_night: flat, gd, vix_change };
    if side == "selling" {
        return seller(pos, priced, now, &gaps, &dv, numbers, &night, night_days, &iv_shift, rules, cfg, costs, event_next, o);
    }
    Ok(buyer(pos, numbers, &night, rules))
}

struct Night {
    ev: f64,
    tail: f64,
    through_sl: f64,
    prob_favourable: f64,
    decay_night: f64,
    gd: f64,
    vix_change: f64,
}

#[allow(clippy::too_many_arguments)]
fn seller<P: NightPosition + ?Sized>(
    pos: &P,
    priced: &PricedChain,
    now: &Dt,
    gaps: &[f64],
    dv: &[f64],
    mut numbers: Map<String, Value>,
    n: &Night,
    night_days: f64,
    iv_shift: &[f64],
    rules: &OvernightRules,
    cfg: &Settings,
    costs: &CostModel,
    event_next: Option<&Event>,
    o: &NightInputs,
) -> Result<OvernightDecision, String> {
    let truthy = |x: f64| x != 0.0;
    let planned = if truthy(pos.original_sl_gd().abs()) {
        pos.original_sl_gd().abs()
    } else if truthy(pos.sl_gd().abs()) {
        pos.sl_gd().abs()
    } else {
        1.0
    };
    let mut max_through = rules.max_through_sl;
    let mut reasons = vec![];
    if finite(n.vix_change) && n.vix_change >= rules.vix_jump_points {
        max_through *= 0.5;
        reasons.push(format!("VIX up {} points today: half the SL-gap allowance", fmt_f(n.vix_change, 1, false, false)));
    }
    let tail_limit = rules.tail_sl_multiple * planned;
    let wings = protective_legs(pos, priced, rules.hedge_steps)?;
    let naked = !wings.is_empty(); // some issued leg has no protection beyond it
    let mut blockers = vec![];
    if naked && rules.no_naked_hold_into_event {
        if let Some(ev) = event_next {
            blockers.push(format!("major event next session: {}", ev.title));
        }
    }
    if naked {
        if let Some(alert) = o.news_alert.filter(|a| !a.is_empty()) {
            blockers.push(format!("major headline today: {alert}"));
        }
    }
    if let (Some(book), Some(capital)) = (o.book, o.capital.filter(|&c| c != 0.0)) {
        if book.open_margin / capital > rules.max_margin_share {
            blockers.push(format!("open margin is {} of the capital", fmt_pct(book.open_margin / capital, 0)));
        }
    }
    let exit_cost = exit_cost(pos, priced, now, costs, cfg);
    numbers.insert("tail_limit".into(), fnum(-tail_limit));
    numbers.insert("max_through_sl".into(), fnum(max_through));
    numbers.insert("exit_cost".into(), fnum(exit_cost));

    let trade_id = pos.trade_id();
    let comma = |x: f64| fmt_f(x, 0, false, true);
    if blockers.is_empty() && n.through_sl <= max_through && n.tail >= -tail_limit && n.ev >= rules.min_hold_ev {
        reasons.push(format!(
            "hold: keeps {} on average (theta {}), tail loss {} within {}, {} chance of gapping through the SL",
            comma(n.ev),
            comma(n.decay_night),
            comma(n.tail),
            comma(-tail_limit),
            fmt_pct(n.through_sl, 0)
        ));
        return Ok(OvernightDecision::new(trade_id, "selling", "hold", reasons, numbers));
    }
    let mut why = if blockers.is_empty() {
        vec![format!(
            "holding: tail loss {} against {} allowed, {} chance of gapping through the SL, mean {}",
            comma(n.tail),
            comma(-tail_limit),
            fmt_pct(n.through_sl, 0),
            comma(n.ev)
        )]
    } else {
        blockers
    };
    if !wings.is_empty() {
        let b = pos.build();
        let wing_units: Vec<i64> = wings.iter().map(|w| w.units).collect();
        let wing_dv = overnight_change(&wings, &wing_units, b.multiple, priced, now, gaps, night_days, iv_shift, cfg);
        let mut entry = 0.0;
        for w in &wings {
            let tau = tau_of(w, priced, now, cfg);
            let model = black_76_value(priced.frame.spot * (priced.rate * tau).exp(), w.strike, tau, iv_of(w, priced), priced.rate, w.kind);
            let options = (w.units * b.multiple) as f64;
            let paid = costs.fill(w.entry, true);
            entry += (paid - model) * options + costs.order_cost(paid, options);
        }
        let both: Vec<f64> = dv.iter().zip(&wing_dv).map(|(a, w)| a + w - entry).collect();
        let off_ev = np_mean(&both);
        let off_tail = tail(&both, rules.tail_q);
        let off_through = both.iter().filter(|x| n.gd + **x <= pos.sl_gd()).count() as f64 / both.len() as f64;
        let legs: Vec<String> = wings.iter().map(|w| format!("{} {}", w.kind.value(), comma(w.strike))).collect();
        numbers.insert(
            "hedge".into(),
            json!({"ev": fnum(off_ev), "tail": fnum(off_tail), "through_sl": fnum(off_through), "entry_cost": fnum(entry),
                   "legs": legs}),
        );
        if off_through <= max_through && off_tail >= -tail_limit && off_ev >= -exit_cost {
            reasons.extend(why);
            reasons.push(format!(
                "hedge with {}: tail loss {}, {} through the SL, mean {} after {} to put it on",
                legs.join(", "),
                comma(off_tail),
                fmt_pct(off_through, 0),
                comma(off_ev),
                comma(entry)
            ));
            let mut d = OvernightDecision::new(trade_id, "selling", "hedge", reasons, numbers);
            d.hedge = wings;
            return Ok(d);
        }
        why.push(if off_ev >= -exit_cost {
            format!("an hedge still leaves tail loss {} and {} through the SL", comma(off_tail), fmt_pct(off_through, 0))
        } else {
            format!("an hedge costs more than releasing ({})", comma(off_ev))
        });
    }
    reasons.extend(why);
    reasons.push(format!("exit before the close for about {} in costs", comma(exit_cost)));
    Ok(OvernightDecision::new(trade_id, "selling", "exit", reasons, numbers))
}

fn buyer<P: NightPosition + ?Sized>(pos: &P, numbers: Map<String, Value>, n: &Night, rules: &OvernightRules) -> OvernightDecision {
    let (gd, ev) = (n.gd, n.ev);
    let cost = -n.decay_night;
    let comma = |x: f64| fmt_f(x, 0, false, true);
    let trade_id = pos.trade_id();
    if ev >= rules.buyer_min_ev {
        return OvernightDecision::new(
            trade_id,
            "buying",
            "hold",
            vec![format!(
                "hold: mean change {} after the night's cost of {} (theta and IV), {} chance of a favourable gap; the loss is capped at the premium",
                comma(ev),
                comma(cost),
                fmt_pct(n.prob_favourable, 0)
            )],
            numbers,
        );
    }
    let can_book = pos.units_open().iter().any(|u| *u >= 2);
    if gd > 0.0 && can_book && n.prob_favourable >= rules.min_fav_prob {
        let mut d = OvernightDecision::new(
            trade_id,
            "buying",
            "book_part",
            vec![format!(
                "book {}: the night costs {} and the mean change is {}, but there is a {} chance of a favourable gap and the trade is {} in profit",
                fmt_pct(rules.book_fraction, 0),
                comma(cost),
                comma(ev),
                fmt_pct(n.prob_favourable, 0),
                comma(gd)
            )],
            numbers,
        );
        d.book_fraction = rules.book_fraction;
        return d;
    }
    OvernightDecision::new(
        trade_id,
        "buying",
        "exit",
        vec![format!(
            "exit: the night costs {} and the mean change is {} with {} chance of a favourable gap",
            comma(cost),
            comma(ev),
            fmt_pct(n.prob_favourable, 0)
        )],
        numbers,
    )
}

/// What the overnight plan needs from the paper simulator.
pub trait NightSim {
    type Pos: NightPosition;
    fn open_positions(&self) -> Vec<&Self::Pos>;
    fn position(&self, trade_id: &str) -> Option<&Self::Pos>;
    fn costs(&self) -> &CostModel;
    /// `sim.note(kind, trade_id, now, **fields)`
    fn note(&mut self, kind: &str, trade_id: &str, now: &Dt, fields: Value);
    fn exit(&mut self, trade_id: &str, reason: &str, priced: &PricedChain, now: &Dt);
    fn book(&mut self, trade_id: &str, fraction: f64, reason: &str, priced: &PricedChain, now: &Dt);
    fn add_legs(&mut self, trade_id: &str, legs: &[Leg], reason: &str, priced: &PricedChain, now: &Dt);
}

/// Carry out a plan through the simulator; every plan is journaled with its reasons.
pub fn apply_decision<S: NightSim + ?Sized>(sim: &mut S, d: &OvernightDecision, priced: &PricedChain, now: &Dt) {
    match sim.position(&d.trade_id) {
        Some(pos) if pos.status() == "open" && d.action != "none" => {}
        _ => return,
    }
    let numbers: Map<String, Value> = d.numbers.iter().filter(|(_, v)| !v.is_object()).map(|(k, v)| (k.clone(), v.clone())).collect();
    sim.note(
        "overnight_plan",
        &d.trade_id,
        now,
        json!({"plan": d.action, "reason": d.reasons.last(), "numbers": Value::Object(numbers)}),
    );
    match d.action {
        "exit" => sim.exit(&d.trade_id, "overnight", priced, now),
        "book_part" => sim.book(&d.trade_id, d.book_fraction, "overnight_book", priced, now),
        "hedge" if !d.hedge.is_empty() => sim.add_legs(&d.trade_id, &d.hedge, "overnight_hedge", priced, now),
        _ => {}
    }
}

// --------------------------------------------------------------------------------------------
// Harness planner
// --------------------------------------------------------------------------------------------

/// Makes and applies the overnight plan once a session in the backtester or the paper. The gap model is
/// refitted every `refit_every` sessions on completed sessions only.
///
/// Serializes (for the desk's saved session) with its fitted models.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct OvernightPlanner {
    pub rules: OvernightRules,
    #[serde(with = "strat::persist::SettingsDef")]
    pub cfg: Settings,
    pub refit_every: usize,
    pub warmup: usize,
    /// {day: cues}
    pub cues: HashMap<String, Cue>,
    pub capital: Option<f64>,
    pub model_bars: usize,
    pub regime_refit_every: usize,
    model: Option<GapModel>,
    fit_at: i64,
    #[serde(with = "strat::persist::opt_hmm")]
    regime_model: Option<HiddenMarkovModel>,
    regime_fit_at: i64,
    pub decisions: Vec<OvernightDecision>,
}

impl OvernightPlanner {
    /// Python defaults: refit_every 20, warmup 30, model_bars 60, regime_refit_every 40.
    pub fn new(rules: Option<OvernightRules>, cfg: &Settings, cues: HashMap<String, Cue>, capital: Option<f64>) -> Self {
        OvernightPlanner {
            rules: rules.unwrap_or_default(),
            cfg: cfg.clone(),
            refit_every: 20,
            warmup: 30,
            cues,
            capital,
            model_bars: 60,
            regime_refit_every: 40,
            model: None,
            fit_at: -1_000_000,
            regime_model: None,
            regime_fit_at: -1_000_000,
            decisions: vec![],
        }
    }

    /// {day: regime} for every completed session: the step 8 model (filtered, so no look-ahead) once
    /// `model_bars` sessions exist, the simple rules before that.
    pub fn regimes(&mut self, bars: &[Bar]) -> DayMap<&'static str> {
        if bars.len() < self.model_bars {
            return if bars.len() > 1 { rule_regime_default(bars) } else { DayMap::new() };
        }
        let (days, x) = regime_observations(bars);
        if self.regime_model.is_none() || self.regime_fit_at + self.regime_refit_every as i64 <= bars.len() as i64 {
            match regime_model_for(bars, &x, 0) {
                Ok(m) => {
                    self.regime_model = Some(m);
                    self.regime_fit_at = bars.len() as i64;
                }
                Err(_) => return rule_regime_default(bars),
            }
        }
        let model = self.regime_model.as_ref().expect("fitted");
        let probs = model.calls(&x);
        days.into_iter().zip(probs).map(|(d, p)| (d, REGIMES[top_regime(&p)])).collect()
    }

    pub fn model(&mut self, bars: &[Bar], events: &[Event]) -> (&GapModel, DayMap<&'static str>) {
        let regimes = self.regimes(bars);
        if self.model.is_none() || self.fit_at + self.refit_every as i64 <= bars.len() as i64 {
            let cues = if self.cues.is_empty() { None } else { Some(&self.cues) };
            self.model = Some(gap_model_for(bars, Some(&regimes), events, cues, self.rules.min_records));
            self.fit_at = bars.len() as i64;
        }
        (self.model.as_ref().expect("fitted"), regimes)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn decide<S: NightSim + ?Sized>(
        &mut self,
        sim: &S,
        priced: &PricedChain,
        now: &Dt,
        bars: &[Bar],
        today: Option<&Bar>,
        events: &[Event],
        holidays: Option<&Holidays>,
        book: Option<&Book>,
        news_alert: Option<&str>,
    ) -> Result<Vec<OvernightDecision>, String> {
        if bars.len() < self.warmup || sim.open_positions().is_empty() {
            return Ok(vec![]);
        }
        self.model(bars, events);
        let mut with_today: Vec<Bar> = bars.to_vec();
        if let Some(t) = today {
            with_today.push(t.clone());
        }
        let regime = if with_today.len() > 1 {
            let last = with_today[with_today.len() - 1].day.clone();
            self.regimes(&with_today).get(&last).copied().unwrap_or("calm")
        } else {
            "calm"
        };
        let cues = self.cues.get(&dcore::clock::date_iso(now.date_naive())).cloned();
        let model = self.model.as_ref().expect("fitted");
        let mut out = vec![];
        for pos in sim.open_positions() {
            out.push(overnight_decision(
                pos,
                priced,
                now,
                model,
                bars,
                &self.cfg,
                &NightInputs {
                    today,
                    events,
                    holidays,
                    cues: cues.as_ref(),
                    last_us_close: None,
                    regime: Some(regime),
                    rules: Some(&self.rules),
                    costs: Some(sim.costs()),
                    book,
                    capital: self.capital,
                    news_alert,
                },
            )?);
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn decide_and_apply<S: NightSim + ?Sized>(
        &mut self,
        sim: &mut S,
        priced: &PricedChain,
        now: &Dt,
        bars: &[Bar],
        today: Option<&Bar>,
        events: &[Event],
        holidays: Option<&Holidays>,
        book: Option<&Book>,
        news_alert: Option<&str>,
    ) -> Result<Vec<OvernightDecision>, String> {
        let made = self.decide(&*sim, priced, now, bars, today, events, holidays, book, news_alert)?;
        for d in &made {
            apply_decision(sim, d, priced, now);
        }
        self.decisions.extend(made.iter().cloned());
        Ok(made)
    }
}
