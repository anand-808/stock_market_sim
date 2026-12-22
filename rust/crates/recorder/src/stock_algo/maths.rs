//! What the stock algo reads of a stock and how it builds a trade: the same numbers as python/optionselling/stock_algo.py,
//! which its models were trained on (rust/golden/data/stock_algo.json holds the proof).

use std::collections::HashMap;

use misc::live_models::LiveModel;
use opening::stock_forecaster::join_breaks;
use quant::stock_picker::DailyBar;

pub const NAN: f64 = f64::NAN;
pub const RATE: f64 = 0.065;
pub const YEAR: f64 = 252.0;
const IV0: f64 = 0.213;
const IV_ND: f64 = 0.641;
const IV_VIX: f64 = 0.36;
const SMILE: f64 = 0.055;
pub const HALF_SPREAD: f64 = 0.010;
pub const STOP_SPREAD: f64 = 0.0175;
pub const TICK: f64 = 0.05;
const BROKERAGE: f64 = 20.0;
const GST: f64 = 0.18;
const STT: f64 = 0.0015;
const EXCHANGE: f64 = 3553e-7;
const SEBI: f64 = 1e-6;
const STAMP: f64 = 3e-5;
pub const MARGIN_SPAN: f64 = 0.155;
pub const MARGIN_EXPOSURE: f64 = 0.035;

pub const INSTRUMENTS: [&str; 4] = ["buy", "sell", "debit_spread", "credit_spread"];
/// The last of Python's five, the long straddle, was priced for study only.
pub const NEUTRALS: [&str; 5] = ["short_strangle", "short_straddle", "iron_condor", "iron_butterfly", "long_straddle"];
pub const SIGNALS: [&str; 4] = ["breakout", "move", "gap", "pick"];
pub const HOLD: usize = 5;
/// The least turnover a stock must have had a day over its last 20 sessions (stock_forecaster.MIN_TURNOVER).
pub const MIN_TURNOVER: f64 = 5e7;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Style {
    Intraday,
    Btst,
    BtstAm,
    Multiday,
    Neutral,
}

impl Style {
    pub const ALL: [Style; 5] = [Style::Intraday, Style::Btst, Style::BtstAm, Style::Multiday, Style::Neutral];
    pub fn key(self) -> &'static str {
        match self {
            Style::Intraday => "intraday",
            Style::Btst => "btst",
            Style::BtstAm => "btst_am",
            Style::Multiday => "multiday",
            Style::Neutral => "neutral",
        }
    }
    pub fn of(key: &str) -> Option<Style> {
        Style::ALL.into_iter().find(|s| s.key() == key)
    }
    /// The stop on the stock, in average true ranges.
    pub fn stop_atr(self) -> f64 {
        match self {
            Style::Intraday => 0.4,
            Style::Btst | Style::BtstAm => 0.5,
            _ => 1.0,
        }
    }
    /// Sessions to the expiry a trade needs.
    pub fn min_left(self) -> i64 {
        match self {
            Style::Intraday => 2,
            Style::Btst | Style::BtstAm => 3,
            _ => HOLD as i64 + 2,
        }
    }
    pub fn targets(self) -> &'static [f64] {
        match self {
            Style::Intraday | Style::Btst => &[2.0, 3.0, 4.0],
            Style::Multiday => &[2.0, 3.0],
            _ => &[2.0],
        }
    }
    pub fn instruments(self) -> &'static [&'static str] {
        if self == Style::Neutral {
            &NEUTRALS[..4]
        } else {
            &INSTRUMENTS
        }
    }
    /// Held on its own profit and loss, not on the stock's price.
    pub fn by_pnl(self) -> bool {
        matches!(self, Style::Multiday | Style::Neutral)
    }
}

// ---- what is known before a session ------------------------------------------------------------------------------

fn win(x: &[f64], n: usize) -> &[f64] {
    &x[x.len().saturating_sub(n)..]
}

/// pandas' rolling: over the finite values, NaN with fewer than `least`.
fn finite(x: &[f64], least: usize) -> Option<Vec<f64>> {
    let v: Vec<f64> = x.iter().copied().filter(|a| a.is_finite()).collect();
    (v.len() >= least.max(1)).then_some(v)
}

fn mean(x: &[f64], least: usize) -> f64 {
    finite(x, least).map_or(NAN, |v| v.iter().sum::<f64>() / v.len() as f64)
}

fn std(x: &[f64], least: usize) -> f64 {
    finite(x, least.max(2)).map_or(NAN, |v| {
        let m = v.iter().sum::<f64>() / v.len() as f64;
        (v.iter().map(|a| (a - m) * (a - m)).sum::<f64>() / (v.len() - 1) as f64).sqrt()
    })
}

fn most(x: &[f64], least: usize) -> f64 {
    finite(x, least).map_or(NAN, |v| v.into_iter().fold(f64::NEG_INFINITY, f64::max))
}

fn fewest(x: &[f64], least: usize) -> f64 {
    finite(x, least).map_or(NAN, |v| v.into_iter().fold(f64::INFINITY, f64::min))
}

/// A stock (or Nifty) as its finished sessions left it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Before {
    pub pc: f64,
    pub nd: f64,
    pub atr: f64,
    pub c5: f64,
    pub c20: f64,
    pub c60: f64,
    pub ma20: f64,
    pub ma50: f64,
    pub ma200: f64,
    pub h20: f64,
    pub h55: f64,
    pub h250: f64,
    pub l20: f64,
    pub l55: f64,
    pub l250: f64,
    pub updays: f64,
    pub tight5: f64,
    pub vol5_20: f64,
    pub vol20_250: f64,
    pub av20: f64,
    pub turnover: f64,
}

/// From the finished sessions, oldest first. None under 70 of them.
pub fn before(raw: &[DailyBar]) -> Option<Before> {
    let b = join_breaks(raw);
    let n = b.len();
    if n < 70 {
        return None;
    }
    let col = |f: fn(&DailyBar) -> f64| b.iter().map(f).collect::<Vec<f64>>();
    let (h, lo, c, v) = (col(|x| x.high), col(|x| x.low), col(|x| x.close), col(|x| x.volume));
    let r: Vec<f64> = (0..n).map(|i| if i == 0 { NAN } else { c[i].ln() - c[i - 1].ln() }).collect();
    let tr: Vec<f64> = (0..n).map(|i| if i == 0 { h[0] - lo[0] } else { (h[i] - lo[i]).max((h[i] - c[i - 1]).abs()).max((lo[i] - c[i - 1]).abs()) }).collect();
    let back = |k: usize| c[n - k];
    let (s20, s250) = (std(win(&r, 20), 15), std(win(&r, 250), 60));
    let long = if s250.is_finite() { s250 } else { s20 };
    let r14 = win(&r, 14);
    let (up, size) = (r14.iter().map(|x| x.max(0.0)).sum::<f64>(), r14.iter().map(|x| x.abs()).sum::<f64>());
    let cv: Vec<f64> = c.iter().zip(&v).map(|(a, b)| a * b).collect();
    let hi = |k: usize| most(win(&h, k), k / 2);
    let low = |k: usize| fewest(win(&lo, k), k / 2);
    Some(Before {
        pc: c[n - 1],
        nd: ((s20 * s20 + long * long) / 2.0).sqrt(),
        atr: mean(win(&tr, 14), 14),
        c5: back(5),
        c20: back(20),
        c60: back(60),
        ma20: mean(win(&c, 20), 10),
        ma50: mean(win(&c, 50), 25),
        ma200: mean(win(&c, 200), 100),
        h20: hi(20),
        h55: hi(55),
        h250: hi(250),
        l20: low(20),
        l55: low(55),
        l250: low(250),
        updays: if size > 0.0 { up / size } else { 0.5 },
        tight5: mean(win(&tr, 5), 5) / mean(win(&tr, 50), 25),
        vol5_20: (std(win(&r, 5), 5) / s20).ln(),
        vol20_250: (s20 / s250).ln(),
        av20: mean(win(&v, 20), 10),
        turnover: mean(win(&cv, 20), 10),
    })
}

impl Before {
    pub fn usable(&self) -> bool {
        self.turnover >= MIN_TURNOVER && self.nd > 0.0 && self.atr > 0.0 && self.vol20_250.is_finite()
    }
}

/// The stock's session so far and the market around it.
#[derive(Clone, Copy, Debug)]
pub struct Today {
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub price: f64,
    pub nifty: f64,
    pub vix: f64,
    /// VIX five sessions before the one `vix` belongs to
    pub vix5: f64,
    /// the evening forecasts: chance of a big rise and fall, and the places among all stocks
    pub p_up: f64,
    pub p_dn: f64,
    pub rank_up: f64,
    pub rank_dn: f64,
    /// Monday 0
    pub weekday: f64,
    /// share of the session gone
    pub slot: f64,
    /// today's volume at the close; NaN inside the session
    pub volume: f64,
}

/// breakout, move, gap, pick: +1 up, -1 down, 0 none.
pub fn signals(b: &Before, t: &Today) -> [f64; 4] {
    let f = |up: bool, dn: bool| if up { 1.0 } else if dn { -1.0 } else { 0.0 };
    let (move_, gap) = (t.price - b.pc, t.open - b.pc);
    [
        f(t.price > b.h20, t.price < b.l20),
        f(move_ >= b.atr, move_ <= -b.atr),
        f(gap >= 0.75 * b.atr, gap <= -0.75 * b.atr),
        f(t.rank_up <= 10.0 && t.rank_up <= t.rank_dn, t.rank_dn <= 10.0),
    ]
}

/// The models' inputs by name. `left`: sessions after today to the expiry; `side`: +1 the trade wants the stock up.
pub fn features(b: &Before, m: &Before, t: &Today, side: f64, left: f64, sig: &[f64; 4]) -> HashMap<&'static str, f64> {
    let ln = f64::ln;
    let (d, nd, up, p) = (side, b.nd, side > 0.0, t.price);
    let mv = ln(p / b.pc);
    let mk = ln(t.nifty / m.pc);
    let span = t.high - t.low;
    let loc = if span > 0.0 { (p - t.low) / span } else { 0.5 };
    let high = |h: f64, l: f64| if up { ln(p / h) } else { ln(l / p) } / nd;
    let (r5, r20, r60) = (5f64.sqrt(), 20f64.sqrt(), 60f64.sqrt());
    let (s5, s20, s60) = (ln(p / b.c5), ln(p / b.c20), ln(p / b.c60));
    let (n5, n20) = (ln(t.nifty / m.c5), ln(t.nifty / m.c20));
    HashMap::from([
        ("move", d * mv / nd),
        ("gap", d * ln(t.open / b.pc) / nd),
        ("body", d * ln(p / t.open) / nd),
        ("range", ln(t.high / t.low) / nd),
        ("loc", if up { loc } else { 1.0 - loc }),
        ("hi20", high(b.h20, b.l20)),
        ("hi55", high(b.h55, b.l55)),
        ("hi250", high(b.h250, b.l250)),
        ("lo20", if up { ln(p / b.l20) } else { ln(b.h20 / p) } / nd),
        ("ret5", d * s5 / nd / r5),
        ("ret20", d * s20 / nd / r20),
        ("ret60", d * s60 / nd / r60),
        ("ma20", d * ln(p / b.ma20) / nd),
        ("ma50", d * ln(p / b.ma50) / nd),
        ("ma200", d * ln(p / b.ma200) / nd),
        ("updays", if up { b.updays } else { 1.0 - b.updays }),
        ("tight5", b.tight5),
        ("width20", ln(b.h20 / b.l20) / nd),
        ("vol5_20", b.vol5_20),
        ("vol20_250", b.vol20_250),
        ("vol_level", ln(nd)),
        ("atr_pct", 100.0 * b.atr / p),
        ("mkt1", d * mk / m.nd),
        ("mkt5", d * n5 / m.nd / r5),
        ("mkt20", d * n20 / m.nd / r20),
        ("own1", d * (mv - mk) / nd),
        ("own5", d * (s5 - n5) / nd / r5),
        ("own20", d * (s20 - n20) / nd / r20),
        ("vix", ln(t.vix)),
        ("vix_chg5", ln(t.vix / t.vix5)),
        ("p_with", if up { t.p_up } else { t.p_dn }),
        ("p_against", if up { t.p_dn } else { t.p_up }),
        ("weekday", t.weekday),
        ("slot", t.slot),
        ("left", left),
        // max and min of a missing volume would give a number
        ("volx", if t.volume.is_finite() { ln((t.volume / b.av20).clamp(0.05, 50.0)) } else { NAN }),
        ("side", d),
        ("sig_breakout", d * sig[0]),
        ("sig_move", d * sig[1]),
        ("sig_gap", d * sig[2]),
        ("sig_pick", d * sig[3]),
    ])
}

// ---- option prices ---------------------------------------------------------------------------------------------------

pub fn estimated_iv(nd: f64, vix: f64) -> f64 {
    (IV0 + IV_ND * (nd * YEAR.sqrt()).ln() + IV_VIX * (vix / 100.0).ln()).exp()
}

/// Black-76 on the forward, with the smile around the at-the-money volatility `iv`; `t` in sessions to the expiry's close.
pub fn price(s: f64, k: f64, t: f64, iv: f64, call: bool) -> f64 {
    let t = t.max(0.02) / YEAR;
    let f = s * (RATE * t).exp();
    let q = t.sqrt();
    let m = (k / f).ln() / (iv * q);
    let v = iv * (1.0 + SMILE * (m * m).min(6.0)) * q;
    let d1 = (f / k).ln() / v + v / 2.0;
    let phi = |x: f64| 0.5 * dcore::num::erfc(-x / std::f64::consts::SQRT_2);
    let c = (-RATE * t).exp() * (f * phi(d1) - k * phi(d1 - v));
    if call { c } else { c - (-RATE * t).exp() * (f - k) }
}

/// The at-the-money volatility that gives the option this price; None where there is none.
pub fn implied(px: f64, s: f64, k: f64, t: f64, call: bool) -> Option<f64> {
    let (mut lo, mut hi) = (0.03, 2.5);
    if !(px > price(s, k, t, lo, call) && px < price(s, k, t, hi, call)) {
        return None;
    }
    for _ in 0..60 {
        let mid = (lo + hi) / 2.0;
        if price(s, k, t, mid, call) < px { lo = mid } else { hi = mid }
    }
    Some((lo + hi) / 2.0)
}

pub fn step_of(p: f64) -> f64 {
    match p {
        p if p < 100.0 => 1.0,
        p if p < 250.0 => 2.5,
        p if p < 500.0 => 5.0,
        p if p < 1000.0 => 10.0,
        p if p < 2500.0 => 20.0,
        p if p < 5000.0 => 50.0,
        p if p < 10000.0 => 100.0,
        p if p < 25000.0 => 250.0,
        _ => 500.0,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Leg {
    /// +1 bought, -1 sold
    pub q: f64,
    pub strike: f64,
    pub call: bool,
}

/// The legs around price `p` on strikes `step` apart (numpy rounds halves to even).
pub fn legs_of(inst: &str, side: f64, p: f64, atr: f64, iv: f64, t: f64, step: f64) -> Vec<Leg> {
    let near = |x: f64| (x / step).round_ties_even().max(1.0) * step;
    let k = near(p);
    let w = (1.5 * atr / step).round_ties_even().max(1.0) * step;
    let up = side > 0.0;
    let to = |x: f64| if up { k + x } else { k - x };
    let g = |q: f64, strike: f64, call: bool| Leg { q, strike, call };
    match inst {
        "buy" => return vec![g(1.0, k, up)],
        "sell" => return vec![g(-1.0, k, !up)],
        "debit_spread" => return vec![g(1.0, k, up), g(-1.0, to(w), up)],
        "credit_spread" => return vec![g(-1.0, k, !up), g(1.0, to(-w), !up)],
        _ => {}
    }
    let far = iv * (t.max(0.02) / YEAR).sqrt() * p;
    let (kc, kp) = if matches!(inst, "short_strangle" | "iron_condor") { (near(p + far), near(p - far)) } else { (k, k) };
    let mut legs = vec![g(-1.0, kc, true), g(-1.0, kp, false)];
    if matches!(inst, "iron_condor" | "iron_butterfly") {
        legs.extend([g(1.0, kc + w, true), g(1.0, (kp - w).max(step), false)]);
    }
    legs
}

pub fn value(legs: &[Leg], s: f64, t: f64, iv: f64) -> f64 {
    legs.iter().map(|g| g.q * price(s, g.strike, t, iv, g.call)).sum()
}

pub fn order_cost(px: f64, qty: f64, buying: bool) -> f64 {
    let turn = px.max(TICK) * qty;
    (BROKERAGE + (EXCHANGE + SEBI) * turn) * (1.0 + GST) + if buying { STAMP } else { STT } * turn
}

/// Slippage and charges a share of getting in and out at estimated prices.
#[allow(clippy::too_many_arguments)]
pub fn costs(legs: &[Leg], s0: f64, t0: f64, iv0: f64, s1: f64, t1: f64, iv1: f64, qty: f64, stop: bool) -> f64 {
    let give = |x: f64, share: f64| (share * x.abs()).max(TICK);
    legs.iter()
        .map(|g| {
            let (a, b) = (price(s0, g.strike, t0, iv0, g.call).max(TICK), price(s1, g.strike, t1, iv1, g.call).max(TICK));
            give(a, HALF_SPREAD) + give(b, if stop { STOP_SPREAD } else { HALF_SPREAD }) + (order_cost(a, qty, g.q > 0.0) + order_cost(b, qty, g.q < 0.0)) / qty
        })
        .sum()
}

fn width(legs: &[Leg]) -> f64 {
    (legs[legs.len() - 1].strike - legs[0].strike).abs()
}

/// Rupees a share one lot blocks: what is paid, or SPAN and exposure on the contract's value (Groww, 22 Dec 2026).
pub fn margin(inst: &str, legs: &[Leg], prem: f64, p: f64) -> f64 {
    match inst {
        "buy" | "debit_spread" => prem,
        "credit_spread" | "iron_condor" | "iron_butterfly" => (width(legs) + prem).abs().min(MARGIN_SPAN * p) + MARGIN_EXPOSURE * p,
        _ => (MARGIN_SPAN + MARGIN_EXPOSURE) * p,
    }
}

/// The risk (1R, a share: the loss at the stop with costs) and the most the trade can make. `prem`: paid +, received -;
/// `iv` the volatility it is priced at.
#[allow(clippy::too_many_arguments)]
pub fn risk_and_best(inst: &str, legs: &[Leg], prem: f64, side: f64, p: f64, dist: f64, t: f64, iv: f64, qty: f64) -> (f64, f64) {
    // the premium may be a real quote: what the stop costs is the change of the estimate
    let now = value(legs, p, t, iv);
    let lose = |s: f64| now - value(legs, s, t, iv) + costs(legs, p, t, iv, s, t, iv, qty, true);
    let risk = if INSTRUMENTS.contains(&inst) { lose(p - side * dist) } else { lose(p + dist).max(lose(p - dist)).max(0.35 * -prem) };
    let best = match inst {
        "buy" => f64::INFINITY,
        "debit_spread" => width(legs) - prem,
        _ => -prem,
    };
    (risk, best)
}

// ---- the models ----------------------------------------------------------------------------------------------------------

macro_rules! model {
    ($name:literal) => {
        misc::live_models::from_parts(
            include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../python/optionselling/trained/stocks/algo_", $name, ".json")),
            include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../python/optionselling/trained/stocks/algo_", $name, ".npz")),
        )?
    };
}

pub struct Models {
    by: [LiveModel; 5],
    pub manager: LiveModel,
    /// the manager leaves when it expects less than minus this many R more
    pub leave: f64,
}

impl Models {
    pub fn built_in() -> Result<Models, String> {
        let manager = model!("manager");
        let leave = manager.meta()["leave"].as_f64().ok_or("the stock manager's model has no line to leave at")?;
        Ok(Models { by: [model!("intraday"), model!("btst"), model!("btst_am"), model!("multiday"), model!("neutral")], manager, leave })
    }
    pub fn of(&self, s: Style) -> &LiveModel {
        &self.by[Style::ALL.iter().position(|x| *x == s).expect("listed")]
    }
    pub fn made(&self) -> String {
        self.manager.meta()["trained_to"].as_str().unwrap_or("").to_string()
    }
    /// What the model expects of a trade, in R.
    pub fn expects(&self, s: Style, f: &HashMap<&'static str, f64>, inst: &str, target_r: f64, rr: f64, prem_pct: f64, risk_pct: f64) -> f64 {
        let m = self.of(s);
        let x: Vec<f64> = m
            .features()
            .iter()
            .map(|n| match n.as_str() {
                "target_r" => target_r,
                "rr" => rr,
                "prem_pct" => prem_pct,
                "risk_pct" => risk_pct,
                n => match n.strip_prefix("inst_") {
                    Some(i) => (i == inst) as i64 as f64,
                    None => f.get(n).copied().unwrap_or(NAN),
                },
            })
            // the models were trained on 32-bit numbers
            .map(|x| x as f32 as f64)
            .collect();
        m.predict_one(&x)
    }
}

/// An open multi-day trade at a close, for the manager.
#[derive(Clone, Copy, Debug)]
pub struct State {
    pub r: f64,
    pub best: f64,
    pub worst: f64,
    pub held: f64,
    pub left: f64,
    pub side: f64,
    pub price: f64,
    pub entry: f64,
    pub atr: f64,
    pub pc: f64,
    pub high: f64,
    pub low: f64,
    pub h20: f64,
    pub l20: f64,
    pub nd: f64,
    /// Nifty's day in its normal days
    pub nifty: f64,
    pub vix: f64,
    pub vix0: f64,
    pub risk_pct: f64,
    pub pred: f64,
}

pub fn manager_inputs(s: &State, inst: &str) -> Vec<f64> {
    let (up, span) = (s.side > 0.0, s.high - s.low);
    let loc = if span > 0.0 { (s.price - s.low) / span } else { 0.5 };
    let mut x = vec![
        s.r, s.best, s.worst, s.held, s.left,
        s.side * (s.price - s.entry) / s.atr,
        s.side * (s.price / s.pc).ln() / s.nd,
        if up { loc } else { 1.0 - loc },
        if up { (s.price / s.h20).ln() } else { (s.l20 / s.price).ln() } / s.nd,
        s.side * s.nifty,
        (s.vix / s.vix0).ln(),
        s.side, s.risk_pct, s.pred,
    ];
    x.extend(INSTRUMENTS.iter().map(|i| (*i == inst) as i64 as f64));
    x
}
