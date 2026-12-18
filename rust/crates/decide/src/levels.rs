//! A stop and a target for one order that fit what Nifty normally does while it is held (the order gateway).
//!
//! The order is repriced with Nifty one normal swing up and down (the at-the-money IV over the holding time), now and
//! at the end of the hold. The SL is half of the worst of those results, the target the best of them. Tested on
//! recorded one-minute option candles, March 2025 to December 2026, against the old rule (half the premium, or all of
//! it for a bought option): the worst 5% of trades lose less in nearly every case, for about the same average up to the
//! next day; over 3 sessions sold options and spreads averaged less. It limits losses, it does not turn a losing trade
//! into a winning one. Models trained to place the SL did no better after risk (`python/tools/run_levels_test.py`).

use chrono::{Duration, NaiveDate};
use dcore::clock::{date_iso, is_operating_day, session_bounds, total_seconds, trading_days, Dt, Holidays};
use dcore::config::Settings;
use dcore::costs::CostModel;
use dcore::model::finite;
use dcore::pyjson::fnum;
use quant::pricing::{atm_iv, black_76_value, PricedChain};
use quant::volatility::TRADING_DAYS_PER_YEAR;
use serde_json::{json, Value};
use strat::strategies::Leg;

use crate::evaluator::SESSION_HOURS;

/// A whole session's share of a day's variance (the rest comes overnight).
const SESSION_VARIANCE: f64 = 0.75;
/// The SL and the target as shares of the normal adverse and favourable result.
const SL_SHARE: f64 = 0.5;
const TARGET_SHARE: f64 = 1.0;
/// With less of the session left than this, the order is planned for the next one.
const MIN_REST: f64 = 0.08;

/// How long an order is meant to be held.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HoldPlan {
    /// the share of the entry's session still to come
    pub rest: f64,
    /// whole sessions after it
    pub nights: f64,
    /// the entry is planned for the next session (the market is closed, or about to)
    pub next_session: bool,
    /// the order expires before the chosen hold is over
    pub to_expiry: bool,
}

impl HoldPlan {
    pub fn new(now: &Dt, holding: &str, expiry: NaiveDate, cfg: &Settings) -> Result<HoldPlan, String> {
        let want = match holding {
            "intraday" => 0.0,
            "btst" => 1.0,
            "swing" => 3.0,
            // held to the order's first expiry, however many sessions that is
            "expiry" => f64::INFINITY,
            _ => return Err("holding must be intraday, btst, swing or expiry".into()),
        };
        let today = now.date_naive();
        let holidays = Holidays::new();
        let left = total_seconds(session_bounds(today, cfg).1 - *now) / 3600.0 / SESSION_HOURS;
        let open = is_operating_day(today, &holidays) && left >= MIN_REST;
        let mut first = today;
        if !open {
            first = trading_days(today + Duration::days(1), today + Duration::days(15), &holidays).first().copied().unwrap_or(today);
        }
        let later = if expiry > first { trading_days(first + Duration::days(1), expiry, &holidays).len() as f64 } else { 0.0 };
        Ok(HoldPlan { rest: if open { left.min(1.0) } else { 1.0 }, nights: f64::min(want, later), next_session: !open, to_expiry: later < want })
    }

    /// Trading days of Nifty's variance in the hold.
    pub fn variance_days(&self) -> f64 {
        self.rest * SESSION_VARIANCE + self.nights
    }

    /// Calendar years of time value the hold uses up.
    pub fn years(&self) -> f64 {
        (self.rest * SESSION_HOURS / 24.0 + self.nights) / 365.0
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SwingLevels {
    pub sl_gd: f64,
    pub target_gd: f64,
    /// Nifty's normal (one standard deviation) move over the hold, in points
    pub swing_points: f64,
    /// Nifty near the SL and the target, for an order that loses one way and gains the other
    pub nifty_sl: Option<f64>,
    pub nifty_target: Option<f64>,
    /// brokerage, taxes and slippage, in and out
    pub costs: f64,
    pub plan: HoldPlan,
}

impl SwingLevels {
    pub fn to_json(&self, holding: &str) -> Value {
        json!({"holding": holding, "sl_gd": fnum(self.sl_gd), "target_gd": fnum(self.target_gd), "swing_points": fnum(self.swing_points.round()),
               "nifty_sl": self.nifty_sl.map(f64::round), "nifty_target": self.nifty_target.map(f64::round), "costs": fnum(self.costs.round()),
               "next_session": self.plan.next_session, "to_expiry": self.plan.to_expiry})
    }
}

/// The levels of `legs` (`multiple` options a unit). `max_profit` and `max_loss` are the order's own limits in rupees
/// (None: unbounded; the loss negative), which the levels stay inside.
#[allow(clippy::too_many_arguments)]
pub fn swing_levels(
    legs: &[Leg],
    multiple: i64,
    priced: &PricedChain,
    holding: &str,
    max_profit: Option<f64>,
    max_loss: Option<f64>,
    now: &Dt,
    cfg: &Settings,
) -> Result<SwingLevels, String> {
    let first = legs.iter().map(|l| l.expiry).min().ok_or("no legs")?;
    let plan = HoldPlan::new(now, holding, first, cfg)?;
    let spot = priced.frame.spot;
    let mut known = Vec::with_capacity(legs.len());
    for l in legs {
        let (Some(&tau), Some(&fwd)) = (priced.taus.get(&l.expiry), priced.futures.get(&l.expiry)) else {
            return Err(format!("{} not in the chain", date_iso(l.expiry)));
        };
        let iv = [priced.current_iv(l.expiry, l.strike, l.kind), l.entry_iv, atm_iv(priced, l.expiry)].into_iter().find(|v| finite(*v) && *v > 0.0);
        known.push((l, tau, fwd, iv.ok_or("no IV for the order")?));
    }
    let atm = atm_iv(priced, first);
    if !finite(atm) || !finite(spot) {
        return Err("no IV at the money".into());
    }
    let swing = spot * atm * (plan.variance_days() / TRADING_DAYS_PER_YEAR).sqrt();
    let worth = |points: f64, years: f64| -> f64 {
        known
            .iter()
            .map(|(l, tau, fwd, iv)| {
                let left = (tau - years).max(1e-6);
                (l.side * l.units * multiple) as f64 * black_76_value(fwd + points, l.strike, left, *iv, priced.rate, l.kind)
            })
            .sum()
    };
    let start = worth(0.0, 0.0);
    let result = |points: f64, years: f64| worth(points, years) - start;
    let end = plan.years();
    let ends = [result(swing, 0.0), result(-swing, 0.0), result(swing, end), result(-swing, end), result(0.0, end)];
    let floor = 0.5 * multiple as f64;
    let adverse = ends.iter().fold(0.0, |a: f64, x| a.max(-x)).max(floor);
    let favourable = ends.iter().fold(0.0, |a: f64, x| a.max(*x)).max(floor);
    let mut sl = SL_SHARE * adverse;
    let mut target = TARGET_SHARE * favourable;
    if let Some(m) = max_loss.filter(|m| finite(*m) && *m < 0.0) {
        sl = sl.min(-m);
    }
    if let Some(m) = max_profit.filter(|m| finite(*m) && *m > 0.0) {
        target = target.min(0.9 * m);
    }
    let (sl, target) = (sl.round().max(1.0), target.round().max(1.0));

    // Where Nifty is when the order is worth the level, for an order that loses one way and gains the other.
    let one_way = (ends[0] > 0.0) != (ends[1] > 0.0);
    let at = |level: f64, way: f64| -> Option<f64> {
        let (mut lo, mut hi) = (0.0, 4.0 * swing);
        let reached = |p: f64| if level < 0.0 { result(way * p, 0.0) <= level } else { result(way * p, 0.0) >= level };
        if !reached(hi) {
            return None;
        }
        for _ in 0..40 {
            let mid = 0.5 * (lo + hi);
            if reached(mid) {
                hi = mid
            } else {
                lo = mid
            }
        }
        Some(spot + way * hi)
    };
    let gain = if ends[0] > ends[1] { 1.0 } else { -1.0 };
    Ok(SwingLevels {
        sl_gd: -sl,
        target_gd: target,
        swing_points: swing,
        nifty_sl: if one_way { at(-sl, -gain) } else { None },
        nifty_target: if one_way { at(target, gain) } else { None },
        costs: CostModel::from_settings(cfg).round_trip(legs, multiple),
        plan,
    })
}
