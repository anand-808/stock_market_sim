//! Stock options picker (expansion plan Part 2b), the desk's side of `optionselling/stock_picker.py`: which F&O
//! stocks are worth an option trade, which option trade (or none), how many lots, and whether the stock options
//! book has room for it. Simulator only: nothing here places a broker order.
//!
//! * Scan, the same numbers as the Python module (golden-tested): hard filters (price, turnover, ban, results),
//!   a movement scan (volume, range, gap, move, 20-day breakout) and version 0's rank, expected move in ATRs
//!   times confidence from chart measures. Version 0 stands in for the plan's stock forecaster until Part 1's
//!   stock model exists; version 1 (a LightGBM ranking model) is trained and tested in Python first.
//! * Option chooser: for a picked stock, a long call or put at the money, a debit spread out to the target when
//!   implied volatility is high against the stock's own movement, or no trade. Each is valued at the standard
//!   trade's stop and target (Black-Scholes at each leg's volatility, half the holding time gone) and the best
//!   expected result per rupee at risk wins if it clears a small bar.
//! * Size and risk book: a separate bucket (Rs 2.5 lakh), 0.5% of it at risk per trade (the loss if the stock
//!   reaches its stop, never more than the premium paid), at most 5 open stock trades, 1 per stock, 2 per sector,
//!   and no new trade whose expiry is inside the holding time plus a week (positions close before expiry week).

use std::collections::BTreeMap;

use chrono::NaiveDate;
use dcore::model::Kind;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::pricing::black_scholes_value;

// ---- settings -------------------------------------------------------------------------------------------------

/// Starting values from the plan's Part 2 decisions; Anand sets the real ones (saved by the desk in the shared
/// folder, `stock_picker.json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PickerSettings {
    // scan (the Python module's PickerSettings)
    pub min_price: f64,
    /// average daily turnover over the last 20 sessions, rupees
    pub min_turnover: f64,
    pub vol_ratio: f64,
    pub range_atr: f64,
    pub gap_atr: f64,
    pub move_atr: f64,
    pub top_n: usize,
    pub stop_atr: f64,
    pub target_atr: f64,
    /// sessions a swing trade is held at most
    pub hold_days: i64,
    pub cost_frac: f64,
    // risk book
    /// rupees set aside for stock options, apart from the index desks
    pub bucket: f64,
    /// 1: one lot of every pick, whatever it costs and however many are open, so that every pick can be compared
    /// (simulator only). 0: sized and limited by the four settings below.
    pub every_pick: u32,
    /// percent of the bucket at risk in one trade
    pub risk_pct: f64,
    pub max_open: usize,
    pub per_stock: usize,
    pub per_sector: usize,
    /// calendar days before expiry by which a position is closed (expiry week)
    pub exit_before_expiry_days: i64,
    // option chooser
    /// a debit spread is considered when at-the-money IV is this many times the stock's own volatility
    pub iv_high_ratio: f64,
    /// smallest expected result per rupee at risk for a trade to be worth taking
    pub min_edge: f64,
    /// a live contract needs open interest of at least this many lots
    pub min_oi_lots: f64,
    /// a live contract's bid-ask spread must be at most this share of its price
    pub max_spread: f64,
    /// charges per order (brokerage and fees), rupees
    pub per_order: f64,
}

impl Default for PickerSettings {
    fn default() -> Self {
        PickerSettings {
            min_price: 50.0,
            min_turnover: 25e7,
            vol_ratio: 1.5,
            range_atr: 1.5,
            gap_atr: 0.75,
            move_atr: 1.0,
            top_n: 10,
            stop_atr: 1.0,
            target_atr: 2.0,
            hold_days: 5,
            cost_frac: 0.001,
            bucket: 250_000.0,
            every_pick: 1,
            risk_pct: 0.5,
            max_open: 5,
            per_stock: 1,
            per_sector: 2,
            exit_before_expiry_days: 7,
            iv_high_ratio: 1.25,
            min_edge: 0.05,
            min_oi_lots: 50.0,
            max_spread: 0.05,
            per_order: 20.0,
        }
    }
}

pub const MIN_BARS: usize = 60;
const ATR_N: usize = 14;
const VOL_N: usize = 20;
const HI_N: usize = 20;
const HI_LONG_N: usize = 55;

// ---- the scan --------------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DailyBar {
    pub day: NaiveDate,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
}

/// What the scan reads from one stock's daily bars, on its last bar.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Measures {
    pub day: NaiveDate,
    pub close: f64,
    pub atr: f64,
    pub vol_ratio: f64,
    pub turnover20: f64,
    pub range_atr: f64,
    pub gap_atr: f64,
    pub move_atr: f64,
    pub ret5_atr: f64,
    pub close_loc: f64,
    pub break20: i32,
    pub break55: i32,
}

fn max_of(x: impl Iterator<Item = f64>) -> f64 {
    x.fold(f64::NEG_INFINITY, f64::max)
}
fn min_of(x: impl Iterator<Item = f64>) -> f64 {
    x.fold(f64::INFINITY, f64::min)
}

/// The measures on bar `t` (only bars up to `t` are read); None with fewer than 60 bars or a flat stock.
pub fn measures_at(bars: &[DailyBar], t: usize) -> Option<Measures> {
    if t + 1 < MIN_BARS || t >= bars.len() {
        return None;
    }
    let b = bars;
    let mut tr_sum = 0.0;
    for i in t - ATR_N..t {
        let tr = (b[i].high - b[i].low).max((b[i].high - b[i - 1].close).abs()).max((b[i].low - b[i - 1].close).abs());
        tr_sum += tr;
    }
    let atr = tr_sum / ATR_N as f64;
    if !(atr > 0.0 && atr.is_finite()) {
        return None;
    }
    let mut vol_sum = 0.0;
    let mut turn_sum = 0.0;
    for x in &b[t - VOL_N..t] {
        vol_sum += x.volume;
    }
    for x in &b[t - VOL_N..t] {
        turn_sum += x.close * x.volume;
    }
    let avg_vol = vol_sum / VOL_N as f64;
    let hi20 = max_of(b[t - HI_N..t].iter().map(|x| x.high));
    let lo20 = min_of(b[t - HI_N..t].iter().map(|x| x.low));
    let hi55 = max_of(b[t - HI_LONG_N..t].iter().map(|x| x.high));
    let lo55 = min_of(b[t - HI_LONG_N..t].iter().map(|x| x.low));
    let (c, prev) = (b[t].close, b[t - 1].close);
    let rng = b[t].high - b[t].low;
    let brk = |hi: f64, lo: f64| if c > hi { 1 } else if c < lo { -1 } else { 0 };
    Some(Measures {
        day: b[t].day,
        close: c,
        atr,
        vol_ratio: if avg_vol > 0.0 { b[t].volume / avg_vol } else { 0.0 },
        turnover20: turn_sum / VOL_N as f64,
        range_atr: rng / atr,
        gap_atr: (b[t].open - prev) / atr,
        move_atr: (c - prev) / atr,
        ret5_atr: (c - b[t - 5].close) / atr,
        close_loc: if rng > 0.0 { (c - b[t].low) / rng } else { 0.5 },
        break20: brk(hi20, lo20),
        break55: brk(hi55, lo55),
    })
}

pub fn measures(bars: &[DailyBar]) -> Option<Measures> {
    if bars.len() < MIN_BARS {
        return None;
    }
    measures_at(bars, bars.len() - 1)
}

/// Why a stock is out before the scan (empty: it stays in).
pub fn filter_reasons(m: &Measures, s: &PickerSettings, banned: bool, results_soon: bool) -> Vec<&'static str> {
    let mut out = vec![];
    if m.close < s.min_price {
        out.push("price");
    }
    if m.turnover20 < s.min_turnover {
        out.push("turnover");
    }
    if banned {
        out.push("ban");
    }
    if results_soon {
        out.push("results");
    }
    out
}

/// What is moving more than usual (empty: the stock does not pass the scan).
pub fn movement_reasons(m: &Measures, s: &PickerSettings) -> Vec<&'static str> {
    let mut out = vec![];
    if m.vol_ratio >= s.vol_ratio {
        out.push("volume");
    }
    if m.range_atr >= s.range_atr {
        out.push("range");
    }
    if m.gap_atr.abs() >= s.gap_atr {
        out.push("gap");
    }
    if m.move_atr.abs() >= s.move_atr {
        out.push("move");
    }
    if m.break20 != 0 {
        out.push("breakout");
    }
    out
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Signal {
    /// +1 up (calls), -1 down (puts), 0 none
    pub direction: i32,
    pub expected_move_atr: f64,
    pub confidence: f64,
    pub score: f64,
}

/// Version 0: expected move in ATRs times confidence, from chart measures (a stand-in for the forecaster).
pub fn score_v0(m: &Measures) -> Signal {
    let trend = m.move_atr + 0.25 * m.ret5_atr + 0.75 * m.break20 as f64 + 0.75 * m.break55 as f64 + (m.close_loc - 0.5);
    let d: i32 = if trend > 0.0 {
        1
    } else if trend < 0.0 {
        -1
    } else {
        0
    };
    if d == 0 {
        return Signal { direction: 0, expected_move_atr: 0.0, confidence: 0.0, score: 0.0 };
    }
    let b20 = if m.break20 == d { 1.0 } else { 0.0 };
    let b55 = if m.break55 == d { 1.0 } else { 0.0 };
    let em = f64::min(3.0, 0.5 + 0.5 * m.move_atr.abs() + 0.5 * b20 + 0.5 * b55);
    let loc = if d > 0 { m.close_loc } else { 1.0 - m.close_loc };
    let vol = ((m.vol_ratio - 1.0) / 2.0).clamp(0.0, 1.0);
    let ret5 = if m.ret5_atr * d as f64 > 0.0 { 1.0 } else { 0.0 };
    let conf = (0.35 * vol + 0.25 * loc + 0.2 * b20 + 0.2 * ret5).clamp(0.0, 1.0);
    Signal { direction: d, expected_move_atr: em, confidence: conf, score: em * conf }
}

/// Plain words for why a stock was picked.
pub fn why(m: &Measures, sig: &Signal) -> String {
    let up = sig.direction > 0;
    let mut parts = vec![format!("moved {:+.1} ATR today", m.move_atr)];
    if m.break55 == sig.direction {
        parts.push(format!("closed past its 55-day {}", if up { "high" } else { "low" }));
    } else if m.break20 == sig.direction {
        parts.push(format!("closed past its 20-day {}", if up { "high" } else { "low" }));
    }
    if m.vol_ratio >= 1.5 {
        parts.push(format!("on {:.1}x its usual volume", m.vol_ratio));
    }
    if m.gap_atr.abs() >= 0.75 {
        parts.push(format!("gapped {:+.1} ATR", m.gap_atr));
    }
    parts.join(", ")
}

/// One stock's line in the scan.
#[derive(Clone, Debug, Serialize)]
pub struct ScanRow {
    pub symbol: String,
    pub measures: Measures,
    pub filtered: Vec<&'static str>,
    pub moving: Vec<&'static str>,
    pub signal: Option<Signal>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ScanResult {
    pub scanned: usize,
    pub short_history: Vec<String>,
    pub filtered: usize,
    pub moving: usize,
    pub picks: Vec<ScanRow>,
}

/// The three steps over {symbol: daily bars}; picks are the top `top_n` by score, best first.
pub fn scan(universe: &BTreeMap<String, Vec<DailyBar>>, s: &PickerSettings, banned: &[String], results_soon: &[String]) -> ScanResult {
    let mut rows = vec![];
    let mut short = vec![];
    for (sym, bars) in universe {
        let Some(m) = measures(bars) else {
            short.push(sym.clone());
            continue;
        };
        let filtered = filter_reasons(&m, s, banned.contains(sym), results_soon.contains(sym));
        let (moving, signal) = if filtered.is_empty() {
            let mv = movement_reasons(&m, s);
            let sig = if mv.is_empty() { None } else { Some(score_v0(&m)) };
            (mv, sig)
        } else {
            (vec![], None)
        };
        rows.push(ScanRow { symbol: sym.clone(), measures: m, filtered, moving, signal });
    }
    let scanned = rows.len();
    let n_filtered = rows.iter().filter(|r| !r.filtered.is_empty()).count();
    let n_moving = rows.iter().filter(|r| !r.moving.is_empty()).count();
    let mut ranked: Vec<ScanRow> = rows.into_iter().filter(|r| r.signal.as_ref().is_some_and(|g| g.direction != 0 && g.score > 0.0)).collect();
    ranked.sort_by(|a, b| {
        let (sa, sb) = (a.signal.as_ref().unwrap().score, b.signal.as_ref().unwrap().score);
        sb.total_cmp(&sa).then(b.measures.turnover20.total_cmp(&a.measures.turnover20)).then(a.symbol.cmp(&b.symbol))
    });
    ranked.truncate(s.top_n);
    ScanResult { scanned, short_history: short, filtered: n_filtered, moving: n_moving, picks: ranked }
}

/// Result in R of the desk's standard trade decided on bar `t` (as `stock_picker.standard_trade_r`): enter at the
/// next open, stop and target in ATRs, out at the close of the `hold_days`-th bar, after costs; a bar touching
/// both counts as the stop.
pub fn standard_trade_r(bars: &[DailyBar], t: usize, direction: i32, atr: f64, s: &PickerSettings) -> Option<f64> {
    if direction == 0 || atr <= 0.0 || t + 1 >= bars.len() {
        return None;
    }
    let d = direction as f64;
    let entry = bars[t + 1].open;
    let risk = s.stop_atr * atr;
    let stop = entry - d * risk;
    let target = entry + d * s.target_atr * atr;
    let cost_r = s.cost_frac * entry / risk;
    let last = (bars.len() - 1).min(t + s.hold_days as usize);
    for b in &bars[t + 1..=last] {
        let hit_stop = if direction > 0 { b.low <= stop } else { b.high >= stop };
        let hit_target = if direction > 0 { b.high >= target } else { b.low <= target };
        if hit_stop {
            return Some(-1.0 - cost_r);
        }
        if hit_target {
            return Some(s.target_atr / s.stop_atr - cost_r);
        }
    }
    Some(d * (bars[last].close - entry) / risk - cost_r)
}

// ---- option chooser ----------------------------------------------------------------------------------------------

/// One option contract of a stock's chain, as the desk's chain view gives it.
#[derive(Clone, Debug, Default)]
pub struct OptQuote {
    pub strike: f64,
    pub kind: Option<Kind>,
    pub ltp: f64,
    pub iv: Option<f64>,
    pub oi: Option<f64>,
    pub bid: Option<f64>,
    pub ask: Option<f64>,
    /// the instrument the simulator trades (a search-result style dict)
    pub instrument: Value,
}

/// A stock's chain for one expiry.
#[derive(Clone, Debug, Default)]
pub struct StockChain {
    pub spot: f64,
    pub expiry: Option<NaiveDate>,
    /// years to expiry at the desk's clock
    pub tau: f64,
    pub lot: f64,
    /// true for a simulated (Black-Scholes) chain: no liquidity to check
    pub simulated: bool,
    pub calls: Vec<OptQuote>,
    pub puts: Vec<OptQuote>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Leg {
    /// "buy" | "sell"
    pub side: &'static str,
    /// "CE" | "PE"
    pub option_type: &'static str,
    pub strike: f64,
    /// price paid (buy) or received (sell) per share
    pub price: f64,
    pub iv: f64,
    /// option price per share if the stock reaches its target, and its stop
    pub at_target: f64,
    pub at_stop: f64,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub instrument: Value,
}

#[derive(Clone, Debug, Serialize)]
pub struct Choice {
    /// "long_call" | "long_put" | "call_debit_spread" | "put_debit_spread" | "none"
    pub trade: &'static str,
    pub legs: Vec<Leg>,
    /// net premium per share (what one share of the trade costs)
    pub debit: f64,
    /// per lot, rupees: premium paid, loss if the stock reaches its stop (with charges), expected result
    pub debit_per_lot: f64,
    pub risk_per_lot: f64,
    pub ev_per_lot: f64,
    /// expected result per rupee at risk
    pub edge: f64,
    /// chance of reaching the target before the stop that the values assume
    pub p_target: f64,
    pub atm_iv: f64,
    pub stock_vol: f64,
    pub iv_high: bool,
    /// "ok" | "simulated" | "unchecked" | "thin"
    pub liquidity: &'static str,
    /// candidates that were valued and why the others lost
    pub considered: Vec<String>,
    pub reason: String,
}

fn bs_iv(price: f64, spot: f64, strike: f64, tau: f64, rate: f64, kind: Kind) -> Option<f64> {
    if !(price > 0.0 && tau > 0.0) {
        return None;
    }
    let (mut lo, mut hi) = (0.01_f64, 4.0_f64);
    if black_scholes_value(spot, strike, tau, hi, rate, 0.0, kind) < price || black_scholes_value(spot, strike, tau, lo, rate, 0.0, kind) > price {
        return None;
    }
    for _ in 0..80 {
        let mid = 0.5 * (lo + hi);
        if black_scholes_value(spot, strike, tau, mid, rate, 0.0, kind) > price {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    Some(0.5 * (lo + hi))
}

fn leg_iv(q: &OptQuote, spot: f64, tau: f64, rate: f64, kind: Kind) -> Option<f64> {
    q.iv.filter(|x| x.is_finite() && *x > 0.0).map(|x| if x > 3.0 { x / 100.0 } else { x }).or_else(|| bs_iv(q.ltp, spot, q.strike, tau, rate, kind))
}

fn nearest(qs: &[OptQuote], k: f64) -> Option<&OptQuote> {
    qs.iter().filter(|q| q.ltp > 0.0).min_by(|a, b| (a.strike - k).abs().total_cmp(&(b.strike - k).abs()).then(a.strike.total_cmp(&b.strike)))
}

/// The stock's own yearly volatility from its ATR (a day's high-low range is about 1.6 daily deviations).
pub fn stock_vol_from_atr(atr: f64, spot: f64) -> f64 {
    atr / 1.6 / spot * 252f64.sqrt()
}

/// Is a live contract liquid enough to trade? (`ok`, `thin` or `unchecked` when the chain has no OI or quotes)
fn liquidity(q: &OptQuote, lot: f64, s: &PickerSettings) -> &'static str {
    let mut checked = false;
    if let Some(oi) = q.oi.filter(|x| x.is_finite()) {
        checked = true;
        if oi < s.min_oi_lots * lot.max(1.0) {
            return "thin";
        }
    }
    if let (Some(b), Some(a)) = (q.bid, q.ask) {
        if b > 0.0 && a >= b {
            checked = true;
            if (a - b) / (0.5 * (a + b)) > s.max_spread {
                return "thin";
            }
        }
    }
    if checked {
        "ok"
    } else {
        "unchecked"
    }
}

/// The option trade for a picked stock (or `none`), valued at the standard trade's stop and target.
pub fn choose_option(chain: &StockChain, direction: i32, atr: f64, confidence: f64, rate: f64, s: &PickerSettings) -> Choice {
    let none = |reason: String, considered: Vec<String>, atm_iv: f64, stock_vol: f64| Choice {
        trade: "none",
        legs: vec![],
        debit: 0.0,
        debit_per_lot: 0.0,
        risk_per_lot: 0.0,
        ev_per_lot: 0.0,
        edge: 0.0,
        p_target: 0.0,
        atm_iv,
        stock_vol,
        iv_high: false,
        liquidity: if chain.simulated { "simulated" } else { "unchecked" },
        considered,
        reason,
    };
    let spot = chain.spot;
    if direction == 0 || spot.is_nan() || spot <= 0.0 || atr.is_nan() || atr <= 0.0 {
        return none("no direction or no price".into(), vec![], 0.0, 0.0);
    }
    if chain.tau.is_nan() || chain.tau <= 0.0 {
        return none("the expiry has passed".into(), vec![], 0.0, 0.0);
    }
    let (kind, opt, side_q) = if direction > 0 { (Kind::Upper, "CE", &chain.calls) } else { (Kind::Lower, "PE", &chain.puts) };
    let stock_vol = stock_vol_from_atr(atr, spot);
    let Some(atm) = nearest(side_q, spot) else {
        return none(format!("the chain has no priced {opt} near the money"), vec![], 0.0, stock_vol);
    };
    let Some(atm_iv) = leg_iv(atm, spot, chain.tau, rate, kind) else {
        return none("no volatility for the at-the-money option".into(), vec![], 0.0, stock_vol);
    };
    let iv_high = atm_iv >= s.iv_high_ratio * stock_vol;
    let d = direction as f64;
    let s_target = spot + d * s.target_atr * atr;
    let s_stop = spot - d * s.stop_atr * atr;
    // half the holding time (in calendar days) has gone when the stop or target is met, on average
    let hold_cal = s.hold_days as f64 * 7.0 / 5.0;
    let tau_mid = (chain.tau - 0.5 * hold_cal / 365.0).max(1.0 / 365.0);
    let p = (1.0 / 3.0 + 0.25 * confidence).clamp(0.05, 0.75);
    let lot = chain.lot.max(1.0);
    let value = |q: &OptQuote, iv: f64, st: f64| black_scholes_value(st, q.strike, tau_mid, iv, rate, 0.0, kind);
    let buy_px = |q: &OptQuote| q.ask.filter(|a| *a > 0.0).unwrap_or(q.ltp);
    let sell_px = |q: &OptQuote| q.bid.filter(|b| *b > 0.0).unwrap_or(q.ltp);

    struct Cand {
        trade: &'static str,
        legs: Vec<Leg>,
        debit: f64,
        v_t: f64,
        v_s: f64,
        orders: f64,
        liq: &'static str,
    }
    let mk_leg = |q: &OptQuote, side: &'static str, iv: f64| Leg {
        side,
        option_type: opt,
        strike: q.strike,
        price: if side == "buy" { buy_px(q) } else { sell_px(q) },
        iv,
        at_target: value(q, iv, s_target),
        at_stop: value(q, iv, s_stop),
        instrument: q.instrument.clone(),
    };
    let liq_of = |qs: &[&OptQuote]| -> &'static str {
        if chain.simulated {
            return "simulated";
        }
        let l: Vec<&str> = qs.iter().map(|q| liquidity(q, lot, s)).collect();
        if l.contains(&"thin") {
            "thin"
        } else if l.iter().all(|x| *x == "ok") {
            "ok"
        } else {
            "unchecked"
        }
    };
    let mut cands: Vec<Cand> = vec![];
    let long = mk_leg(atm, "buy", atm_iv);
    cands.push(Cand {
        trade: if direction > 0 { "long_call" } else { "long_put" },
        debit: long.price,
        v_t: long.at_target,
        v_s: long.at_stop,
        legs: vec![long.clone()],
        orders: 2.0,
        liq: liq_of(&[atm]),
    });
    let mut considered = vec![];
    if iv_high {
        let far = side_q.iter().filter(|q| q.ltp > 0.0 && (q.strike - atm.strike) * d > 0.0).min_by(|a, b| (a.strike - s_target).abs().total_cmp(&(b.strike - s_target).abs()));
        match far {
            Some(f) => {
                let iv_f = leg_iv(f, spot, chain.tau, rate, kind).unwrap_or(atm_iv);
                let short = mk_leg(f, "sell", iv_f);
                let debit = long.price - short.price;
                if debit > 0.0 {
                    cands.push(Cand {
                        trade: if direction > 0 { "call_debit_spread" } else { "put_debit_spread" },
                        debit,
                        v_t: long.at_target - short.at_target,
                        v_s: long.at_stop - short.at_stop,
                        legs: vec![long.clone(), short],
                        orders: 4.0,
                        liq: liq_of(&[atm, f]),
                    });
                }
            }
            None => considered.push("debit spread: no strike out toward the target".to_string()),
        }
    } else {
        considered.push(format!("debit spread: IV {:.0}% is not high against the stock's own {:.0}%", atm_iv * 100.0, stock_vol * 100.0));
    }
    // value each per lot: charges are orders times the flat fee plus a share of premium (taxes, slippage)
    let mut best: Option<(f64, Choice)> = None;
    for c in cands {
        let charges = c.orders * s.per_order + 0.01 * c.debit * lot;
        let ev = (p * (c.v_t - c.debit) + (1.0 - p) * (c.v_s - c.debit)) * lot - charges;
        let risk = ((c.debit - c.v_s).clamp(0.0, c.debit)) * lot + charges;
        let edge = if risk > 0.0 { ev / risk } else { 0.0 };
        considered.push(format!("{}: expected {:+.0} per lot for {:.0} at risk ({:+.2} per rupee)", c.trade, ev, risk, edge));
        if c.liq == "thin" {
            considered.push(format!("{}: left out, open interest or spread too thin", c.trade));
            continue;
        }
        let choice = Choice {
            trade: c.trade,
            debit: c.debit,
            debit_per_lot: c.debit * lot,
            risk_per_lot: risk,
            ev_per_lot: ev,
            edge,
            p_target: p,
            atm_iv,
            stock_vol,
            iv_high,
            liquidity: c.liq,
            considered: vec![],
            reason: String::new(),
            legs: c.legs,
        };
        if best.as_ref().is_none_or(|(e, _)| edge > *e) {
            best = Some((edge, choice));
        }
    }
    match best {
        Some((edge, mut ch)) if edge >= s.min_edge && ch.ev_per_lot > 0.0 => {
            ch.reason = format!("best expected result per rupee at risk ({edge:+.2})");
            ch.considered = considered;
            ch
        }
        Some((edge, _)) => {
            let mut n = none(format!("no option trade clears the bar: best {edge:+.2} per rupee at risk, needs {:+.2}", s.min_edge), considered, atm_iv, stock_vol);
            n.iv_high = iv_high;
            n
        }
        None => none("every option trade was too thin to trade".into(), considered, atm_iv, stock_vol),
    }
}

/// The expiry to trade: the first one far enough out that the position can be held `hold_days` sessions and still
/// close before expiry week.
pub fn choose_expiry(expiries: &[NaiveDate], today: NaiveDate, s: &PickerSettings) -> Option<NaiveDate> {
    let need = (s.hold_days as f64 * 7.0 / 5.0).ceil() as i64 + s.exit_before_expiry_days;
    let mut e: Vec<NaiveDate> = expiries.iter().copied().filter(|e| (*e - today).num_days() > need).collect();
    e.sort();
    e.first().copied()
}

// ---- size and risk book -----------------------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize)]
pub struct Size {
    pub lots: i64,
    /// rupees at risk per trade the settings allow (risk_pct of the bucket)
    pub risk_budget: f64,
    /// percent of the bucket one lot would need, when no lot fits
    pub needs_pct: Option<f64>,
    pub outlay: f64,
    pub risk: f64,
}

/// Lots within the risk per trade and a fair share of the bucket (bucket over max open trades).
pub fn size(choice: &Choice, s: &PickerSettings) -> Size {
    let budget = s.bucket * s.risk_pct / 100.0;
    if choice.trade == "none" || choice.risk_per_lot <= 0.0 {
        return Size { lots: 0, risk_budget: budget, needs_pct: None, outlay: 0.0, risk: 0.0 };
    }
    let by_risk = (budget / choice.risk_per_lot).floor();
    let share = s.bucket / s.max_open.max(1) as f64;
    let by_cash = if choice.debit_per_lot > 0.0 { (share / choice.debit_per_lot).floor() } else { by_risk };
    let lots = by_risk.min(by_cash).max(0.0) as i64;
    Size {
        lots,
        risk_budget: budget,
        needs_pct: if lots == 0 { Some(100.0 * choice.risk_per_lot / s.bucket) } else { None },
        outlay: lots as f64 * choice.debit_per_lot,
        risk: lots as f64 * choice.risk_per_lot,
    }
}

/// An open trade of the stock options book.
#[derive(Clone, Debug, Serialize)]
pub struct OpenPick {
    pub symbol: String,
    pub sector: String,
    /// premium paid, rupees
    pub outlay: f64,
}

/// Why the book has no room for a new trade on `symbol` (empty: it has).
pub fn book_blocks(open: &[OpenPick], symbol: &str, sector: &str, outlay: f64, s: &PickerSettings) -> Vec<String> {
    let mut out = vec![];
    let mut symbols: Vec<&str> = open.iter().map(|o| o.symbol.as_str()).collect();
    symbols.sort();
    symbols.dedup();
    if open.iter().filter(|o| o.symbol == symbol).count() >= s.per_stock.max(1) {
        out.push(format!("a trade on {symbol} is already open"));
    }
    if symbols.len() >= s.max_open {
        out.push(format!("{} stock trades are open, the most allowed", symbols.len()));
    }
    if sector != UNKNOWN_SECTOR {
        let mut in_sector: Vec<&str> = open.iter().filter(|o| o.sector == sector).map(|o| o.symbol.as_str()).collect();
        in_sector.sort();
        in_sector.dedup();
        if in_sector.len() >= s.per_sector {
            out.push(format!("{} trades are open in {sector}, the most per sector", in_sector.len()));
        }
    }
    let used: f64 = open.iter().map(|o| o.outlay).sum();
    if used + outlay > s.bucket + 1e-6 {
        out.push(format!("the bucket would hold Rs {:.0} of Rs {:.0}", used + outlay, s.bucket));
    }
    out
}

// ---- sectors ---------------------------------------------------------------------------------------------------

pub const UNKNOWN_SECTOR: &str = "Unmapped";

/// The sector of an F&O stock for the per-sector limit. A stock missing here is "Unmapped" and not counted
/// against any sector (the page says so).
pub fn sector_of(symbol: &str) -> &'static str {
    SECTORS.iter().find(|(_, list)| list.contains(&symbol)).map(|(s, _)| *s).unwrap_or(UNKNOWN_SECTOR)
}

const SECTORS: &[(&str, &[&str])] = &[
    ("Banks", &["HDFCBANK", "ICICIBANK", "KOTAKBANK", "SBIN", "AXISBANK", "INDUSINDBK", "BANKBARODA", "PNB", "CANBK", "FEDERALBNK",
                "IDFCFIRSTB", "AUBANK", "BANDHANBNK", "RBLBANK", "UNIONBANK", "BANKINDIA", "INDIANB", "YESBANK", "IDBI"]),
    ("Financials", &["BAJFINANCE", "BAJAJFINSV", "SHRIRAMFIN", "CHOLAFIN", "MUTHOOTFIN", "MANAPPURAM", "LICHSGFIN", "PFC", "RECLTD",
                     "IRFC", "M&MFIN", "SBICARD", "POONAWALLA", "LTF", "PNBHOUSING", "HUDCO", "IREDA", "JIOFIN", "ABCAPITAL",
                     "BAJAJHFL", "IIFL", "PEL", "CDSL", "BSE", "MCX", "CAMS", "KFINTECH", "ANGELONE", "NUVAMA", "360ONE", "HDFCAMC", "POLICYBZR"]),
    ("Insurance", &["HDFCLIFE", "SBILIFE", "ICICIPRULI", "ICICIGI", "LICI", "MFSL"]),
    ("IT", &["TCS", "INFY", "HCLTECH", "WIPRO", "TECHM", "LTIM", "MPHASIS", "COFORGE", "PERSISTENT", "OFSS", "KPITTECH", "TATAELXSI",
             "CYIENT", "LTTS", "TATATECH", "BSOFT", "NAUKRI", "PAYTM", "ZOMATO", "ETERNAL", "NYKAA", "DELHIVERY"]),
    ("Auto", &["MARUTI", "M&M", "TATAMOTORS", "TMPV", "BAJAJ-AUTO", "EICHERMOT", "HEROMOTOCO", "TVSMOTOR", "ASHOKLEY", "BOSCHLTD",
               "MOTHERSON", "BHARATFORG", "EXIDEIND", "MRF", "APOLLOTYRE", "BALKRISIND", "SONACOMS", "TIINDIA", "UNOMINDA"]),
    ("Pharma", &["SUNPHARMA", "DRREDDY", "CIPLA", "DIVISLAB", "LUPIN", "AUROPHARMA", "ZYDUSLIFE", "TORNTPHARM", "ALKEM", "BIOCON",
                 "GLENMARK", "LAURUSLABS", "MANKIND", "IPCALAB", "GRANULES", "SYNGENE", "PPLPHARMA"]),
    ("Healthcare", &["APOLLOHOSP", "MAXHEALTH", "FORTIS", "LALPATHLAB", "METROPOLIS"]),
    ("Metals", &["TATASTEEL", "JSWSTEEL", "HINDALCO", "VEDL", "SAIL", "JINDALSTEL", "NMDC", "NATIONALUM", "HINDZINC", "HINDCOPPER",
                 "COALINDIA", "APLAPOLLO"]),
    ("Energy", &["RELIANCE", "ONGC", "IOC", "BPCL", "HINDPETRO", "GAIL", "OIL", "PETRONET", "IGL", "MGL", "GUJGASLTD", "ATGL"]),
    ("Power", &["NTPC", "POWERGRID", "TATAPOWER", "ADANIPOWER", "ADANIGREEN", "JSWENERGY", "NHPC", "SJVN", "TORNTPOWER", "CESC",
                "ADANIENSOL", "SUZLON", "INOXWIND", "WAAREEENER", "PREMIERENE"]),
    ("FMCG", &["HINDUNILVR", "ITC", "NESTLEIND", "BRITANNIA", "TATACONSUM", "DABUR", "MARICO", "GODREJCP", "COLPAL", "UNITDSPR",
               "VBL", "PATANJALI", "UBL"]),
    ("Consumer", &["TITAN", "ASIANPAINT", "BERGEPAINT", "PIDILITIND", "HAVELLS", "VOLTAS", "DIXON", "CROMPTON", "BLUESTARCO",
                   "KALYANKJIL", "TRENT", "DMART", "PAGEIND", "JUBLFOOD", "INDHOTEL", "IRCTC", "AMBER", "PGEL", "POLYCAB", "KEI"]),
    ("Cement", &["ULTRACEMCO", "SHREECEM", "AMBUJACEM", "ACC", "DALBHARAT", "JKCEMENT", "GRASIM"]),
    ("Capital goods", &["LT", "SIEMENS", "ABB", "BHEL", "BEL", "HAL", "CGPOWER", "CUMMINSIND", "THERMAX", "BDL", "MAZDOCK",
                        "SOLARINDS", "ASTRAL", "SUPREMEIND", "POWERINDIA", "HFCL", "KAYNES"]),
    ("Infra", &["ADANIPORTS", "ADANIENT", "GMRAIRPORT", "IRB", "RVNL", "NBCC", "CONCOR", "INDIGO", "NCC"]),
    ("Realty", &["DLF", "GODREJPROP", "OBEROIRLTY", "PRESTIGE", "LODHA", "PHOENIXLTD"]),
    ("Telecom", &["BHARTIARTL", "IDEA", "INDUSTOWER", "TATACOMM"]),
    ("Chemicals", &["UPL", "PIIND", "SRF", "DEEPAKNTR", "AARTIIND", "NAVINFLUOR", "TATACHEM", "COROMANDEL", "CHAMBLFERT"]),
    ("Media", &["SUNTV", "ZEEL", "PVRINOX"]),
];
