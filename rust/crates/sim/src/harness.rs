//! Step 10: backtester (harness.py).
//!
//! Replays strategies and rules over history before they are trusted, for selling and buying alike (both go through
//! the same simulator):
//!
//! * History: stored snapshots (intraday from our own logs, end-of-day from NSE imports) or synthetic sessions;
//!   priced once and reused by every plan.
//! * Plan: a strategy template plus entry rules (times of day, an optional filter), holding type, exit rules, size
//!   and fill mode. Fills default to the touch (bid / ask), plus slippage, brokerage and taxes, so the wide gaps of
//!   far OTM strikes are not hidden.
//! * Carry trades: positions held overnight are marked at the next session's first snapshot, so a SL that gaps
//!   through fills at the open, and every night held pays its theta (calendar days, weekends and holidays
//!   included).
//! * Walk-forward splits with a final untouched period, walk-forward selection between plans, results by regime, by
//!   tag, and a comparison of two rule sets on the same history.

use crate::simulator::{SafeExitRule, SimError, Simulator, SimulatorOptions};
use chrono::{NaiveDate, NaiveTime};
use dcore::clock::{capture_grid, combine, date_iso, is_operating_day, parse_date, Dt, Holidays};
use dcore::config::Settings;
use dcore::costs::CostModel;
use dcore::model::{ChainFrame, Event};
use dcore::num::{np_cumsum, np_mean, np_std, py_max, py_min, py_round_int, py_sum};
use dcore::pyjson::fnum;
use dcore::pyrand::PyRandom;
use feeds::feeds::{BrokerFeed, SyntheticFeed, SyntheticOptions};
use indexmap::IndexMap;
use parking_lot::Mutex;
use quant::pricing::{price_chain_arc, PricedChain};
use quant::util::{fmt_f, Bar};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use store::news::NewsSL;
use store::telemetry::{TelemetryStore, SESSION_KINDS};
use strat::buyer::{hours, trade_metrics, BuyerExitRules, RiskBook, RiskLimits, TradeMetrics};
use strat::carry::{BuilderOutcome, CarryRuleBuilder, EveryCloseBuilder, MoveSignal, RegimeLookup};
use strat::exits::ExitManager;
use strat::strategies::{build, pick_expiry, with_holding, StrategyBuild, StrategyTemplate, BUYING_LIBRARY};

/// A priced history: (capture time, priced chain), in time order.
pub type PricedHistory = Vec<(Dt, PricedChain)>;
/// An unpriced history: (capture time, chain snapshot).
pub type FrameHistory = Vec<(Dt, ChainFrame)>;

// ------------------------------------------------------------------------------------------------
// History
// ------------------------------------------------------------------------------------------------

/// Synthetic regimes: VIX level, realized volatility as a share of VIX, and a daily drift in units of the day's
/// volatility (its sign is drawn per trending episode).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RegimeParams {
    pub vix: f64,
    pub ratio: f64,
    pub drift: f64,
}

pub const REGIME_PARAMS: [(&str, RegimeParams); 3] = [
    ("calm", RegimeParams { vix: 11.0, ratio: 0.6, drift: 0.0 }),
    ("trending", RegimeParams { vix: 14.0, ratio: 0.85, drift: 0.7 }),
    ("stressed", RegimeParams { vix: 24.0, ratio: 1.8, drift: 0.0 }),
];

pub fn regime_params(name: &str) -> Option<RegimeParams> {
    REGIME_PARAMS.iter().find(|(n, _)| *n == name).map(|(_, p)| *p)
}

/// A persistent sequence of calm, trending and stressed days: each day keeps its regime with a set probability.
/// (Python defaults: seed 1, persistence 0.93, start "calm".)
pub fn synthetic_regime_path(days: usize, seed: i64, persistence: f64, start: &str) -> Vec<String> {
    let mut rng = PyRandom::new(seed);
    let mut out = Vec::with_capacity(days);
    let mut cur = start.to_string();
    for _ in 0..days {
        out.push(cur.clone());
        if rng.random() > persistence {
            let others: Vec<&str> = REGIME_PARAMS.iter().map(|(n, _)| *n).filter(|n| *n != cur).collect();
            cur = rng.choice(&others).to_string();
        }
    }
    out
}

/// An event move in a synthetic history. `size` is in daily standard moves (signed); `at` None is an overnight gap
/// at the open. VIX points are added before the event and after it (negative = crush); moves are `after_ratio`
/// times larger for `after_hours` afterwards, and `follow_share` of the move comes after the first jump, spread
/// over those hours (news keeps moving the market for a while).
#[derive(Clone, Debug, PartialEq)]
pub struct Shock {
    pub size: f64,
    pub at: Option<NaiveTime>,
    pub vix_before: f64,
    pub vix_after: f64,
    pub after_ratio: f64,
    pub after_hours: f64,
    pub follow_share: f64,
    pub category: String,
    pub title: String,
    pub scheduled: bool,
    pub importance: i64,
}

impl Shock {
    /// `Shock(size, at)` with every other field at its default.
    pub fn new(size: f64, at: Option<NaiveTime>) -> Shock {
        Shock {
            size,
            at,
            vix_before: 0.0,
            vix_after: 0.0,
            after_ratio: 1.0,
            after_hours: 2.0,
            follow_share: 0.0,
            category: "global".into(),
            title: "Event".into(),
            scheduled: true,
            importance: 3,
        }
    }
}

/// Random event days, about one in `every` sessions: some overnight gaps, some intraday jumps; a share of them
/// scheduled (on the event calendar) and the rest surprises. (Python defaults: seed 1, every 8, size 3.0,
/// overnight_share 0.5, scheduled_share 0.6, at 12:30.)
pub fn synthetic_shocks(
    days: usize,
    seed: i64,
    every: i64,
    size: f64,
    overnight_share: f64,
    scheduled_share: f64,
    at: NaiveTime,
) -> BTreeMap<usize, Shock> {
    let mut rng = PyRandom::new(seed + 503);
    let mut out = BTreeMap::new();
    for i in 10..days {
        if rng.random() >= 1.0 / every as f64 {
            continue;
        }
        let sign = *rng.choice(&[1.0, -1.0]);
        let overnight = rng.random() < overnight_share;
        let scheduled = rng.random() < scheduled_share;
        let sz = sign * size * rng.uniform(0.7, 1.3);
        let category = if scheduled { rng.choice(&["rbi", "fed", "budget", "global"]).to_string() } else { "global".into() };
        out.insert(
            i,
            Shock {
                size: sz,
                at: if overnight { None } else { Some(at) },
                vix_before: if scheduled && !overnight { 1.5 } else { 0.0 },
                vix_after: if scheduled { -1.5 } else { 2.0 },
                after_ratio: 2.0,
                after_hours: 3.0,
                follow_share: 0.4,
                category,
                title: format!("{} event {i}", if scheduled { "Scheduled" } else { "Surprise" }),
                scheduled,
                importance: 3,
            },
        );
    }
    out
}

/// Event calendar items for the scheduled shocks of a synthetic history.
pub fn shock_events(history: &[Dt], shocks: &BTreeMap<usize, Shock>, cfg: &Settings) -> Vec<Event> {
    let days: Vec<NaiveDate> = history.iter().map(|t| t.date_naive()).collect::<BTreeSet<_>>().into_iter().collect();
    let mut out = vec![];
    for (&i, sh) in shocks {
        if sh.scheduled && i < days.len() {
            let at = sh.at.unwrap_or(cfg.market_open);
            out.push(Event::new(days[i], &sh.category, &sh.title, sh.importance, Some(at), "synthetic").expect("a valid shock event"));
        }
    }
    out
}

/// The optional parts of `synthetic_history(...)` (Python defaults).
pub struct SyntheticHistoryOptions {
    pub interval_minutes: i64,
    pub seed: i64,
    pub spot: f64,
    pub vix: f64,
    pub realized_ratio: f64,
    pub strikes_each_side: i64,
    pub holidays: Holidays,
    pub ratio_by_day: Option<Box<dyn Fn(usize) -> f64>>,
    pub gap_bias: f64,
    pub regime_path: Option<Vec<String>>,
    pub shocks: Option<BTreeMap<usize, Shock>>,
}

impl Default for SyntheticHistoryOptions {
    fn default() -> Self {
        SyntheticHistoryOptions {
            interval_minutes: 15,
            seed: 7,
            spot: 24000.0,
            vix: 13.0,
            realized_ratio: 0.75,
            strikes_each_side: 12,
            holidays: Holidays::new(),
            ratio_by_day: None,
            gap_bias: 0.0,
            regime_path: None,
            shocks: None,
        }
    }
}

/// Snapshots over `days` trading days from a synthetic market whose realized volatility is `realized_ratio` of its
/// VIX (below one: IV rich; above one: IV cheap). `ratio_by_day(i)` can change that ratio per operating day.
/// `gap_bias` makes the overnight gap lean with the previous close's strength. `regime_path` sets VIX, realized
/// volatility and drift per day. `shocks` ({operating-day index: Shock}) adds event moves.
pub fn synthetic_history(start: NaiveDate, days: usize, cfg: &Settings, o: &SyntheticHistoryOptions) -> FrameHistory {
    let mut feed = SyntheticFeed::new(SyntheticOptions {
        spot: o.spot,
        vix: o.vix,
        strikes_each_side: o.strikes_each_side,
        seed: o.seed,
        move_spot: true,
        expiry_base: Some(start),
        realized_ratio: o.realized_ratio,
        cfg: cfg.clone(),
        ..Default::default()
    });
    let step_cfg = Settings { capture_interval_minutes: o.interval_minutes, ..cfg.clone() };
    let mut out = vec![];
    let mut day = start;
    let mut taken = 0usize;
    let mut sign = 1.0;
    let mut last_regime: Option<String> = None;
    let mut rng = PyRandom::new(o.seed + 101);
    let sqrt252 = 252.0f64.sqrt();
    while taken < days {
        if is_operating_day(day, &o.holidays) {
            if let Some(f) = &o.ratio_by_day {
                feed.realized_ratio = f(taken);
            }
            let slots = capture_grid(day, &step_cfg);
            let mut per_slot_drift = 0.0;
            if let Some(path) = &o.regime_path {
                let regime_now = &path[taken.min(path.len() - 1)];
                let params = regime_params(regime_now).expect("a known regime");
                feed.vix = params.vix;
                feed.realized_ratio = params.ratio;
                if regime_now == "trending" && last_regime.as_deref() != Some("trending") {
                    sign = *rng.choice(&[1.0, -1.0]);
                }
                last_regime = Some(regime_now.clone());
                let daily_sd = params.vix / 100.0 * params.ratio / sqrt252;
                per_slot_drift = sign * params.drift * daily_sd / slots.len().max(1) as f64;
            }
            let shock = o.shocks.as_ref().and_then(|s| s.get(&taken));
            let (base_vix, base_ratio) = (feed.vix, feed.realized_ratio);
            let mut daily_sd = 0.0;
            if let Some(sh) = shock {
                daily_sd = feed.vix / 100.0 * feed.realized_ratio / sqrt252;
                if sh.at.is_none() {
                    // overnight: the session opens with the gap
                    feed.pending_drift += sh.size * (1.0 - sh.follow_share) * daily_sd;
                    feed.vix = base_vix + sh.vix_after;
                    feed.realized_ratio = base_ratio * sh.after_ratio;
                } else {
                    feed.vix = base_vix + sh.vix_before;
                }
            }
            let mut day_spots = vec![];
            let mut jumped = false;
            for &slot in &slots {
                if per_slot_drift != 0.0 {
                    feed.pending_drift += per_slot_drift;
                }
                if let Some(sh) = shock {
                    let after = hours(sh.after_hours);
                    match sh.at {
                        Some(at) => {
                            let hit = combine(day, at, cfg);
                            if hit <= slot && !jumped {
                                feed.pending_drift += sh.size * (1.0 - sh.follow_share) * daily_sd;
                                feed.vix = base_vix + sh.vix_after;
                                feed.realized_ratio = base_ratio * sh.after_ratio;
                                jumped = true;
                            } else if jumped && slot >= hit + after {
                                feed.realized_ratio = base_ratio;
                            }
                        }
                        None => {
                            if slot >= slots[0] + after {
                                feed.realized_ratio = base_ratio;
                            }
                        }
                    }
                    if sh.follow_share != 0.0 {
                        let from = match sh.at {
                            None => slots[0],
                            Some(at) => combine(day, at, cfg),
                        };
                        if from < slot && slot <= from + after && (sh.at.is_none() || jumped) {
                            let per = step_cfg.capture_interval_minutes as f64 / 60.0 / sh.after_hours;
                            feed.pending_drift += sh.size * sh.follow_share * per * daily_sd;
                        }
                    }
                }
                let frame = feed.fetch_frame(&slot).expect("the synthetic feed always prices");
                day_spots.push(frame.spot);
                out.push((slot, frame));
            }
            if shock.is_some() {
                feed.vix = base_vix;
                feed.realized_ratio = base_ratio;
            }
            taken += 1;
            if o.gap_bias != 0.0 && day_spots.len() > 1 {
                let hi = day_spots.iter().copied().fold(f64::NAN, |m, x| if m.is_nan() { x } else { py_max(m, x) });
                let lo = day_spots.iter().copied().fold(f64::NAN, |m, x| if m.is_nan() { x } else { py_min(m, x) });
                let strength = if hi > lo { (day_spots[day_spots.len() - 1] - lo) / (hi - lo) } else { 0.5 };
                let daily_sd = o.vix / 100.0 * feed.realized_ratio / sqrt252;
                feed.pending_drift = o.gap_bias * (strength - 0.5) * daily_sd;
            }
        }
        day = day.succ_opt().expect("a next day");
    }
    out
}

/// Spot levels at n captures through one real daily bar: opens at the open, touches the low and the high (the low
/// first on an up day, the high first on a down day) and ends at the close. Each stretch is a Brownian bridge whose
/// step size comes from the day's high-low range (scaled by `noise`), kept inside that range.
pub fn bar_path(bar: &Bar, n: usize, rng: &mut PyRandom, noise: f64) -> Vec<f64> {
    let (o, c) = (bar.open, bar.close);
    let h = py_max(py_max(bar.high, o), c);
    let l = py_min(py_min(bar.low, o), c);
    if n == 1 {
        return vec![c];
    }
    let (first, second) = if c >= o { (l, h) } else { (h, l) };
    let nm1 = (n - 1) as f64;
    let i1 = 1i64.max((n as i64 - 3).min(py_round_int(rng.uniform(0.1, 0.45) * nm1)));
    let i2 = (i1 + 1).max((n as i64 - 2).min(py_round_int(rng.uniform(0.55, 0.9) * nm1)));
    let marks = [(0i64, o), (i1, first), (i2, second), (n as i64 - 1, c)];
    // range-based daily move
    let day_sd = if h > l && l > 0.0 { (h / l).ln() / (2.0 * 2.0f64.ln().sqrt()) } else { 0.0 };
    let step_sd = noise * day_sd / nm1.sqrt();
    let mut out = vec![o];
    for w in marks.windows(2) {
        let ((ia, va), (ib, vb)) = (w[0], w[1]);
        let m = ib - ia;
        let mut walk = vec![0.0];
        for _ in 0..m {
            let next = walk[walk.len() - 1] + rng.gauss(0.0, step_sd);
            walk.push(next);
        }
        let last = walk[walk.len() - 1];
        for j in 1..=m {
            let base = va.ln() + (vb.ln() - va.ln()) * j as f64 / m as f64;
            let bridge = walk[j as usize] - last * j as f64 / m as f64;
            out.push(py_min(py_max((base + bridge).exp(), l), h));
        }
    }
    out
}

/// The optional parts of `bar_history(...)` (Python defaults).
#[derive(Clone, Copy, Debug)]
pub struct BarHistoryOptions {
    pub interval_minutes: i64,
    pub seed: i64,
    pub strikes_each_side: i64,
    pub vix: f64,
    pub strike_step: f64,
    pub noise: f64,
}

impl Default for BarHistoryOptions {
    fn default() -> Self {
        BarHistoryOptions { interval_minutes: 15, seed: 7, strikes_each_side: 16, vix: 13.0, strike_step: 50.0, noise: 1.0 }
    }
}

/// Snapshots built from real daily bars: the spot follows each day's open, low, high and close (which extreme
/// comes first and the path in between are drawn with `seed`) and the chain is priced at the real closing VIX,
/// moved linearly from the previous close through the session. Option prices come from the synthetic market's IV
/// smile. Days without a VIX close keep the previous one. Bars with a missing (NaN) open, high, low or close are
/// left out.
pub fn bar_history(bars: &[Bar], cfg: &Settings, o: &BarHistoryOptions) -> Result<FrameHistory, String> {
    let mut bars: Vec<&Bar> = bars.iter().filter(|b| [b.open, b.high, b.low, b.close].iter().all(|x| x.is_finite())).collect();
    bars.sort_by(|a, b| a.day.cmp(&b.day));
    if bars.is_empty() {
        return Err("no complete daily bars".into());
    }
    let mut rng = PyRandom::new(o.seed);
    let day_of = |b: &Bar| parse_date(&b.day).ok_or_else(|| format!("Invalid isoformat string: {:?}", b.day));
    let start = day_of(bars[0])?;
    let mut feed = SyntheticFeed::new(SyntheticOptions {
        spot: bars[0].open,
        vix: o.vix,
        strikes_each_side: o.strikes_each_side,
        strike_step: o.strike_step,
        move_spot: false,
        seed: o.seed,
        expiry_base: Some(start),
        cfg: cfg.clone(),
        ..Default::default()
    });
    let step_cfg = Settings { capture_interval_minutes: o.interval_minutes, ..cfg.clone() };
    let mut out = vec![];
    let mut prev_vix: Option<f64> = None;
    for bar in bars {
        let day = day_of(bar)?;
        let slots = capture_grid(day, &step_cfg);
        let close_vix = match bar.vix_close {
            Some(v) if v.is_finite() => v,
            _ => match prev_vix {
                Some(p) if p != 0.0 => p,
                _ => o.vix,
            },
        };
        let open_vix = prev_vix.unwrap_or(close_vix);
        let path = bar_path(bar, slots.len(), &mut rng, o.noise);
        let denom = (slots.len() as i64 - 1).max(1) as f64;
        for (i, (&slot, &level)) in slots.iter().zip(&path).enumerate() {
            feed.spot = level;
            feed.vix = open_vix + (close_vix - open_vix) * (i as f64 / denom);
            out.push((slot, feed.fetch_frame(&slot).map_err(|e| e.to_string())?));
        }
        prev_vix = Some(close_vix);
    }
    Ok(out)
}

/// Stored snapshots sorted by time (our own intraday logs and end-of-day captures). `kinds` defaults to the
/// session kinds plus "eod".
pub fn store_history(store: &TelemetryStore, start: &Dt, end: &Dt, kinds: Option<&[&str]>) -> Result<FrameHistory, String> {
    let default: Vec<&str> = SESSION_KINDS.iter().copied().chain(["eod"]).collect();
    let kinds = kinds.unwrap_or(&default);
    let caps = store.captures_between(start, end, kinds).map_err(|e| e.to_string())?;
    let mut out = vec![];
    for c in caps {
        let f = store.load_frame(c.capture_id).map_err(|e| e.to_string())?;
        out.push((f.ts, f));
    }
    Ok(out)
}

/// Price every snapshot once (snapshots without an expiry are left out).
pub fn price_history(history: FrameHistory, cfg: &Settings) -> PricedHistory {
    let mut out = vec![];
    for (ts, frame) in history {
        let Ok(priced) = price_chain_arc(Arc::new(frame), cfg, Some(ts), "black-76") else { continue };
        if priced.nearest_expiry().is_some() {
            out.push((ts, priced));
        }
    }
    out
}

fn bars_from_spots<'a, I: Iterator<Item = (&'a Dt, &'a ChainFrame)>>(items: I) -> Vec<Bar> {
    let mut days: BTreeMap<NaiveDate, Vec<f64>> = BTreeMap::new();
    let mut vixs: HashMap<NaiveDate, f64> = HashMap::new();
    for (ts, frame) in items {
        days.entry(ts.date_naive()).or_default().push(frame.spot);
        vixs.insert(ts.date_naive(), frame.vix);
    }
    days.into_iter()
        .map(|(d, v)| {
            let hi = v[1..].iter().fold(v[0], |m, &x| py_max(m, x));
            let lo = v[1..].iter().fold(v[0], |m, &x| py_min(m, x));
            Bar {
                day: date_iso(d),
                open: v[0],
                high: hi,
                low: lo,
                close: v[v.len() - 1],
                vix_close: Some(vixs[&d]),
                source: String::new(),
            }
        })
        .collect()
}

/// Daily open, high, low and close of the spot (and the closing VIX) from a priced history's snapshots.
pub fn bars_from_history(priced_history: &[(Dt, PricedChain)]) -> Vec<Bar> {
    bars_from_spots(priced_history.iter().map(|(ts, p)| (ts, &*p.frame)))
}

/// `bars_from_history` for an unpriced history.
pub fn bars_from_frames(history: &[(Dt, ChainFrame)]) -> Vec<Bar> {
    bars_from_spots(history.iter().map(|(ts, f)| (ts, f)))
}

// ------------------------------------------------------------------------------------------------
// Plans and results
// ------------------------------------------------------------------------------------------------

/// What a plan's callbacks see at an entry time (Python's `ctx` dict: the caller's `context` plus these keys).
pub struct Ctx<'a> {
    pub context: &'a Map<String, Value>,
    pub ts: Dt,
    pub day: NaiveDate,
    pub closes: &'a [f64],
    pub bars: &'a [Bar],
    pub today: &'a Bar,
    pub sim: &'a Simulator,
    pub plan: &'a Plan,
    pub holidays: &'a Holidays,
    pub events: &'a [Event],
}

/// What a plan builder made: a trade (holding and buyer rules None keep the plan's), or the skip reason.
#[derive(Clone, Debug)]
pub enum Built {
    Trade { build: StrategyBuild, holding: Option<String>, buyer_rules: Option<BuyerExitRules> },
    Skip(String),
}

impl From<BuilderOutcome> for Built {
    fn from(o: BuilderOutcome) -> Built {
        match o {
            BuilderOutcome::Skip(r) => Built::Skip(r),
            BuilderOutcome::Trade { build, holding, buyer_rules } => {
                Built::Trade { build, holding: Some(holding), buyer_rules: Some(buyer_rules) }
            }
        }
    }
}

/// A plan's builder (Python: `function(priced, ctx) -> {"build", "holding", "buyer_rules"} or a skip reason`).
/// State a Python builder keeps in `ctx` lives on the builder and is cleared by `reset` at the start of every
/// backtest.
pub trait PlanBuilder: Send {
    fn reset(&mut self) {}
    fn build(&mut self, priced: &PricedChain, ctx: &Ctx) -> Result<Built, String>;
    /// `builder.on_capture(sim, priced, ts)`, when the builder has one.
    fn has_on_capture(&self) -> bool {
        false
    }
    fn on_capture(&mut self, _sim: &mut Simulator, _priced: &PricedChain, _ts: Dt) {}
}

/// `signal_for(priced, ctx)` of a carry builder.
pub type SignalFor = Arc<dyn Fn(&PricedChain, &Ctx) -> Option<MoveSignal> + Send + Sync>;

/// `carry_rule_builder(cfg, rules, warmup, refit_every, signal_for)` as a plan builder.
pub struct CarryPlanBuilder {
    pub inner: CarryRuleBuilder,
    pub signal_for: Option<SignalFor>,
}

impl CarryPlanBuilder {
    pub fn new(inner: CarryRuleBuilder, signal_for: Option<SignalFor>) -> CarryPlanBuilder {
        CarryPlanBuilder { inner, signal_for }
    }
}

impl PlanBuilder for CarryPlanBuilder {
    fn reset(&mut self) {
        let b = &self.inner;
        self.inner = CarryRuleBuilder::new(&b.cfg, Some(b.rules.clone()), b.warmup, b.refit_every);
    }

    fn build(&mut self, priced: &PricedChain, ctx: &Ctx) -> Result<Built, String> {
        let signal = self.signal_for.as_ref().and_then(|f| f(priced, ctx));
        Ok(self
            .inner
            .call(priced, ctx.bars, ctx.today, ctx.ts, ctx.events, ctx.holidays, ctx.sim.risk.as_ref(), signal.as_ref())
            .into())
    }
}

impl PlanBuilder for EveryCloseBuilder {
    fn build(&mut self, priced: &PricedChain, ctx: &Ctx) -> Result<Built, String> {
        Ok(self.call(priced, ctx.bars, ctx.today)?.into())
    }
}

/// `entry_filter(priced, ctx)`: Ok to take the entry, Err(reason) to skip it (an empty reason reads "filter").
pub type EntryFilter = Arc<dyn Fn(&PricedChain, &Ctx) -> Result<(), String> + Send + Sync>;
/// `tag(priced, build, ctx)`: a label kept with the trade.
pub type TagFn = Arc<dyn Fn(&PricedChain, &StrategyBuild, &Ctx) -> Value + Send + Sync>;
pub type SharedBuilder = Arc<Mutex<dyn PlanBuilder>>;

#[derive(Clone)]
pub struct Plan {
    pub name: String,
    pub template: StrategyTemplate,
    pub entry_times: Vec<NaiveTime>,
    pub holding: String,
    pub units: i64,
    pub fill: String,
    pub safe_exit: Option<SafeExitRule>,
    pub buyer_rules: Option<BuyerExitRules>,
    pub max_open: usize,
    pub entry_filter: Option<EntryFilter>,
    pub tag: Option<TagFn>,
    pub builder: Option<SharedBuilder>,
}

impl Plan {
    /// `Plan(name, template)` with the defaults: entry at 10:00, intraday, one unit, touch fills, one open trade.
    pub fn new(name: &str, template: &StrategyTemplate) -> Plan {
        Plan {
            name: name.to_string(),
            template: template.clone(),
            entry_times: vec![NaiveTime::from_hms_opt(10, 0, 0).unwrap()],
            holding: "intraday".into(),
            units: 1,
            fill: "touch".into(),
            safe_exit: None,
            buyer_rules: None,
            max_open: 1,
            entry_filter: None,
            tag: None,
            builder: None,
        }
    }

    pub fn with_builder<B: PlanBuilder + 'static>(mut self, b: B) -> Plan {
        self.builder = Some(Arc::new(Mutex::new(b)));
        self
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TradeRecord {
    pub trade_id: String,
    pub plan: String,
    pub family: String,
    pub holding: String,
    pub day: NaiveDate,
    pub opened_at: Dt,
    pub exited_at: Option<Dt>,
    pub reason: Option<String>,
    pub gd: f64,
    pub costs: f64,
    pub decay_paid: f64,
    pub premium_paid: f64,
    pub tag: Value,
    pub regime: Option<String>,
}

impl TradeRecord {
    pub fn as_metric(&self) -> (f64, f64) {
        (self.gd, self.decay_paid)
    }

    /// One attribute as JSON (Python `getattr(record, attr)`), for grouping.
    pub fn attr(&self, name: &str) -> Value {
        let opt = |s: &Option<String>| s.as_ref().map(|x| json!(x)).unwrap_or(Value::Null);
        match name {
            "trade_id" => json!(self.trade_id),
            "plan" => json!(self.plan),
            "family" => json!(self.family),
            "holding" => json!(self.holding),
            "day" => json!(date_iso(self.day)),
            "reason" => opt(&self.reason),
            "tag" => self.tag.clone(),
            "regime" => opt(&self.regime),
            "gd" => fnum(self.gd),
            "costs" => fnum(self.costs),
            "decay_paid" => fnum(self.decay_paid),
            "premium_paid" => fnum(self.premium_paid),
            _ => Value::Null,
        }
    }

    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("trade_id".into(), json!(self.trade_id));
        m.insert("plan".into(), json!(self.plan));
        m.insert("family".into(), json!(self.family));
        m.insert("holding".into(), json!(self.holding));
        m.insert("day".into(), json!(date_iso(self.day)));
        m.insert("opened_at".into(), json!(dcore::clock::dt_iso(&self.opened_at)));
        m.insert("exited_at".into(), self.exited_at.map(|t| json!(dcore::clock::dt_iso(&t))).unwrap_or(Value::Null));
        m.insert("reason".into(), self.attr("reason"));
        m.insert("gd".into(), fnum(self.gd));
        m.insert("costs".into(), fnum(self.costs));
        m.insert("decay_paid".into(), fnum(self.decay_paid));
        m.insert("premium_paid".into(), fnum(self.premium_paid));
        m.insert("tag".into(), self.tag.clone());
        m.insert("regime".into(), self.attr("regime"));
        Value::Object(m)
    }
}

impl store::news::TradeSpan for TradeRecord {
    fn opened_at(&self) -> Dt {
        self.opened_at
    }
    fn exited_at(&self) -> Option<Dt> {
        self.exited_at
    }
    fn gd(&self) -> f64 {
        self.gd
    }
}

/// `trade_metrics(...)` plus the total costs and P and L of the trades.
#[derive(Clone, Debug, PartialEq)]
pub struct Metrics {
    pub base: TradeMetrics,
    pub costs: f64,
    pub gd_total: f64,
}

impl Metrics {
    pub fn to_json(&self) -> Value {
        let mut v = self.base.to_json();
        let m = v.as_object_mut().expect("an object");
        m.insert("costs".into(), fnum(self.costs));
        m.insert("gd_total".into(), fnum(self.gd_total));
        v
    }

    /// `m.get(key)` as a number (None for an unknown key).
    pub fn get(&self, key: &str) -> Option<f64> {
        let b = &self.base;
        Some(match key {
            "trades" => b.trades as f64,
            "win_rate" => b.win_rate,
            "avg_win" => b.avg_win,
            "avg_loss" => b.avg_loss,
            "expectancy" => b.expectancy,
            "longest_losing_streak" => b.longest_losing_streak as f64,
            "max_drawdown" => b.max_drawdown,
            "decay_paid" => b.decay_paid,
            "costs" => self.costs,
            "gd_total" => self.gd_total,
            _ => return None,
        })
    }
}

/// A trade's P and L change over one night.
#[derive(Clone, Debug, PartialEq)]
pub struct OvernightMove {
    pub trade_id: String,
    pub night_of: String,
    pub family: String,
    pub change: f64,
}

impl OvernightMove {
    pub fn to_json(&self) -> Value {
        json!({"trade_id": self.trade_id, "night_of": self.night_of, "family": self.family, "change": fnum(self.change)})
    }
}

/// An entry not taken: when and why.
#[derive(Clone, Debug, PartialEq)]
pub struct Skipped {
    pub ts: Dt,
    pub reason: String,
}

/// An entry refused by the risk limits.
#[derive(Clone, Debug, PartialEq)]
pub struct Refused {
    pub ts: Dt,
    pub reasons: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct HarnessResult {
    pub plan: String,
    pub trades: Vec<TradeRecord>,
    pub refused: Vec<Refused>,
    pub skipped: Vec<Skipped>,
    pub days: Vec<NaiveDate>,
    /// P and L change of each trade over each night
    pub overnight: Vec<OvernightMove>,
    /// step 14 plans, when a planner is used
    pub overnight_decisions: Vec<Value>,
    /// step 15 alerts, when a news sl is used
    pub news_alerts: Vec<Value>,
}

impl HarnessResult {
    /// Nights held, total overnight loss (positive number), profit, net and the worst night.
    pub fn overnight_metrics(&self, family: Option<&str>) -> Value {
        let moves: Vec<f64> = self.overnight.iter().filter(|m| family.is_none_or(|f| m.family == f)).map(|m| m.change).collect();
        let losses: Vec<f64> = moves.iter().filter(|x| **x < 0.0).map(|x| -x).collect();
        let profits: Vec<f64> = moves.iter().filter(|x| **x > 0.0).copied().collect();
        let (worst, worst5) = if moves.is_empty() {
            (f64::NAN, f64::NAN)
        } else {
            let mut sorted = moves.clone();
            sorted.sort_by(|a, b| a.total_cmp(b));
            let worst = moves[1..].iter().fold(moves[0], |m, &x| py_min(m, x));
            (worst, np_mean(&sorted[..(moves.len() / 20).max(1)]))
        };
        json!({"nights": moves.len(), "loss": fnum(py_sum(losses)), "profit": fnum(py_sum(profits)),
               "net": fnum(py_sum(moves.iter().copied())), "worst": fnum(worst), "worst_5pct": fnum(worst5)})
    }

    pub fn metrics(&self, trades: Option<&[&TradeRecord]>) -> Metrics {
        let all: Vec<&TradeRecord>;
        let chosen: &[&TradeRecord] = match trades {
            Some(t) => t,
            None => {
                all = self.trades.iter().collect();
                &all
            }
        };
        let pairs: Vec<(f64, f64)> = chosen.iter().map(|r| r.as_metric()).collect();
        Metrics {
            base: trade_metrics(&pairs),
            costs: py_sum(chosen.iter().map(|r| r.costs)),
            gd_total: py_sum(chosen.iter().map(|r| r.gd)),
        }
    }

    /// Metrics by one attribute of the trades (keys are the attribute's JSON value, in first-seen order).
    pub fn by(&self, attr: &str) -> Vec<(Value, Metrics)> {
        let mut groups: Vec<(Value, Vec<&TradeRecord>)> = vec![];
        for r in &self.trades {
            let k = r.attr(attr);
            match groups.iter_mut().find(|(g, _)| *g == k) {
                Some((_, v)) => v.push(r),
                None => groups.push((k, vec![r])),
            }
        }
        groups.into_iter().map(|(k, v)| (k, self.metrics(Some(&v)))).collect()
    }

    /// Metrics per walk-forward split. The final period stays untouched unless asked for.
    pub fn by_split(&self, splits: &[(String, NaiveDate, NaiveDate)], reveal_final: bool) -> Value {
        let mut out = Map::new();
        for (label, first, last) in splits {
            if label == "final" && !reveal_final {
                out.insert(label.clone(), json!("untouched"));
                continue;
            }
            let chosen: Vec<&TradeRecord> = self.trades.iter().filter(|r| *first <= r.day && r.day <= *last).collect();
            out.insert(label.clone(), self.metrics(Some(&chosen)).to_json());
        }
        Value::Object(out)
    }

    /// Mean P and L per trade over its spread, tail loss (mean of the worst 5 percent), max drawdown.
    pub fn risk_adjusted(&self, trades: Option<&[&TradeRecord]>) -> Value {
        let xs: Vec<f64> = match trades {
            Some(t) => t.iter().map(|r| r.gd).collect(),
            None => self.trades.iter().map(|r| r.gd).collect(),
        };
        if xs.len() < 2 {
            return json!({"trades": xs.len(), "ratio": null, "tail": null, "max_drawdown": null, "mean": null});
        }
        let k = 1i64.max(py_round_int(xs.len() as f64 * 0.05)) as usize;
        let cum = np_cumsum(&xs);
        let mut wall = 0.0f64;
        let mut drawdown = f64::NEG_INFINITY;
        for c in &cum {
            wall = dcore::num::np_maximum(wall, *c);
            drawdown = dcore::num::np_maximum(drawdown, wall - c);
        }
        let mut sorted = xs.clone();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let mean = np_mean(&xs);
        let sd = np_std(&xs, 1);
        json!({"trades": xs.len(), "mean": fnum(mean), "ratio": fnum(if sd != 0.0 { mean / sd } else { f64::NAN }),
               "tail": fnum(np_mean(&sorted[..k])), "max_drawdown": fnum(drawdown)})
    }

    pub fn reasons(&self) -> IndexMap<String, i64> {
        let mut counts = IndexMap::new();
        for r in &self.trades {
            let k = r.reason.clone().unwrap_or_else(|| "None".into());
            *counts.entry(k).or_insert(0) += 1;
        }
        counts
    }

    /// The result's trades and lists as JSON.
    pub fn to_json(&self) -> Value {
        json!({
            "plan": self.plan,
            "trades": self.trades.iter().map(TradeRecord::to_json).collect::<Vec<_>>(),
            "refused": self.refused.iter().map(|r| json!({"ts": dcore::clock::dt_iso(&r.ts), "reasons": r.reasons})).collect::<Vec<_>>(),
            "skipped": self.skipped.iter().map(|s| json!({"ts": dcore::clock::dt_iso(&s.ts), "reason": s.reason})).collect::<Vec<_>>(),
            "days": self.days.iter().map(|d| date_iso(*d)).collect::<Vec<_>>(),
            "overnight": self.overnight.iter().map(OvernightMove::to_json).collect::<Vec<_>>(),
            "overnight_decisions": self.overnight_decisions,
            "news_alerts": self.news_alerts,
        })
    }
}

/// Consecutive folds over the first part of the history, then a final untouched period. (Python defaults: folds 3,
/// final_fraction 0.2.)
pub fn walk_forward_splits(days: &[NaiveDate], folds: usize, final_fraction: f64) -> Result<Vec<(String, NaiveDate, NaiveDate)>, String> {
    let days: Vec<NaiveDate> = days.iter().copied().collect::<BTreeSet<_>>().into_iter().collect();
    if days.len() < folds + 1 {
        return Err("not enough days for the requested folds".into());
    }
    let n_final = 1i64.max(py_round_int(days.len() as f64 * final_fraction)) as usize;
    let body = &days[..days.len() - n_final];
    let size = 1usize.max(body.len() / folds);
    let mut out = vec![];
    for i in 0..folds {
        let first = body[i * size];
        let last = if i == folds - 1 { body[body.len() - 1] } else { body[(i + 1) * size - 1] };
        out.push((format!("fold{}", i + 1), first, last));
    }
    out.push(("final".into(), days[days.len() - n_final], days[days.len() - 1]));
    Ok(out)
}

// ------------------------------------------------------------------------------------------------
// Backtest
// ------------------------------------------------------------------------------------------------

fn carry_template(plan: &Plan) -> Result<StrategyTemplate, String> {
    if plan.template.family == "buying" || plan.holding != "intraday" {
        return with_holding(&plan.template, &plan.holding, None);
    }
    Ok(plan.template.clone())
}

/// The step 14 overnight planner the harness can drive (optionselling/overnight.py is not ported in Rust; a caller
/// supplies its own).
pub trait OvernightPlanner {
    /// `planner.rules.decide_at`
    fn decide_at(&self) -> NaiveTime;
    /// `planner.decide_and_apply(...)`: the summaries of the decisions whose action is not "none".
    #[allow(clippy::too_many_arguments)]
    fn decide_and_apply(
        &mut self,
        sim: &mut Simulator,
        priced: &PricedChain,
        ts: Dt,
        bars: &[Bar],
        today: &Bar,
        events: &[Event],
        holidays: &Holidays,
        news_alert: Option<String>,
    ) -> Vec<Value>;
}

/// The optional parts of `backtest(...)`.
#[derive(Default)]
pub struct BacktestOptions<'a> {
    pub costs: Option<CostModel>,
    pub risk_limits: Option<RiskLimits>,
    pub events: &'a [Event],
    pub holidays: Holidays,
    pub regimes: Option<&'a dyn RegimeLookup>,
    pub context: Option<Map<String, Value>>,
    pub exit_manager: Option<ExitManager>,
    pub overnight: Option<&'a mut dyn OvernightPlanner>,
    pub news: Option<&'a mut NewsSL>,
    pub on_capture: Option<&'a mut dyn FnMut(&mut Simulator, &PricedChain, Dt)>,
}

fn sim_err(e: SimError) -> String {
    e.to_string()
}

/// Trade one plan over a priced history through the shared simulator, costs always included. `on_capture(sim,
/// priced, ts)` trades after the marks at every snapshot (a builder may carry its own).
pub fn backtest(plan: &Plan, priced_history: &[(Dt, PricedChain)], cfg: &Settings, o: BacktestOptions) -> Result<HarnessResult, String> {
    if priced_history.is_empty() {
        return Err("empty history".into());
    }
    let BacktestOptions { costs, risk_limits, events, holidays, regimes, context, exit_manager, mut overnight, mut news, mut on_capture } = o;
    let costs = costs.unwrap_or_else(|| CostModel::from_settings(cfg));
    let risk = risk_limits.map(|l| RiskBook::new(Some(l), cfg, Some(costs.clone())));
    let mut sim = Simulator::new(
        cfg,
        SimulatorOptions {
            costs: Some(costs),
            risk,
            holidays: holidays.clone(),
            touch_fills: plan.fill == "touch",
            exit_manager,
            ..Default::default()
        },
    )
    .map_err(sim_err)?;
    let template = carry_template(plan)?;
    if let Some(b) = &plan.builder {
        b.lock().reset();
    }
    let mut taken: HashSet<(NaiveDate, NaiveTime)> = HashSet::new();
    let mut tags: HashMap<String, Value> = HashMap::new();
    let mut days_seen: Vec<NaiveDate> = vec![];
    let mut result = HarnessResult { plan: plan.name.clone(), ..Default::default() };
    let ctx_extra = context.unwrap_or_default();
    let mut closes: Vec<f64> = vec![];
    let mut bars: Vec<Bar> = vec![];
    let mut today = Bar { day: String::new(), open: 0.0, high: 0.0, low: 0.0, close: 0.0, vix_close: None, source: String::new() };
    let mut last_spot = f64::NAN; // the previous capture's spot, set at the end of each pass
    let mut planned_days: HashSet<NaiveDate> = HashSet::new();
    let builder_hook = plan.builder.as_ref().filter(|b| b.lock().has_on_capture()).cloned();
    for (ts, priced) in priced_history {
        let ts = *ts;
        let day = ts.date_naive();
        let spot = priced.frame.spot;
        let mut at_close: Vec<(String, f64)> = vec![];
        if days_seen.last() != Some(&day) {
            if !days_seen.is_empty() {
                closes.push(last_spot);
                bars.push(today.clone());
                at_close = sim
                    .positions
                    .values()
                    .filter(|p| p.is_open())
                    .filter_map(|p| p.last_mark.as_ref().map(|m| (p.trade_id.clone(), m.gd)))
                    .collect();
            }
            days_seen.push(day);
            today = Bar { day: date_iso(day), open: spot, high: spot, low: spot, close: spot, vix_close: None, source: String::new() };
        }
        today.high = py_max(today.high, spot);
        today.low = py_min(today.low, spot);
        today.close = spot;
        today.vix_close = Some(priced.frame.vix);
        last_spot = spot;
        if let Some(n) = news.as_deref_mut() {
            // step 15: headlines that have arrived tighten risk before the trades are marked
            let raised = n.on_capture(Some(&mut sim), priced, &ts);
            result.news_alerts.extend(raised);
        }
        sim.mark(Some(priced), Some(ts), events).map_err(sim_err)?;
        for (trade_id, before) in at_close {
            let pos = &sim.positions[&trade_id];
            let after = if pos.is_open() {
                pos.last_mark.as_ref().map(|m| m.gd).unwrap_or(f64::NAN)
            } else {
                pos.final_gd.unwrap_or(f64::NAN)
            };
            result.overnight.push(OvernightMove {
                trade_id,
                night_of: date_iso(days_seen[days_seen.len() - 2]),
                family: pos.family.clone(),
                change: after - before,
            });
        }
        if let Some(planner) = overnight.as_deref_mut() {
            if !planned_days.contains(&day) && ts.time() >= planner.decide_at() && is_operating_day(day, &holidays) {
                planned_days.insert(day);
                let alert = news.as_deref().and_then(|n| n.alert_today(&ts));
                let made = planner.decide_and_apply(&mut sim, priced, ts, &bars, &today, events, &holidays, alert);
                result.overnight_decisions.extend(made);
            }
        }
        if let Some(hook) = on_capture.as_deref_mut() {
            hook(&mut sim, priced, ts);
        } else if let Some(b) = &builder_hook {
            b.lock().on_capture(&mut sim, priced, ts);
        }
        for &at in &plan.entry_times {
            let key = (day, at);
            if taken.contains(&key) || ts < combine(day, at, cfg) {
                continue;
            }
            taken.insert(key);
            if !is_operating_day(day, &holidays) {
                continue;
            }
            if sim.positions.values().filter(|p| p.is_open()).count() >= plan.max_open {
                result.skipped.push(Skipped { ts, reason: "maximum open positions".into() });
                continue;
            }
            if news.as_deref().is_some_and(|n| n.paused(&ts)) {
                result.skipped.push(Skipped { ts, reason: "news pause: no new trades after a major headline".into() });
                continue;
            }
            let (b, holding, rules, tag) = {
                let ctx = Ctx {
                    context: &ctx_extra,
                    ts,
                    day,
                    closes: &closes,
                    bars: &bars,
                    today: &today,
                    sim: &sim,
                    plan,
                    holidays: &holidays,
                    events,
                };
                if let Some(f) = &plan.entry_filter {
                    if let Err(reason) = f(priced, &ctx) {
                        result.skipped.push(Skipped { ts, reason: if reason.is_empty() { "filter".into() } else { reason } });
                        continue;
                    }
                }
                let mut holding = plan.holding.clone();
                let mut rules = plan.buyer_rules.clone();
                let b = if let Some(builder) = &plan.builder {
                    match builder.lock().build(priced, &ctx)? {
                        Built::Skip(reason) => {
                            result.skipped.push(Skipped { ts, reason: if reason.is_empty() { "builder".into() } else { reason } });
                            continue;
                        }
                        Built::Trade { build, holding: h, buyer_rules } => {
                            if let Some(h) = h {
                                holding = h;
                            }
                            if buyer_rules.is_some() {
                                rules = buyer_rules;
                            }
                            build
                        }
                    }
                } else {
                    let expiry = match &template.expiry_rule {
                        Some(rule) => pick_expiry(priced, Some(rule)),
                        None => priced.nearest_expiry(),
                    };
                    match build(&template, priced, expiry, plan.units, None, &plan.fill, cfg) {
                        Ok(b) => b,
                        Err(err) => {
                            result.skipped.push(Skipped { ts, reason: err });
                            continue;
                        }
                    }
                };
                let tag = plan.tag.as_ref().map(|f| f(priced, &b, &ctx)).unwrap_or(Value::Null);
                (b, holding, rules, tag)
            };
            match sim.place(&b, priced, Some(ts), &holding, plan.safe_exit, rules, None) {
                Ok(trade_id) => {
                    tags.insert(trade_id, tag);
                }
                Err(SimError::Limit(err)) => {
                    result.refused.push(Refused { ts, reasons: err.reasons });
                }
                Err(e) => return Err(e.to_string()),
            }
        }
    }
    let (last_ts, last_priced) = &priced_history[priced_history.len() - 1];
    let open: Vec<String> = sim.positions.values().filter(|p| p.is_open()).map(|p| p.trade_id.clone()).collect();
    for id in open {
        sim.exit(&id, "end_of_history", Some(last_priced), Some(*last_ts)).map_err(sim_err)?;
    }
    for pos in sim.positions.values() {
        if pos.status != "exited" {
            continue;
        }
        let day = pos.opened_at.date_naive();
        result.trades.push(TradeRecord {
            trade_id: pos.trade_id.clone(),
            plan: plan.name.clone(),
            family: pos.family.clone(),
            holding: pos.holding.clone(),
            day,
            opened_at: pos.opened_at,
            exited_at: pos.exited_at,
            reason: pos.exit_reason.clone(),
            gd: pos.final_gd.unwrap_or(f64::NAN),
            costs: pos.costs_paid,
            decay_paid: py_max(0.0, -pos.decay_accrued),
            premium_paid: pos.premium_paid,
            tag: tags.get(&pos.trade_id).cloned().unwrap_or(Value::Null),
            regime: regimes.and_then(|r| r.regime_of(&date_iso(day)).map(str::to_string)),
        });
    }
    result.days = days_seen;
    Ok(result)
}

/// `{plan.name: backtest(plan, ...)}` for every plan; `opts()` gives each backtest its options.
pub fn compare_plans<'a>(
    plans: &[Plan],
    priced_history: &[(Dt, PricedChain)],
    cfg: &Settings,
    opts: &dyn Fn() -> BacktestOptions<'a>,
) -> Result<IndexMap<String, HarnessResult>, String> {
    let mut out = IndexMap::new();
    for p in plans {
        out.insert(p.name.clone(), backtest(p, priced_history, cfg, opts())?);
    }
    Ok(out)
}

/// For each fold after the first, choose the plan that was best on the folds before it and report how that choice
/// did on the fold itself. The final period stays untouched. (Python default key: "expectancy".)
pub fn walk_forward_choice<'a>(
    plans: &[Plan],
    priced_history: &[(Dt, PricedChain)],
    splits: &[(String, NaiveDate, NaiveDate)],
    key: &str,
    cfg: &Settings,
    opts: &dyn Fn() -> BacktestOptions<'a>,
) -> Result<Vec<Value>, String> {
    let results = compare_plans(plans, priced_history, cfg, opts)?;
    let folds: Vec<&(String, NaiveDate, NaiveDate)> = splits.iter().filter(|s| s.0 != "final").collect();
    let mut out = vec![];
    for i in 1..folds.len() {
        let (first, last) = (folds[0].1, folds[i - 1].2);
        let mut best: Option<(f64, &str)> = None;
        for (name, res) in &results {
            let chosen: Vec<&TradeRecord> = res.trades.iter().filter(|r| first <= r.day && r.day <= last).collect();
            let value = res.metrics(Some(&chosen)).get(key).filter(|v| !v.is_nan()).unwrap_or(f64::NEG_INFINITY);
            let better = match best {
                None => true,
                Some((bv, bn)) => value > bv || (value == bv && name.as_str() > bn),
            };
            if better {
                best = Some((value, name.as_str()));
            }
        }
        let best = best.expect("at least one plan").1.to_string();
        let (label, f_first, f_last) = folds[i];
        let chosen = &results[&best];
        let trades: Vec<&TradeRecord> = chosen.trades.iter().filter(|r| *f_first <= r.day && r.day <= *f_last).collect();
        out.push(json!({"fold": label, "chosen": best, "metrics": chosen.metrics(Some(&trades)).to_json()}));
    }
    Ok(out)
}

/// A fixed SL and target for buyers (no booking, trail, time stop, decay or event rules), the baseline that the
/// step 20 rule set has to beat. (Python defaults: 0.35, 1.0.)
pub fn fixed_buyer_rules(premium_sl_pct: f64, target_r: f64) -> BuyerExitRules {
    BuyerExitRules {
        premium_sl_pct,
        book_at_r: target_r,
        book_fraction: 1.0,
        time_stop_minutes: 1_000_000,
        time_stop_sessions: 1_000_000,
        decay_vs_profit_fraction: 1e9,
        event_exit: false,
        ..Default::default()
    }
}

/// (holding, entry time) cases of `compare_exit_rules`.
pub fn exit_cases() -> Vec<(String, NaiveTime)> {
    vec![
        ("intraday".into(), NaiveTime::from_hms_opt(10, 0, 0).unwrap()),
        ("btst".into(), NaiveTime::from_hms_opt(15, 10, 0).unwrap()),
    ]
}

/// One side of one exit-rule case.
#[derive(Clone, Debug, PartialEq)]
pub struct ExitSide {
    pub trades: i64,
    pub expectancy: f64,
    pub gd_total: f64,
    pub win_rate: f64,
    pub max_drawdown: f64,
}

impl ExitSide {
    fn get(&self, field: &str) -> f64 {
        match field {
            "expectancy" => self.expectancy,
            "gd_total" => self.gd_total,
            "win_rate" => self.win_rate,
            "max_drawdown" => self.max_drawdown,
            _ => f64::NAN,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({"trades": self.trades, "expectancy": fnum(self.expectancy), "gd_total": fnum(self.gd_total),
               "win_rate": fnum(self.win_rate), "max_drawdown": fnum(self.max_drawdown)})
    }
}

/// One (world, strategy) case of `compare_exit_rules`.
#[derive(Clone, Debug, PartialEq)]
pub struct ExitCase {
    pub world: String,
    pub strategy: String,
    pub rules: ExitSide,
    pub rules_folds: Value,
    pub baseline: ExitSide,
    pub baseline_folds: Value,
}

impl ExitCase {
    fn side(&self, name: &str) -> &ExitSide {
        if name == "rules" {
            &self.rules
        } else {
            &self.baseline
        }
    }

    pub fn to_json(&self) -> Value {
        json!({"world": self.world, "strategy": self.strategy, "rules": self.rules.to_json(), "rules_folds": self.rules_folds,
               "baseline": self.baseline.to_json(), "baseline_folds": self.baseline_folds})
    }
}

/// Step 20 done-when on history: the buyer exit rules (`rules`, the step 20 set by default) against a fixed SL and
/// target (`baseline`), for each buying strategy, holding and world. Per holding the rule set beats the baseline
/// when its mean expectancy is higher, it wins in at least `win_share` of the cases, and its mean drawdown is no
/// worse. (Python defaults: strategies long_call and long_put, cases `exit_cases()`, folds 3, win_share 2/3.)
#[allow(clippy::too_many_arguments)]
pub fn compare_exit_rules(
    worlds: &[(String, PricedHistory)],
    cfg: &Settings,
    rules: Option<BuyerExitRules>,
    baseline: Option<BuyerExitRules>,
    strategies: &[&str],
    cases: &[(String, NaiveTime)],
    folds: usize,
    reveal_final: bool,
    win_share: f64,
) -> Result<Value, String> {
    let rules = rules.unwrap_or_default();
    let baseline = baseline.unwrap_or_else(|| fixed_buyer_rules(0.35, 1.0));
    let sides = [("rules", &rules), ("baseline", &baseline)];
    let mut holding_types = Map::new();
    for (holding, at) in cases {
        let mut rows: Vec<ExitCase> = vec![];
        let mut reasons: IndexMap<&str, IndexMap<String, i64>> = sides.iter().map(|(n, _)| (*n, IndexMap::new())).collect();
        for (label, priced) in worlds {
            if priced.is_empty() {
                continue;
            }
            let days: Vec<NaiveDate> = priced.iter().map(|(ts, _)| ts.date_naive()).collect::<BTreeSet<_>>().into_iter().collect();
            let splits = if days.len() > folds { Some(walk_forward_splits(&days, folds, 0.2)?) } else { None };
            for key in strategies {
                let mut got: Vec<(ExitSide, Value)> = vec![];
                for (name, chosen) in &sides {
                    let template = BUYING_LIBRARY.get(*key).ok_or_else(|| format!("unknown strategy {key}"))?;
                    let plan = Plan {
                        entry_times: vec![*at],
                        holding: holding.clone(),
                        buyer_rules: Some((*chosen).clone()),
                        ..Plan::new(&format!("{key} {name}"), template)
                    };
                    let res = backtest(&plan, priced, cfg, BacktestOptions::default())?;
                    let m = res.metrics(None);
                    let side = ExitSide {
                        trades: m.base.trades,
                        expectancy: m.base.expectancy,
                        gd_total: m.gd_total,
                        win_rate: m.base.win_rate,
                        max_drawdown: m.base.max_drawdown,
                    };
                    let f = match &splits {
                        Some(s) => res.by_split(s, reveal_final),
                        None => json!({}),
                    };
                    for (reason, count) in res.reasons() {
                        *reasons[*name].entry(reason).or_insert(0) += count;
                    }
                    got.push((side, f));
                }
                let (base_side, base_folds) = got.pop().expect("baseline");
                let (rule_side, rule_folds) = got.pop().expect("rules");
                rows.push(ExitCase {
                    world: label.clone(),
                    strategy: key.to_string(),
                    rules: rule_side,
                    rules_folds: rule_folds,
                    baseline: base_side,
                    baseline_folds: base_folds,
                });
            }
        }
        holding_types.insert(holding.clone(), exit_verdict(&rows, &reasons, win_share));
    }
    let world_names: Vec<&str> = worlds.iter().map(|(l, _)| l.as_str()).collect();
    Ok(json!({"holding_types": holding_types, "worlds": world_names}))
}

/// The verdict of one holding type over its cases.
pub fn exit_verdict(rows: &[ExitCase], reasons: &IndexMap<&str, IndexMap<String, i64>>, win_share: f64) -> Value {
    let mean = |name: &str, field: &str| {
        let xs: Vec<f64> = rows
            .iter()
            .map(|r| r.side(name))
            .filter(|s| s.trades != 0 && s.get(field).is_finite())
            .map(|s| s.get(field))
            .collect();
        if xs.is_empty() {
            f64::NAN
        } else {
            np_mean(&xs)
        }
    };
    let scored: Vec<&ExitCase> = rows.iter().filter(|r| r.rules.trades != 0 && r.baseline.trades != 0).collect();
    let wins = scored.iter().filter(|r| r.rules.expectancy > r.baseline.expectancy).count();
    let mut summary = Map::new();
    let mut means: HashMap<&str, (f64, f64)> = HashMap::new();
    for name in ["rules", "baseline"] {
        let (e, d) = (mean(name, "expectancy"), mean(name, "max_drawdown"));
        means.insert(name, (e, d));
        let reason_map: Map<String, Value> = reasons[name].iter().map(|(k, v)| (k.clone(), json!(v))).collect();
        summary.insert(
            name.into(),
            json!({"expectancy": fnum(e), "gd_total": fnum(mean(name, "gd_total")), "win_rate": fnum(mean(name, "win_rate")),
                   "max_drawdown": fnum(d), "trades": rows.iter().map(|r| r.side(name).trades).sum::<i64>(),
                   "reasons": reason_map}),
        );
    }
    let higher = means["rules"].0 > means["baseline"].0;
    let often = !scored.is_empty() && wins as f64 >= win_share * scored.len() as f64;
    let drawdown_ok = !(means["rules"].1 > means["baseline"].1);
    let beats = !scored.is_empty() && higher && often && drawdown_ok;
    let mut why: Vec<String> = vec![];
    if scored.is_empty() {
        why.push("no trades on one side".into());
    } else {
        if !higher {
            why.push("mean expectancy is not higher".into());
        }
        if !often {
            why.push(format!("wins {wins} of {} cases, below {}%", scored.len(), fmt_f(win_share * 100.0, 0, false, false)));
        }
        if !drawdown_ok {
            why.push("mean drawdown is worse".into());
        }
    }
    json!({"cases": rows.iter().map(ExitCase::to_json).collect::<Vec<_>>(), "wins": wins, "scored": scored.len(),
           "summary": summary, "beats": beats, "why_not": why})
}

pub fn summary_table(results: &IndexMap<String, HarnessResult>) -> Vec<Value> {
    results
        .iter()
        .map(|(name, res)| {
            let m = res.metrics(None);
            let b = &m.base;
            json!({"plan": name, "trades": b.trades, "win_rate": fnum(b.win_rate), "expectancy": fnum(b.expectancy),
                   "avg_win": fnum(b.avg_win), "avg_loss": fnum(b.avg_loss), "gd_total": fnum(m.gd_total),
                   "costs": fnum(m.costs), "decay_paid": fnum(b.decay_paid), "max_drawdown": fnum(b.max_drawdown),
                   "longest_losing_streak": b.longest_losing_streak, "refused": res.refused.len()})
        })
        .collect()
}
