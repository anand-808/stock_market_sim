//! Brokerage, taxes and slippage for simulated and backtested orders (costs.py).

use crate::config::Settings;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CostModel {
    pub fee_per_order: f64,
    pub levy_pct: f64,
    pub slippage_points: f64,
}

impl Default for CostModel {
    fn default() -> Self {
        CostModel { fee_per_order: 20.0, levy_pct: 0.001, slippage_points: 0.05 }
    }
}

/// What `round_trip` needs from a leg: units held and the entry price.
pub trait CostLeg {
    fn units(&self) -> f64;
    fn entry(&self) -> f64;
}

impl CostModel {
    pub fn from_settings(cfg: &Settings) -> Self {
        CostModel { fee_per_order: cfg.fee_per_order, levy_pct: cfg.levy_pct, slippage_points: cfg.slippage_points }
    }

    /// Brokerage plus taxes for one leg order of `options` (units x unit multiple) at `price`.
    pub fn order_cost(&self, price: f64, options: f64) -> f64 {
        self.fee_per_order + self.levy_pct * price.abs() * options.abs()
    }

    /// Price after slippage: a buy pays up, a sell receives less (never below zero).
    pub fn fill(&self, price: f64, buying: bool) -> f64 {
        if buying {
            price + self.slippage_points
        } else {
            crate::num::py_max(price - self.slippage_points, 0.0)
        }
    }

    /// Costs of opening and closing every leg at its entry price, slippage both ways.
    pub fn round_trip<L: CostLeg>(&self, legs: &[L], multiple: i64) -> f64 {
        let mut total = 0.0;
        for c in legs {
            let options = c.units() * multiple as f64;
            total += 2.0 * self.order_cost(c.entry(), options) + 2.0 * self.slippage_points * options;
        }
        total
    }
}
