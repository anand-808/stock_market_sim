//! The Main algo's rules: one paper book over every index, on one shared margin of Rs 2.5 lakh.
//!
//! The models' signals come from Profile 5's books on each index ([`Signal`]); this book picks among them and runs its own
//! trades. Nothing here reads a desk, a clock or a database: [`Book::beat`] gets what the indices answered and the time.
//!
//! * which signals count, by index and model: [`bar`];
//! * first come, first served; of the same minute the higher score first;
//! * one BTST or BTST v2 open over all indices, one multi-day an index, one intraday trade an index a day;
//! * margin is never passed: fewer lots, or no trade. A BTST without margin may close the multi-day trade that is at least
//!   +0.5R up (the one with the least of them);
//! * every leg needs a two-sided price at most 2% apart, our quantity waiting at it, and our order at most 5% of what traded
//!   in it today ([`liquid`]). Midcap Select's BTSTs go to the nearest strike ending in 00, where that market trades;
//! * buys fill at the ask and sells at the bid, with every charge;
//! * a multi-day trade leaves at -1R, at its target (+2R), at 15:20 of its third session, at 15:28 of its expiry, or 0.75R under its best once it
//!   has been 1.5R up. The other trades leave when the model's own book leaves;
//! * no trade without a stop and a target at the option's own price, as a broker holds them ([`Guard`]): they are there from
//!   the entry, move with the trail, and close the trade when one is reached.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use dcore::charges::DEFAULT_CHARGES;
use dcore::tgfmt as tg;
use serde_json::{json, Map, Value};

pub const CAPITAL: f64 = 250_000.0;
/// The traded indices, in the page's order.
pub const INDICES: [&str; 4] = ["nifty", "banknifty", "midcpnifty", "sensex"];
pub const MULTIDAY_RISK: f64 = 5_000.0;
pub const BTST_RISK: f64 = 7_500.0;
pub const MAX_DAYS: i64 = 21;
pub const SWAP_R: f64 = 0.5;
pub const TRAIL_FROM: f64 = 1.5;
pub const TRAIL_BEHIND: f64 = 0.75;
pub const MAX_GAP: f64 = 0.02;
/// two ticks are never too wide: on an option of a few rupees they are more than 2%
pub const TICKS: f64 = 0.10;
pub const MAX_SHARE: f64 = 0.05;
/// a quote read longer ago than this is no price to trade on
pub const QUOTE_AGE: i64 = 100;
/// how long a signal waits for the other indices' look at the same minute
pub const WAIT_ALL: i64 = 12;
/// how long a signal waits for a price it can be filled at
pub const WAIT_PRICE: i64 = 45;
/// a signal seen later than this is not entered any more
pub const LATE: i64 = 300;
/// how far beyond its trigger a stop's order may fill (an exchange takes no stop without a limit on options)
pub const SL_ROOM: f64 = 0.10;
/// Two options or more are closed together by the desk, on the P and L of them all. The orders that wait for each of them
/// stand this much (of the risk) further away: they are for the day the desk does not answer.
pub const PAIR_ROOM: f64 = 0.5;
/// how often the waiting orders are worked out again while the trade's own stop stands still
pub const GUARD_EVERY: i64 = 300;
const TICK: f64 = 0.05;
const IST: i64 = 19_800;

pub fn ist(epoch: i64) -> NaiveDateTime {
    chrono::DateTime::from_timestamp(epoch + IST, 0).unwrap_or_default().naive_utc()
}

fn hm(h: u32, m: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(h, m, 0).expect("a time")
}

/// The model behind a row of Profile 5's books, as this book names it; None for the rows it does not follow.
pub fn model_of(ix: &str, sim: &str, piece: &str, style: &str) -> Option<&'static str> {
    Some(match (sim, piece) {
        ("p5m", "multiday") if ix != "banknifty" => "multiday",
        ("p5s", "multiday") if ix == "banknifty" => "multiday",
        ("p5b", _) => "btst",
        ("p5v", _) => "btst2",
        ("p5i", _) if style == "intraday" => "intraday",
        _ => return None,
    })
}

/// The score a signal must be above; None: this index's model is not traded.
pub fn bar(ix: &str, model: &str) -> Option<f64> {
    Some(match (ix, model) {
        ("nifty", "multiday") | ("banknifty", "multiday") => 0.0,
        ("nifty", "btst" | "btst2") => 0.20,
        ("banknifty", "btst2" | "intraday") => 0.10,
        ("midcpnifty", "multiday" | "btst" | "btst2") => 0.20,
        ("sensex", "multiday" | "btst2") => 0.20,
        _ => return None,
    })
}

pub fn model_words(model: &str) -> &'static str {
    match model {
        "multiday" => "Multi-day",
        "btst" => "BTST",
        "btst2" => "BTST v2",
        _ => "Intraday",
    }
}

fn is_btst(model: &str) -> bool {
    matches!(model, "btst" | "btst2")
}

/// One leg of one lot (`q` in units, sold negative). `inn`, `now` and `out` are the prices of whoever holds it.
#[derive(Clone, Debug, PartialEq)]
pub struct Leg {
    pub q: i64,
    pub k: String,
    pub x: f64,
    pub e: String,
    pub inn: f64,
    pub now: f64,
    pub out: f64,
}

/// "2027-01-25|14300|CE"
pub type Contract = String;

pub fn contract(e: &str, x: f64, k: &str) -> Contract {
    format!("{e}|{x}|{k}")
}

fn num(v: Option<&Value>) -> f64 {
    v.and_then(Value::as_f64).unwrap_or(f64::NAN)
}

fn text(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

fn fin(x: f64) -> Value {
    if x.is_finite() {
        json!(x)
    } else {
        Value::Null
    }
}

impl Leg {
    pub fn key(&self) -> Contract {
        contract(&self.e, self.x, &self.k)
    }
    pub fn json(&self) -> Value {
        json!({"q": self.q, "k": self.k, "x": self.x, "e": self.e, "in": fin(self.inn), "now": fin(self.now), "out": fin(self.out)})
    }
    pub fn from(v: &Value) -> Option<Leg> {
        Some(Leg {
            q: v.get("q")?.as_i64()?,
            k: v.get("k")?.as_str()?.to_string(),
            x: v.get("x")?.as_f64()?,
            e: v.get("e")?.as_str()?.to_string(),
            inn: num(v.get("in")),
            now: num(v.get("now")),
            out: num(v.get("out")),
        })
    }
}

/// Where the index stood, and what closes a trade that its model's own book closes. NaN where there is none.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Levels {
    pub spot_in: f64,
    pub spot_out: f64,
    /// the index at its stop and at its target
    pub stop: f64,
    pub target: f64,
    /// the option's own price at which it is closed
    pub prem: f64,
    /// its stop follows the index once it has gone far enough, and whether it has moved
    pub trail: bool,
    pub moved: bool,
}

impl Levels {
    fn from(v: &Value) -> Levels {
        let n = |k: &str| num(v.get(k));
        let on = |k: &str| v.get(k).is_some_and(|x| x.as_bool().unwrap_or(x.as_i64().is_some_and(|i| i != 0)));
        Levels { spot_in: n("spot_in"), spot_out: n("spot_out"), stop: n("stop"), target: n("target"), prem: n("prem_stop"), trail: on("trail"), moved: on("moved") }
    }
    fn json(&self) -> Value {
        json!({"spot_in": fin(self.spot_in), "spot_out": fin(self.spot_out), "stop": fin(self.stop), "target": fin(self.target), "prem_stop": fin(self.prem), "trail": self.trail, "moved": self.moved})
    }
}

/// A trade of a model's own book on one index, for one lot.
#[derive(Clone, Debug, PartialEq)]
pub struct Signal {
    pub ix: String,
    pub id: i64,
    pub model: String,
    pub ts: i64,
    pub score: f64,
    pub risk1: f64,
    pub margin1: f64,
    pub lots: i64,
    pub legs: Vec<Leg>,
    pub name: String,
    pub target1: f64,
    pub last_ts: i64,
    pub expiry: String,
    pub open: bool,
    pub exit_ts: i64,
    pub reason: String,
    /// when its book last looked at its prices
    pub checked: i64,
    pub levels: Levels,
}

/// Units in one lot as a row's trade was opened with: its strategy's own multiplier, else its quantity over its lots.
pub fn lot_of_row(v: &Value) -> Option<i64> {
    let (leg, lots) = (v["legs"].as_array()?.first()?, v["lots"].as_i64().filter(|n| *n > 0)?);
    leg["mult"].as_i64().or_else(|| Some(leg["q"].as_i64()?.abs() / lots)).filter(|n| *n > 0)
}

impl Signal {
    /// From a row of an index's answer (the index desk's `live_trades`, with its legs for all its lots). `real_lot`: what
    /// the exchange's lot of this expiry is over the one the trade was opened with ([`lot_of_row`]). Sensex trades opened
    /// with the old fixed 20 on January's 25: 1.25. 0 or unknown: the same.
    pub fn from(ix: &str, v: &Value) -> Option<Signal> {
        let model = model_of(ix, v["sim"].as_str()?, v["piece"].as_str()?, v["style"].as_str().unwrap_or(""))?;
        let lots = v["lots"].as_i64().filter(|n| *n > 0)?;
        let bigger = v["real_lot"].as_f64().filter(|x| *x > 0.0).unwrap_or(1.0);
        let legs: Vec<Leg> = v["legs"].as_array()?.iter().filter_map(Leg::from).map(|l| Leg { q: ((l.q / lots) as f64 * bigger).round() as i64, ..l }).collect();
        if legs.is_empty() || legs.iter().any(|l| l.q == 0) {
            return None;
        }
        let one = |k: &str| num(v.get(k)) / lots as f64 * bigger;
        // a single sold put is stored with its whole possible loss as margin: a broker asks about 9% of that
        let mut margin1 = one("margin");
        // (three lakh is for a lot of the desk's table; the trade's may be larger)
        let table = dcore::underlyings::get(ix).map(|u| u.lot as f64).unwrap_or(f64::NAN);
        let larger = lot_of_row(v).map(|own| own as f64 * bigger / table).filter(|x| x.is_finite()).unwrap_or(bigger);
        if margin1 > 300_000.0 * larger {
            margin1 *= 0.09;
        }
        Some(Signal {
            ix: ix.to_string(),
            id: v["id"].as_i64()?,
            model: model.to_string(),
            ts: v["entry_ts"].as_i64()?,
            score: num(v.get("pred")),
            risk1: one("risk"),
            margin1,
            lots,
            legs,
            name: text(v, "name"),
            target1: one("pnl_target"),
            last_ts: v["last_ts"].as_i64().unwrap_or(0),
            expiry: text(v, "expiry"),
            open: v["status"].as_str() == Some("open"),
            exit_ts: v["exit_ts"].as_i64().unwrap_or(0),
            reason: text(v, "reason"),
            // when its leg prices were read (older rows only have the time the model last looked at the trade)
            checked: v["priced_ts"].as_i64().or(v["checked_ts"].as_i64()).unwrap_or(0),
            levels: Levels::from(v),
        })
    }

    /// The legs this book trades for it. Midcap Select's BTSTs move to the nearest strike ending in 00 (half way: to the
    /// even one, as tested).
    pub fn own_legs(&self) -> Vec<Leg> {
        let mut legs = self.legs.clone();
        if self.ix == "midcpnifty" && is_btst(&self.model) && legs.len() == 1 {
            let x = (legs[0].x / 100.0).round_ties_even() * 100.0;
            if x != legs[0].x {
                legs[0] = Leg { x, inn: f64::NAN, now: f64::NAN, out: f64::NAN, ..legs[0].clone() };
            }
        }
        legs
    }

    fn minute(&self) -> i64 {
        self.ts.div_euclid(60)
    }

    fn days_left(&self) -> i64 {
        NaiveDate::parse_from_str(&self.expiry, "%Y-%m-%d").map(|e| (e - ist(self.ts).date()).num_days()).unwrap_or(0)
    }
}

/// An option's price as its index desk last read it. `at`: when (epoch). Volume and quantities in units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quote {
    pub bid: f64,
    pub ask: f64,
    pub bid_qty: f64,
    pub ask_qty: f64,
    pub volume: f64,
    pub ltp: f64,
    pub at: i64,
}

impl Quote {
    pub fn json(&self) -> Value {
        json!([fin(self.bid), fin(self.ask), fin(self.bid_qty), fin(self.ask_qty), fin(self.volume), fin(self.ltp), self.at])
    }
    pub fn from(v: &Value) -> Option<Quote> {
        let a = v.as_array().filter(|a| a.len() == 7)?;
        Some(Quote {
            bid: num(a.first()),
            ask: num(a.get(1)),
            bid_qty: num(a.get(2)),
            ask_qty: num(a.get(3)),
            volume: num(a.get(4)),
            ltp: num(a.get(5)),
            at: a[6].as_i64()?,
        })
    }
    fn two_sided(&self) -> bool {
        self.bid > 0.0 && self.ask >= self.bid
    }
    fn gap(&self) -> f64 {
        (self.ask - self.bid) / ((self.ask + self.bid) / 2.0)
    }
    /// What the option is worth: the middle of a close market, else the last trade (held within the market there is).
    pub fn mark(&self) -> Option<f64> {
        if self.two_sided() && self.gap() <= 0.05 {
            return Some((self.bid + self.ask) / 2.0);
        }
        if !(self.ltp > 0.0) {
            return None;
        }
        Some(if self.two_sided() { self.ltp.clamp(self.bid, self.ask) } else { self.ltp })
    }
    /// What an order gets: the ask when buying, the bid when selling; without one, the last trade less a usual slip.
    fn fill(&self, buying: bool) -> Option<f64> {
        let side = if buying { self.ask } else { self.bid };
        if self.two_sided() {
            return Some(side);
        }
        self.mark().map(|m| dcore::charges::DEFAULT_SLIPPAGE.fill(m, buying, true))
    }
}

/// Whether an order of `units` (sold negative) can be filled near the price shown: None when it can, else why not.
pub fn liquid(q: Option<&Quote>, units: i64, now: i64) -> Option<String> {
    let Some(q) = q else { return Some("no live price".into()) };
    if now - q.at > QUOTE_AGE {
        return Some("the price is old".into());
    }
    if !q.two_sided() {
        return Some("no buyer or no seller".into());
    }
    if q.ask - q.bid > (MAX_GAP * (q.ask + q.bid) / 2.0).max(TICKS) + 1e-9 {
        return Some(format!("price gap {:.1}%", 100.0 * q.gap()));
    }
    let want = units.unsigned_abs() as f64;
    if !(if units > 0 { q.ask_qty >= want } else { q.bid_qty >= want }) {
        return Some("too few waiting at the price".into());
    }
    // the day has hardly begun: a quarter of it is asked for
    let share = if ist(now).time() < hm(10, 0) { 4.0 * MAX_SHARE } else { MAX_SHARE };
    if !(want <= share * q.volume) {
        return Some("too little traded today".into());
    }
    None
}

/// The stop and the target that wait for one option of a trade, at the option's own price: what a broker holds as one order
/// of which each half cancels the other. On paper the desk plays the broker.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Guard {
    /// which of the trade's legs
    pub leg: usize,
    /// the stop's trigger, and the worst price it may fill at
    pub sl: f64,
    pub limit: f64,
    pub target: f64,
    /// when it was last changed, and how often
    pub at: i64,
    pub moves: i64,
}

impl Guard {
    fn json(&self) -> Value {
        json!({"leg": self.leg, "sl": self.sl, "limit": self.limit, "target": self.target, "at": self.at, "moves": self.moves})
    }
    fn from(v: &Value) -> Option<Guard> {
        let n = |k: &str| v.get(k).and_then(Value::as_f64);
        Some(Guard { leg: v["leg"].as_u64()? as usize, sl: n("sl")?, limit: n("limit")?, target: n("target")?, at: v["at"].as_i64()?, moves: v["moves"].as_i64()? })
    }
}

fn on_tick(x: f64) -> f64 {
    ((x / TICK).round() * TICK * 100.0).round() / 100.0
}

/// A trade that goes by the index's levels, and the index has no price now: its orders wait for one.
fn needs_index(legs: usize, model: &str, v: &Levels, spot: f64) -> bool {
    legs == 1 && model != "multiday" && v.stop > 0.0 && v.target > 0.0 && !(spot > 0.0)
}

/// What the option would cost with the index at its stop and at its target, by the volatility its price holds now. The stop is
/// never beyond the option's own price stop, nor beyond the planned risk.
fn at_levels(l: &Leg, v: &Levels, risk: f64, spot: f64, now: i64) -> Option<(f64, f64)> {
    if !(spot > 0.0 && v.stop > 0.0 && v.target > 0.0) {
        return None;
    }
    let end = NaiveDate::parse_from_str(&l.e, "%Y-%m-%d").ok()?.and_time(hm(15, 30)).and_utc().timestamp() - IST;
    let o = (l.k == "CE", l.x, ((end - now) as f64 / 86_400.0).max(0.02) / 365.0);
    let iv = crate::real_trades::implied(o, spot, l.now)?;
    let (stop, target) = (crate::real_trades::value(o, v.stop, iv), crate::real_trades::value(o, v.target, iv));
    let own = if v.prem > 0.0 { v.prem } else { l.inn * if l.q < 0 { 2.0 } else { 0.5 } };
    let planned = l.inn - risk / l.q as f64;
    Some((if l.q < 0 { stop.min(own).min(planned) } else { stop.max(own).max(planned) }, target))
}

/// The orders that are to wait for a trade with these legs: for each sold option, or for each one when all are bought.
/// `floor` and `target`: the P and L at which the trade is closed.
#[allow(clippy::too_many_arguments)]
fn guards(legs: &[Leg], model: &str, floor: f64, target: f64, risk: f64, levels: &Levels, spot: f64, now: i64) -> Option<Vec<Guard>> {
    if legs.is_empty() || legs.iter().any(|l| !(l.now > 0.0 && l.inn > 0.0)) || needs_index(legs.len(), model, levels, spot) {
        return None;
    }
    let pnl: f64 = legs.iter().map(|l| l.q as f64 * (l.now - l.inn)).sum();
    let sold = legs.iter().any(|l| l.q < 0);
    let room = if legs.len() > 1 { PAIR_ROOM * risk } else { 0.0 };
    let goal = if target.is_finite() { target } else { 2.0 * risk };
    let one = |(leg, l): (usize, &Leg)| {
        let levels = if legs.len() == 1 && model != "multiday" { at_levels(l, levels, risk, spot, now) } else { None };
        // the price at which this option alone brings the trade to its stop, and to its target
        let (sl, target) = levels.unwrap_or_else(|| (l.now + (floor - room - pnl) / l.q as f64, l.now + (goal + room - pnl) / l.q as f64));
        let (sl, target) = (on_tick(sl).max(TICK), on_tick(target).max(TICK));
        let limit = on_tick(sl * if l.q < 0 { 1.0 + SL_ROOM } else { 1.0 - SL_ROOM }).max(TICK);
        Guard { leg, sl, limit, target, at: now, moves: 0 }
    };
    let out: Vec<Guard> = legs.iter().enumerate().filter(|(_, l)| l.q < 0 || !sold).map(one).collect();
    out.iter().all(|g| g.sl.is_finite() && g.target.is_finite()).then_some(out)
}

/// One trade of the Main algo. Legs are for all its lots.
#[derive(Clone, Debug, PartialEq)]
pub struct Trade {
    pub id: i64,
    pub ix: String,
    pub src: i64,
    pub model: String,
    pub name: String,
    pub lots: i64,
    pub legs: Vec<Leg>,
    pub score: f64,
    pub risk: f64,
    pub margin: f64,
    pub target: f64,
    pub expiry: String,
    pub last_ts: i64,
    /// when the signal came, when this book entered
    pub signal_ts: i64,
    pub entry_ts: i64,
    pub peak: f64,
    pub pnl: f64,
    pub priced_ts: i64,
    pub open: bool,
    pub exit_ts: i64,
    pub reason: String,
    pub gross: f64,
    pub costs: f64,
    pub net: f64,
    /// entered (or left) from the day's record instead of at a live price
    pub recorded: bool,
    pub levels: Levels,
    /// the lowest its P and L has been; NaN for a trade from before this was written down
    pub low: f64,
    /// the orders that wait for it; the trade's own stop they were made from, and when that was last looked at
    pub guards: Vec<Guard>,
    guard_level: f64,
    guard_ts: i64,
    /// the leg whose waiting order closed it, and whether the price had jumped over that order's limit
    pub by_order: Option<usize>,
    pub jumped: bool,
}

impl Trade {
    /// The P and L at or under which a multi-day trade is closed.
    pub fn floor(&self) -> f64 {
        if self.trailing() {
            self.peak - TRAIL_BEHIND * self.risk
        } else {
            -self.risk
        }
    }
    pub fn trailing(&self) -> bool {
        self.model == "multiday" && self.peak >= TRAIL_FROM * self.risk
    }
    pub fn json(&self) -> Value {
        json!({"id": self.id, "ix": self.ix, "src": self.src, "model": self.model, "name": self.name, "lots": self.lots,
               "legs": self.legs.iter().map(Leg::json).collect::<Vec<_>>(), "score": fin(self.score), "risk": fin(self.risk),
               "margin": fin(self.margin), "target": fin(self.target), "expiry": self.expiry, "last_ts": self.last_ts,
               "signal_ts": self.signal_ts, "entry_ts": self.entry_ts, "peak": fin(self.peak), "pnl": fin(self.pnl),
               "priced_ts": self.priced_ts, "open": self.open, "exit_ts": self.exit_ts, "reason": self.reason,
               "gross": fin(self.gross), "costs": fin(self.costs), "net": fin(self.net), "recorded": self.recorded,
               "levels": self.levels.json(), "low": fin(self.low), "guards": self.guards.iter().map(Guard::json).collect::<Vec<_>>(),
               "by_order": self.by_order, "jumped": self.jumped})
    }
    pub fn from(v: &Value) -> Option<Trade> {
        let n = |k: &str| num(v.get(k));
        let i = |k: &str| v.get(k).and_then(Value::as_i64);
        Some(Trade {
            id: i("id")?,
            ix: text(v, "ix"),
            src: i("src")?,
            model: text(v, "model"),
            name: text(v, "name"),
            lots: i("lots")?,
            legs: v["legs"].as_array()?.iter().filter_map(Leg::from).collect(),
            score: n("score"),
            risk: n("risk"),
            margin: n("margin"),
            target: n("target"),
            expiry: text(v, "expiry"),
            last_ts: i("last_ts").unwrap_or(0),
            signal_ts: i("signal_ts").unwrap_or(0),
            entry_ts: i("entry_ts")?,
            peak: n("peak"),
            pnl: n("pnl"),
            priced_ts: i("priced_ts").unwrap_or(0),
            open: v["open"].as_bool()?,
            exit_ts: i("exit_ts").unwrap_or(0),
            reason: text(v, "reason"),
            gross: n("gross"),
            costs: n("costs"),
            net: n("net"),
            recorded: v["recorded"].as_bool().unwrap_or(false),
            levels: Levels::from(&v["levels"]),
            low: n("low"),
            guards: v["guards"].as_array().into_iter().flatten().filter_map(Guard::from).collect(),
            guard_level: f64::NAN,
            guard_ts: 0,
            by_order: v["by_order"].as_u64().map(|x| x as usize),
            jumped: v["jumped"].as_bool().unwrap_or(false),
        })
    }

    /// Puts the waiting orders where they belong now: at once when the trade's own stop has moved, else every five minutes.
    /// An order whose price hardly changes is left alone.
    fn guard(&mut self, spot: f64, now: i64) {
        let level = if self.model == "multiday" { self.floor() } else { self.levels.stop };
        let moved = (level - self.guard_level).abs() > 1e-6;
        if !self.guards.is_empty() && !moved && now - self.guard_ts < GUARD_EVERY {
            return;
        }
        // without the index's price the orders of a trade on its levels stay as they are
        if !self.guards.is_empty() && self.model != "multiday" && !(spot > 0.0) {
            return;
        }
        let Some(new) = guards(&self.legs, &self.model, self.floor(), self.target, self.risk, &self.levels, spot, now) else { return };
        (self.guard_level, self.guard_ts) = (level, now);
        if self.guards.is_empty() {
            self.guards = new;
            return;
        }
        let far = |a: f64, b: f64| (a - b).abs() > (0.02 * b).max(2.0 * TICK) - 1e-9;
        for (old, new) in self.guards.iter_mut().zip(new) {
            if far(new.sl, old.sl) || far(new.target, old.target) {
                *old = Guard { moves: old.moves + 1, ..new };
            }
        }
    }

    /// The waiting order that the prices of now have reached: (its leg, its stop or its target, the price is beyond its limit).
    fn reached(&self) -> Option<(usize, bool, bool)> {
        self.guards.iter().find_map(|g| {
            let l = self.legs.get(g.leg)?;
            // seen from the side that loses
            let way = if l.q < 0 { 1.0 } else { -1.0 };
            if way * (l.now - g.sl) >= 0.0 {
                return Some((g.leg, true, way * (l.now - g.limit) > 0.0));
            }
            (way * (l.now - g.target) <= 0.0).then_some((g.leg, false, false))
        })
    }

    /// "SL ₹203.60 · target ₹62.30", "SL 25550 CE ₹54.10, 25050 PE ₹66.00 · target 25550 CE ₹5.00, 25050 PE ₹9.00"
    pub fn guard_words(&self) -> String {
        let list = |f: &dyn Fn(&Guard) -> f64| {
            let one = |g: &Guard| if self.legs.len() == 1 { tg::price(f(g)) } else { self.legs.get(g.leg).map(|l| format!("{} {} {}", l.x, l.k, tg::price(f(g)))).unwrap_or_default() };
            self.guards.iter().map(one).collect::<Vec<_>>().join(", ")
        };
        format!("SL {} · target {}", list(&|g| g.sl), list(&|g| g.target))
    }

    /// The charges of the whole trade, were it closed at the prices of now.
    pub fn costs_now(&self) -> f64 {
        self.legs.iter().map(|l| DEFAULT_CHARGES.round_trip(l.inn, l.now, l.q.abs() as f64, l.q > 0)).sum()
    }

    /// What its model's book says of the index and of its stops. The option's own price stop only holds for the same option.
    fn learn(&mut self, s: &Signal) {
        let (was, same) = (self.levels, s.legs.len() == 1 && self.legs.len() == 1 && s.legs[0].key() == self.legs[0].key());
        self.levels = Levels { spot_out: was.spot_out, prem: if same { s.levels.prem } else { f64::NAN }, ..s.levels };
    }

    /// What the legs are worth now at `price`; None without a price for each.
    fn value(&mut self, price: impl Fn(&Leg) -> Option<f64>) -> Option<f64> {
        let now: Option<Vec<f64>> = self.legs.iter().map(&price).collect();
        let now = now?;
        let mut v = 0.0;
        for (l, p) in self.legs.iter_mut().zip(now) {
            l.now = p;
            v += l.q as f64 * (p - l.inn);
        }
        Some(v)
    }

    fn leave(&mut self, outs: &[f64], reason: &str, at: i64) {
        let (mut gross, mut costs) = (0.0, 0.0);
        for (l, out) in self.legs.iter_mut().zip(outs) {
            l.out = *out;
            l.now = *out;
            gross += l.q as f64 * (out - l.inn);
            costs += DEFAULT_CHARGES.round_trip(l.inn, *out, l.q.abs() as f64, l.q > 0);
        }
        self.gross = gross;
        self.costs = costs;
        self.net = gross - costs;
        self.pnl = gross;
        self.open = false;
        self.exit_ts = at;
        self.reason = reason.to_string();
    }
}

/// What became of a signal, for the page.
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    pub ix: String,
    pub src: i64,
    pub ts: i64,
    pub model: String,
    pub name: String,
    pub score: f64,
    pub taken: bool,
    pub why: String,
}

impl Look {
    pub fn json(&self) -> Value {
        json!({"ix": self.ix, "src": self.src, "ts": self.ts, "model": self.model, "name": self.name, "score": fin(self.score), "taken": self.taken, "why": self.why})
    }
    pub fn from(v: &Value) -> Option<Look> {
        Some(Look {
            ix: text(v, "ix"),
            src: v["src"].as_i64()?,
            ts: v["ts"].as_i64()?,
            model: text(v, "model"),
            name: text(v, "name"),
            score: num(v.get("score")),
            taken: v["taken"].as_bool()?,
            why: text(v, "why"),
        })
    }
}

/// One index's answer.
#[derive(Clone, Debug, Default)]
pub struct Feed {
    pub signals: Vec<Signal>,
    pub quotes: HashMap<Contract, Quote>,
    /// the last minute its books have gone through (epoch)
    pub step_at: i64,
    pub spot: f64,
}

/// A message for the owner: (key, HTML).
pub type Told = (String, String);

/// The book, and what the last beat changed.
#[derive(Clone, Debug, Default)]
pub struct Book {
    pub trades: Vec<Trade>,
    pub looks: Vec<Look>,
    pub paused: bool,
    /// Going through a day's record again (examples/main_algo_replay.rs): every signal is entered at the price its model's
    /// book recorded, however late it is seen, and the market's width is not asked for. Never on a desk.
    pub replay: bool,
    seen: HashSet<(String, i64)>,
    pending: Vec<Signal>,
    /// trades and looks to save
    pub changed: Vec<i64>,
    pub new_looks: Vec<Look>,
}

enum Say {
    Take { lots: i64, fills: Vec<f64>, swap: Option<usize> },
    Wait(String),
    No(String),
}

fn plural(n: i64) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

/// An index's name in messages.
pub fn label(ix: &str) -> &'static str {
    match ix {
        "banknifty" => "Bank Nifty",
        "midcpnifty" => "Midcap Select",
        "sensex" => "Sensex",
        "finnifty" => "Fin Nifty",
        _ => "Nifty",
    }
}

/// "Sell 25550 CE", "Short strangle"
pub fn trade_words(name: &str, legs: &[Leg]) -> String {
    if legs.len() == 1 {
        return format!("{} {} {}", if legs[0].q > 0 { "Buy" } else { "Sell" }, legs[0].x, legs[0].k);
    }
    let s = name.replace('_', " ");
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

pub fn reason_words(r: &str) -> &str {
    match r {
        "stop" => "Stop hit",
        "trail" => "Trailing stop hit, profit kept",
        "target" => "Target reached",
        "day3" => "Third day over",
        "expiry" => "Expiry day",
        "swap" => "Closed in profit to make room for a BTST",
        "time" => "Planned time over",
        "premium_stop" => "Option price stop hit",
        "one_rupee" => "Option down to ₹1",
        other => other,
    }
}

impl Book {
    pub fn load(trades: Vec<Trade>, looks: Vec<Look>, paused: bool) -> Book {
        let seen = looks.iter().map(|l| (l.ix.clone(), l.src)).chain(trades.iter().map(|t| (t.ix.clone(), t.src))).collect();
        Book { trades, looks, paused, seen, ..Default::default() }
    }

    pub fn used(&self) -> f64 {
        self.trades.iter().filter(|t| t.open).map(|t| t.margin).sum()
    }

    /// The contracts this book needs a price for, by index.
    pub fn wanted(&self) -> BTreeMap<String, Vec<Contract>> {
        let mut out: BTreeMap<String, Vec<Contract>> = BTreeMap::new();
        for t in self.trades.iter().filter(|t| t.open) {
            out.entry(t.ix.clone()).or_default().extend(t.legs.iter().map(Leg::key));
        }
        for s in &self.pending {
            out.entry(s.ix.clone()).or_default().extend(s.own_legs().iter().map(Leg::key));
        }
        for v in out.values_mut() {
            v.sort();
            v.dedup();
        }
        out
    }

    /// The model books' trades this book still follows, by index.
    pub fn followed(&self, ix: &str) -> Vec<i64> {
        // a trade from before the index's level was written down is asked for once more, for that
        self.trades.iter().filter(|t| t.ix == ix && (t.open || t.levels.spot_in.is_nan() && t.id > self.trades.len() as i64 - 20)).map(|t| t.src).collect()
    }

    /// Signals not decided yet: the next beat should come at once, with their prices.
    pub fn in_a_hurry(&self) -> bool {
        !self.pending.is_empty()
    }

    /// One round. `sessions`: trading days from one day to another, both counted. `trading`: orders can be sent now.
    pub fn beat(&mut self, feeds: &BTreeMap<String, Feed>, now: i64, trading: bool, sessions: &dyn Fn(NaiveDate, NaiveDate) -> i64) -> Vec<Told> {
        let mut told = vec![];
        self.exits(feeds, now, trading, sessions, &mut told);
        self.collect(feeds, now);
        self.entries(feeds, now, trading, &mut told);
        told
    }

    // -- exits

    fn exits(&mut self, feeds: &BTreeMap<String, Feed>, now: i64, trading: bool, sessions: &dyn Fn(NaiveDate, NaiveDate) -> i64, told: &mut Vec<Told>) {
        let (today, clock) = (ist(now).date(), ist(now).time());
        for k in 0..self.trades.len() {
            if !self.trades[k].open {
                let t = &mut self.trades[k];
                if t.levels.spot_in.is_nan() {
                    if let Some(s) = feeds.get(&t.ix).and_then(|f| f.signals.iter().find(|s| s.id == t.src)).filter(|s| s.levels.spot_in.is_finite()) {
                        t.learn(s);
                        self.changed.push(t.id);
                    }
                }
                continue;
            }
            let Some(feed) = feeds.get(&self.trades[k].ix) else { continue };
            let src = feed.signals.iter().find(|s| s.id == self.trades[k].src);
            let t = &mut self.trades[k];
            // the model's own leg price stands in while the chain has none for the same option
            let price = |l: &Leg| -> Option<f64> {
                let fresh = feed.quotes.get(&l.key()).filter(|q| !trading || now - q.at <= QUOTE_AGE).and_then(Quote::mark);
                fresh.or_else(|| src.filter(|s| s.open && (!trading || now - s.checked <= 2 * QUOTE_AGE))?.legs.iter().find(|m| m.key() == l.key()).map(|m| m.now).filter(|p| p.is_finite()))
            };
            let was_moving = t.trailing() || t.levels.moved;
            if let Some(s) = src {
                t.learn(s);
            }
            let pnl = t.value(price);
            if let Some(v) = pnl {
                t.pnl = v;
                t.priced_ts = now;
                if trading {
                    t.peak = t.peak.max(v);
                    if t.low.is_finite() {
                        t.low = t.low.min(v);
                    }
                }
            }
            if !self.changed.contains(&t.id) {
                self.changed.push(t.id);
            }
            // the model's book left some time ago, while this desk was away: its own price of that moment
            if let Some(s) = src.filter(|s| !s.open && s.exit_ts > 0 && (self.replay || now - s.exit_ts > LATE)) {
                let follows = t.model != "multiday" || matches!(s.reason.as_str(), "expiry" | "one_rupee");
                let outs: Option<Vec<f64>> = t.legs.iter().map(|l| s.legs.iter().find(|m| m.key() == l.key()).map(|m| m.out).filter(|p| p.is_finite())).collect();
                if follows {
                    if let Some(outs) = outs {
                        t.recorded = true;
                        t.levels.spot_out = s.levels.spot_out;
                        t.leave(&outs, &s.reason.clone(), s.exit_ts);
                        told.push(exit_note(t));
                        continue;
                    }
                }
            }
            if !trading {
                // a trade from before the orders were kept gets its own
                if pnl.is_some() && t.guards.is_empty() && !self.replay {
                    t.guard(feed.spot, now);
                }
                continue;
            }
            let mut reason = None;
            // what waits at the broker is reached before anybody asks the desk
            let order = pnl.filter(|_| clock >= hm(9, 16)).and_then(|_| t.reached());
            if let Some((leg, stop, jumped)) = order {
                (t.by_order, t.jumped) = (Some(leg), jumped);
                reason = Some(if !stop { "target" } else if t.trailing() || t.levels.moved { "trail" } else { "stop" });
            } else if t.model == "multiday" {
                if let Some(v) = pnl.filter(|_| clock >= hm(9, 16)) {
                    if v <= t.floor() {
                        reason = Some(if t.trailing() { "trail" } else { "stop" });
                    } else if v >= t.target {
                        reason = Some("target");
                    }
                }
                let late_enough = clock >= hm(15, 20);
                if reason.is_none() && late_enough && sessions(ist(t.entry_ts).date(), today) >= 3 {
                    reason = Some("day3");
                }
                if reason.is_none() && (clock >= hm(15, 28) && t.expiry.as_str() <= today.to_string().as_str() || src.is_some_and(|s| !s.open && matches!(s.reason.as_str(), "expiry" | "one_rupee"))) {
                    reason = Some("expiry");
                }
            } else if let Some(s) = src.filter(|s| !s.open) {
                reason = Some(s.reason.as_str());
            } else if now >= t.last_ts + 60 && t.last_ts > 0 {
                reason = Some("time");
            }
            let Some(why) = reason.map(str::to_string) else {
                if pnl.is_some() && !self.replay {
                    t.guard(feed.spot, now);
                }
                if (t.trailing() || t.levels.moved) && !was_moving {
                    told.push(trail_note(t));
                }
                continue;
            };
            let outs: Option<Vec<f64>> = t
                .legs
                .iter()
                .map(|l| {
                    let q = feed.quotes.get(&l.key()).filter(|q| now - q.at <= QUOTE_AGE).and_then(|q| q.fill(l.q < 0));
                    q.or_else(|| price(l).map(|p| dcore::charges::DEFAULT_SLIPPAGE.fill(p, l.q < 0, true)))
                })
                .collect();
            // no price for a leg: tried again at the next beat
            let Some(outs) = outs else { continue };
            t.levels.spot_out = feed.spot;
            t.leave(&outs, &why, now);
            told.push(exit_note(t));
        }
    }

    // -- entries

    fn note(&mut self, s: &Signal, taken: bool, why: String) {
        let l = Look { ix: s.ix.clone(), src: s.id, ts: s.ts, model: s.model.clone(), name: trade_words(&s.name, &s.own_legs()), score: s.score, taken, why };
        self.seen.insert((s.ix.clone(), s.id));
        self.looks.push(l.clone());
        self.new_looks.push(l);
    }

    /// New signals: those the rules turn down whatever the prices are told so, the others wait for theirs.
    fn collect(&mut self, feeds: &BTreeMap<String, Feed>, now: i64) {
        let today = ist(now).date();
        let mut fresh: Vec<Signal> = vec![];
        for s in feeds.values().flat_map(|f| &f.signals) {
            let key = (s.ix.clone(), s.id);
            if self.seen.contains(&key) || ist(s.ts).date() != today || self.pending.iter().any(|p| p.ix == s.ix && p.id == s.id) {
                continue;
            }
            fresh.push(s.clone());
        }
        // of the same minute the higher score first
        fresh.sort_by(|a, b| a.minute().cmp(&b.minute()).then(b.score.total_cmp(&a.score)));
        for s in fresh {
            if let Some(why) = refused(&s) {
                self.note(&s, false, why);
            } else if now - s.ts <= LATE || self.replay {
                self.pending.push(s);
            } else {
                self.note(&s, false, "Missed: the desk was away".into());
            }
        }
        self.pending.sort_by(|a, b| a.minute().cmp(&b.minute()).then(b.score.total_cmp(&a.score)));
    }

    /// Why this signal's place is taken; None when it is free.
    fn place_taken(&self, s: &Signal) -> Option<String> {
        let held = || self.trades.iter().filter(|x| x.open);
        if s.model == "multiday" && held().any(|x| x.model == "multiday" && x.ix == s.ix) {
            return Some(format!("A multi-day trade is already open on {}", label(&s.ix)));
        }
        if is_btst(&s.model) && held().any(|x| is_btst(&x.model)) {
            return Some("A BTST is already open".into());
        }
        let day = ist(s.ts).date();
        if s.model == "intraday" && self.trades.iter().any(|x| x.model == "intraday" && x.ix == s.ix && ist(x.entry_ts).date() == day) {
            return Some(format!("{} has had its intraday trade today", label(&s.ix)));
        }
        None
    }

    fn lots(&self, s: &Signal, free: f64) -> i64 {
        let most = match s.model.as_str() {
            "multiday" => ((MULTIDAY_RISK / s.risk1).floor() as i64).clamp(1, s.lots.max(1)),
            "intraday" => s.lots.max(1),
            _ => 1,
        };
        most.min((free / s.margin1).floor().max(0.0) as i64)
    }

    fn judge(&self, s: &Signal, feed: &Feed, now: i64) -> Say {
        if let Some(why) = self.place_taken(s) {
            return Say::No(why);
        }
        if !s.open {
            return Say::No("The model's own trade is already over".into());
        }
        let free = CAPITAL - self.used();
        let mut lots = self.lots(s, free);
        let mut swap = None;
        if lots < 1 && is_btst(&s.model) {
            swap = self
                .trades
                .iter()
                .enumerate()
                .filter(|(_, t)| t.open && t.model == "multiday" && free + t.margin >= s.margin1 && t.pnl >= SWAP_R * t.risk && now - t.priced_ts <= QUOTE_AGE)
                .min_by(|a, b| (a.1.pnl / a.1.risk).total_cmp(&(b.1.pnl / b.1.risk)))
                .map(|(k, _)| k);
            lots = swap.map(|_| 1).unwrap_or(0);
        }
        if lots < 1 {
            return Say::No(format!("Margin short: needs {}, {} free", tg::rs(s.margin1), tg::rs(free.max(0.0))));
        }
        let legs = s.own_legs();
        let mut fills = vec![];
        for l in &legs {
            if self.replay {
                if !l.inn.is_finite() {
                    return Say::No(format!("{} {}: no recorded price", l.x, l.k));
                }
                fills.push(l.inn);
                continue;
            }
            let q = feed.quotes.get(&l.key());
            if let Some(why) = liquid(q, l.q * lots, now) {
                return Say::Wait(format!("{} {}: {why}", l.x, l.k));
            }
            fills.push(q.and_then(|q| q.fill(l.q > 0)).expect("a two-sided price"));
        }
        // no trade without a stop and a target that can wait at the broker
        if !self.replay {
            if needs_index(legs.len(), &s.model, &s.levels, feed.spot) {
                return Say::Wait("no index price".into());
            }
            let held: Vec<Leg> = legs.iter().zip(&fills).map(|(l, f)| Leg { q: l.q * lots, inn: *f, now: *f, ..l.clone() }).collect();
            let n = lots as f64;
            let set = guards(&held, &s.model, -s.risk1 * n, s.target1 * n, s.risk1 * n, &s.levels, feed.spot, now);
            let fits = |g: &Guard| {
                let (way, inn) = (if held[g.leg].q < 0 { 1.0 } else { -1.0 }, held[g.leg].inn);
                way * (g.sl - inn) >= 2.0 * TICK - 1e-9 && way * (inn - g.target) >= TICK - 1e-9
            };
            if !set.is_some_and(|v| v.iter().all(fits)) {
                return Say::No("No SL and target could be set".into());
            }
        }
        Say::Take { lots, fills, swap }
    }

    fn entries(&mut self, feeds: &BTreeMap<String, Feed>, now: i64, trading: bool, told: &mut Vec<Told>) {
        let mut left = vec![];
        let mut held_back: Option<i64> = None;
        for s in std::mem::take(&mut self.pending) {
            let age = now - s.ts;
            if self.paused {
                self.note(&s, false, "New trades are paused".into());
                continue;
            }
            if !trading {
                self.note(&s, false, "The market had closed".into());
                continue;
            }
            // the other indices' signals of this minute first, so the best score gets the margin
            let all_in = INDICES.iter().all(|ix| feeds.get(*ix).is_some_and(|f| f.step_at.div_euclid(60) >= s.minute()));
            // a better signal of the same minute still waits for its price: its turn first, for a little while
            let behind = held_back == Some(s.minute()) && age < WAIT_ALL + 8;
            if !self.replay && ((!all_in && age < WAIT_ALL) || behind) {
                left.push(s);
                continue;
            }
            let Some(feed) = feeds.get(&s.ix) else {
                if age > WAIT_PRICE {
                    self.note(&s, false, "Its index desk did not answer".into());
                } else {
                    left.push(s);
                }
                continue;
            };
            let s = feed.signals.iter().find(|x| x.id == s.id).cloned().unwrap_or(s);
            match self.judge(&s, feed, now) {
                Say::No(why) => self.note(&s, false, why),
                Say::Wait(why) if age > WAIT_PRICE => self.note(&s, false, format!("Hard to trade, {why}")),
                Say::Wait(_) => {
                    held_back = Some(s.minute());
                    left.push(s);
                }
                Say::Take { lots, fills, swap } => {
                    if let Some(k) = swap {
                        let t = &mut self.trades[k];
                        let outs: Option<Vec<f64>> = t
                            .legs
                            .iter()
                            .map(|l| {
                                let q = feeds.get(&t.ix)?.quotes.get(&l.key()).filter(|q| now - q.at <= QUOTE_AGE).and_then(|q| q.fill(l.q < 0));
                                q.or_else(|| self.replay.then(|| dcore::charges::DEFAULT_SLIPPAGE.fill(l.now, l.q < 0, true)))
                            })
                            .collect();
                        let Some(outs) = outs else {
                            left.push(s);
                            continue;
                        };
                        t.levels.spot_out = feeds.get(&t.ix).map_or(f64::NAN, |f| f.spot);
                        t.leave(&outs, "swap", now);
                        told.push(exit_note(t));
                        let id = t.id;
                        self.changed.push(id);
                    }
                    let (at, recorded) = if self.replay { (s.ts, true) } else { (now, false) };
                    let id = self.enter(&s, lots, s.own_legs(), &fills, at, recorded);
                    let (replay, free) = (self.replay, CAPITAL - self.used());
                    let t = self.trades.iter_mut().find(|t| t.id == id).expect("just entered");
                    if !replay {
                        t.guard(feed.spot, at);
                    }
                    let t = &*t;
                    told.push(entry_note(t, free));
                    self.note(&s, true, format!("Taken, {lots} lot{}", plural(lots)));
                }
            }
        }
        self.pending = left;
    }

    fn enter(&mut self, s: &Signal, lots: i64, legs: Vec<Leg>, fills: &[f64], at: i64, recorded: bool) -> i64 {
        let id = self.trades.iter().map(|t| t.id).max().unwrap_or(0) + 1;
        let n = lots as f64;
        let legs = legs.into_iter().zip(fills).map(|(l, f)| Leg { q: l.q * lots, inn: *f, now: *f, out: f64::NAN, ..l }).collect();
        self.trades.push(Trade {
            id,
            ix: s.ix.clone(),
            src: s.id,
            model: s.model.clone(),
            name: s.name.clone(),
            lots,
            legs,
            score: s.score,
            risk: s.risk1 * n,
            margin: s.margin1 * n,
            target: s.target1 * n,
            expiry: s.expiry.clone(),
            last_ts: s.last_ts,
            signal_ts: s.ts,
            entry_ts: at,
            peak: 0.0,
            pnl: 0.0,
            priced_ts: at,
            open: true,
            exit_ts: 0,
            reason: String::new(),
            gross: f64::NAN,
            costs: f64::NAN,
            net: f64::NAN,
            recorded,
            levels: s.levels,
            low: 0.0,
            guards: vec![],
            guard_level: f64::NAN,
            guard_ts: 0,
            by_order: None,
            jumped: false,
        });
        self.trades.last_mut().expect("just pushed").learn(s);
        self.changed.push(id);
        id
    }

    // -- totals

    /// (booked in all, booked today, open P and L, open trades, closed today)
    pub fn totals(&self, today: NaiveDate) -> (f64, f64, f64, i64, i64) {
        let closed = || self.trades.iter().filter(|t| !t.open);
        let now = || closed().filter(|t| ist(t.exit_ts).date() == today);
        (
            closed().map(|t| t.net).sum(),
            now().map(|t| t.net).sum(),
            self.trades.iter().filter(|t| t.open).map(|t| t.pnl).sum(),
            self.trades.iter().filter(|t| t.open).count() as i64,
            now().count() as i64,
        )
    }

    /// (trades closed, won, deepest fall of the running total)
    pub fn record(&self) -> (i64, i64, f64) {
        let mut done: Vec<&Trade> = self.trades.iter().filter(|t| !t.open).collect();
        done.sort_by_key(|t| (t.exit_ts, t.id));
        let (mut sum, mut top, mut fall) = (0.0f64, 0.0f64, 0.0f64);
        for t in &done {
            sum += t.net;
            top = top.max(sum);
            fall = fall.min(sum - top);
        }
        (done.len() as i64, done.iter().filter(|t| t.net > 0.0).count() as i64, fall)
    }

    /// The day in one message, after the close.
    pub fn day_text(&self, today: NaiveDate) -> String {
        let (all, booked, open, n_open, n_closed) = self.totals(today);
        let opened = self.trades.iter().filter(|t| ist(t.entry_ts).date() == today).count();
        let mut c = tg::Card::new(tg::dot(booked), &format!("{} · Main algo today", tg::b(&tg::rs_signed(booked))));
        c = c.text(&format!("{opened} opened · {n_closed} closed"));
        for t in self.trades.iter().filter(|t| !t.open && ist(t.exit_ts).date() == today) {
            c = c.line(format!("{} {} · {}", tg::dot(t.net), tg::esc(&format!("{} {}", label(&t.ix), trade_words(&t.name, &t.legs))), tg::b(&tg::rs_signed(t.net))));
        }
        for t in self.trades.iter().filter(|t| t.open) {
            c = c.text(&format!("Open: {} {}, {}", label(&t.ix), trade_words(&t.name, &t.legs), tg::rs_signed(t.pnl)));
        }
        let (n, won, _) = self.record();
        c = c.text(&format!("Since the start: {} booked{}, {won} of {n} won", tg::rs_signed(all), if n_open > 0 { format!(" and {} open", tg::rs_signed(open)) } else { String::new() }));
        c.foot("Main algo · paper").html()
    }
}

/// Why the rules turn a signal down whatever the prices and the margin are; None when they do not.
fn refused(s: &Signal) -> Option<String> {
    let bar = match bar(&s.ix, &s.model) {
        Some(b) => b,
        None => return Some(format!("{} is off for {}", model_words(&s.model), label(&s.ix))),
    };
    if !(s.score > bar) {
        return Some(format!("Score too low, needs {bar:.2}"));
    }
    if s.model == "multiday" && s.days_left() > MAX_DAYS {
        return Some(format!("Expiry too far, {} days", s.days_left()));
    }
    let most = if s.model == "multiday" { MULTIDAY_RISK } else { BTST_RISK };
    if !(s.risk1 > 0.0 && s.risk1 <= most) {
        return Some(format!("Risk too high, {}", tg::rs(s.risk1)));
    }
    if !(s.margin1 > 0.0) || (s.model == "multiday" && !(s.target1 > 0.0)) {
        return Some("The signal has no margin or target".into());
    }
    None
}

fn leg_lines(t: &Trade, out: bool) -> String {
    let n = t.lots.max(1);
    t.legs
        .iter()
        .map(|l| {
            let units = l.q.abs();
            let at = if out { format!("{} → {}", tg::price(l.inn), tg::price(l.out)) } else { tg::price(l.inn) };
            format!("{} {units} × {} {} @ {at}", if l.q > 0 { "Buy" } else { "Sell" }, l.x, l.k)
        })
        .collect::<Vec<_>>()
        .join(" · ")
        + &format!(" ({n} lot{})", plural(n))
}

fn entry_note(t: &Trade, free: f64) -> Told {
    let mut c = tg::Card::new("📥", &format!("{} · {}", tg::b(&format!("{} {}", label(&t.ix), trade_words(&t.name, &t.legs))), model_words(&t.model))).text(&leg_lines(t, false));
    c = if t.model == "multiday" {
        c.text(&format!("Stop {} · target {}", tg::rs_signed(-t.risk), tg::rs_signed(t.target)))
    } else {
        c.text(&format!("Risk {}", tg::rs(t.risk)))
    };
    if !t.guards.is_empty() {
        c = c.text(&t.guard_words());
    }
    c = c.text(&format!("Margin {} · {} free", tg::rs(t.margin), tg::rs(free.max(0.0))));
    if t.recorded {
        c = c.text(&format!("Entered at the price recorded at {}", ist(t.entry_ts).format("%H:%M")));
    }
    (format!("main-open-{}", t.id), c.foot(&format!("Main algo · paper · {}", ist(t.entry_ts).format("%H:%M:%S"))).html())
}

fn exit_note(t: &Trade) -> Told {
    let mut c = tg::Card::new(tg::dot(t.net), &format!("{} · {} closed", tg::b(&tg::rs_signed(t.net)), tg::esc(&format!("{} {}", label(&t.ix), trade_words(&t.name, &t.legs)))))
        .text(reason_words(&t.reason))
        .text(&leg_lines(t, true));
    if t.jumped {
        c = c.text("The price jumped past the SL's limit, so it was closed at the price there was.");
    }
    (format!("main-close-{}", t.id), c.foot(&format!("Main algo · paper · {}", ist(t.exit_ts).format("%H:%M:%S"))).html())
}

fn trail_note(t: &Trade) -> Told {
    let c = tg::Card::new("🔒", &format!("{} · stop moved", tg::b(&format!("{} {}", label(&t.ix), trade_words(&t.name, &t.legs)))))
        .text(&if t.model == "multiday" { format!("Now {}. The stop follows it, at {} now.", tg::rs_signed(t.pnl), tg::rs_signed(t.floor())) } else { format!("Now {}. The stop has moved with it.", tg::rs_signed(t.pnl)) })
        .text(&t.guard_words());
    (format!("main-trail-{}", t.id), c.foot("Main algo · paper").html())
}

/// The orders a broker would get for this trade: buys first, each at a limit. Written down only; nothing sends them.
pub fn tickets(t: &Trade) -> Vec<Value> {
    let mut legs: Vec<&Leg> = t.legs.iter().collect();
    legs.sort_by_key(|l| l.q < 0);
    legs.iter()
        .map(|l| {
            let mut m = Map::new();
            m.insert("side".into(), json!(if l.q > 0 { "BUY" } else { "SELL" }));
            m.insert("contract".into(), json!(l.key()));
            m.insert("qty".into(), json!(l.q.abs()));
            m.insert("limit".into(), fin(l.inn));
            Value::Object(m)
        })
        .collect()
}
