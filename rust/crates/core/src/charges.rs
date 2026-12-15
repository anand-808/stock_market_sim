//! What an NSE index-option order really costs: brokerage, taxes and fees, and slippage (charges.py).

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Charges {
    pub brokerage_per_order: f64,
    pub gst: f64,
    pub stt_sell: f64,
    pub exchange: f64,
    pub sebi: f64,
    pub stamp_buy: f64,
}

impl Default for Charges {
    fn default() -> Self {
        Charges {
            brokerage_per_order: 20.0,
            gst: 0.18,
            stt_sell: 0.0015,
            exchange: 3553.0 / 1e7,
            sebi: 10.0 / 1e7,
            stamp_buy: 0.00003,
        }
    }
}

impl Charges {
    /// Charges for one executed order of `quantity` options (lots x lot size) at `premium`.
    pub fn order(&self, premium: f64, quantity: f64, buying: bool) -> f64 {
        let turnover = premium.abs() * quantity.abs();
        if turnover <= 0.0 {
            return 0.0;
        }
        let fees = self.brokerage_per_order + self.exchange * turnover + self.sebi * turnover;
        let tax = self.gst * fees;
        let stt = if buying { 0.0 } else { self.stt_sell * turnover };
        let stamp = if buying { self.stamp_buy * turnover } else { 0.0 };
        fees + tax + stt + stamp
    }

    /// Both orders of a trade.
    pub fn round_trip(&self, entry: f64, exit: f64, quantity: f64, long: bool) -> f64 {
        self.order(entry, quantity, long) + self.order(exit, quantity, !long)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slippage {
    pub floor: f64,
    pub limit_share: f64,
    pub stop_share: f64,
    pub cheap_floor: f64,
}

impl Default for Slippage {
    fn default() -> Self {
        Slippage { floor: 0.25, limit_share: 0.003, stop_share: 0.012, cheap_floor: 0.5 }
    }
}

impl Slippage {
    pub fn points(&self, premium: f64, stop: bool) -> f64 {
        let share = if stop { self.stop_share } else { self.limit_share };
        let floor = if premium < 10.0 { self.cheap_floor } else { self.floor };
        crate::num::py_max(floor, share * premium.abs())
    }

    /// The price actually paid (buying) or received (selling); a sale never goes below 0.05.
    pub fn fill(&self, premium: f64, buying: bool, stop: bool) -> f64 {
        let give = self.points(premium, stop);
        if buying {
            premium + give
        } else {
            crate::num::py_max(premium - give, 0.05)
        }
    }
}

pub const DEFAULT_CHARGES: Charges = Charges {
    brokerage_per_order: 20.0,
    gst: 0.18,
    stt_sell: 0.0015,
    exchange: 3553.0 / 1e7,
    sebi: 10.0 / 1e7,
    stamp_buy: 0.00003,
};
pub const DEFAULT_SLIPPAGE: Slippage = Slippage { floor: 0.25, limit_share: 0.003, stop_share: 0.012, cheap_floor: 0.5 };
