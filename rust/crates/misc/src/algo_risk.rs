//! The algo's risk book (algo_risk.py): how much it may risk, how often it may trade, and when it must stop.
//!
//! The user's limits (12 Dec 2026): capital up to Rs 2.5 lakh; at most 3 trades a day (intraday and multi-day
//! together), only one multi-day position open at a time; one BTST a day on top; every trade planned with a
//! reward at least twice its risk. Defaults from retail risk guidance: risk per trade 1% intraday, 2% for BTST
//! and multi-day; daily loss limit 3%, weekly 6%, a pause after a 10% fall from the equity peak; premium for
//! one trade at most 25% of capital, margin for one at most 60% and for everything open at most all of it.
//! `check` says whether a planned trade may be opened now and why not; `lots` sizes it.

use crate::util::format_g;
use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime};
use dcore::num::{py_max, py_min, py_sum};
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq)]
pub struct RiskLimits {
    pub capital: f64,
    pub risk_per_trade: f64,
    pub max_daily_loss: f64,
    pub max_weekly_loss: f64,
    pub pause_drawdown: f64,
    /// trades a day other than the BTST: intraday and multi-day together
    pub max_intraday_trades: i64,
    pub max_btst_trades: i64,
    /// multi-day positions open at once
    pub max_multiday_open: i64,
    /// intraday positions open at once
    pub max_intraday_open: i64,
    /// BTST positions open at once
    pub max_btst_open: i64,
    /// planned reward : risk of every trade
    pub min_reward_risk: f64,
    pub risk_per_trade_overnight: f64,
    pub max_premium_share: f64,
    pub max_margin_share: f64,
    pub max_total_margin_share: f64,
    pub max_lots: i64,
    /// no new trade from this long before a high-importance event (RBI, Fed, Budget)
    pub event_before_minutes: i64,
    /// ... until this long after it; nor one that would be held through it
    pub event_after_minutes: i64,
    /// 3 = high only; 2 adds medium events
    pub event_min_importance: i64,
}

impl Default for RiskLimits {
    fn default() -> Self {
        RiskLimits {
            capital: dcore::underlyings::algo_capital(),
            risk_per_trade: 0.01,
            max_daily_loss: 0.03,
            max_weekly_loss: 0.06,
            pause_drawdown: 0.10,
            max_intraday_trades: 3,
            max_btst_trades: 1,
            max_multiday_open: 1,
            max_intraday_open: 1,
            max_btst_open: 1,
            min_reward_risk: 2.0,
            risk_per_trade_overnight: 0.02,
            max_premium_share: 0.25,
            max_margin_share: 0.60,
            max_total_margin_share: 1.0,
            max_lots: 10,
            event_before_minutes: 60,
            event_after_minutes: 30,
            event_min_importance: 3,
        }
    }
}

impl RiskLimits {
    /// `asdict(self)`, fields in order.
    pub fn to_dict(&self) -> Value {
        json!({
            "capital": self.capital, "risk_per_trade": self.risk_per_trade, "max_daily_loss": self.max_daily_loss,
            "max_weekly_loss": self.max_weekly_loss, "pause_drawdown": self.pause_drawdown,
            "max_intraday_trades": self.max_intraday_trades, "max_btst_trades": self.max_btst_trades,
            "max_multiday_open": self.max_multiday_open, "max_intraday_open": self.max_intraday_open,
            "max_btst_open": self.max_btst_open, "min_reward_risk": self.min_reward_risk,
            "risk_per_trade_overnight": self.risk_per_trade_overnight, "max_premium_share": self.max_premium_share,
            "max_margin_share": self.max_margin_share, "max_total_margin_share": self.max_total_margin_share,
            "max_lots": self.max_lots, "event_before_minutes": self.event_before_minutes,
            "event_after_minutes": self.event_after_minutes, "event_min_importance": self.event_min_importance,
        })
    }
}

/// One candidate trade as the decision engine sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct TradePlan {
    /// the rule or model proposing it
    pub source: String,
    /// intraday, btst or swing (multi-day)
    pub style: String,
    /// +1 long Nifty, -1 short
    pub side: i64,
    /// buying the option (true) or selling it
    pub buying: bool,
    /// option price now
    pub premium: f64,
    /// premium lost per option if the stop is hit
    pub loss_per_unit: f64,
    /// premium gained per option at the target (0 when there is no target)
    pub gain_per_unit: f64,
    pub lot_size: i64,
    /// for sold options
    pub margin_per_lot: f64,
    /// out-of-sample mean R of this source (the edge it has shown)
    pub expected_r: f64,
    /// planned exit (time exit or last day of a swing), naive market time
    pub until: Option<NaiveDateTime>,
}

impl TradePlan {
    /// The required fields; the rest take the Python defaults (the underlying's lot: Nifty 65, Bank Nifty 30; no margin, no edge, no planned exit).
    #[allow(clippy::too_many_arguments)]
    pub fn new(source: &str, style: &str, side: i64, buying: bool, premium: f64, loss_per_unit: f64, gain_per_unit: f64) -> Self {
        TradePlan {
            source: source.into(),
            style: style.into(),
            side,
            buying,
            premium,
            loss_per_unit,
            gain_per_unit,
            lot_size: dcore::underlyings::active().lot,
            margin_per_lot: 0.0,
            expected_r: 0.0,
            until: None,
        }
    }

    pub fn reward_risk(&self) -> f64 {
        if self.loss_per_unit > 0.0 {
            self.gain_per_unit / self.loss_per_unit
        } else {
            0.0
        }
    }
}

/// A calendar event at its market time (naive, like the engine's clock).
#[derive(Clone, Debug, PartialEq)]
pub struct EventTime {
    pub at: NaiveDateTime,
    pub title: String,
    pub importance: i64,
}

impl EventTime {
    pub fn new(at: NaiveDateTime, title: &str, importance: i64) -> Self {
        EventTime { at, title: title.into(), importance }
    }
}

/// Why an event stops a new trade now, or None: inside the window around a high-importance event, or the
/// event falls before the trade's planned exit (it would be held through it).
pub fn event_block(events: &[EventTime], now: NaiveDateTime, until: Option<NaiveDateTime>, lim: &RiskLimits) -> Option<String> {
    for ev in events {
        if ev.importance < lim.event_min_importance {
            continue;
        }
        let lo = ev.at - Duration::minutes(lim.event_before_minutes);
        let hi = ev.at + Duration::minutes(lim.event_after_minutes);
        let when = ev.at.format("%d %b %H:%M");
        if lo <= now && now <= hi {
            return Some(format!("event blackout: {} at {when}", ev.title));
        }
        if let Some(until) = until {
            if now < ev.at && ev.at <= until {
                return Some(format!("would be held through {} ({when})", ev.title));
            }
        }
    }
    None
}

#[derive(Clone, Debug, PartialEq)]
pub struct ClosedTrade {
    pub day: NaiveDate,
    pub net: f64,
    pub style: String,
}

/// The book: closed trades, what is open, the day's counters and the equity peak.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct AlgoRiskBook {
    pub limits: RiskLimits,
    pub closed: Vec<ClosedTrade>,
    pub open_styles: Vec<String>,
    pub open_margins: Vec<f64>,
    pub opened_today: HashMap<String, i64>,
    pub today: Option<NaiveDate>,
    pub peak: f64,
}

impl AlgoRiskBook {
    pub fn new(limits: RiskLimits) -> Self {
        AlgoRiskBook { limits, ..Default::default() }
    }

    fn roll(&mut self, now: NaiveDateTime) {
        if self.today != Some(now.date()) {
            self.today = Some(now.date());
            self.opened_today.clear();
        }
    }

    pub fn equity(&self) -> f64 {
        self.limits.capital + py_sum(self.closed.iter().map(|t| t.net))
    }

    pub fn pnl_since(&self, start: NaiveDate) -> f64 {
        py_sum(self.closed.iter().filter(|t| t.day >= start).map(|t| t.net))
    }

    /// Lots so the loss at the stop stays within the risk per trade (0 when even one lot is too much).
    pub fn lots(&self, plan: &TradePlan) -> i64 {
        let lim = &self.limits;
        let share = if plan.style == "btst" || plan.style == "swing" { lim.risk_per_trade_overnight } else { lim.risk_per_trade };
        let risk_budget = share * py_min(self.equity(), lim.capital);
        let per_lot = plan.loss_per_unit * plan.lot_size as f64;
        if per_lot <= 0.0 {
            return 0;
        }
        let mut n = (risk_budget / per_lot).floor() as i64;
        if plan.buying && plan.premium > 0.0 {
            n = n.min((lim.max_premium_share * lim.capital / (plan.premium * plan.lot_size as f64)).floor() as i64);
        }
        if !plan.buying && plan.margin_per_lot > 0.0 {
            n = n.min((lim.max_margin_share * lim.capital / plan.margin_per_lot).floor() as i64);
        }
        0.max(n.min(lim.max_lots))
    }

    fn margin_per_lot_used(plan: &TradePlan) -> f64 {
        if !plan.buying || plan.margin_per_lot > 0.0 {
            plan.margin_per_lot
        } else {
            plan.premium * plan.lot_size as f64
        }
    }

    /// May this trade be opened now? Ok(()) or Err(the reason).
    pub fn check(&mut self, plan: &TradePlan, now: NaiveDateTime, events: &[EventTime]) -> Result<(), String> {
        self.roll(now);
        let lim = self.limits.clone();
        let cap = lim.capital;
        if self.pnl_since(now.date()) <= -lim.max_daily_loss * cap {
            return Err(format!("daily loss limit reached ({}% of capital)", format_g(100.0 * lim.max_daily_loss)));
        }
        let week_start = now.date() - Duration::days(now.weekday().num_days_from_monday() as i64);
        if self.pnl_since(week_start) <= -lim.max_weekly_loss * cap {
            return Err(format!("weekly loss limit reached ({}% of capital)", format_g(100.0 * lim.max_weekly_loss)));
        }
        let eq = self.equity();
        self.peak = py_max(py_max(self.peak, eq), cap);
        if eq <= self.peak * (1.0 - lim.pause_drawdown) {
            return Err(format!("down {}% from the peak: paused for review", format_g(100.0 * lim.pause_drawdown)));
        }
        if let Some(blocked) = event_block(events, now, plan.until, &lim) {
            return Err(blocked);
        }
        let today = |k: &str| self.opened_today.get(k).copied().unwrap_or(0);
        if plan.style == "btst" {
            if today("overnight") >= lim.max_btst_trades {
                return Err("today's BTST trade is already used".into());
            }
            if self.open_styles.iter().filter(|s| *s == "btst").count() as i64 >= lim.max_btst_open {
                return Err("a BTST position is already open".into());
            }
        } else {
            if today("intraday") >= lim.max_intraday_trades {
                return Err(format!("already {} trades today", lim.max_intraday_trades));
            }
            if plan.style == "swing" && self.open_styles.iter().filter(|s| *s == "swing").count() as i64 >= lim.max_multiday_open {
                return Err("a multi-day position is already open".into());
            }
            if plan.style == "intraday" && self.open_styles.iter().filter(|s| *s == "intraday").count() as i64 >= lim.max_intraday_open {
                return Err("an intraday position is already open".into());
            }
        }
        if plan.gain_per_unit <= 0.0 {
            return Err("no target: every trade needs a planned reward".into());
        }
        if plan.reward_risk() < lim.min_reward_risk - 1e-9 {
            return Err(format!(
                "reward {}x the risk (needs {}x)",
                crate::util::format_fixed(plan.reward_risk(), ".2f"),
                format_g(lim.min_reward_risk)
            ));
        }
        if plan.expected_r <= 0.0 {
            return Err("no proven edge: this source has not been profitable out of sample".into());
        }
        let n = self.lots(plan);
        if n < 1 {
            return Err("one lot would risk more than the risk per trade".into());
        }
        let need = n as f64 * Self::margin_per_lot_used(plan);
        if py_sum(self.open_margins.iter().copied()) + need > lim.max_total_margin_share * lim.capital {
            return Err("not enough margin left with the open positions".into());
        }
        Ok(())
    }

    /// Count a trade opened now. Day counters: "intraday" holds the day's trades other than the BTST
    /// (intraday and multi-day), "overnight" the BTST.
    pub fn opened(&mut self, plan: &TradePlan, now: NaiveDateTime, lots: Option<i64>) {
        self.roll(now);
        let key = if plan.style == "btst" { "overnight" } else { "intraday" };
        *self.opened_today.entry(key.to_string()).or_insert(0) += 1;
        self.open_styles.push(plan.style.clone());
        let n = lots.unwrap_or_else(|| self.lots(plan));
        self.open_margins.push(n as f64 * Self::margin_per_lot_used(plan));
    }

    pub fn closed_trade(&mut self, style: &str, net: f64, when: NaiveDateTime) {
        if let Some(k) = self.open_styles.iter().position(|s| s == style) {
            self.open_styles.remove(k);
            if k < self.open_margins.len() {
                self.open_margins.remove(k);
            }
        }
        self.closed.push(ClosedTrade { day: when.date(), net, style: style.into() });
        self.peak = py_max(self.peak, self.equity());
    }
}

/// The best plan the risk book allows (highest proven edge, then reward to risk), or None with the reasons
/// each candidate was turned down (source, reason). None is a normal answer: no trade today.
pub fn choose<'a>(plans: &'a [TradePlan], book: &mut AlgoRiskBook, now: NaiveDateTime, events: &[EventTime]) -> (Option<&'a TradePlan>, Vec<(String, String)>) {
    let mut reasons = vec![];
    let mut best: Option<&TradePlan> = None;
    for p in plans {
        match book.check(p, now, events) {
            Ok(()) => {
                // sort(key=(expected_r, reward_risk), reverse=True)[0]: the first of the largest keys
                let better = match best {
                    None => true,
                    Some(b) => p.expected_r > b.expected_r || (p.expected_r == b.expected_r && p.reward_risk() > b.reward_risk()),
                };
                if better {
                    best = Some(p);
                }
            }
            Err(why) => reasons.push((p.source.clone(), why)),
        }
    }
    (best, reasons)
}
