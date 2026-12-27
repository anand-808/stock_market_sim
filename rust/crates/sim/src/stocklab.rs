//! The Stocks side's simulator: baskets of stock trades (shares, stock options, stock futures) with everything the
//! index simulator does with its own: a stop, a target and a trailing stop on the basket's P and L, exits and undo,
//! the archive, GTT entries and exits, what-if prices and payoff curves.
//!
//! The trades themselves are the simulator's trades on other instruments ([`OutrightPos`]), as they always were, so
//! every trade made before this module existed is in the book as it was. This module adds the baskets around them and
//! nothing here touches an index basket. The index simulator, in turn, leaves these trades alone (its Clear too).
//!
//! What-if never closes a trade by itself: stops, targets and GTTs always follow the real prices.

use std::collections::BTreeMap;

use chrono::NaiveDate;
use dcore::clock::{date_iso, dt_iso, localize, tau_years, timestamp, Dt};
use dcore::model::{finite, Kind};
use dcore::num::{np_linspace, py_round};
use dcore::pyjson::{fnum, onum};
use indexmap::IndexMap;
use quant::pricing::{black_76_greeks, black_76_value, intrinsic, solve_iv, Greeks};
use serde_json::{json, Map, Value};
use strat::strategies::{extremes, ExitRules, Leg, StrategyBuild};

use crate::simlab::{
    level_hit, outright_codes, trail_levels_since, ExitGtt, LabError, LabResult, OutrightPos, SimulationSession, EXIT_GTT_TRIGGERS, GTT_TRIGGERS,
};
use crate::util::py_str_v;

/// SPAN and exposure on a sold stock option, as shares of the contract's value (python/optionselling/stock_algo.py,
/// from Groww on 22 Dec 2026), and what a share sold short needs.
const SPAN: f64 = 0.155;
const EXPOSURE: f64 = 0.035;
const SHORT_SHARE: f64 = 0.20;
/// A spot trigger needs a price of the stock read within this many seconds.
const SPOT_FRESH_S: f64 = 600.0;
/// Trades with one title opened this close together are one basket (the picker opens a spread leg by leg).
const ONE_BASKET_S: f64 = 90.0;
/// How many triggered or cancelled GTTs are kept.
const GTT_KEEP: usize = 60;

/// What the index names of the option contracts start with: a contract on one of these is not a stock's.
const INDEX_WORDS: [&str; 10] = ["NIFTY", "BANKNIFTY", "FINNIFTY", "MIDCPNIFTY", "NIFTYNXT", "NIFTYNXT50", "SENSEX", "SENSEX50", "BANKEX", "INDIAVIX"];

fn text(v: &Value, k: &str) -> String {
    match v.get(k) {
        None | Some(Value::Null) => String::new(),
        Some(x) => py_str_v(x).trim().to_uppercase(),
    }
}

/// The stock (or index) an instrument belongs to: its underlying, else the first word of its symbol.
pub fn underlying_of(inst: &Value) -> String {
    let u = text(inst, "underlying");
    if !u.is_empty() {
        return u;
    }
    let s = [text(inst, "symbol"), text(inst, "name")].into_iter().find(|s| !s.is_empty()).unwrap_or_default();
    if inst.get("option_type").is_some_and(|v| !v.is_null()) || inst.get("expiry").is_some_and(|v| !v.is_null()) {
        // RELIANCE-Dec2026-2960-CE, RELIANCE 29 DEC 2960 CALL
        let word = s.split_whitespace().next().unwrap_or("").to_string();
        let b = word.as_bytes();
        let cut = word.char_indices().find(|(i, c)| *c == '-' && is_date(&b[i + 1..])).map(|(i, _)| i).unwrap_or(word.len());
        return word[..cut].to_string();
    }
    s
}

/// "29DEC", "DEC2026"...: the part of a contract's symbol after the stock's name.
fn is_date(rest: &[u8]) -> bool {
    rest.first().is_some_and(u8::is_ascii_digit) || (rest.len() >= 5 && rest[..3].iter().all(u8::is_ascii_alphabetic) && rest[3].is_ascii_digit())
}

/// Whether a trade belongs to the Stocks side: a share, or an option or future on a stock.
pub fn is_stock_trade(p: &OutrightPos) -> bool {
    is_stock(&p.instrument, &p.kind)
}

pub fn is_stock(inst: &Value, kind: &str) -> bool {
    if ["MCX", "NCDEX", "CDS", "BCD", "NCO", "BCO"].contains(&text(inst, "exchange").as_str()) {
        return false;
    }
    match kind {
        "stock" => true,
        "index" => false,
        _ => !INDEX_WORDS.contains(&underlying_of(inst).split_whitespace().next().unwrap_or("")),
    }
}

fn yes() -> bool {
    true
}
fn ok_status() -> String {
    "ok".into()
}
fn pending() -> String {
    "pending".into()
}

/// A basket's stop, target and trail. The stop and target of a one-leg basket are the trade's own prices
/// (`OutrightPos::sl_price`, `target_price`); those of a basket with more legs are kept here, in rupees.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StockBasket {
    #[serde(default)]
    pub sl_gd: Option<f64>,
    #[serde(default)]
    pub target_gd: Option<f64>,
    #[serde(default)]
    pub original_sl_gd: Option<f64>,
    #[serde(default)]
    pub peak_gd: f64,
    #[serde(default)]
    pub trail_peak: Option<f64>,
    #[serde(default)]
    pub trailing_sl: bool,
    #[serde(default)]
    pub sl_note: String,
    /// "ok" | "sl_hit" | "target_hit"
    #[serde(default = "ok_status")]
    pub level_status: String,
    #[serde(default = "yes")]
    pub armed: bool,
}

impl Default for StockBasket {
    fn default() -> Self {
        StockBasket {
            sl_gd: None,
            target_gd: None,
            original_sl_gd: None,
            peak_gd: 0.0,
            trail_peak: None,
            trailing_sl: false,
            sl_note: String::new(),
            level_status: ok_status(),
            armed: true,
        }
    }
}

/// The last price read of a stock its options are on.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StockSpot {
    pub price: f64,
    pub ts: Dt,
}

/// An order that opens a stock trade when the stock, or the contract, reaches a price.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StockGtt {
    pub gtt_id: String,
    pub title: String,
    pub trigger_type: String,
    pub trigger_value: f64,
    pub instrument: Value,
    pub side: String,
    pub qty: f64,
    /// rupees on the whole order, both positive
    #[serde(default)]
    pub sl_rs: Option<f64>,
    #[serde(default)]
    pub target_rs: Option<f64>,
    #[serde(default)]
    pub trailing_sl: bool,
    #[serde(default = "pending")]
    pub status: String,
    #[serde(default)]
    pub created_at: Option<Dt>,
    #[serde(default)]
    pub triggered_at: Option<Dt>,
    #[serde(default)]
    pub triggered_spot: Option<f64>,
    #[serde(default)]
    pub trade_id: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub advice: Value,
}

/// What the Stocks side's simulator keeps besides the trades.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct StockLab {
    /// the older trades have been put in baskets and the auto-exit switch taken over
    pub ready: bool,
    pub auto_exit: bool,
    pub whatif: bool,
    /// what-if: every stock moved by this many percent, its options' IV by this many points, days gone by
    pub move_pct: f64,
    pub iv_points: f64,
    pub days_forward: f64,
    pub baskets: IndexMap<String, StockBasket>,
    pub spots: IndexMap<String, StockSpot>,
    pub gtts: Vec<StockGtt>,
    pub exit_gtts: Vec<ExitGtt>,
    pub gtt_seq: i64,
    pub exit_gtt_seq: i64,
    /// the legs closed together, the last batch last
    pub undo: Vec<Vec<String>>,
    /// trades taken over from another index's engine, by where they came from
    pub moved_in: Vec<String>,
}

impl Default for StockLab {
    fn default() -> Self {
        StockLab {
            ready: false,
            auto_exit: true,
            whatif: false,
            move_pct: 0.0,
            iv_points: 0.0,
            days_forward: 0.0,
            baskets: IndexMap::new(),
            spots: IndexMap::new(),
            gtts: vec![],
            exit_gtts: vec![],
            gtt_seq: 0,
            exit_gtt_seq: 0,
            undo: vec![],
            moved_in: vec![],
        }
    }
}

impl StockLab {
    pub fn is_new(&self) -> bool {
        *self == StockLab::default()
    }
}

/// One leg of a stock order.
#[derive(Clone, Debug)]
pub struct StockLeg {
    pub instrument: Value,
    pub side: String,
    pub qty: f64,
    pub price: f64,
    pub source: String,
}

/// A contract as its price needs it.
#[derive(Clone, Copy, Debug)]
struct Contract {
    strike: f64,
    expiry: NaiveDate,
    kind: Kind,
}

fn contract(inst: &Value) -> Option<Contract> {
    let kind = match text(inst, "option_type").as_str() {
        "CE" => Kind::Upper,
        "PE" => Kind::Lower,
        _ => return None,
    };
    let strike = inst.get("strike").and_then(|v| v.as_f64().or_else(|| v.as_str()?.trim().parse().ok())).filter(|x| *x > 0.0)?;
    let expiry = dcore::clock::parse_date(inst.get("expiry")?.as_str()?.get(..10)?)?;
    Some(Contract { strike, expiry, kind })
}

/// The stock's price a simulated contract was drawn around (it is in the contract's code).
pub fn sim_spot(inst: &Value) -> Option<f64> {
    feeds::stock_chain::parse_sim_code(inst.get("ws_code")?.as_str()?).map(|x| x.4)
}

fn lot_of(inst: &Value) -> f64 {
    inst.get("lot_size").and_then(|v| v.as_f64()).filter(|x| *x > 0.0).unwrap_or(1.0)
}

/// What to call a leg: "2960 CE", "Shares", "Future".
fn leg_name(p: &OutrightPos) -> String {
    match contract(&p.instrument) {
        Some(c) => format!("{} {}", trim(c.strike), if c.kind == Kind::Upper { "CE" } else { "PE" }),
        None if p.kind == "future" => "Future".into(),
        None => "Shares".into(),
    }
}

fn trim(x: f64) -> String {
    if x.fract() == 0.0 { format!("{x:.0}") } else { format!("{x:.2}") }
}

/// The scenario a price is asked at: the stock's move in percent, IV points, days gone by.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Scenario {
    move_pct: f64,
    iv_points: f64,
    days: f64,
}

struct Mark {
    price: f64,
    greeks: Greeks,
    iv: Option<f64>,
    /// the stock's price in the scenario
    spot: Option<f64>,
}

/// What an order can make and lose and what it needs.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OrderRisk {
    /// None: no limit
    pub max_profit: Option<f64>,
    /// negative; None: no limit
    pub max_loss: Option<f64>,
    pub margin: f64,
}

/// One leg as the risk sums need it: (instrument, kind, +1 or -1, quantity, entry, the stock's price).
type RiskLeg<'a> = (&'a Value, &'a str, f64, f64, f64, Option<f64>);

pub fn order_risk(legs: &[RiskLeg]) -> OrderRisk {
    let mut out = OrderRisk { max_profit: Some(0.0), max_loss: Some(0.0), margin: 0.0 };
    let add = |a: &mut Option<f64>, b: Option<f64>| *a = a.zip(b).map(|(x, y)| x + y);
    // options of one expiry count together, so a spread's bought leg covers its sold one
    let mut by: BTreeMap<NaiveDate, Vec<(Contract, f64, f64, f64, Option<f64>)>> = BTreeMap::new();
    for &(inst, kind, sign, qty, entry, spot) in legs {
        if let Some(c) = contract(inst) {
            by.entry(c.expiry).or_default().push((c, sign, qty, entry, spot));
            continue;
        }
        let worth = entry * qty;
        if sign > 0.0 {
            add(&mut out.max_profit, None);
            add(&mut out.max_loss, Some(-worth));
        } else {
            add(&mut out.max_profit, Some(worth));
            add(&mut out.max_loss, None);
        }
        out.margin += if kind == "future" { (SPAN + EXPOSURE) * worth } else if sign > 0.0 { worth } else { SHORT_SHARE * worth };
    }
    for (expiry, l) in by {
        let whole = l.iter().all(|x| x.2.fract() == 0.0);
        let b = StrategyBuild {
            key: "stock".into(),
            title: "Stock".into(),
            legs: l.iter().map(|(c, sign, qty, entry, _)| Leg::new(c.kind, c.strike, expiry, *sign as i64, *qty as i64, *entry, f64::NAN)).collect(),
            multiple: 1,
            exit: ExitRules::new(0.5, 0.5, 30),
            defined_risk: false,
            spot_at_build: 0.0,
            futures_at_build: 0.0,
            built_at: None,
        };
        let (mp, ml) = extremes(&b).ok().filter(|_| whole).unwrap_or((f64::INFINITY, f64::NEG_INFINITY));
        add(&mut out.max_profit, finite(mp).then_some(mp));
        add(&mut out.max_loss, finite(ml).then_some(ml));
        let sold: f64 = l.iter().filter(|x| x.1 < 0.0).map(|(c, _, q, _, s)| q * s.unwrap_or(c.strike)).sum();
        out.margin += if sold == 0.0 {
            l.iter().map(|x| x.2 * x.3).sum::<f64>()
        } else if finite(ml) {
            (-ml).min(SPAN * sold) + EXPOSURE * sold
        } else {
            (SPAN + EXPOSURE) * sold
        };
    }
    out.max_profit = out.max_profit.map(|x| py_round(x, 2));
    out.max_loss = out.max_loss.map(|x| py_round(x, 2));
    out.margin = py_round(out.margin, 2);
    out
}

fn signed(p: &OutrightPos) -> f64 {
    if p.side == "sell" { -p.qty } else { p.qty }
}

fn rupees(x: f64) -> String {
    quant::util::fmt_f(x, 0, false, true)
}

impl SimulationSession {
    fn is_mine(p: &OutrightPos) -> bool {
        p.status != "moved" && is_stock_trade(p)
    }

    /// Puts the trades made before baskets existed into theirs, once each, and takes over the auto-exit switch as it
    /// was. Nothing else about a trade changes.
    pub fn stocks_ready(&mut self) {
        if !self.stocks.ready {
            self.stocks.ready = true;
            self.stocks.auto_exit = self.auto_exit_on_levels;
        }
        for i in 0..self.outrights.len() {
            if !self.outrights[i].basket.is_empty() || !is_stock_trade(&self.outrights[i]) {
                continue;
            }
            let p = &self.outrights[i];
            let picked = p.title.starts_with("Picker · ") || p.title.starts_with("Learned picker · ");
            let first = self.outrights[..i].iter().rev().find(|q| {
                picked && q.title == p.title && q.instrument != p.instrument && (timestamp(&p.opened_at) - timestamp(&q.opened_at)).abs() <= ONE_BASKET_S
            });
            self.outrights[i].basket = first.map(|q| q.basket.clone()).filter(|b| !b.is_empty()).unwrap_or_else(|| p.trade_id.clone());
        }
    }

    /// The stock baskets, oldest first: (basket id, its legs as places in `outrights`).
    pub fn stock_baskets(&self) -> Vec<(String, Vec<usize>)> {
        let mut out: IndexMap<String, Vec<usize>> = IndexMap::new();
        for (i, p) in self.outrights.iter().enumerate().filter(|(_, p)| Self::is_mine(p)) {
            let id = if p.basket.is_empty() { &p.trade_id } else { &p.basket };
            out.entry(id.clone()).or_default().push(i);
        }
        out.into_iter().collect()
    }

    fn stock_legs(&self, id: &str) -> LabResult<Vec<usize>> {
        self.stock_baskets().into_iter().find(|b| b.0 == id).map(|b| b.1).ok_or_else(|| LabError::Value(format!("There is no stock trade {id} in the simulator.")))
    }

    fn stock_open(&self, legs: &[usize]) -> bool {
        legs.iter().any(|&i| self.outrights[i].status == "open")
    }

    /// The day a basket's last leg closed (None while one is open).
    fn stock_closed_on(&self, legs: &[usize]) -> Option<NaiveDate> {
        if self.stock_open(legs) {
            return None;
        }
        legs.iter().filter_map(|&i| self.outrights[i].closed_at).max().map(|t| localize(t, &self.cfg).date_naive())
    }

    fn stock_archived(&self, legs: &[usize]) -> bool {
        let today = self.now().date_naive();
        matches!(self.stock_closed_on(legs), Some(d) if d < today)
    }

    /// The P and L of a basket at its real prices.
    fn stock_pnl(&self, legs: &[usize]) -> f64 {
        legs.iter().map(|&i| self.outrights[i].pnl()).sum()
    }

    // ---------------------------------------------------------------- prices

    /// The last price of a stock, from its own trades' quotes or read beside its options.
    pub fn set_stock_spot(&mut self, underlying: &str, price: f64) {
        if price.is_finite() && price > 0.0 {
            let ts = self.now();
            self.stocks.spots.insert(underlying.to_uppercase(), StockSpot { price, ts });
        }
    }

    fn spot_of(&self, p: &OutrightPos) -> Option<f64> {
        if p.kind == "stock" || p.kind == "future" {
            return Some(p.last);
        }
        self.spot_for(&p.instrument)
    }

    pub fn spot_for(&self, inst: &Value) -> Option<f64> {
        sim_spot(inst).or_else(|| self.stocks.spots.get(&underlying_of(inst)).map(|s| s.price))
    }

    /// The stock's price for a trigger: only one read lately.
    fn fresh_spot(&self, inst: &Value) -> Option<f64> {
        let now = timestamp(&self.now());
        sim_spot(inst).or_else(|| self.stocks.spots.get(&underlying_of(inst)).filter(|s| now - timestamp(&s.ts) <= SPOT_FRESH_S).map(|s| s.price))
    }

    /// The stocks whose own price the open option trades and waiting GTTs need.
    pub fn stock_underlyings(&self) -> Vec<String> {
        let mut out: Vec<String> = vec![];
        let open = self.outrights.iter().filter(|p| p.status == "open" && is_stock_trade(p)).map(|p| &p.instrument);
        let waiting = self.stocks.gtts.iter().filter(|g| g.status == "pending").map(|g| &g.instrument);
        for inst in open.chain(waiting) {
            if contract(inst).is_some() && sim_spot(inst).is_none() {
                let u = underlying_of(inst);
                if !u.is_empty() && !out.contains(&u) {
                    out.push(u);
                }
            }
        }
        out
    }

    fn scenario(&self) -> Scenario {
        let s = &self.stocks;
        if s.whatif { Scenario { move_pct: s.move_pct, iv_points: s.iv_points, days: s.days_forward } } else { Scenario::default() }
    }

    /// A leg's price and Greeks (one unit) in a scenario. With nothing moved it is exactly the last price.
    fn stock_mark(&self, p: &OutrightPos, sc: Scenario) -> Mark {
        let up = 1.0 + sc.move_pct / 100.0;
        let Some(c) = contract(&p.instrument) else {
            return Mark { price: p.last * up, greeks: Greeks::new(1.0, 0.0, 0.0, 0.0), iv: None, spot: Some(p.last * up) };
        };
        let Some(spot) = self.spot_of(p) else { return Mark { price: p.last, greeks: Greeks::default(), iv: None, spot: None } };
        let (r, at) = (self.cfg.carry_rate, p.last_ts.unwrap_or_else(|| self.now()));
        let tau = tau_years(&at, c.expiry, &self.cfg);
        let s = spot * up;
        let solved = if tau > 0.0 { solve_iv(p.last, spot * (r * tau).exp(), c.strike, tau, r, c.kind) } else { f64::NAN };
        let left = (tau - sc.days / self.cfg.year_days).max(0.0);
        if left <= 0.0 {
            return Mark { price: intrinsic(c.kind, s, c.strike), greeks: Greeks::default(), iv: finite(solved).then_some(solved), spot: Some(s) };
        }
        // a price below the option's bare worth has no IV: move it by what a usual IV says
        let iv0 = if finite(solved) && solved > 0.0 { solved } else { 0.30 };
        let iv = (iv0 + sc.iv_points / 100.0).max(self.cfg.iv_floor);
        let fwd = s * (r * left).exp();
        let greeks = black_76_greeks(fwd, c.strike, left, iv, r, c.kind, self.cfg.year_days);
        let price = if sc == Scenario::default() {
            p.last
        } else if finite(solved) {
            black_76_value(fwd, c.strike, left, iv, r, c.kind)
        } else {
            let base = black_76_value(spot * (r * tau).exp(), c.strike, tau, iv0, r, c.kind);
            (p.last + black_76_value(fwd, c.strike, left, iv, r, c.kind) - base).max(0.0)
        };
        Mark { price, greeks, iv: finite(solved).then_some(iv), spot: Some(s) }
    }

    /// Moves the what-if market: every stock by `move_pct` percent, IV by points, days gone by. Closes nothing.
    pub fn set_stock_market(&mut self, move_pct: Option<f64>, iv_points: Option<f64>, days: Option<f64>) -> LabResult<()> {
        if !self.stocks.whatif {
            return Err(LabError::Value("Pick What-if first: the simulator is following the live market.".into()));
        }
        let check = |v: Option<f64>, lo: f64, hi: f64, what: &str| match v {
            Some(x) if !(lo..=hi).contains(&x) => Err(LabError::Value(format!("{what} must be between {lo} and {hi}"))),
            v => Ok(v),
        };
        let (m, i, d) = (check(move_pct, -50.0, 50.0, "The move")?, check(iv_points, -50.0, 100.0, "The IV change")?, check(days, 0.0, 180.0, "Days forward")?);
        let s = &mut self.stocks;
        s.move_pct = m.unwrap_or(s.move_pct);
        s.iv_points = i.unwrap_or(s.iv_points);
        s.days_forward = d.unwrap_or(s.days_forward);
        Ok(())
    }

    pub fn reset_stock_market(&mut self) {
        let s = &mut self.stocks;
        (s.move_pct, s.iv_points, s.days_forward) = (0.0, 0.0, 0.0);
    }

    pub fn set_stock_whatif(&mut self, on: bool) {
        self.stocks.whatif = on;
        self.reset_stock_market();
    }

    // ---------------------------------------------------------------- opening

    /// Opens a basket of stock trades. The stop and the target are rupees on the whole basket (a loss negative).
    pub fn execute_stock(&mut self, title: &str, legs: &[StockLeg], sl_gd: Option<f64>, target_gd: Option<f64>, trailing: bool, advice: Value) -> LabResult<String> {
        self.stocks_ready();
        if legs.is_empty() {
            return Err(LabError::Value("The order is empty: add a leg first.".into()));
        }
        if let Some(l) = legs.iter().find(|l| !is_stock(&l.instrument, &crate::simlab::outright_kind(&l.instrument))) {
            return Err(LabError::Value(format!("{} is not a stock: trade it on the F&O side.", underlying_of(&l.instrument))));
        }
        let had = self.outrights.len();
        let seq = self.outright_seq;
        for l in legs {
            if let Err(e) = self.execute_outright(title, &l.instrument, &l.side, l.qty, l.price, &l.source, None, None, Some(advice.clone())) {
                self.outrights.truncate(had);
                self.outright_seq = seq;
                return Err(e);
            }
        }
        let id = self.outrights[had].trade_id.clone();
        for p in &mut self.outrights[had..] {
            p.basket = id.clone();
        }
        for i in had..self.outrights.len() {
            self.outrights[i].spot_at_entry = self.spot_of(&self.outrights[i]);
        }
        let places: Vec<usize> = (had..self.outrights.len()).collect();
        let (sl, tg) = (sl_gd.filter(|x| finite(*x)).map(|x| -x.abs()), target_gd.filter(|x| finite(*x) && *x != 0.0).map(f64::abs));
        self.write_level(&id, &places, true, sl.filter(|x| self.reachable(&places, *x)));
        self.write_level(&id, &places, false, tg.filter(|x| self.reachable(&places, *x)));
        let b = self.stocks.baskets.entry(id.clone()).or_default();
        b.trailing_sl = trailing;
        b.original_sl_gd = sl;
        b.sl_note = if sl.is_some() { "set when it opened".into() } else { String::new() };
        Ok(id)
    }

    /// Whether a one-leg basket's price can get to where it has made this many rupees.
    fn reachable(&self, legs: &[usize], gd: f64) -> bool {
        match legs {
            [i] => self.price_for(*i, gd) > 0.0,
            _ => true,
        }
    }

    fn price_for(&self, i: usize, gd: f64) -> f64 {
        let p = &self.outrights[i];
        p.entry + gd / signed(p)
    }

    /// The stop and the target of a basket in rupees.
    fn stock_levels(&self, id: &str, legs: &[usize]) -> (Option<f64>, Option<f64>) {
        if let [i] = legs {
            let p = &self.outrights[*i];
            let gd = |x: Option<f64>| x.map(|x| (x - p.entry) * signed(p));
            return (gd(p.sl_price), gd(p.target_price));
        }
        self.stocks.baskets.get(id).map(|b| (b.sl_gd, b.target_gd)).unwrap_or_default()
    }

    fn write_level(&mut self, id: &str, legs: &[usize], stop: bool, gd: Option<f64>) {
        if let [i] = legs {
            let x = gd.map(|g| self.price_for(*i, g));
            let p = &mut self.outrights[*i];
            if stop { p.sl_price = x } else { p.target_price = x }
            return;
        }
        let b = self.stocks.baskets.entry(id.to_string()).or_default();
        if stop { b.sl_gd = gd } else { b.target_gd = gd }
    }

    /// Sets a basket's stop and target (rupees on the basket; `Some(None)` takes one off) and its trailing stop.
    pub fn set_stock_levels(&mut self, id: &str, sl: Option<Option<f64>>, target: Option<Option<f64>>, trailing: Option<bool>) -> LabResult<()> {
        self.stocks_ready();
        let legs = self.stock_legs(id)?;
        if !self.stock_open(&legs) {
            return Err(LabError::Value(format!("{id} is closed.")));
        }
        for (v, what) in [(sl.flatten(), "stop"), (target.flatten(), "target")] {
            let Some(x) = v else { continue };
            if !x.is_finite() || (what == "target" && x <= 0.0) {
                return Err(LabError::Value(format!("The {what} must be a number{}.", if what == "target" { " above zero" } else { "" })));
            }
            if !self.reachable(&legs, x) {
                return Err(LabError::Value(format!("A {what} at {} rupees is past a price of zero, so it can't be reached.", rupees(x))));
            }
        }
        let (pnl, was) = (self.stock_pnl(&legs), self.stock_levels(id, &legs).0);
        if let Some(v) = sl {
            self.write_level(id, &legs, true, v);
        }
        if let Some(v) = target {
            self.write_level(id, &legs, false, v);
        }
        let b = self.stocks.baskets.entry(id.to_string()).or_default();
        if let Some(v) = sl {
            let moved = match (v, was) {
                (Some(a), Some(b)) => (a - b).abs() > 0.005,
                (a, b) => a.is_some() != b.is_some(),
            };
            if moved {
                b.trail_peak = Some(pnl);
                b.sl_note = if v.is_some() { "set by you".into() } else { String::new() };
            }
            b.original_sl_gd = match (b.original_sl_gd, v) {
                (Some(a), Some(x)) => Some(a.min(x)),
                (_, x) => x,
            };
        }
        if let Some(t) = trailing {
            b.trailing_sl = t;
        }
        b.armed = true;
        b.level_status = "ok".into();
        self.check_stocks();
        Ok(())
    }

    // ---------------------------------------------------------------- closing and undo

    /// Closes the open legs among `legs` together. `reason`: "manual", "stop", "target" or "gtt".
    fn close_stock_legs(&mut self, legs: &[usize], reason: &str) -> usize {
        let (now, sc) = (self.now(), self.scenario());
        let mut batch = vec![];
        for &i in legs {
            if self.outrights[i].status != "open" {
                continue;
            }
            // in What-if a trade you close goes at the price you see; stops and GTTs close at the real one
            let m = self.stock_mark(&self.outrights[i], if reason == "manual" { sc } else { Scenario::default() });
            let p = &mut self.outrights[i];
            p.status = "closed".into();
            p.exit_price = Some(if m.price == p.last { p.last } else { py_round(m.price, 2) });
            p.exit_spot = m.spot;
            p.closed_at = Some(now);
            p.exit_reason = reason.into();
            batch.push(p.trade_id.clone());
        }
        let n = batch.len();
        if n > 0 {
            self.stocks.undo.push(batch);
        }
        n
    }

    /// Closes trades on other instruments that reached their end while the desk had no prices, at their last price
    /// (`catch_up`).
    pub(crate) fn close_outrights_late(&mut self, on: &[usize], basket: &str, reason: &str) {
        let (stocks, others): (Vec<usize>, Vec<usize>) = on.iter().partition(|&&i| is_stock_trade(&self.outrights[i]));
        if self.close_stock_legs(&stocks, reason) > 0 {
            if reason != "gtt" {
                self.mark_hit(basket, reason);
            }
            self.tidy_stock_gtts();
        }
        let now = self.now();
        for i in others {
            let p = &mut self.outrights[i];
            (p.status, p.exit_price, p.closed_at, p.exit_reason) = ("closed".into(), Some(p.last), Some(now), reason.into());
        }
    }

    pub fn exit_stock(&mut self, id: &str, leg: Option<&str>) -> LabResult<usize> {
        self.stocks_ready();
        let mut legs = self.stock_legs(id)?;
        if let Some(l) = leg {
            legs.retain(|&i| self.outrights[i].trade_id == l);
        }
        let n = self.close_stock_legs(&legs, "manual");
        if n == 0 {
            return Err(LabError::Value(format!("{} is already closed.", leg.unwrap_or(id))));
        }
        self.tidy_stock_gtts();
        Ok(n)
    }

    pub fn exit_all_stocks(&mut self) -> usize {
        self.stocks_ready();
        let legs: Vec<usize> = self.stock_baskets().into_iter().flat_map(|b| b.1).collect();
        let n = self.close_stock_legs(&legs, "manual");
        self.tidy_stock_gtts();
        n
    }

    fn reopen_legs(&mut self, legs: &[usize]) -> usize {
        let mut ids: Vec<String> = vec![];
        let mut n = 0;
        for &i in legs {
            let p = &mut self.outrights[i];
            if p.status != "closed" {
                continue;
            }
            p.status = "open".into();
            p.exit_price = None;
            p.exit_spot = None;
            p.closed_at = None;
            p.exit_reason = String::new();
            n += 1;
            if !ids.contains(&p.basket) {
                ids.push(p.basket.clone());
            }
        }
        // a stop or target already crossed would close it again at once: it waits until you save the levels
        for id in ids {
            let Ok(legs) = self.stock_legs(&id) else { continue };
            let (pnl, (sl, tg)) = (self.stock_pnl(&legs), self.stock_levels(&id, &legs));
            let own = legs.iter().any(|&i| self.outrights[i].status == "open" && self.outrights[i].hit(self.outrights[i].last).is_some());
            let b = self.stocks.baskets.entry(id).or_default();
            if own || b.level_status != "ok" || level_hit(pnl, sl.unwrap_or(f64::NEG_INFINITY), tg.unwrap_or(0.0)).is_some() {
                b.armed = false;
                b.sl_note = "save the SL and target to turn it back on".into();
            }
            b.level_status = "ok".into();
        }
        n
    }

    pub fn reopen_stock(&mut self, id: &str, leg: Option<&str>) -> LabResult<usize> {
        self.stocks_ready();
        let mut legs = self.stock_legs(id)?;
        if self.stock_archived(&legs) {
            return Err(LabError::Value(format!("{id} is in the archive, so it stays closed.")));
        }
        if let Some(l) = leg {
            legs.retain(|&i| self.outrights[i].trade_id == l);
        }
        Ok(self.reopen_legs(&legs))
    }

    /// The closed legs of the current book (the archive stays closed).
    fn undoable(&self) -> Vec<usize> {
        self.stock_baskets().into_iter().filter(|b| !self.stock_archived(&b.1)).flat_map(|b| b.1).filter(|&i| self.outrights[i].status == "closed").collect()
    }

    pub fn undo_stock_exit(&mut self) -> usize {
        self.stocks_ready();
        let can = self.undoable();
        while let Some(batch) = self.stocks.undo.pop() {
            let legs: Vec<usize> = can.iter().copied().filter(|&i| batch.contains(&self.outrights[i].trade_id)).collect();
            if !legs.is_empty() {
                return self.reopen_legs(&legs);
            }
        }
        // closed before there was an undo list: the ones that closed last
        let Some(last) = can.iter().filter_map(|&i| self.outrights[i].closed_at).max() else { return 0 };
        let legs: Vec<usize> = can.into_iter().filter(|&i| self.outrights[i].closed_at.is_some_and(|t| (timestamp(&last) - timestamp(&t)).abs() <= 0.1)).collect();
        self.reopen_legs(&legs)
    }

    pub fn undo_all_stock_exits(&mut self) -> usize {
        self.stocks_ready();
        let legs = self.undoable();
        self.stocks.undo.clear();
        self.reopen_legs(&legs)
    }

    /// Takes stock baskets off the book: `keep(is it archived)` says which stay. Returns how many went.
    fn drop_stocks(&mut self, keep: impl Fn(&str, bool) -> bool) -> usize {
        let (mut gone, mut n): (Vec<String>, usize) = (vec![], 0);
        for (id, legs) in self.stock_baskets() {
            if !keep(&id, self.stock_archived(&legs)) {
                gone.extend(legs.iter().map(|&i| self.outrights[i].trade_id.clone()));
                self.stocks.baskets.shift_remove(&id);
                n += 1;
            }
        }
        self.outrights.retain(|p| !gone.contains(&p.trade_id));
        for b in &mut self.stocks.undo {
            b.retain(|id| !gone.contains(id));
        }
        self.stocks.undo.retain(|b| !b.is_empty());
        self.tidy_stock_gtts();
        n
    }

    pub fn remove_stock(&mut self, id: &str) -> LabResult<String> {
        self.stocks_ready();
        let legs = self.stock_legs(id)?;
        let title = self.outrights[legs[0]].title.clone();
        self.drop_stocks(|x, _| x != id);
        Ok(title)
    }

    /// Clears the current stock book: open baskets, those closed today, and the GTTs. The archive stays, and so does
    /// everything of the index simulator.
    pub fn clear_stocks(&mut self) -> usize {
        self.stocks_ready();
        let n = self.drop_stocks(|_, archived| archived);
        self.stocks.gtts.clear();
        self.stocks.exit_gtts.clear();
        self.stocks.undo.clear();
        n
    }

    pub fn clear_stock_archive(&mut self) -> usize {
        self.stocks_ready();
        self.drop_stocks(|_, archived| !archived)
    }

    /// A price typed for a trade with no live quote.
    pub fn set_stock_price(&mut self, id: &str, leg: &str, price: f64) -> LabResult<()> {
        self.stocks_ready();
        let legs = self.stock_legs(id)?;
        if !legs.iter().any(|&i| self.outrights[i].trade_id == leg) {
            return Err(LabError::Value(format!("There is no trade {leg} in {id}.")));
        }
        self.set_outright_price(leg, price)
    }

    // ---------------------------------------------------------------- stops, targets and GTTs

    /// A trade on live prices after the desk's orders ended: its price moves, its stop and target wait for the open.
    fn waits_for_open(&self, legs: &[usize]) -> bool {
        self.orders_ended && legs.iter().any(|&i| self.outrights[i].price_source == "live")
    }

    /// Everything that waits on a price, checked against the real prices: trailing stops, stops and targets, GTT exits
    /// and GTT entries. Run after every price that comes in.
    pub fn check_stocks(&mut self) {
        self.stocks_ready();
        let auto = self.stocks.auto_exit;
        for (id, legs) in self.stock_baskets() {
            if !self.stock_open(&legs) || self.waits_for_open(&legs) {
                continue;
            }
            let pnl = self.stock_pnl(&legs);
            if !finite(pnl) {
                continue;
            }
            let (sl, target) = self.stock_levels(&id, &legs);
            let mut b = self.stocks.baskets.get(&id).cloned().unwrap_or_default();
            if let (true, Some(sl), Some(target)) = (b.trailing_sl, sl, target) {
                let from = b.trail_peak.unwrap_or(b.peak_gd);
                let (peak, new, note) = trail_levels_since(pnl, from, sl, b.original_sl_gd.unwrap_or(sl), target, true, b.trail_peak.is_some());
                if b.trail_peak.is_some() {
                    b.trail_peak = Some(peak);
                }
                if let Some(note) = note {
                    b.sl_note = note.into();
                    self.write_level(&id, &legs, true, Some(new));
                    if legs.len() > 1 {
                        b.sl_gd = Some(new);
                    }
                }
            }
            b.peak_gd = b.peak_gd.max(pnl);
            let armed = b.armed;
            if b != StockBasket::default() {
                self.stocks.baskets.insert(id.clone(), b);
            }
            if !(auto && armed) {
                continue;
            }
            // a leg's own stop or target, then the basket's
            for &i in &legs {
                let p = &self.outrights[i];
                if p.status != "open" {
                    continue;
                }
                if let Some((why, _)) = p.hit(p.last) {
                    self.close_stock_legs(&[i], why);
                    if legs.len() == 1 {
                        self.mark_hit(&id, why);
                    }
                }
            }
            if legs.len() > 1 && self.stock_open(&legs) {
                let (sl, target) = self.stock_levels(&id, &legs);
                if let Some(hit) = level_hit(self.stock_pnl(&legs), sl.unwrap_or(f64::NEG_INFINITY), target.unwrap_or(0.0)) {
                    let why = if hit == "sl_hit" { "stop" } else { "target" };
                    self.close_stock_legs(&legs, why);
                    self.mark_hit(&id, why);
                }
            }
        }
        self.check_exit_gtts();
        self.check_entry_gtts();
    }

    fn mark_hit(&mut self, id: &str, why: &str) {
        let b = self.stocks.baskets.entry(id.to_string()).or_default();
        b.level_status = if why == "stop" { "sl_hit" } else { "target_hit" }.into();
    }

    /// Cancels the waiting GTT exits of trades that are closed or gone, and drops the oldest finished GTTs.
    fn tidy_stock_gtts(&mut self) {
        for i in 0..self.stocks.exit_gtts.len() {
            let g = &self.stocks.exit_gtts[i];
            if g.status != "pending" {
                continue;
            }
            let open = self.stock_legs(&g.trade_id).ok().map(|l| l.iter().any(|&i| self.outrights[i].status == "open" && g.leg_id.as_ref().is_none_or(|x| *x == self.outrights[i].trade_id)));
            if open != Some(true) {
                let g = &mut self.stocks.exit_gtts[i];
                g.status = "cancelled".into();
                g.note = if open.is_none() { "trade removed" } else { "already closed another way" }.into();
            }
        }
        let done = self.stocks.exit_gtts.iter().filter(|g| g.status != "pending").count();
        let mut over = done.saturating_sub(GTT_KEEP);
        self.stocks.exit_gtts.retain(|g| g.status == "pending" || over == 0 || { over -= 1; false });
    }

    pub fn place_stock_exit_gtt(&mut self, id: &str, leg: Option<&str>, triggers: &[(String, f64)]) -> LabResult<()> {
        self.stocks_ready();
        let legs = self.stock_legs(id)?;
        let on: Vec<usize> = legs.iter().copied().filter(|&i| self.outrights[i].status == "open" && leg.is_none_or(|l| l == self.outrights[i].trade_id)).collect();
        if on.is_empty() {
            return Err(LabError::Value("This trade is closed: a GTT exit needs an open trade.".into()));
        }
        if triggers.is_empty() || triggers.len() > 2 {
            return Err(LabError::Value("Give one trigger, or two (a stop and a target).".into()));
        }
        for (t, v) in triggers {
            if !EXIT_GTT_TRIGGERS.contains(&t.as_str()) {
                return Err(LabError::Value(format!("trigger_type must be one of {}", EXIT_GTT_TRIGGERS.join(", "))));
            }
            if !v.is_finite() || (!t.starts_with("pnl") && *v <= 0.0) {
                return Err(LabError::Value("A trigger price must be a number above zero.".into()));
            }
        }
        let now = self.now();
        let s = &mut self.stocks;
        let oco = (triggers.len() == 2).then(|| format!("O{:04}", s.exit_gtt_seq + 1));
        for (t, v) in triggers {
            s.exit_gtt_seq += 1;
            s.exit_gtts.push(ExitGtt {
                gtt_id: format!("E{:04}", s.exit_gtt_seq),
                trade_id: id.to_string(),
                leg_id: leg.map(str::to_string),
                trigger_type: t.clone(),
                trigger_value: *v,
                status: pending(),
                oco: oco.clone(),
                created_at: Some(now),
                triggered_at: None,
                triggered_spot: None,
                note: String::new(),
            });
        }
        self.check_stocks();
        Ok(())
    }

    pub fn cancel_stock_exit_gtt(&mut self, gtt_id: &str) -> LabResult<()> {
        let g = self.stocks.exit_gtts.iter_mut().find(|g| g.gtt_id == gtt_id).ok_or_else(|| LabError::Value(format!("There is no GTT {gtt_id}.")))?;
        if g.status == "pending" {
            g.status = "cancelled".into();
            g.note = "cancelled by you".into();
        }
        Ok(())
    }

    fn check_exit_gtts(&mut self) {
        self.tidy_stock_gtts();
        for i in 0..self.stocks.exit_gtts.len() {
            let g = self.stocks.exit_gtts[i].clone();
            if g.status != "pending" {
                continue;
            }
            let Ok(legs) = self.stock_legs(&g.trade_id) else { continue };
            let on: Vec<usize> = legs.iter().copied().filter(|&k| self.outrights[k].status == "open" && g.leg_id.as_ref().is_none_or(|x| *x == self.outrights[k].trade_id)).collect();
            let Some(&first) = on.first().filter(|_| !self.waits_for_open(&legs)) else { continue };
            let p = &self.outrights[first];
            let spot = if p.kind == "option" { self.fresh_spot(&p.instrument) } else { Some(p.last) };
            let value = match g.trigger_type.split('_').next() {
                Some("spot") => spot,
                Some("ltp") => Some(p.last),
                _ => Some(if g.leg_id.is_some() { p.pnl() } else { self.stock_pnl(&legs) }),
            };
            let Some(value) = value else { continue };
            let above = g.trigger_type.ends_with("_above");
            if !(if above { value >= g.trigger_value } else { value <= g.trigger_value }) {
                continue;
            }
            self.close_stock_legs(&on, "gtt");
            let what = match g.trigger_type.split('_').next() {
                Some("spot") => "the stock",
                Some("ltp") => "the price",
                _ => "the P and L",
            };
            let now = self.now();
            for (j, x) in self.stocks.exit_gtts.iter_mut().enumerate() {
                if j == i {
                    x.status = "triggered".into();
                    x.triggered_at = Some(now);
                    x.triggered_spot = spot;
                    x.note = format!("closed with {what} at or {} {:.2}", if above { "above" } else { "below" }, g.trigger_value);
                } else if x.status == "pending" && g.oco.is_some() && x.oco == g.oco {
                    x.status = "cancelled".into();
                    x.note = format!("the other side {} fired", g.gtt_id);
                }
            }
        }
        self.tidy_stock_gtts();
    }

    pub fn place_stock_gtt(&mut self, mut g: StockGtt) -> LabResult<String> {
        self.stocks_ready();
        if !GTT_TRIGGERS.contains(&g.trigger_type.as_str()) {
            return Err(LabError::Value(format!("trigger_type must be one of {}", GTT_TRIGGERS.join(", "))));
        }
        if !(g.trigger_value.is_finite() && g.trigger_value > 0.0) {
            return Err(LabError::Value("The trigger price must be above zero.".into()));
        }
        if !g.instrument.is_object() || !is_stock(&g.instrument, &crate::simlab::outright_kind(&g.instrument)) {
            return Err(LabError::Value("A GTT here needs a stock, or an option on one.".into()));
        }
        if !(g.qty.is_finite() && g.qty > 0.0) {
            return Err(LabError::Value("The quantity must be above zero.".into()));
        }
        self.stocks.gtt_seq += 1;
        g.gtt_id = format!("G{:04}", self.stocks.gtt_seq);
        g.status = pending();
        g.created_at = Some(self.now());
        let id = g.gtt_id.clone();
        self.stocks.gtts.push(g);
        Ok(id)
    }

    /// Cancels a waiting GTT entry, or sets a cancelled one waiting again.
    pub fn switch_stock_gtt(&mut self, gtt_id: &str, on: bool) -> LabResult<()> {
        let g = self.stocks.gtts.iter_mut().find(|g| g.gtt_id == gtt_id).ok_or_else(|| LabError::Value(format!("There is no GTT {gtt_id}.")))?;
        match (g.status.as_str(), on) {
            ("pending", false) => g.status = "cancelled".into(),
            ("cancelled", true) => {
                g.status = pending();
                g.note = None;
            }
            _ => {}
        }
        Ok(())
    }

    /// The instruments the waiting GTT entries need a price of.
    pub fn stock_gtt_instruments(&self) -> Vec<Value> {
        self.stocks.gtts.iter().filter(|g| g.status == "pending").map(|g| g.instrument.clone()).collect()
    }

    /// A price for the instruments of waiting GTTs, which have no trade to keep it.
    pub fn mark_stock_gtt(&mut self, code: &str, price: f64) {
        let now = self.now();
        for g in self.stocks.gtts.iter().filter(|g| g.status == "pending" && outright_codes(&g.instrument).iter().any(|c| c == code)) {
            self.gtt_prices.insert(g.gtt_id.clone(), (price, now));
        }
    }

    fn check_entry_gtts(&mut self) {
        for i in 0..self.stocks.gtts.len() {
            let g = self.stocks.gtts[i].clone();
            if g.status != "pending" {
                continue;
            }
            if self.orders_ended && sim_spot(&g.instrument).is_none() {
                continue;
            }
            // it opens at the contract's price now, so it waits for one whatever it watches
            let now = self.now();
            let Some(px) = self.gtt_prices.get(&g.gtt_id).filter(|x| timestamp(&now) - timestamp(&x.1) <= SPOT_FRESH_S).map(|x| x.0) else { continue };
            let share = contract(&g.instrument).is_none();
            let value = if share || g.trigger_type.starts_with("ltp") { Some(px) } else { self.fresh_spot(&g.instrument) };
            let Some(value) = value else { continue };
            if !(if g.trigger_type.ends_with("_above") { value >= g.trigger_value } else { value <= g.trigger_value }) {
                continue;
            }
            let source = if sim_spot(&g.instrument).is_some() { "sim" } else { "live" };
            let leg = StockLeg { instrument: g.instrument.clone(), side: g.side.clone(), qty: g.qty, price: px, source: source.into() };
            let opened = self.execute_stock(&g.title, &[leg], g.sl_rs.map(|x| -x.abs()), g.target_rs, g.trailing_sl, g.advice.clone());
            self.gtt_prices.remove(&g.gtt_id);
            let spot = if share { Some(px) } else { self.spot_for(&g.instrument) };
            let x = &mut self.stocks.gtts[i];
            x.triggered_at = Some(now);
            x.triggered_spot = spot;
            match opened {
                Ok(id) => {
                    x.status = "triggered".into();
                    x.trade_id = Some(id);
                }
                Err(e) => {
                    x.status = "cancelled".into();
                    x.note = Some(e.to_string());
                }
            }
        }
        let done = self.stocks.gtts.iter().filter(|g| g.status != "pending").count();
        let mut over = done.saturating_sub(GTT_KEEP);
        self.stocks.gtts.retain(|g| g.status == "pending" || over == 0 || { over -= 1; false });
    }

    // ---------------------------------------------------------------- one book for every index's desk

    /// This desk's stock trades for the main desk to take over (each as it is saved), when this one runs another index.
    pub fn stock_handover(&mut self) -> Vec<Value> {
        self.stocks_ready();
        self.outrights.iter().filter(|p| Self::is_mine(p)).filter_map(|p| serde_json::to_value(p).ok()).collect()
    }

    /// The main desk has these: they stay here as they were, out of the book.
    pub fn stock_handed_over(&mut self, ids: &[String]) -> usize {
        let mut n = 0;
        for p in self.outrights.iter_mut().filter(|p| Self::is_mine(p) && ids.contains(&p.trade_id)) {
            p.status = "moved".into();
            n += 1;
        }
        n
    }

    /// The trader's own note on a trade, kept with what the order gateway said, for the journal.
    pub fn set_stock_note(&mut self, id: &str, note: &str) -> LabResult<()> {
        let i = self.stock_legs(id)?[0];
        let a = &mut self.outrights[i].advice;
        if !a.is_object() {
            *a = json!({});
        }
        a["note"] = json!(note);
        Ok(())
    }

    /// A closed trade as the journal lists it: its P and L, when its last leg closed and what each leg did.
    pub fn closed_stock_trades(&self) -> Vec<Value> {
        let rows = self.stock_baskets().into_iter().filter(|(_, legs)| !self.stock_open(legs));
        rows.map(|(id, legs)| {
            let first = &self.outrights[legs[0]];
            let at = |t: Dt| localize(t, &self.cfg).format("%Y-%m-%d %H:%M").to_string();
            let last = legs.iter().map(|&i| &self.outrights[i]).max_by_key(|p| p.closed_at);
            let note = self.stocks.baskets.get(&id).map(|b| b.sl_note.clone()).unwrap_or_default();
            let hit = self.stocks.baskets.get(&id).is_some_and(|b| b.level_status != "ok");
            let why = last.map(|p| p.exit_reason.clone()).unwrap_or_default();
            json!({
                "id": id, "title": first.title, "net": fnum(py_round(self.stock_pnl(&legs), 2)), "opened": at(first.opened_at),
                "closed": last.and_then(|p| p.closed_at).map(at), "exit_why": if hit && !note.is_empty() { note } else { why }, "advice": first.advice,
                "sl_gd": onum(self.stock_levels(&id, &legs).0), "target_gd": onum(self.stock_levels(&id, &legs).1),
                "legs": legs.iter().map(|&i| {
                    let p = &self.outrights[i];
                    format!("{} {} {} @ {:.2} → {}", if p.side == "sell" { "SELL" } else { "BUY" }, fnum(p.qty), leg_name(p), p.entry, p.exit_price.map(|x| format!("{x:.2}")).unwrap_or_else(|| "—".into()))
                }).collect::<Vec<_>>(),
            })
        }).collect()
    }

    /// Takes over the stock trades of another index's desk, each once. Everything about a trade stays as it was but its
    /// number, which is this book's next one. Returns the ids there that are in this book now.
    pub fn take_over_stocks(&mut self, from: &str, trades: &[Value]) -> Vec<String> {
        self.stocks_ready();
        let (mut taken, mut names): (Vec<String>, BTreeMap<String, String>) = (vec![], BTreeMap::new());
        for t in trades {
            let mut p: OutrightPos = match serde_json::from_value(t.clone()) {
                Ok(p) => p,
                Err(e) => {
                    log::error!("a stock trade of the {from} desk could not be read: {e}");
                    continue;
                }
            };
            let origin = format!("{from}:{}:{}", p.trade_id, dt_iso(&p.opened_at));
            taken.push(p.trade_id.clone());
            if self.stocks.moved_in.contains(&origin) {
                continue;
            }
            self.stocks.moved_in.push(origin);
            self.outright_seq += 1;
            let id = format!("X{}", self.outright_seq);
            names.insert(p.trade_id.clone(), id.clone());
            p.basket = names.get(&p.basket).cloned().unwrap_or_else(|| id.clone());
            p.trade_id = id;
            self.outrights.push(p);
        }
        taken
    }

    // ---------------------------------------------------------------- the page's view

    /// The Stocks simulator for the page, in the same shape as the index simulator's `state`.
    pub fn stock_state(&self) -> Value {
        let (sc, now) = (self.scenario(), self.now());
        let today = now.date_naive();
        let s = &self.stocks;
        let (mut rows, mut curves) = (vec![], Map::new());
        let mut days: BTreeMap<NaiveDate, (f64, i64)> = BTreeMap::new();
        let (mut open_gd, mut real_gd, mut arch_gd, mut arch_n, mut open_n, mut closed_n) = (0.0, 0.0, 0.0, 0i64, 0i64, 0i64);
        let (mut delta_rs, mut gamma, mut theta, mut vega, mut margin, mut max_days) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.5f64);
        let mut no_spot: Vec<String> = vec![];
        let reach = 15.0f64.max(sc.move_pct.abs() * 1.1);
        let xs = np_linspace(-reach, reach, 81);
        let (mut all_now, mut all_exp) = (vec![0.0; xs.len()], vec![0.0; xs.len()]);

        for (id, legs) in self.stock_baskets() {
            let b = s.baskets.get(&id).cloned().unwrap_or_default();
            let closed_on = self.stock_closed_on(&legs);
            let archived = matches!(closed_on, Some(d) if d < today);
            let open = self.stock_open(&legs);
            let (mut o, mut r, mut g) = (0.0, 0.0, [0.0; 4]);
            let mut views = vec![];
            for &i in &legs {
                let p = &self.outrights[i];
                let q = signed(p);
                let m = self.stock_mark(p, sc);
                let is_open = p.status == "open";
                let pnl = if is_open { (m.price - p.entry) * q } else { p.pnl() };
                if is_open {
                    o += pnl;
                    for (a, x) in g.iter_mut().zip([m.greeks.delta, m.greeks.gamma, m.greeks.theta, m.greeks.vega]) {
                        *a += x * q;
                    }
                    delta_rs += m.greeks.delta * q * m.spot.unwrap_or(0.0) / 100.0;
                    if let Some(c) = contract(&p.instrument) {
                        max_days = max_days.max(tau_years(&now, c.expiry, &self.cfg) * self.cfg.year_days);
                        if m.spot.is_none() && !no_spot.contains(&underlying_of(&p.instrument)) {
                            no_spot.push(underlying_of(&p.instrument));
                        }
                    }
                } else {
                    r += pnl;
                }
                let (c, lot) = (contract(&p.instrument), lot_of(&p.instrument));
                views.push(json!({
                    "leg_id": p.trade_id, "action": if q > 0.0 { "BUY" } else { "SELL" }, "side": if q > 0.0 { "direct" } else { "inverse" },
                    "name": leg_name(p), "kind": p.kind, "underlying": underlying_of(&p.instrument),
                    "option_type": c.map(|c| if c.kind == Kind::Upper { "CE" } else { "PE" }), "strike": c.map(|c| fnum(c.strike)),
                    "expiry": p.instrument.get("expiry").and_then(Value::as_str).and_then(|e| e.get(..10)),
                    "units": if p.kind == "stock" { Value::Null } else { fnum(p.qty / lot) }, "qty": fnum(p.qty), "entry": fnum(p.entry), "mark": fnum(m.price), "iv": onum(m.iv),
                    "pnl": fnum(py_round(pnl, 2)), "status": if is_open { "open" } else { "exited" }, "exit_price": onum(p.exit_price), "exit_spot": onum(p.exit_spot),
                    "exit_ts": p.closed_at.as_ref().map(dt_iso), "exit_reason": p.exit_reason, "price_source": p.price_source, "last_ts": p.last_ts.as_ref().map(dt_iso),
                    "sl_price": onum(p.sl_price), "target_price": onum(p.target_price), "instrument": p.instrument,
                }));
            }
            let first = &self.outrights[legs[0]];
            let risk = order_risk(&legs.iter().map(|&i| {
                let p = &self.outrights[i];
                (&p.instrument, p.kind.as_str(), signed(p).signum(), p.qty, p.entry, self.spot_of(p))
            }).collect::<Vec<_>>());
            if archived {
                let e = days.entry(closed_on.unwrap_or(today)).or_insert((0.0, 0));
                e.0 += r;
                e.1 += 1;
                arch_gd += r;
                arch_n += 1;
            } else {
                open_gd += o;
                real_gd += r;
                if open { open_n += 1 } else { closed_n += 1 }
            }
            if open {
                margin += risk.margin;
                gamma += g[1];
                theta += g[2];
                vega += g[3];
                let one = legs.iter().all(|&i| underlying_of(&self.outrights[i].instrument) == underlying_of(&first.instrument));
                let spot = legs.iter().find_map(|&i| self.spot_of(&self.outrights[i]));
                let (n, e) = self.stock_curve(&legs, &xs, sc, r);
                for k in 0..xs.len() {
                    all_now[k] += n[k];
                    all_exp[k] += e[k];
                }
                if let (true, Some(spot)) = (one, spot) {
                    let f = |v: &[f64]| v.iter().map(|x| fnum(py_round(*x, 2))).collect::<Vec<_>>();
                    curves.insert(id.clone(), json!({"prices": xs.iter().map(|x| fnum(spot * (1.0 + x / 100.0))).collect::<Vec<_>>(), "now": f(&n), "at_expiry": f(&e),
                        "at": fnum(spot * (1.0 + sc.move_pct / 100.0)), "spot": fnum(spot), "underlying": underlying_of(&first.instrument)}));
                }
            } else if !archived {
                for k in 0..xs.len() {
                    all_now[k] += r;
                    all_exp[k] += r;
                }
            }
            let (sl, tg) = self.stock_levels(&id, &legs);
            let round = |x: Option<f64>| onum(x.map(|x| py_round(x, 2)));
            let title = first.title.clone();
            rows.push(json!({
                "trade_id": id, "title": title, "source_mode": first.price_source, "opened_at": dt_iso(&first.opened_at), "underlying": underlying_of(&first.instrument),
                "spot_at_entry": onum(first.spot_at_entry.or((first.kind == "stock").then_some(first.entry))), "spot": onum(legs.iter().find_map(|&i| self.spot_of(&self.outrights[i]))),
                "multiple": 1, "status": if open { "open" } else { "exited" },
                "open_pnl": fnum(py_round(o, 2)), "realized_pnl": fnum(py_round(r, 2)), "total_pnl": fnum(py_round(o + r, 2)),
                "sl_gd": round(sl), "original_sl_gd": round(b.original_sl_gd), "target_gd": round(tg), "peak_gd": fnum(py_round(b.peak_gd, 2)),
                "trailing_sl": b.trailing_sl, "sl_note": b.sl_note, "level_status": b.level_status, "auto_exit_armed": b.armed,
                "max_profit": onum(risk.max_profit), "max_loss": onum(risk.max_loss), "margin_required": fnum(risk.margin),
                "net_greeks": {"delta": fnum(g[0]), "gamma": fnum(g[1]), "theta": fnum(g[2]), "vega": fnum(g[3])},
                "legs": views, "archived": archived, "archived_on": closed_on.map(date_iso), "advice": first.advice,
            }));
        }
        let has_exited = !self.undoable().is_empty();
        let list = |v: &[f64]| v.iter().map(|x| fnum(py_round(*x, 2))).collect::<Vec<_>>();
        let newest = self.outrights.iter().filter(|p| p.status == "open" && is_stock_trade(p) && p.price_source == "live").filter_map(|p| p.last_ts).max();
        json!({
            "book": "stocks", "now": dt_iso(&now), "live_mode": !s.whatif, "auto_exit_on_levels": s.auto_exit, "last_live_ts": newest.map(|t| dt_iso(&t)),
            "move_pct": fnum(sc.move_pct), "iv_points": fnum(sc.iv_points), "days_forward": fnum(sc.days), "max_days_forward": fnum(py_round(max_days, 2)),
            "open_pnl": fnum(py_round(open_gd, 2)), "realized_pnl": fnum(py_round(real_gd, 2)), "total_pnl": fnum(py_round(open_gd + real_gd, 2)),
            "margin_required": fnum(py_round(margin, 2)),
            "net_greeks": {"one_percent": fnum(py_round(delta_rs, 2)), "gamma": fnum(gamma), "theta": fnum(theta), "vega": fnum(vega)},
            "positions": rows, "gtts": s.gtts.iter().map(gtt_view).collect::<Vec<_>>(), "exit_gtts": s.exit_gtts.iter().map(|g| self.stock_exit_gtt_view(g)).collect::<Vec<_>>(),
            "can_undo": has_exited, "has_open": open_n > 0, "has_exited": has_exited, "no_spot": no_spot,
            "curve": {"prices": xs.iter().map(|x| fnum(*x)).collect::<Vec<_>>(), "now": list(&all_now), "at_expiry": list(&all_exp)}, "position_curves": curves,
            "archive": {"today": date_iso(today), "count": arch_n, "open_count": open_n, "closed_today_count": closed_n, "active_count": open_n + closed_n,
                "realized_pnl": fnum(py_round(arch_gd, 2)), "active_open_pnl": fnum(py_round(open_gd, 2)), "active_realized_pnl": fnum(py_round(real_gd, 2)),
                "active_total_pnl": fnum(py_round(open_gd + real_gd, 2)),
                "days": days.iter().rev().map(|(d, (pnl, n))| json!({"date": date_iso(*d), "pnl": fnum(py_round(*pnl, 2)), "count": n})).collect::<Vec<_>>()},
            "outrights": self.outrights_view(),
        })
    }

    /// A basket's result across the stock's moves, now (with the what-if's IV and days) and at its options' expiry. An
    /// option whose stock has no price yet counts at its P and L now.
    fn stock_curve(&self, legs: &[usize], xs: &[f64], sc: Scenario, realized: f64) -> (Vec<f64>, Vec<f64>) {
        let (mut n, mut e) = (vec![realized; xs.len()], vec![realized; xs.len()]);
        for p in legs.iter().map(|&i| &self.outrights[i]).filter(|p| p.status == "open") {
            let (q, spot, c) = (signed(p), self.spot_of(p), contract(&p.instrument));
            for (k, x) in xs.iter().enumerate() {
                let m = self.stock_mark(p, Scenario { move_pct: *x, ..sc });
                n[k] += (m.price - p.entry) * q;
                let last = match (c, spot) {
                    (Some(c), Some(s)) => intrinsic(c.kind, s * (1.0 + x / 100.0), c.strike),
                    _ => m.price,
                };
                e[k] += (last - p.entry) * q;
            }
        }
        (n, e)
    }

    fn stock_exit_gtt_view(&self, g: &ExitGtt) -> Value {
        let legs = self.stock_legs(&g.trade_id).unwrap_or_default();
        let leg = g.leg_id.as_ref().and_then(|l| legs.iter().map(|&i| &self.outrights[i]).find(|p| p.trade_id == *l));
        json!({
            "gtt_id": g.gtt_id, "trade_id": g.trade_id, "title": legs.first().map(|&i| self.outrights[i].title.clone()).unwrap_or_default(), "leg_id": g.leg_id,
            "applies_to": leg.map(|p| format!("{} {}", if p.side == "sell" { "SELL" } else { "BUY" }, leg_name(p))).unwrap_or_else(|| "whole trade".into()),
            "trigger_type": g.trigger_type, "trigger_value": fnum(g.trigger_value), "status": g.status, "oco": g.oco,
            "created_at": g.created_at.as_ref().map(dt_iso), "triggered_at": g.triggered_at.as_ref().map(dt_iso), "triggered_spot": onum(g.triggered_spot), "note": g.note,
        })
    }

    /// What an order on stocks can make and lose, what it needs, and each leg's IV, before it is placed.
    pub fn preview_stock(&self, legs: &[StockLeg]) -> Vec<(OutrightPos, Option<f64>, Option<f64>)> {
        let now = self.now();
        legs.iter()
            .map(|l| {
                let kind = crate::simlab::outright_kind(&l.instrument);
                let p = OutrightPos::quick(&l.instrument, &kind, &l.side, l.qty, l.price, now);
                let m = self.stock_mark(&p, Scenario::default());
                (p, m.iv, m.spot)
            })
            .collect()
    }
}

fn gtt_view(g: &StockGtt) -> Value {
    let (c, lot) = (contract(&g.instrument), lot_of(&g.instrument));
    let what = match c {
        Some(c) => format!("{} {} {}", underlying_of(&g.instrument), trim(c.strike), if c.kind == Kind::Upper { "CE" } else { "PE" }),
        None => underlying_of(&g.instrument),
    };
    let many = if c.is_some() && lot > 1.0 { format!("{} lot{}", trim(g.qty / lot), if g.qty == lot { "" } else { "s" }) } else { trim(g.qty) };
    json!({
        "gtt_id": g.gtt_id, "title": g.title, "order_text": format!("{} {many} {what}", if g.side == "sell" { "SELL" } else { "BUY" }), "trigger_type": g.trigger_type, "trigger_value": fnum(g.trigger_value),
        "legs": [], "sl_gd": onum(g.sl_rs.map(|x| -x.abs())), "target_gd": onum(g.target_rs), "trailing_sl": g.trailing_sl, "status": g.status,
        "created_at": g.created_at.as_ref().map(dt_iso), "triggered_at": g.triggered_at.as_ref().map(dt_iso), "triggered_spot": onum(g.triggered_spot),
        "trade_id": g.trade_id, "note": g.note,
    })
}
