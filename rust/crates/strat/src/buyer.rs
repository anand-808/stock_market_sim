//! Steps 20 and 24: buyer exits, risk limits and sizing (buyer.py).
//!
//! `evaluate_buyer_exits` turns the step 20 rules into actions that the simulator applies through the same exit
//! path as selling trades (premium SL, underlying SL, book part at a multiple of R and move the SL to cost,
//! trail, time stop, theta budget, expiry, event and next-morning gap rules). `RiskBook` enforces the step 24
//! hard limits; no model can override them.
//!
//! The simulator's positions and marks are read through the `PositionView` and `MarkView` traits.

use crate::strategies::{payoff_at_expiry, StrategyBuild};
use chrono::{Datelike, Duration};
use dcore::clock::{combine, next_operating_day, session_bounds, total_seconds, Dt, Holidays};
use dcore::config::Settings;
use dcore::costs::CostModel;
use dcore::model::Event;
use dcore::num::{py_floordiv, py_max, py_min, py_sum};
use dcore::pyjson::{fnum, onum};
use quant::pricing::Greeks;
use quant::util::fmt_f;
use serde_json::{json, Map, Value};
use std::collections::VecDeque;

pub const CARRY_HOLDINGS: [&str; 2] = ["btst", "swing"];
pub const GAP_PLANS: [&str; 2] = ["hold_for_target", "exit_early"];

pub fn is_carry(holding: &str) -> bool {
    CARRY_HOLDINGS.contains(&holding)
}

/// A new buy was refused by a hard limit.
#[derive(Clone, Debug, PartialEq)]
pub struct LimitBreach {
    pub reasons: Vec<String>,
    pub units_allowed: i64,
}

impl LimitBreach {
    pub fn new(reasons: Vec<String>, units_allowed: i64) -> LimitBreach {
        LimitBreach { reasons, units_allowed }
    }
}

impl std::fmt::Display for LimitBreach {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.reasons.join("; "))
    }
}

impl std::error::Error for LimitBreach {}

/// An SL change that would widen beyond the plan, or remove the SL.
#[derive(Clone, Debug, PartialEq)]
pub struct GuardrailError(pub String);

impl std::fmt::Display for GuardrailError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for GuardrailError {}

/// One proposed change: kind is exit | book | sl | underlying_sl | milestone | flag | alert.
#[derive(Clone, Debug, PartialEq)]
pub struct Action {
    pub kind: String,
    pub reason: String,
    pub value: Option<f64>,
}

impl Action {
    pub fn new(kind: &str, reason: &str, value: Option<f64>) -> Action {
        Action { kind: kind.to_string(), reason: reason.to_string(), value }
    }
    pub fn of(kind: &str, reason: &str) -> Action {
        Action::new(kind, reason, None)
    }
    pub fn to_json(&self) -> Value {
        json!({"kind": self.kind, "reason": self.reason, "value": onum(self.value)})
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct BuyerExitRules {
    /// exit when the position loses this share of the premium paid
    pub premium_sl_pct: f64,
    /// or when the spot crosses this level against the trade
    pub underlying_sl: Option<f64>,
    /// book part at this multiple of R
    pub book_at_r: f64,
    /// share of units booked at the first target
    pub book_fraction: f64,
    /// after the first target, SL keeps (1 - trail_pct) of the wall P and L
    pub trail_pct: f64,
    /// also trail an underlying level under the recent low (or over the high)
    pub trail_on_underlying: bool,
    /// marks used for that recent low or high
    pub trail_lookback: i64,
    /// intraday window for the expected move
    pub time_stop_minutes: i64,
    /// carry trades: by this session
    pub time_stop_sessions: i64,
    /// favourable spot move that counts as "moved as expected"
    pub expected_move_points: f64,
    /// carry trades: exit when a day of theta exceeds this share of open profit
    pub decay_vs_profit_fraction: f64,
    /// every position exits this long before close on expiry day
    pub closing_buffer_minutes: i64,
    /// carry trades may be held into the final day only when planned
    pub planned_final_day: bool,
    /// exit or reduce before scheduled events
    pub event_exit: bool,
    pub event_window_hours: f64,
    pub min_event_importance: i64,
    /// carry trades: next-morning plan fixed at entry
    pub gap_plan: String,
    /// with "exit_early": exit this long after the next open
    pub gap_exit_minutes: i64,
}

impl Default for BuyerExitRules {
    fn default() -> Self {
        BuyerExitRules {
            premium_sl_pct: 0.35,
            underlying_sl: None,
            book_at_r: 1.0,
            book_fraction: 0.5,
            trail_pct: 0.3,
            trail_on_underlying: false,
            trail_lookback: 3,
            time_stop_minutes: 60,
            time_stop_sessions: 2,
            expected_move_points: 0.0,
            decay_vs_profit_fraction: 0.5,
            closing_buffer_minutes: 15,
            planned_final_day: false,
            event_exit: true,
            event_window_hours: 18.0,
            min_event_importance: 3,
            gap_plan: "hold_for_target".into(),
            gap_exit_minutes: 20,
        }
    }
}

impl BuyerExitRules {
    /// The dataclass's `__post_init__` checks.
    pub fn validated(self) -> Result<BuyerExitRules, String> {
        if !(0.0 < self.premium_sl_pct && self.premium_sl_pct <= 1.0) {
            return Err("premium_sl_pct must be in (0, 1]".into());
        }
        if !GAP_PLANS.contains(&self.gap_plan.as_str()) {
            return Err(format!("gap_plan must be one of {}", crate::strategies::tuple_repr(&GAP_PLANS)));
        }
        Ok(self)
    }

    /// `BuyerExitRules(**v)`: missing keys keep their defaults; the checks of `validated` apply.
    pub fn from_json(v: &Value) -> Result<BuyerExitRules, String> {
        let d = BuyerExitRules::default();
        let fl = |k: &str, x: f64| v.get(k).and_then(|y| y.as_f64()).unwrap_or(x);
        let it = |k: &str, x: i64| v.get(k).and_then(|y| y.as_i64()).unwrap_or(x);
        let bo = |k: &str, x: bool| v.get(k).and_then(|y| y.as_bool()).unwrap_or(x);
        BuyerExitRules {
            premium_sl_pct: fl("premium_sl_pct", d.premium_sl_pct),
            underlying_sl: v.get("underlying_sl").and_then(|y| y.as_f64()),
            book_at_r: fl("book_at_r", d.book_at_r),
            book_fraction: fl("book_fraction", d.book_fraction),
            trail_pct: fl("trail_pct", d.trail_pct),
            trail_on_underlying: bo("trail_on_underlying", d.trail_on_underlying),
            trail_lookback: it("trail_lookback", d.trail_lookback),
            time_stop_minutes: it("time_stop_minutes", d.time_stop_minutes),
            time_stop_sessions: it("time_stop_sessions", d.time_stop_sessions),
            expected_move_points: fl("expected_move_points", d.expected_move_points),
            decay_vs_profit_fraction: fl("decay_vs_profit_fraction", d.decay_vs_profit_fraction),
            closing_buffer_minutes: it("closing_buffer_minutes", d.closing_buffer_minutes),
            planned_final_day: bo("planned_final_day", d.planned_final_day),
            event_exit: bo("event_exit", d.event_exit),
            event_window_hours: fl("event_window_hours", d.event_window_hours),
            min_event_importance: it("min_event_importance", d.min_event_importance),
            gap_plan: v.get("gap_plan").and_then(|y| y.as_str()).unwrap_or(&d.gap_plan).to_string(),
            gap_exit_minutes: it("gap_exit_minutes", d.gap_exit_minutes),
        }
        .validated()
    }

    /// `asdict(rules)`.
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("premium_sl_pct".into(), fnum(self.premium_sl_pct));
        m.insert("underlying_sl".into(), onum(self.underlying_sl));
        m.insert("book_at_r".into(), fnum(self.book_at_r));
        m.insert("book_fraction".into(), fnum(self.book_fraction));
        m.insert("trail_pct".into(), fnum(self.trail_pct));
        m.insert("trail_on_underlying".into(), json!(self.trail_on_underlying));
        m.insert("trail_lookback".into(), json!(self.trail_lookback));
        m.insert("time_stop_minutes".into(), json!(self.time_stop_minutes));
        m.insert("time_stop_sessions".into(), json!(self.time_stop_sessions));
        m.insert("expected_move_points".into(), fnum(self.expected_move_points));
        m.insert("decay_vs_profit_fraction".into(), fnum(self.decay_vs_profit_fraction));
        m.insert("closing_buffer_minutes".into(), json!(self.closing_buffer_minutes));
        m.insert("planned_final_day".into(), json!(self.planned_final_day));
        m.insert("event_exit".into(), json!(self.event_exit));
        m.insert("event_window_hours".into(), fnum(self.event_window_hours));
        m.insert("min_event_importance".into(), json!(self.min_event_importance));
        m.insert("gap_plan".into(), json!(self.gap_plan));
        m.insert("gap_exit_minutes".into(), json!(self.gap_exit_minutes));
        Value::Object(m)
    }
}

// ------------------------------------------------------------------------------------------------
// What the rules read from the simulator's positions and marks
// ------------------------------------------------------------------------------------------------

/// The fields of the simulator's `Mark` that the exit rules and the risk book read.
pub trait MarkView {
    fn spot(&self) -> f64;
    fn gd(&self) -> f64;
    fn open_value(&self) -> f64;
    fn decay_per_day(&self) -> f64;
    fn sessions_held(&self) -> i64;
}

/// The fields of the simulator's `Position` that the exit rules and the risk book read.
pub trait PositionView {
    type Mark: MarkView;
    fn trade_id(&self) -> &str;
    fn build(&self) -> &StrategyBuild;
    fn family(&self) -> &str;
    fn holding(&self) -> &str;
    fn opened_at(&self) -> Dt;
    fn spot_at_entry(&self) -> f64;
    fn direction(&self) -> i64;
    fn sl_gd(&self) -> f64;
    fn buyer_rules(&self) -> Option<&BuyerExitRules>;
    fn units_open(&self) -> &[i64];
    fn costs_paid(&self) -> f64;
    fn premium_paid(&self) -> f64;
    fn underlying_sl(&self) -> Option<f64>;
    fn wall_gd(&self) -> f64;
    fn first_target_hit(&self) -> bool;
    fn event_reduced(&self) -> bool;
    fn decay_accrued(&self) -> f64;
    fn last_mark(&self) -> Option<&Self::Mark>;
    fn spot_marks(&self) -> &VecDeque<f64>;
    /// (call wall, trough) when the position was placed (None when not known).
    fn levels_at_entry(&self) -> (Option<f64>, Option<f64>);
    fn vix_at_entry(&self) -> f64;
    fn max_profit_at_entry(&self) -> f64;
    /// `pos.flags.get(name)` truthiness.
    fn flag(&self, name: &str) -> bool;
    fn exit_reason(&self) -> Option<&str>;
    fn final_gd(&self) -> Option<f64>;

    /// Premium paid for the units still open (0 when it is a credit).
    fn open_premium_paid(&self) -> f64 {
        let b = self.build();
        let units = self.units_open();
        let mut any = false;
        let total = py_sum(b.legs.iter().zip(units).filter(|(_, u)| **u > 0).map(|(c, u)| {
            any = true;
            ((-c.side * *u * b.multiple) as f64) * c.entry
        }));
        if !any {
            return 0.0;
        }
        py_max(-total, 0.0)
    }
}

/// The simulator's mark of one open position (simulator.py `Mark`), for crates that want a ready type.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Mark {
    pub trade_id: String,
    pub ts: Dt,
    pub spot: f64,
    pub gd: f64,
    pub open_value: f64,
    pub premium_paid: f64,
    pub premium_left_pct: f64,
    pub margin_used: f64,
    #[serde(with = "crate::persist::GreeksDef")]
    pub net_greeks: Greeks,
    pub decay_per_day: f64,
    pub distance_to_sl: f64,
    pub distance_to_target: f64,
    pub breakeven_distance: f64,
    pub days_held: f64,
    pub sessions_held: i64,
}

impl MarkView for Mark {
    fn spot(&self) -> f64 {
        self.spot
    }
    fn gd(&self) -> f64 {
        self.gd
    }
    fn open_value(&self) -> f64 {
        self.open_value
    }
    fn decay_per_day(&self) -> f64 {
        self.decay_per_day
    }
    fn sessions_held(&self) -> i64 {
        self.sessions_held
    }
}

// ------------------------------------------------------------------------------------------------
// Step 20 rules
// ------------------------------------------------------------------------------------------------

/// `timedelta(hours=h)` (rounded to the microsecond, as Python does).
pub fn hours(h: f64) -> Duration {
    Duration::microseconds((h * 3_600_000_000.0).round() as i64)
}

/// `timedelta(days=d)` (rounded to the microsecond).
pub fn days(d: f64) -> Duration {
    Duration::microseconds((d * 86_400_000_000.0).round() as i64)
}

fn moved<P: PositionView>(pos: &P, spot: f64, expected: f64) -> bool {
    let mv = spot - pos.spot_at_entry();
    let signed = if pos.direction() != 0 { mv * pos.direction() as f64 } else { mv.abs() };
    if expected > 0.0 {
        signed >= expected
    } else {
        signed > 0.0
    }
}

/// When an event happens: its day at its time (the market open when it has none), in the market zone.
pub fn event_at(ev: &Event, cfg: &Settings) -> Dt {
    combine(ev.day, ev.at.unwrap_or(cfg.market_open), cfg)
}

fn event_ahead<'a>(events: &'a [Event], now: Dt, window_hours: f64, min_importance: i64, cfg: &Settings) -> Option<&'a Event> {
    let end = now + hours(window_hours);
    events.iter().find(|ev| {
        if ev.importance < min_importance {
            return false;
        }
        let at = event_at(ev, cfg);
        now < at && at <= end
    })
}

/// Step 20 rules for one bought position at one mark. Pure: returns actions, changes nothing.
pub fn evaluate_buyer_exits<P: PositionView, M: MarkView>(
    pos: &P,
    mark: &M,
    now: Dt,
    cfg: &Settings,
    events: &[Event],
    holidays: &Holidays,
) -> Vec<Action> {
    let Some(r) = pos.buyer_rules() else { return vec![] };
    let mut acts: Vec<Action> = vec![];
    let carry = is_carry(pos.holding());
    let expiry = pos.build().expiry().expect("this needs all legs on one expiry");
    let today = now.date_naive();
    let (open_dt, close_dt) = session_bounds(today, cfg);
    let closing = now >= close_dt - Duration::minutes(r.closing_buffer_minutes);

    // Expiry rules.
    if today >= expiry && (closing || carry && !r.planned_final_day) {
        return vec![Action::of("exit", if today >= expiry && closing { "expiry_close" } else { "final_day" })];
    }
    if carry && !r.planned_final_day && closing && next_operating_day(today, holidays) >= expiry {
        return vec![Action::of("exit", "final_day")];
    }
    if !carry && closing {
        return vec![Action::of("exit", "intraday_close")]; // an intraday trade never stays overnight
    }

    // Event rules: IV usually falls after the event even when the move is right.
    if r.event_exit && event_ahead(events, now, r.event_window_hours, r.min_event_importance, cfg).is_some() {
        if pos.units_open().iter().sum::<i64>() >= 2 && !pos.event_reduced() {
            acts.push(Action::new("book", "event_reduce", Some(0.5)));
            acts.push(Action::of("milestone", "event_reduced"));
        } else {
            return vec![Action::of("exit", "event")];
        }
    }

    // Gap plan for carry trades, fixed at entry.
    if carry && r.gap_plan == "exit_early" && today > pos.opened_at().date_naive() && now >= open_dt + Duration::minutes(r.gap_exit_minutes) {
        acts.push(Action::of("exit", "gap_plan"));
        return acts;
    }

    // Underlying SL, whichever comes first with the premium SL.
    if let Some(level) = pos.underlying_sl() {
        let crossed = if pos.direction() >= 0 { mark.spot() <= level } else { mark.spot() >= level };
        if crossed {
            acts.push(Action::of("exit", "underlying_sl"));
            return acts;
        }
    }

    // Target and booking, then trail.
    let risk = r.premium_sl_pct * pos.premium_paid();
    if !pos.first_target_hit() && risk > 0.0 && mark.gd() >= r.book_at_r * risk {
        acts.push(Action::new("book", "target_book", Some(r.book_fraction)));
        acts.push(Action::of("milestone", "first_target"));
        acts.push(Action::new("sl", "sl_to_cost", Some(0.0)));
    } else if pos.first_target_hit() {
        let wall = py_max(pos.wall_gd(), mark.gd());
        if wall > 0.0 {
            let candidate = wall * (1.0 - r.trail_pct);
            if candidate > pos.sl_gd() {
                acts.push(Action::new("sl", "trail", Some(candidate)));
            }
        }
        let marks = pos.spot_marks();
        if r.trail_on_underlying && marks.len() >= 2 {
            let n = marks.len();
            let start = python_tail_start(n, r.trail_lookback);
            let recent = marks.iter().skip(start);
            let level = if pos.direction() >= 0 {
                recent.fold(f64::NAN, |m, &x| if m.is_nan() { x } else { py_min(m, x) })
            } else {
                recent.fold(f64::NAN, |m, &x| if m.is_nan() { x } else { py_max(m, x) })
            };
            let better = match pos.underlying_sl() {
                None => true,
                Some(current) => {
                    if pos.direction() >= 0 {
                        level > current
                    } else {
                        level < current
                    }
                }
            };
            if better {
                acts.push(Action::new("underlying_sl", "trail_underlying", Some(level)));
            }
        }
    }

    // Time stop.
    if !pos.first_target_hit() && !moved(pos, mark.spot(), r.expected_move_points) {
        if !carry && now - pos.opened_at() >= Duration::minutes(r.time_stop_minutes) {
            acts.push(Action::of("exit", "time_stop"));
            return acts;
        }
        if carry && mark.sessions_held() >= r.time_stop_sessions {
            acts.push(Action::of("exit", "time_stop"));
            return acts;
        }
    }

    // Theta budget for carry trades.
    if carry && mark.gd() > 0.0 && py_max(0.0, -mark.decay_per_day()) > r.decay_vs_profit_fraction * mark.gd() {
        acts.push(Action::of("exit", "decay_budget"));
        return acts;
    }
    acts
}

/// Start index of `list[-k:]` for a list of length n.
fn python_tail_start(n: usize, k: i64) -> usize {
    if k <= 0 {
        // list[-0:] is the whole list; list[-(-k):] slices from position -k... from the start for k <= 0
        if k == 0 {
            return 0;
        }
        return ((-k) as usize).min(n);
    }
    n.saturating_sub(k as usize)
}

// ------------------------------------------------------------------------------------------------
// Step 24: risk limits and sizing
// ------------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RiskLimits {
    pub capital: f64,
    /// planned loss per trade capped at this share of capital
    pub risk_per_trade_pct: f64,
    pub max_premium_per_trade: f64,
    pub max_premium_per_day: f64,
    pub max_premium_per_week: f64,
    pub max_open_carry_trades: i64,
    /// all Nifty positions move together: one combined bet
    pub max_open_risk_pct: f64,
    pub daily_loss_limit: f64,
    pub weekly_loss_limit: f64,
    /// cut size after this many losses in a row
    pub streak_length: i64,
    pub streak_size_factor: f64,
    /// no new buy this long after an SL is hit
    pub cooloff_minutes: i64,
}

impl Default for RiskLimits {
    fn default() -> Self {
        RiskLimits {
            capital: 1_000_000.0,
            risk_per_trade_pct: 0.01,
            max_premium_per_trade: 15_000.0,
            max_premium_per_day: 30_000.0,
            max_premium_per_week: 75_000.0,
            max_open_carry_trades: 2,
            max_open_risk_pct: 0.02,
            daily_loss_limit: 10_000.0,
            weekly_loss_limit: 25_000.0,
            streak_length: 3,
            streak_size_factor: 0.5,
            cooloff_minutes: 60,
        }
    }
}

impl RiskLimits {
    /// `RiskLimits(**v)`: missing keys keep their defaults.
    pub fn from_json(v: &Value) -> RiskLimits {
        let d = RiskLimits::default();
        let fl = |k: &str, x: f64| v.get(k).and_then(|y| y.as_f64()).unwrap_or(x);
        let it = |k: &str, x: i64| v.get(k).and_then(|y| y.as_i64()).unwrap_or(x);
        RiskLimits {
            capital: fl("capital", d.capital),
            risk_per_trade_pct: fl("risk_per_trade_pct", d.risk_per_trade_pct),
            max_premium_per_trade: fl("max_premium_per_trade", d.max_premium_per_trade),
            max_premium_per_day: fl("max_premium_per_day", d.max_premium_per_day),
            max_premium_per_week: fl("max_premium_per_week", d.max_premium_per_week),
            max_open_carry_trades: it("max_open_carry_trades", d.max_open_carry_trades),
            max_open_risk_pct: fl("max_open_risk_pct", d.max_open_risk_pct),
            daily_loss_limit: fl("daily_loss_limit", d.daily_loss_limit),
            weekly_loss_limit: fl("weekly_loss_limit", d.weekly_loss_limit),
            streak_length: it("streak_length", d.streak_length),
            streak_size_factor: fl("streak_size_factor", d.streak_size_factor),
            cooloff_minutes: it("cooloff_minutes", d.cooloff_minutes),
        }
    }

    /// `limits.__dict__`.
    pub fn to_json(&self) -> Value {
        json!({"capital": fnum(self.capital), "risk_per_trade_pct": fnum(self.risk_per_trade_pct),
               "max_premium_per_trade": fnum(self.max_premium_per_trade), "max_premium_per_day": fnum(self.max_premium_per_day),
               "max_premium_per_week": fnum(self.max_premium_per_week), "max_open_carry_trades": self.max_open_carry_trades,
               "max_open_risk_pct": fnum(self.max_open_risk_pct), "daily_loss_limit": fnum(self.daily_loss_limit),
               "weekly_loss_limit": fnum(self.weekly_loss_limit), "streak_length": self.streak_length,
               "streak_size_factor": fnum(self.streak_size_factor), "cooloff_minutes": self.cooloff_minutes})
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Verdict {
    pub allowed: bool,
    pub units: i64,
    pub risk_per_unit: f64,
    pub reasons: Vec<String>,
}

impl Verdict {
    pub fn to_json(&self) -> Value {
        json!({"allowed": self.allowed, "units": self.units, "risk_per_unit": fnum(self.risk_per_unit), "reasons": self.reasons})
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TradeMetrics {
    pub trades: i64,
    pub win_rate: f64,
    pub avg_win: f64,
    pub avg_loss: f64,
    pub expectancy: f64,
    pub longest_losing_streak: i64,
    pub max_drawdown: f64,
    pub decay_paid: f64,
}

impl TradeMetrics {
    pub fn to_json(&self) -> Value {
        json!({"trades": self.trades, "win_rate": fnum(self.win_rate), "avg_win": fnum(self.avg_win),
               "avg_loss": fnum(self.avg_loss), "expectancy": fnum(self.expectancy),
               "longest_losing_streak": self.longest_losing_streak, "max_drawdown": fnum(self.max_drawdown),
               "decay_paid": fnum(self.decay_paid)})
    }
}

/// Win rate, average win, average loss, expectancy after costs, longest losing streak, maximum drawdown and
/// theta paid, from closed trades given as (gd, decay_paid) pairs (decay_paid 0.0 when a record has none).
pub fn trade_metrics(results: &[(f64, f64)]) -> TradeMetrics {
    let n = results.len();
    if n == 0 {
        return TradeMetrics {
            trades: 0,
            win_rate: f64::NAN,
            avg_win: f64::NAN,
            avg_loss: f64::NAN,
            expectancy: f64::NAN,
            longest_losing_streak: 0,
            max_drawdown: 0.0,
            decay_paid: 0.0,
        };
    }
    let wins: Vec<f64> = results.iter().map(|r| r.0).filter(|g| *g > 0.0).collect();
    let losses: Vec<f64> = results.iter().map(|r| r.0).filter(|g| *g <= 0.0).collect();
    let (mut longest, mut streak) = (0i64, 0i64);
    for r in results {
        streak = if r.0 <= 0.0 { streak + 1 } else { 0 };
        longest = longest.max(streak);
    }
    let (mut wall, mut cum, mut drawdown) = (0.0, 0.0, 0.0);
    for r in results {
        cum += r.0;
        wall = py_max(wall, cum);
        drawdown = py_max(drawdown, wall - cum);
    }
    TradeMetrics {
        trades: n as i64,
        win_rate: wins.len() as f64 / n as f64,
        avg_win: if wins.is_empty() { 0.0 } else { py_sum(wins.iter().copied()) / wins.len() as f64 },
        avg_loss: if losses.is_empty() { 0.0 } else { py_sum(losses.iter().copied()) / losses.len() as f64 },
        expectancy: py_sum(results.iter().map(|r| r.0)) / n as f64,
        longest_losing_streak: longest,
        max_drawdown: drawdown,
        decay_paid: py_sum(results.iter().map(|r| r.1)),
    }
}

/// One recorded buy (RiskBook.opens).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct OpenRecord {
    pub trade_id: String,
    pub ts: Dt,
    pub premium: f64,
}

/// One closed buy (RiskBook.closed).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ClosedRecord {
    pub trade_id: String,
    pub ts: Dt,
    pub gd: f64,
    pub sl_hit: bool,
    pub decay_paid: f64,
    pub holding: String,
}

/// Hard limits for buying trades, enforced in the simulator and available to the evaluator.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RiskBook {
    pub limits: RiskLimits,
    #[serde(with = "crate::persist::SettingsDef")]
    pub cfg: Settings,
    #[serde(with = "crate::persist::CostModelDef")]
    pub costs: CostModel,
    pub opens: Vec<OpenRecord>,
    pub closed: Vec<ClosedRecord>,
    pub last_sl_hit: Option<Dt>,
}

fn same_day(a: &Dt, b: &Dt) -> bool {
    a.date_naive() == b.date_naive()
}

fn same_week(a: &Dt, b: &Dt) -> bool {
    let (x, y) = (a.date_naive().iso_week(), b.date_naive().iso_week());
    x.year() == y.year() && x.week() == y.week()
}

impl RiskBook {
    /// `RiskBook(limits, cfg, costs)` (defaults: RiskLimits(), the settings' cost model).
    pub fn new(limits: Option<RiskLimits>, cfg: &Settings, costs: Option<CostModel>) -> RiskBook {
        RiskBook {
            limits: limits.unwrap_or_default(),
            cfg: cfg.clone(),
            costs: costs.unwrap_or_else(|| CostModel::from_settings(cfg)),
            opens: vec![],
            closed: vec![],
            last_sl_hit: None,
        }
    }

    // ---- sizing ----

    pub fn losing_streak(&self) -> i64 {
        let mut streak = 0;
        for r in self.closed.iter().rev() {
            if r.gd > 0.0 {
                break;
            }
            streak += 1;
        }
        streak
    }

    pub fn size_factor(&self) -> f64 {
        if self.losing_streak() >= self.limits.streak_length {
            self.limits.streak_size_factor
        } else {
            1.0
        }
    }

    /// Planned loss at SL; for carry trades the full premium, since a gap can skip the SL.
    pub fn risk_of(&self, build: &StrategyBuild, holding: &str, sl_pct: f64) -> f64 {
        let paid = py_max(-build.net_premium(), 0.0);
        let share = if is_carry(holding) { 1.0 } else { sl_pct };
        paid * share + self.costs.round_trip(&build.legs, build.multiple)
    }

    pub fn risk_per_unit(&self, build: &StrategyBuild, holding: &str, sl_pct: f64) -> f64 {
        let sets = build.legs.iter().map(|c| c.units).min().unwrap_or(0).max(1);
        self.risk_of(build, holding, sl_pct) / sets as f64
    }

    pub fn max_units(&self, build: &StrategyBuild, holding: &str, sl_pct: f64) -> i64 {
        let cap = self.limits.risk_per_trade_pct * self.limits.capital * self.size_factor();
        let per_unit = self.risk_per_unit(build, holding, sl_pct);
        if per_unit > 0.0 {
            py_floordiv(cap, per_unit) as i64
        } else {
            0
        }
    }

    // ---- checks ----

    pub fn realized(&self, now: &Dt, week: bool) -> f64 {
        let m = if week { same_week } else { same_day };
        py_sum(self.closed.iter().filter(|r| m(&r.ts, now)).map(|r| r.gd))
    }

    pub fn premium_used(&self, now: &Dt, week: bool) -> f64 {
        let m = if week { same_week } else { same_day };
        py_sum(self.opens.iter().filter(|o| m(&o.ts, now)).map(|o| o.premium))
    }

    pub fn open_risk<P: PositionView>(&self, open_positions: &[&P]) -> f64 {
        let mut total = 0.0;
        for p in open_positions {
            if p.family() != "buying" {
                continue;
            }
            let share = if is_carry(p.holding()) { 1.0 } else { p.buyer_rules().map(|r| r.premium_sl_pct).unwrap_or(1.0) };
            total += p.open_premium_paid() * share;
        }
        total
    }

    pub fn check<P: PositionView>(&self, build: &StrategyBuild, holding: &str, now: &Dt, open_positions: &[&P], sl_pct: f64) -> Verdict {
        let lim = &self.limits;
        let mut reasons: Vec<String> = vec![];
        let units = build.legs.iter().map(|c| c.units).min().expect("min() arg is an empty sequence");
        let per_unit = self.risk_per_unit(build, holding, sl_pct);
        let allowed_units = self.max_units(build, holding, sl_pct);
        let paid = py_max(-build.net_premium(), 0.0);

        if self.realized(now, false) <= -lim.daily_loss_limit {
            reasons.push("daily loss limit reached".into());
        }
        if self.realized(now, true) <= -lim.weekly_loss_limit {
            reasons.push("weekly loss limit reached".into());
        }
        if let Some(hit) = self.last_sl_hit {
            if *now < hit + Duration::minutes(lim.cooloff_minutes) {
                reasons.push("cool-off after an SL hit".into());
            }
        }
        if paid > lim.max_premium_per_trade {
            reasons.push(format!(
                "premium {} above the per-trade maximum {}",
                fmt_f(paid, 0, false, true),
                fmt_f(lim.max_premium_per_trade, 0, false, true)
            ));
        }
        if self.premium_used(now, false) + paid > lim.max_premium_per_day {
            reasons.push("daily premium maximum reached".into());
        }
        if self.premium_used(now, true) + paid > lim.max_premium_per_week {
            reasons.push("weekly premium maximum reached".into());
        }
        if is_carry(holding) {
            let open_carry = open_positions.iter().filter(|p| p.family() == "buying" && is_carry(p.holding())).count() as i64;
            if open_carry >= lim.max_open_carry_trades {
                reasons.push("maximum open carry trades reached".into());
            }
        }
        if self.open_risk(open_positions) + self.risk_of(build, holding, sl_pct) > lim.max_open_risk_pct * lim.capital {
            reasons.push("combined open risk on Nifty above its limit".into());
        }
        let direction = direction_of(build);
        for p in open_positions {
            if p.family() != "buying" || p.direction() != direction {
                continue;
            }
            let Some(m) = p.last_mark() else { continue };
            let mv = m.spot() - p.spot_at_entry();
            let against = if direction != 0 { mv * (direction as f64) < 0.0 } else { mv.abs() == 0.0 };
            if against && m.gd() < -p.costs_paid() {
                reasons.push("no averaging down: an open buy in the same direction has moved into loss".into());
                break;
            }
        }
        if allowed_units < 1 {
            reasons.push("risk per unit is above the per-trade risk cap".into());
        } else if units > allowed_units {
            reasons.push(format!("size above the risk cap: at most {allowed_units} units"));
        }
        Verdict { allowed: reasons.is_empty(), units: allowed_units, risk_per_unit: per_unit, reasons }
    }

    // ---- bookkeeping ----

    pub fn record_open<P: PositionView>(&mut self, pos: &P, now: Dt) {
        self.opens.push(OpenRecord { trade_id: pos.trade_id().to_string(), ts: now, premium: pos.premium_paid() });
    }

    pub fn record_close<P: PositionView>(&mut self, pos: &P, now: Dt) {
        let sl_hit = matches!(pos.exit_reason(), Some("sl") | Some("premium_sl") | Some("underlying_sl"));
        self.closed.push(ClosedRecord {
            trade_id: pos.trade_id().to_string(),
            ts: now,
            gd: pos.final_gd().unwrap_or(f64::NAN),
            sl_hit,
            decay_paid: py_max(0.0, -pos.decay_accrued()),
            holding: pos.holding().to_string(),
        });
        if sl_hit {
            self.last_sl_hit = Some(now);
        }
    }

    pub fn metrics(&self) -> TradeMetrics {
        let rows: Vec<(f64, f64)> = self.closed.iter().map(|r| (r.gd, r.decay_paid)).collect();
        trade_metrics(&rows)
    }

    pub fn status<P: PositionView>(&self, now: &Dt, open_positions: &[&P]) -> Value {
        let lim = &self.limits;
        let cool = self.last_sl_hit.map(|hit| {
            let left = total_seconds(hit + Duration::minutes(lim.cooloff_minutes) - *now) / 60.0;
            py_max(0.0, left)
        });
        let mut m = Map::new();
        m.insert("limits".into(), lim.to_json());
        m.insert("realized_day".into(), fnum(self.realized(now, false)));
        m.insert("realized_week".into(), fnum(self.realized(now, true)));
        m.insert("premium_day".into(), fnum(self.premium_used(now, false)));
        m.insert("premium_week".into(), fnum(self.premium_used(now, true)));
        m.insert(
            "open_carry_trades".into(),
            json!(open_positions.iter().filter(|p| p.family() == "buying" && is_carry(p.holding())).count()),
        );
        m.insert("open_risk".into(), fnum(self.open_risk(open_positions)));
        m.insert("losing_streak".into(), json!(self.losing_streak()));
        m.insert("size_factor".into(), fnum(self.size_factor()));
        m.insert("cooloff_minutes_left".into(), onum(cool));
        m.insert("metrics".into(), self.metrics().to_json());
        Value::Object(m)
    }
}

/// +1 when the structure profits as the spot rises, -1 when it profits as it falls, 0 when two-sided.
/// Compares the payoff at expiry well above and well below the strikes.
pub fn direction_of(build: &StrategyBuild) -> i64 {
    let strikes: Vec<f64> = build.legs.iter().map(|c| c.strike).collect();
    let hi_k = strikes.iter().copied().fold(f64::NAN, |m, x| if m.is_nan() { x } else { py_max(m, x) });
    let lo_k = strikes.iter().copied().fold(f64::NAN, |m, x| if m.is_nan() { x } else { py_min(m, x) });
    let width = py_max(hi_k - lo_k, 0.01 * hi_k);
    let (lo, hi) = (lo_k - 2.0 * width, hi_k + 2.0 * width);
    let f = payoff_at_expiry(build, &[lo, hi]);
    let (f_lo, f_hi) = (f[0], f[1]);
    let diff = f_hi - f_lo;
    if diff.abs() <= 0.25 * py_max(py_max(f_hi.abs(), f_lo.abs()), 1e-9) {
        return 0;
    }
    if diff > 0.0 {
        1
    } else {
        -1
    }
}
