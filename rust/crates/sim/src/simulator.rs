//! Step 5: simulator upgrade, shared by selling and buying trades (simulator.py).
//!
//! * Multi-leg orders from the strategy library (or typed in by hand), with fill slippage, brokerage and taxes on
//!   every order.
//! * Position tracker: live P and L, net Greeks, distance to SL and target, margin used (for buyers: the premium
//!   paid and the percent of it left), theta per day, distance to the nearest breakeven and time held.
//! * Basic exits for both sides: SL, target, Safe Exit and time exit, plus settlement at expiry. Bought positions
//!   also go through the step 20 rules (strat::buyer), applied by this same exit path. SL changes follow the
//!   guardrails: tightened freely, never widened beyond the original plan, never removed.
//! * Mode switch: a live broker feed or manual price entry (ManualFeed / FileFeed / SyntheticFeed).
//! * Trade journal: every action is logged, in memory and in the telemetry store when one is attached.

use crate::util::{now_from, Clock};
use dcore::clock::{dt_iso, localize, session_index, tau_years, total_seconds, Dt, Holidays};
use dcore::config::Settings;
use dcore::costs::CostModel;
use dcore::model::{finite, Event};
use dcore::num::{py_max, py_sum};
use dcore::pyjson::{fnum, onum};
use feeds::feeds::BrokerFeed;
use indexmap::IndexMap;
use quant::analyzer::density_levels;
use quant::pricing::{black_76_value, intrinsic, price_chain_arc, Greeks, PricedChain};
use serde_json::{json, Map, Value};
use std::collections::VecDeque;
use std::sync::Arc;
use store::telemetry::TelemetryStore;
use strat::buyer::{
    direction_of, evaluate_buyer_exits, BuyerExitRules, GuardrailError, LimitBreach, Mark, PositionView, RiskBook,
};
use strat::exits::ExitManager;
use strat::strategies::{breakevens, exit_levels, extremes, margin_estimate, net_greeks, side_of, Leg, StrategyBuild, DIRECT, HOLDINGS};

pub const FEED_MODES: [&str; 2] = ["live", "manual"];
pub const SL_REASONS: [&str; 3] = ["sl", "premium_sl", "underlying_sl"];

/// What the simulator raises: Python's ValueError / KeyError, the buyer guardrails and limits, and store or feed
/// failures.
#[derive(Debug)]
pub enum SimError {
    Value(String),
    Key(String),
    Guardrail(GuardrailError),
    Limit(LimitBreach),
    Store(String),
    Feed(String),
}

impl std::fmt::Display for SimError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SimError::Value(m) | SimError::Store(m) | SimError::Feed(m) => f.write_str(m),
            SimError::Key(m) => write!(f, "{}", misc::util::py_repr_str(m)),
            SimError::Guardrail(e) => write!(f, "{e}"),
            SimError::Limit(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for SimError {}

impl From<store::util::StoreError> for SimError {
    fn from(e: store::util::StoreError) -> Self {
        SimError::Store(e.to_string())
    }
}

impl From<GuardrailError> for SimError {
    fn from(e: GuardrailError) -> Self {
        SimError::Guardrail(e)
    }
}

impl From<LimitBreach> for SimError {
    fn from(e: LimitBreach) -> Self {
        SimError::Limit(e)
    }
}

pub type SimResult<T> = Result<T, SimError>;

fn val(m: String) -> SimError {
    SimError::Value(m)
}

/// Arms once P and L reaches `arm_fraction` of the target, then exits if P and L falls back to `floor_gd` (cost by
/// default).
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SafeExitRule {
    pub arm_fraction: f64,
    pub floor_gd: f64,
}

impl Default for SafeExitRule {
    fn default() -> Self {
        SafeExitRule { arm_fraction: 0.5, floor_gd: 0.0 }
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Position {
    pub trade_id: String,
    pub build: StrategyBuild,
    pub family: String,
    pub holding: String,
    pub opened_at: Dt,
    pub spot_at_entry: f64,
    pub direction: i64,
    pub sl_gd: f64,
    pub original_sl_gd: f64,
    pub target_gd: f64,
    pub time_exit: Dt,
    pub safe_exit: Option<SafeExitRule>,
    pub buyer_rules: Option<BuyerExitRules>,
    pub units_open: Vec<i64>,
    pub costs_paid: f64,
    pub premium_paid: f64,
    pub underlying_sl: Option<f64>,
    pub realized_gross: f64,
    /// "open" | "exited" | "abandoned"
    pub status: String,
    pub wall_gd: f64,
    pub safe_exit_armed: bool,
    pub first_target_hit: bool,
    pub event_reduced: bool,
    pub decay_accrued: f64,
    pub last_mark: Option<Mark>,
    /// the last 30 spots seen
    pub spot_marks: VecDeque<f64>,
    /// call wall and trough when placed
    pub levels_at_entry: Option<(f64, f64)>,
    pub vix_at_entry: f64,
    pub max_profit_at_entry: f64,
    /// one-off exit manager rules already applied
    pub flags: IndexMap<String, bool>,
    pub exited_at: Option<Dt>,
    pub exit_reason: Option<String>,
    pub final_gd: Option<f64>,
}

pub const SPOT_MARKS_MAX: usize = 30;

impl Position {
    fn push_spot(&mut self, spot: f64) {
        if self.spot_marks.len() == SPOT_MARKS_MAX {
            self.spot_marks.pop_front();
        }
        self.spot_marks.push_back(spot);
    }

    /// The build with only the units still open (None when nothing is open).
    pub fn open_build(&self) -> Option<StrategyBuild> {
        let comps: Vec<Leg> = self
            .build
            .legs
            .iter()
            .zip(&self.units_open)
            .filter(|(_, u)| **u > 0)
            .map(|(c, u)| Leg { units: *u, ..c.clone() })
            .collect();
        if comps.is_empty() {
            None
        } else {
            Some(StrategyBuild { legs: comps, ..self.build.clone() })
        }
    }

    pub fn is_open(&self) -> bool {
        self.status == "open"
    }

    pub fn summary(&self) -> Value {
        let mut d = Map::new();
        d.insert("trade_id".into(), json!(self.trade_id));
        d.insert("strategy".into(), json!(self.build.title));
        d.insert("key".into(), json!(self.build.key));
        d.insert("family".into(), json!(self.family));
        d.insert("holding".into(), json!(self.holding));
        d.insert("status".into(), json!(self.status));
        d.insert("opened_at".into(), json!(dt_iso(&self.opened_at)));
        d.insert("units_open".into(), json!(self.units_open));
        d.insert("legs".into(), Value::Array(self.build.legs.iter().map(Leg::to_dict).collect()));
        d.insert("premium_paid".into(), fnum(self.premium_paid));
        d.insert("sl_gd".into(), fnum(self.sl_gd));
        d.insert("target_gd".into(), fnum(self.target_gd));
        d.insert("underlying_sl".into(), onum(self.underlying_sl));
        d.insert("first_target_hit".into(), json!(self.first_target_hit));
        d.insert("safe_exit_armed".into(), json!(self.safe_exit_armed));
        d.insert("costs_paid".into(), fnum(self.costs_paid));
        d.insert("decay_accrued".into(), fnum(self.decay_accrued));
        d.insert("exit_reason".into(), self.exit_reason.as_ref().map(|r| json!(r)).unwrap_or(Value::Null));
        d.insert("exited_at".into(), self.exited_at.map(|t| json!(dt_iso(&t))).unwrap_or(Value::Null));
        d.insert("final_gd".into(), onum(self.final_gd));
        d.insert(
            "mark".into(),
            match &self.last_mark {
                None => Value::Null,
                Some(m) => {
                    let mut x = Map::new();
                    x.insert("ts".into(), json!(dt_iso(&m.ts)));
                    x.insert("spot".into(), fnum(m.spot));
                    x.insert("gd".into(), fnum(m.gd));
                    x.insert("open_value".into(), fnum(m.open_value));
                    x.insert("premium_left_pct".into(), fnum(m.premium_left_pct));
                    x.insert("margin_used".into(), fnum(m.margin_used));
                    x.insert("delta".into(), fnum(m.net_greeks.delta));
                    x.insert("gamma".into(), fnum(m.net_greeks.gamma));
                    x.insert("decay_per_day".into(), fnum(m.decay_per_day));
                    x.insert("vega".into(), fnum(m.net_greeks.vega));
                    x.insert("distance_to_sl".into(), fnum(m.distance_to_sl));
                    x.insert("distance_to_target".into(), fnum(m.distance_to_target));
                    x.insert("breakeven_distance".into(), fnum(m.breakeven_distance));
                    x.insert("days_held".into(), fnum(m.days_held));
                    x.insert("sessions_held".into(), json!(m.sessions_held));
                    Value::Object(x)
                }
            },
        );
        Value::Object(d)
    }

    fn news_view(&self) -> store::news::PositionView {
        store::news::PositionView {
            trade_id: self.trade_id.clone(),
            status: self.status.clone(),
            sl_gd: self.sl_gd,
            original_sl_gd: self.original_sl_gd,
            mark_gd: self.last_mark.as_ref().map(|m| m.gd),
            family: self.family.clone(),
            defined_risk: self.build.defined_risk,
        }
    }
}

impl PositionView for Position {
    type Mark = Mark;
    fn trade_id(&self) -> &str {
        &self.trade_id
    }
    fn build(&self) -> &StrategyBuild {
        &self.build
    }
    fn family(&self) -> &str {
        &self.family
    }
    fn holding(&self) -> &str {
        &self.holding
    }
    fn opened_at(&self) -> Dt {
        self.opened_at
    }
    fn spot_at_entry(&self) -> f64 {
        self.spot_at_entry
    }
    fn direction(&self) -> i64 {
        self.direction
    }
    fn sl_gd(&self) -> f64 {
        self.sl_gd
    }
    fn buyer_rules(&self) -> Option<&BuyerExitRules> {
        self.buyer_rules.as_ref()
    }
    fn units_open(&self) -> &[i64] {
        &self.units_open
    }
    fn costs_paid(&self) -> f64 {
        self.costs_paid
    }
    fn premium_paid(&self) -> f64 {
        self.premium_paid
    }
    fn underlying_sl(&self) -> Option<f64> {
        self.underlying_sl
    }
    fn wall_gd(&self) -> f64 {
        self.wall_gd
    }
    fn first_target_hit(&self) -> bool {
        self.first_target_hit
    }
    fn event_reduced(&self) -> bool {
        self.event_reduced
    }
    fn decay_accrued(&self) -> f64 {
        self.decay_accrued
    }
    fn last_mark(&self) -> Option<&Mark> {
        self.last_mark.as_ref()
    }
    fn spot_marks(&self) -> &VecDeque<f64> {
        &self.spot_marks
    }
    fn levels_at_entry(&self) -> (Option<f64>, Option<f64>) {
        match self.levels_at_entry {
            Some((c, p)) => (Some(c), Some(p)),
            None => (None, None),
        }
    }
    fn vix_at_entry(&self) -> f64 {
        self.vix_at_entry
    }
    fn max_profit_at_entry(&self) -> f64 {
        self.max_profit_at_entry
    }
    fn flag(&self, name: &str) -> bool {
        self.flags.get(name).copied().unwrap_or(false)
    }
    fn exit_reason(&self) -> Option<&str> {
        self.exit_reason.as_deref()
    }
    fn final_gd(&self) -> Option<f64> {
        self.final_gd
    }
}

/// A journal listener (notifications): given every record; its errors are logged, not raised.
pub type Listener = Box<dyn FnMut(&Value) -> Result<(), String> + Send>;

///
/// Serializes (for the desk's saved session) everything but its connections: the store, the broker feed, the
/// journal listeners and the clock come back empty and are put back by the owner.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Simulator {
    #[serde(with = "strat::persist::SettingsDef")]
    pub cfg: Settings,
    #[serde(skip)]
    pub store: Option<Arc<TelemetryStore>>,
    #[serde(skip)]
    pub feed: Option<Box<dyn BrokerFeed>>,
    pub mode: String,
    #[serde(with = "strat::persist::CostModelDef")]
    pub costs: CostModel,
    pub risk: Option<RiskBook>,
    pub holidays: Holidays,
    /// exit at the bid / ask quote instead of the mid
    pub touch_fills: bool,
    /// step 13: dynamic SL and target for every open trade
    pub exit_manager: Option<ExitManager>,
    pub positions: IndexMap<String, Position>,
    pub actions: Vec<Value>,
    /// callables given every journal record (notifications); errors are logged, not raised
    #[serde(skip)]
    pub listeners: Vec<Listener>,
    ids: i64,
    /// `now_local` (tests and golden runs pin it).
    #[serde(skip)]
    pub clock: Option<Clock>,
}

/// The optional parts of a `Simulator(...)`.
#[derive(Default)]
pub struct SimulatorOptions {
    pub store: Option<Arc<TelemetryStore>>,
    pub feed: Option<Box<dyn BrokerFeed>>,
    /// "manual" when None
    pub mode: Option<String>,
    pub costs: Option<CostModel>,
    pub risk: Option<RiskBook>,
    pub holidays: Holidays,
    pub touch_fills: bool,
    pub exit_manager: Option<ExitManager>,
    pub clock: Option<Clock>,
}

impl Simulator {
    pub fn new(cfg: &Settings, o: SimulatorOptions) -> SimResult<Simulator> {
        let mode = o.mode.unwrap_or_else(|| "manual".into());
        if !FEED_MODES.contains(&mode.as_str()) {
            return Err(val("mode must be one of ('live', 'manual')".into()));
        }
        Ok(Simulator {
            cfg: cfg.clone(),
            store: o.store,
            feed: o.feed,
            mode,
            costs: o.costs.unwrap_or_else(|| CostModel::from_settings(cfg)),
            risk: o.risk,
            holidays: o.holidays,
            touch_fills: o.touch_fills,
            exit_manager: o.exit_manager,
            positions: IndexMap::new(),
            actions: vec![],
            listeners: vec![],
            ids: 0,
            clock: o.clock,
        })
    }

    /// `Simulator(cfg)` with every default.
    pub fn basic(cfg: &Settings) -> Simulator {
        Simulator::new(cfg, SimulatorOptions::default()).expect("manual mode")
    }

    fn now_or(&self, now: Option<Dt>) -> Dt {
        localize(now.unwrap_or_else(|| now_from(&self.clock, &self.cfg)), &self.cfg)
    }

    // ---- journal ------------------------------------------------------------------------------------------------

    fn log(&mut self, action: &str, trade_id: Option<&str>, ts: Option<Dt>, detail: Map<String, Value>) -> SimResult<Value> {
        let ts = self.now_or(ts);
        let detail = Value::Object(detail);
        let record = json!({"ts": dt_iso(&ts), "trade_id": trade_id, "action": action, "detail": detail});
        self.actions.push(record.clone());
        if let Some(store) = &self.store {
            store.log_sim_action(trade_id, action, &detail, Some(&ts))?;
        }
        for listen in self.listeners.iter_mut() {
            if let Err(e) = listen(&record) {
                log::error!("journal listener failed: {e}");
            }
        }
        Ok(record)
    }

    /// Journal a decision made outside the exit rules (an overnight plan, a news alert).
    pub fn note(&mut self, action: &str, trade_id: Option<&str>, ts: Option<Dt>, detail: Map<String, Value>) -> SimResult<Value> {
        self.log(action, trade_id, ts, detail)
    }

    /// Journal a order refused before placement (hard rules or risk limits).
    pub fn log_refusal(&mut self, strategy: &str, reasons: &[String], ts: Option<Dt>) -> SimResult<()> {
        let mut d = Map::new();
        d.insert("strategy".into(), json!(strategy));
        d.insert("reasons".into(), json!(reasons));
        self.log("refused", None, ts, d)?;
        Ok(())
    }

    pub fn journal(&self, trade_id: Option<&str>) -> Vec<&Value> {
        self.actions
            .iter()
            .filter(|a| match trade_id {
                None => true,
                Some(t) => a["trade_id"].as_str() == Some(t),
            })
            .collect()
    }

    // ---- feed ---------------------------------------------------------------------------------------------------

    /// Switch between a live broker feed and manual price entry.
    pub fn set_feed(&mut self, feed: Option<Box<dyn BrokerFeed>>, mode: &str, now: Option<Dt>) -> SimResult<()> {
        if !FEED_MODES.contains(&mode) {
            return Err(val("mode must be one of ('live', 'manual')".into()));
        }
        let name = feed.as_ref().map(|f| f.name().to_string()).unwrap_or_else(|| "NoneType".into());
        self.feed = feed;
        self.mode = mode.to_string();
        let mut d = Map::new();
        d.insert("mode".into(), json!(mode));
        d.insert("feed".into(), json!(name));
        self.log("mode", None, now, d)?;
        Ok(())
    }

    pub fn snapshot(&mut self, now: Option<Dt>) -> SimResult<PricedChain> {
        let now = self.now_or(now);
        let Some(feed) = self.feed.as_mut() else {
            return Err(val("no feed: set a live feed or manual price entry first".into()));
        };
        let frame = feed.fetch_frame(&now).map_err(|e| SimError::Feed(e.to_string()))?;
        price_chain_arc(Arc::new(frame), &self.cfg, Some(now), "black-76").map_err(val)
    }

    // ---- prices -------------------------------------------------------------------------------------------------

    fn tau(&self, expiry: chrono::NaiveDate, priced: &PricedChain, now: &Dt) -> f64 {
        match priced.taus.get(&expiry) {
            Some(t) => *t,
            None => tau_years(now, expiry, &self.cfg),
        }
    }

    pub fn price(&self, c: &Leg, priced: &PricedChain, now: &Dt) -> f64 {
        let tau = self.tau(c.expiry, priced, now);
        let spot = priced.frame.spot;
        if tau <= 0.0 {
            return intrinsic(c.kind, spot, c.strike);
        }
        if let Some(row) = priced.row(c.expiry, c.strike, c.kind) {
            if finite(row.market_value) && row.market_value > 0.0 {
                return row.market_value;
            }
        }
        let fwd = priced.futures.get(&c.expiry).copied().unwrap_or_else(|| spot * (priced.rate * tau).exp());
        let iv = match priced.curves.get(&c.expiry) {
            Some(curve) => curve.iv_at(c.strike),
            None => c.entry_iv,
        };
        black_76_value(fwd, c.strike, tau, iv, priced.rate, c.kind)
    }

    /// Price to close a leg: the mid, or with touch fills the quote on the closing side (sell at the bid, buy back
    /// at the ask), so wide far-strike gaps cost what they cost.
    fn close_price(&self, c: &Leg, priced: &PricedChain, now: &Dt) -> f64 {
        let px = self.price(c, priced, now);
        if !self.touch_fills || self.tau(c.expiry, priced, now) <= 0.0 {
            return px;
        }
        let Some(row) = priced.row(c.expiry, c.strike, c.kind) else { return px };
        let quote = if c.side == DIRECT { row.row.bid } else { row.row.ask };
        if finite(quote) && quote > 0.0 {
            quote
        } else {
            px
        }
    }

    fn fill(&self, c: &Leg, price: f64, closing: bool) -> f64 {
        let buying = (c.side == DIRECT) != closing;
        self.costs.fill(price, buying)
    }

    // ---- place --------------------------------------------------------------------------------------------------

    fn id_taken(&self, trade_id: &str) -> SimResult<bool> {
        if self.positions.contains_key(trade_id) {
            return Ok(true);
        }
        match &self.store {
            Some(s) => Ok(s.has_sim_trade(trade_id)?),
            None => Ok(false),
        }
    }

    /// Open a position at the current prices (with slippage and costs). Buys pass the step 24 limits first.
    /// Returns the trade id.
    #[allow(clippy::too_many_arguments)]
    pub fn place(
        &mut self,
        build: &StrategyBuild,
        priced: &PricedChain,
        now: Option<Dt>,
        holding: &str,
        safe_exit: Option<SafeExitRule>,
        buyer_rules: Option<BuyerExitRules>,
        trade_id: Option<&str>,
    ) -> SimResult<String> {
        let now = localize(now.unwrap_or(priced.now), &self.cfg);
        if !HOLDINGS.contains(&holding) {
            return Err(val("holding must be one of ('intraday', 'btst', 'swing')".into()));
        }
        let family = side_of(build);
        let (safe_exit, buyer_rules) = if family == "buying" {
            // off unless asked for: buyers trail instead
            (safe_exit, Some(buyer_rules.unwrap_or_default()))
        } else {
            (Some(safe_exit.unwrap_or_default()), None)
        };
        let comps: Vec<Leg> = build.legs.iter().map(|c| Leg { entry: self.fill(c, c.entry, false), ..c.clone() }).collect();
        let filled = StrategyBuild { legs: comps, ..build.clone() };
        let premium_paid = py_max(-filled.net_premium(), 0.0);
        if family == "buying" {
            if let Some(risk) = &self.risk {
                let open: Vec<&Position> = self.positions.values().filter(|p| p.is_open()).collect();
                let pct = buyer_rules.as_ref().expect("buying").premium_sl_pct;
                let verdict = risk.check(&filled, holding, &now, &open, pct);
                if !verdict.allowed {
                    let mut d = Map::new();
                    d.insert("strategy".into(), json!(build.key));
                    d.insert("reasons".into(), json!(verdict.reasons));
                    d.insert("units_allowed".into(), json!(verdict.units));
                    self.log("refused", None, Some(now), d)?;
                    return Err(SimError::Limit(LimitBreach::new(verdict.reasons, verdict.units)));
                }
            }
        }
        let costs = py_sum(filled.legs.iter().map(|c| self.costs.order_cost(c.entry, (c.units * filled.multiple) as f64)));
        let levels = exit_levels(&filled, &self.cfg).map_err(val)?;
        let (mut sl, mut target) = (levels.sl_gd, levels.target_gd);
        if let Some(r) = &buyer_rules {
            sl = -r.premium_sl_pct * premium_paid;
            target = r.book_at_r * r.premium_sl_pct * premium_paid;
        }
        let trade_id = match trade_id {
            Some(t) => t.to_string(),
            None => {
                // A shared SQLite keeps trades from earlier sessions: never reuse one of their ids.
                self.ids += 1;
                let mut t = format!("R{:04}", self.ids);
                while self.id_taken(&t)? {
                    self.ids += 1;
                    t = format!("R{:04}", self.ids);
                }
                t
            }
        };
        if self.id_taken(&trade_id)? {
            return Err(val(format!("trade {trade_id} already exists")));
        }
        let expiry = filled.expiry().map_err(val)?;
        let units_open: Vec<i64> = filled.legs.iter().map(|c| c.units).collect();
        let mut pos = Position {
            trade_id: trade_id.clone(),
            family: family.to_string(),
            holding: holding.to_string(),
            opened_at: now,
            spot_at_entry: priced.frame.spot,
            direction: direction_of(&filled),
            sl_gd: sl,
            original_sl_gd: sl,
            target_gd: target,
            time_exit: levels.time_exit,
            safe_exit,
            underlying_sl: buyer_rules.as_ref().and_then(|r| r.underlying_sl),
            buyer_rules,
            units_open,
            costs_paid: costs,
            premium_paid,
            realized_gross: 0.0,
            status: "open".into(),
            wall_gd: 0.0,
            safe_exit_armed: false,
            first_target_hit: false,
            event_reduced: false,
            decay_accrued: 0.0,
            last_mark: None,
            spot_marks: VecDeque::with_capacity(SPOT_MARKS_MAX),
            levels_at_entry: Some(density_levels(&priced.frame, Some(expiry))),
            vix_at_entry: priced.frame.vix,
            max_profit_at_entry: extremes(&filled).map_err(val)?.0,
            flags: IndexMap::new(),
            exited_at: None,
            exit_reason: None,
            final_gd: None,
            build: filled,
        };
        pos.push_spot(priced.frame.spot);
        let legs: Vec<Value> = pos.build.legs.iter().map(Leg::to_dict).collect();
        let net_premium = pos.build.net_premium();
        if let Some(store) = &self.store {
            // stored first, so a failed write leaves no untracked position behind
            let state = json!({"spot": fnum(priced.frame.spot), "vix": fnum(priced.frame.vix), "holding": holding, "family": family});
            store.open_sim_trade(&trade_id, &build.key, &Value::Array(legs.clone()), net_premium, sl, target, &state, Some(&now))?;
        }
        self.positions.insert(trade_id.clone(), pos);
        let mut d = Map::new();
        d.insert("strategy".into(), json!(build.key));
        d.insert("family".into(), json!(family));
        d.insert("holding".into(), json!(holding));
        d.insert("legs".into(), Value::Array(legs));
        d.insert("net_premium".into(), fnum(net_premium));
        d.insert("sl".into(), fnum(sl));
        d.insert("target".into(), fnum(target));
        d.insert("costs".into(), fnum(costs));
        d.insert("mode".into(), json!(self.mode));
        self.log("place", Some(&trade_id), Some(now), d)?;
        if family == "buying" {
            if let Some(risk) = self.risk.as_mut() {
                risk.record_open(&self.positions[&trade_id], now);
            }
        }
        let m = self.mark_of(&self.positions[&trade_id], priced, &now)?;
        self.positions[&trade_id].last_mark = Some(m);
        Ok(trade_id)
    }

    // ---- tracking -----------------------------------------------------------------------------------------------

    fn mark_of(&self, pos: &Position, priced: &PricedChain, now: &Dt) -> SimResult<Mark> {
        let b = &pos.build;
        let mult = b.multiple;
        let spot = priced.frame.spot;
        let (mut open_value, mut mtm, mut paid_open) = (0.0, 0.0, 0.0);
        for (c, &u) in b.legs.iter().zip(&pos.units_open) {
            if u <= 0 {
                continue;
            }
            let px = self.price(c, priced, now);
            let q = (c.side * u * mult) as f64;
            open_value += q * px;
            mtm += q * (px - c.entry);
            paid_open += q * c.entry;
        }
        let gd = pos.realized_gross + mtm - pos.costs_paid;
        let ob = pos.open_build();
        let expiry = b.expiry().map_err(val)?;
        let tau = self.tau(expiry, priced, now);
        let fwd = priced.futures.get(&expiry).copied().unwrap_or_else(|| spot * (priced.rate * tau).exp());
        let iv_for = |c: &Leg| {
            let iv = priced.current_iv(c.expiry, c.strike, c.kind);
            if finite(iv) {
                iv
            } else {
                c.entry_iv
            }
        };
        let sens = match &ob {
            Some(ob) => net_greeks(ob, fwd, tau, priced.rate, Some(&iv_for), self.cfg.year_days),
            None => Greeks::default(),
        };
        let mut margin = 0.0;
        if let Some(ob) = &ob {
            if pos.family == "selling" && tau > 0.0 {
                margin = margin_estimate(ob, spot, tau, priced.rate, &self.cfg, Some(&iv_for)).total;
            }
        }
        let bps = match &ob {
            Some(ob) => breakevens(ob).map_err(val)?,
            None => vec![],
        };
        let mut bp_distance = f64::NAN;
        for bp in &bps {
            let d = bp - spot;
            if bp_distance.is_nan() || d.abs() < bp_distance.abs() {
                bp_distance = d;
            }
        }
        let buying = pos.family == "buying";
        Ok(Mark {
            trade_id: pos.trade_id.clone(),
            ts: *now,
            spot,
            gd,
            open_value,
            premium_paid: if buying { py_max(paid_open, 0.0) } else { 0.0 },
            premium_left_pct: if buying && paid_open > 0.0 { open_value / paid_open * 100.0 } else { f64::NAN },
            margin_used: margin,
            net_greeks: sens,
            decay_per_day: sens.theta,
            distance_to_sl: gd - pos.sl_gd,
            distance_to_target: pos.target_gd - gd,
            breakeven_distance: bp_distance,
            days_held: total_seconds(*now - pos.opened_at) / 86400.0,
            sessions_held: session_index(&pos.opened_at, now, &self.holidays),
        })
    }

    /// Track every open position against the latest snapshot and apply the exits.
    pub fn mark(&mut self, priced: Option<&PricedChain>, now: Option<Dt>, events: &[Event]) -> SimResult<Vec<Mark>> {
        let owned;
        let priced = match priced {
            Some(p) => p,
            None => {
                owned = self.snapshot(now)?;
                &owned
            }
        };
        let now = localize(now.unwrap_or(priced.now), &self.cfg);
        let ids: Vec<String> = self.positions.values().filter(|p| p.is_open()).map(|p| p.trade_id.clone()).collect();
        let mut out = vec![];
        for id in ids {
            let m = self.mark_of(&self.positions[&id], priced, &now)?;
            let pos = &mut self.positions[&id];
            if let Some(last) = &pos.last_mark {
                let elapsed = py_max(total_seconds(now - last.ts) / 86400.0, 0.0);
                pos.decay_accrued += 0.5 * (last.decay_per_day + m.decay_per_day) * elapsed;
            }
            pos.wall_gd = py_max(pos.wall_gd, m.gd);
            pos.push_spot(m.spot);
            pos.last_mark = Some(m.clone());
            self.apply_rules(&id, m, priced, now, events)?;
            out.push(self.positions[&id].last_mark.clone().expect("marked"));
        }
        Ok(out)
    }

    fn apply_rules(&mut self, id: &str, m: Mark, priced: &PricedChain, now: Dt, events: &[Event]) -> SimResult<()> {
        let actions = {
            let pos = &self.positions[id];
            if let Some(em) = self.exit_manager.as_mut() {
                em.evaluate(pos, &m, priced, now, events, &self.holidays)
            } else if pos.buyer_rules.is_some() {
                evaluate_buyer_exits(pos, &m, now, &self.cfg, events, &self.holidays)
            } else {
                vec![]
            }
        };
        let mut m = m;
        if !actions.is_empty() {
            for act in &actions {
                let value = act.value.unwrap_or(f64::NAN);
                match act.kind.as_str() {
                    "exit" => {
                        self.exit(id, &act.reason, Some(priced), Some(now))?;
                        return Ok(());
                    }
                    "book" => {
                        self.book(id, value, &act.reason, priced, now)?;
                    }
                    "sl" => {
                        // the manager only ever tightens
                        if value > self.positions[id].sl_gd {
                            self.set_sl(id, value, &act.reason, Some(now), None)?;
                        }
                    }
                    "target" => self.set_target(id, value, &act.reason, Some(now))?,
                    "underlying_sl" => self.set_underlying_sl(id, value, &act.reason, Some(now))?,
                    "milestone" => {
                        let pos = &mut self.positions[id];
                        match act.reason.as_str() {
                            "first_target" => pos.first_target_hit = true,
                            "event_reduced" => pos.event_reduced = true,
                            other => return Err(SimError::Key(other.to_string())),
                        }
                        let mut d = Map::new();
                        d.insert("milestone".into(), json!(act.reason));
                        self.log("milestone", Some(id), Some(now), d)?;
                    }
                    "flag" => {
                        self.positions[id].flags.insert(act.reason.clone(), true);
                    }
                    "alert" => {
                        let mut d = Map::new();
                        d.insert("reason".into(), json!(act.reason));
                        self.log("alert", Some(id), Some(now), d)?;
                    }
                    _ => {}
                }
                // a booking of every unit exits the trade; stop here
                if !self.positions[id].is_open() {
                    return Ok(());
                }
            }
            m = self.mark_of(&self.positions[id], priced, &now)?;
            self.positions[id].last_mark = Some(m.clone());
        }
        if let Some(reason) = self.basic_exit(id, &m, priced, now)? {
            self.exit(id, reason, Some(priced), Some(now))?;
        }
        Ok(())
    }

    fn basic_exit(&mut self, id: &str, m: &Mark, priced: &PricedChain, now: Dt) -> SimResult<Option<&'static str>> {
        let pos = &self.positions[id];
        let expiry = pos.build.expiry().map_err(val)?;
        if self.tau(expiry, priced, &now) <= 0.0 {
            return Ok(Some("expiry"));
        }
        if m.gd <= pos.sl_gd {
            if pos.family == "buying" {
                return Ok(Some(if pos.first_target_hit { "trail_sl" } else { "premium_sl" }));
            }
            return Ok(Some("sl"));
        }
        if pos.buyer_rules.is_none() && m.gd >= pos.target_gd {
            return Ok(Some("target"));
        }
        if let Some(se) = pos.safe_exit {
            if pos.target_gd > 0.0 {
                if !pos.safe_exit_armed && m.gd >= se.arm_fraction * pos.target_gd {
                    self.positions[id].safe_exit_armed = true;
                    let mut d = Map::new();
                    d.insert("gd".into(), fnum(m.gd));
                    self.log("safe_exit_armed", Some(id), Some(now), d)?;
                } else if pos.safe_exit_armed && m.gd <= se.floor_gd {
                    return Ok(Some("safe_exit"));
                }
            }
        }
        if now >= self.positions[id].time_exit {
            return Ok(Some("time"));
        }
        Ok(None)
    }

    // ---- exits and changes --------------------------------------------------------------------------------------

    fn open_pos(&self, trade_id: &str) -> SimResult<&Position> {
        let pos = self.positions.get(trade_id).ok_or_else(|| SimError::Key(trade_id.to_string()))?;
        if !pos.is_open() {
            return Err(val(format!("trade {trade_id} is {}", pos.status)));
        }
        Ok(pos)
    }

    /// Close every open unit of a trade (settled at intrinsic value once expired).
    pub fn exit(&mut self, trade_id: &str, reason: &str, priced: Option<&PricedChain>, now: Option<Dt>) -> SimResult<&Position> {
        self.open_pos(trade_id)?;
        let owned;
        let priced = match priced {
            Some(p) => p,
            None => {
                owned = self.snapshot(now)?;
                &owned
            }
        };
        let now = localize(now.unwrap_or(priced.now), &self.cfg);
        let pos = &self.positions[trade_id];
        let b = &pos.build;
        let mult = b.multiple;
        let settle = self.tau(b.expiry().map_err(val)?, priced, &now) <= 0.0;
        let mut fills: Vec<(usize, i64, f64, f64)> = vec![];
        let mut costs = 0.0;
        let mut realized = pos.realized_gross;
        for (i, (c, &u)) in b.legs.iter().zip(&pos.units_open).enumerate() {
            if u <= 0 {
                continue;
            }
            let px = if settle { self.price(c, priced, &now) } else { self.close_price(c, priced, &now) };
            let fill = if settle { px } else { self.fill(c, px, true) };
            realized += ((c.side * u * mult) as f64) * (fill - c.entry);
            if !settle {
                costs += self.costs.order_cost(fill, (u * mult) as f64);
            }
            fills.push((i, u, px, fill));
        }
        let pos = &mut self.positions[trade_id];
        pos.realized_gross = realized;
        for &(i, _, _, _) in &fills {
            pos.units_open[i] = 0;
        }
        pos.costs_paid += costs;
        let final_gd = pos.realized_gross - pos.costs_paid;
        pos.final_gd = Some(final_gd);
        pos.status = "exited".into();
        pos.exit_reason = Some(reason.to_string());
        pos.exited_at = Some(now);
        if let Some(store) = &self.store {
            let state = json!({"spot": fnum(priced.frame.spot), "vix": fnum(priced.frame.vix)});
            let value = py_sum(fills.iter().map(|f| f.3 * f.1 as f64 * mult as f64));
            store.close_sim_trade(trade_id, reason, value, final_gd, &state, Some(&now))?;
        }
        let fills_json: Vec<Value> =
            fills.iter().map(|&(i, u, px, fill)| json!({"leg": i, "units": u, "price": fnum(px), "fill": fnum(fill)})).collect();
        let mut d = Map::new();
        d.insert("reason".into(), json!(reason));
        d.insert("gd".into(), fnum(final_gd));
        d.insert("fills".into(), Value::Array(fills_json));
        d.insert("costs".into(), fnum(costs));
        self.log("exit", Some(trade_id), Some(now), d)?;
        if self.positions[trade_id].family == "buying" {
            if let Some(risk) = self.risk.as_mut() {
                risk.record_close(&self.positions[trade_id], now);
            }
        }
        Ok(&self.positions[trade_id])
    }

    /// Add legs to an open trade (for example a protective leg as an hedge), filled with slippage and costs like
    /// any entry. SL and target stay in P and L terms.
    pub fn add_legs(&mut self, trade_id: &str, legs: &[Leg], reason: &str, priced: &PricedChain, now: Dt) -> SimResult<&Position> {
        let pos = self.open_pos(trade_id)?;
        let now = localize(now, &self.cfg);
        if legs.is_empty() {
            return Err(val("nothing to add".into()));
        }
        let mult = pos.build.multiple;
        let comps: Vec<Leg> = legs.iter().map(|c| Leg { entry: self.fill(c, c.entry, false), ..c.clone() }).collect();
        let expiry = pos.build.expiry().map_err(val)?;
        if comps.iter().any(|c| c.expiry != expiry) {
            return Err(val("added legs must share the trade's expiry".into()));
        }
        let costs = py_sum(comps.iter().map(|c| self.costs.order_cost(c.entry, (c.units * mult) as f64)));
        let before = pos.build.legs.len();
        let pos = &mut self.positions[trade_id];
        pos.build.legs.extend(comps.iter().cloned());
        pos.units_open.extend(comps.iter().map(|c| c.units));
        pos.costs_paid += costs;
        let after = pos.build.legs.len();
        if let Some(store) = &self.store {
            let state = json!({"spot": fnum(priced.frame.spot), "vix": fnum(priced.frame.vix)});
            store.change_sim_trade(trade_id, "legs", before as f64, after as f64, reason, &state, Some(&now))?;
        }
        let mut d = Map::new();
        d.insert("reason".into(), json!(reason));
        d.insert("legs".into(), Value::Array(comps.iter().map(Leg::to_dict).collect()));
        d.insert("costs".into(), fnum(costs));
        self.log("hedge", Some(trade_id), Some(now), d)?;
        let m = self.mark_of(&self.positions[trade_id], priced, &now)?;
        self.positions[trade_id].last_mark = Some(m);
        Ok(&self.positions[trade_id])
    }

    /// Exit a share of every leg's open units (rounded down). Returns units booked.
    pub fn book(&mut self, trade_id: &str, fraction: f64, reason: &str, priced: &PricedChain, now: Dt) -> SimResult<i64> {
        let pos = self.open_pos(trade_id)?;
        let take: Vec<i64> = pos.units_open.iter().map(|&u| (u as f64 * fraction).trunc() as i64).collect();
        if !take.iter().any(|t| *t != 0) {
            let mut d = Map::new();
            d.insert("reason".into(), json!(reason));
            d.insert("units_open".into(), json!(pos.units_open));
            self.log("book_skipped", Some(trade_id), Some(now), d)?;
            return Ok(0);
        }
        let total: i64 = take.iter().sum();
        if take.iter().zip(&pos.units_open).all(|(t, u)| t >= u) {
            self.exit(trade_id, reason, Some(priced), Some(now))?;
            return Ok(total);
        }
        let mult = pos.build.multiple;
        let mut booked = vec![];
        let mut steps = vec![];
        for (i, (c, &k)) in pos.build.legs.iter().zip(&take).enumerate() {
            if k <= 0 {
                continue;
            }
            let px = self.close_price(c, priced, &now);
            let fill = self.fill(c, px, true);
            steps.push((i, ((c.side * k * mult) as f64) * (fill - c.entry), self.costs.order_cost(fill, (k * mult) as f64), k));
            booked.push(json!({"leg": i, "units": k, "fill": fnum(fill)}));
        }
        let pos = &mut self.positions[trade_id];
        for (i, gross, cost, k) in steps {
            pos.realized_gross += gross;
            pos.costs_paid += cost;
            pos.units_open[i] -= k;
        }
        let mut d = Map::new();
        d.insert("reason".into(), json!(reason));
        d.insert("booked".into(), Value::Array(booked));
        d.insert("units_open".into(), json!(pos.units_open));
        self.log("book", Some(trade_id), Some(now), d)?;
        Ok(total)
    }

    /// Guardrails: tighten freely; widen only with an explicit rule and never beyond the original plan; an SL is
    /// never removed.
    pub fn set_sl(&mut self, trade_id: &str, new_sl: f64, reason: &str, now: Option<Dt>, widen_rule: Option<&str>) -> SimResult<()> {
        let pos = self.open_pos(trade_id)?;
        if !finite(new_sl) {
            return Err(GuardrailError("an SL is never removed".into()).into());
        }
        if new_sl < pos.sl_gd {
            if widen_rule.is_none() {
                return Err(GuardrailError("SL can only be tightened without an explicit widening rule".into()).into());
            }
            if new_sl < pos.original_sl_gd {
                return Err(GuardrailError("SL is never widened beyond the original plan".into()).into());
            }
        }
        if new_sl == pos.sl_gd {
            return Ok(());
        }
        let old = pos.sl_gd;
        let state = json!({
            "spot": pos.last_mark.as_ref().map(|m| fnum(m.spot)).unwrap_or(Value::Null),
            "gd": pos.last_mark.as_ref().map(|m| fnum(m.gd)).unwrap_or(Value::Null),
        });
        self.positions[trade_id].sl_gd = new_sl;
        if let Some(store) = &self.store {
            store.change_sim_trade(trade_id, "sl", old, new_sl, reason, &state, now.as_ref())?;
        }
        let mut d = Map::new();
        d.insert("old".into(), fnum(old));
        d.insert("new".into(), fnum(new_sl));
        d.insert("reason".into(), json!(reason));
        d.insert("widen_rule".into(), widen_rule.map(|w| json!(w)).unwrap_or(Value::Null));
        self.log("sl", Some(trade_id), now, d)?;
        Ok(())
    }

    pub fn set_target(&mut self, trade_id: &str, new_target: f64, reason: &str, now: Option<Dt>) -> SimResult<()> {
        let old = self.open_pos(trade_id)?.target_gd;
        self.positions[trade_id].target_gd = new_target;
        if let Some(store) = &self.store {
            store.change_sim_trade(trade_id, "target", old, new_target, reason, &json!({}), now.as_ref())?;
        }
        let mut d = Map::new();
        d.insert("old".into(), fnum(old));
        d.insert("new".into(), fnum(new_target));
        d.insert("reason".into(), json!(reason));
        self.log("target", Some(trade_id), now, d)?;
        Ok(())
    }

    /// Underlying level that exits the trade; it only ever moves in the trade's favour.
    pub fn set_underlying_sl(&mut self, trade_id: &str, level: f64, reason: &str, now: Option<Dt>) -> SimResult<()> {
        let pos = self.open_pos(trade_id)?;
        let current = pos.underlying_sl;
        if let Some(cur) = current {
            let looser = if pos.direction >= 0 { level < cur } else { level > cur };
            if looser {
                return Err(GuardrailError("the underlying SL can only be tightened".into()).into());
            }
        }
        self.positions[trade_id].underlying_sl = Some(level);
        let mut d = Map::new();
        d.insert("old".into(), onum(current));
        d.insert("new".into(), fnum(level));
        d.insert("reason".into(), json!(reason));
        self.log("underlying_sl", Some(trade_id), now, d)?;
        Ok(())
    }

    /// Drop open positions without a fill (for example when the synthetic market is rebuilt).
    pub fn abandon_all(&mut self, reason: &str, now: Option<Dt>) -> SimResult<usize> {
        let ids: Vec<String> = self.positions.values().filter(|p| p.is_open()).map(|p| p.trade_id.clone()).collect();
        for id in &ids {
            let at = self.now_or(now);
            let pos = &mut self.positions[id];
            pos.status = "abandoned".into();
            pos.exit_reason = Some(reason.to_string());
            pos.exited_at = Some(at);
            let mut d = Map::new();
            d.insert("reason".into(), json!(reason));
            self.log("abandon", Some(id), now, d)?;
        }
        Ok(ids.len())
    }

    // ---- views --------------------------------------------------------------------------------------------------

    pub fn open_positions(&self) -> Vec<&Position> {
        self.positions.values().filter(|p| p.is_open()).collect()
    }

    pub fn closed_positions(&self) -> Vec<&Position> {
        self.positions.values().filter(|p| p.status == "exited").collect()
    }

    pub fn state(&self, now: Option<Dt>, journal_tail: usize) -> Value {
        let now = self.now_or(now);
        let mut positions: Vec<&Position> = self.positions.values().collect();
        positions.sort_by(|a, b| (!a.is_open(), a.opened_at).cmp(&(!b.is_open(), b.opened_at)));
        let start = self.actions.len().saturating_sub(journal_tail);
        let journal: Vec<Value> = self.actions[start..].iter().rev().cloned().collect();
        let mut m = Map::new();
        m.insert("mode".into(), json!(self.mode));
        m.insert("positions".into(), Value::Array(positions.iter().map(|p| p.summary()).collect()));
        m.insert("journal".into(), Value::Array(journal));
        m.insert(
            "risk".into(),
            match &self.risk {
                Some(r) => r.status(&now, &self.open_positions()),
                None => Value::Null,
            },
        );
        m.insert(
            "exit_manager".into(),
            match &self.exit_manager {
                Some(em) => em.rules.to_json(),
                None => Value::Null,
            },
        );
        Value::Object(m)
    }
}

impl store::news::NewsSim for Simulator {
    type Priced = PricedChain;

    fn position(&self, trade_id: &str) -> Option<store::news::PositionView> {
        self.positions.get(trade_id).map(Position::news_view)
    }

    fn open_positions(&self) -> Vec<store::news::PositionView> {
        self.positions.values().filter(|p| p.is_open()).map(Position::news_view).collect()
    }

    fn set_sl(&mut self, trade_id: &str, sl: f64, reason: &str, now: &Dt, widen_rule: Option<&str>) {
        if let Err(e) = Simulator::set_sl(self, trade_id, sl, reason, Some(*now), widen_rule) {
            log::error!("news SL change on {trade_id} failed: {e}");
        }
    }

    fn exit(&mut self, trade_id: &str, reason: &str, priced: &PricedChain, now: &Dt) {
        if let Err(e) = Simulator::exit(self, trade_id, reason, Some(priced), Some(*now)) {
            log::error!("news exit of {trade_id} failed: {e}");
        }
    }

    fn note(&mut self, action: &str, trade_id: Option<&str>, now: &Dt, detail: Map<String, Value>) {
        if let Err(e) = Simulator::note(self, action, trade_id, Some(*now), detail) {
            log::error!("journal note failed: {e}");
        }
    }
}
