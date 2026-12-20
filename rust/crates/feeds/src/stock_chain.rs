//! Option chains of F&O stocks (not the desk's own index): the list of stocks with options from the broker's
//! instrument master, the page's view of one stock's chain, and a simulated chain priced by Black-Scholes for
//! when no broker is connected (or the page asks for simulated prices).
//!
//! Simulated contracts carry everything their price needs in their code, `SIMSTK:<symbol>:<expiry>:<strike>:
//! <CE|PE>:<spot>:<iv>`, so a simulator trade on one can be repriced later without any stored state: the spot
//! and volatility stay as they were when the chain was drawn, and only time to expiry moves the price.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use chrono::{Datelike, Duration, NaiveDate, Weekday};
use dcore::clock::{date_iso, dt_iso, tau_years, Dt};
use dcore::model::{finite, strike_key, ChainRow, Kind};
use dcore::Settings;
use serde_json::{json, Map, Value};

use crate::feeds::{ChainExtra, Instrument, MasterInstrument};

/// (expiry, strike key, kind) -> contract.
pub type ContractMap = HashMap<(NaiveDate, i64, Kind), Arc<Instrument>>;

/// One stock with running options on NSE.
#[derive(Clone, Debug)]
pub struct FnoStock {
    /// the stock's NSE symbol (BAJAJ-AUTO)
    pub symbol: String,
    /// the master's underlying key of its contracts (the symbol up to its first '-' or digit: BAJAJ)
    pub key: String,
    /// the stock's own NSE equity row (its quote is the chain's spot)
    pub equity: Arc<Instrument>,
    pub expiries: BTreeSet<NaiveDate>,
    /// units in one lot of the nearest expiry, where the master gives it
    pub lot_size: Option<f64>,
}

impl FnoStock {
    pub fn to_json(&self) -> Value {
        json!({
            "symbol": self.symbol,
            "name": &*self.equity.name(),
            "instrument": Value::Object(self.equity.to_json()),
            "lot_size": self.lot_size,
            "expiries": self.expiries.iter().map(|e| date_iso(*e)).collect::<Vec<_>>(),
        })
    }
}

/// How well an equity row stands for the stock: its exact symbol first, then SYMBOL-EQ, then the shortest.
fn equity_rank(m: &MasterInstrument) -> (u8, usize) {
    let s: &str = &m.symbol;
    let u: &str = &m.underlying;
    (
        if s == u {
            0
        } else if s.strip_prefix(u) == Some("-EQ") {
            1
        } else {
            2
        },
        s.len(),
    )
}

fn master(inst: &Instrument) -> Option<&MasterInstrument> {
    match inst {
        Instrument::Master(m) => Some(m),
        Instrument::Dict(_) => None,
    }
}

/// Every stock with NSE options still running on or after `today`, by symbol. An underlying with options but
/// no NSE equity row (an index) is left out.
pub fn stock_universe(pool: &[Arc<Instrument>], today: NaiveDate) -> BTreeMap<String, FnoStock> {
    // underlying -> (expiries, (nearest expiry, its lot size))
    let mut opts: HashMap<&str, (BTreeSet<NaiveDate>, Option<(NaiveDate, f64)>)> = HashMap::new();
    let mut eq: HashMap<&str, &Arc<Instrument>> = HashMap::new();
    for inst in pool {
        let Some(m) = master(inst) else { continue };
        if m.underlying.is_empty() {
            continue;
        }
        if m.prefix == "NFO" && &*m.instrument_type == "OPT" {
            let Some(e) = m.expiry.filter(|e| *e >= today) else { continue };
            let ent = opts.entry(&m.underlying).or_default();
            ent.0.insert(e);
            if let Some(lot) = m.lot_size {
                if ent.1.is_none_or(|(have, _)| e < have) {
                    ent.1 = Some((e, lot));
                }
            }
        } else if m.prefix == "NSE" && m.segment == "EQUITY" {
            let better = match eq.get(&*m.underlying).and_then(|c| master(c)) {
                None => true,
                Some(cur) => equity_rank(m) < equity_rank(cur),
            };
            if better {
                eq.insert(&m.underlying, inst);
            }
        }
    }
    let mut out = BTreeMap::new();
    for (und, (expiries, lot)) in opts {
        let Some(e) = eq.get(und) else { continue };
        let eq_sym = e.symbol();
        let symbol = eq_sym.strip_suffix("-EQ").unwrap_or(&eq_sym).to_string();
        out.insert(symbol.clone(), FnoStock { symbol, key: und.to_string(), equity: (*e).clone(), expiries, lot_size: lot.map(|x| x.1) });
    }
    out
}

/// The stock a typed symbol names: its NSE symbol, or the master's key of its contracts.
pub fn find_stock<'a>(universe: &'a BTreeMap<String, FnoStock>, symbol: &str) -> Option<&'a FnoStock> {
    universe.get(symbol).or_else(|| universe.values().find(|s| s.key == symbol))
}

/// The stock's option contracts of one expiry.
pub fn stock_contracts(pool: &[Arc<Instrument>], symbol: &str, expiry: NaiveDate) -> ContractMap {
    let mut out = ContractMap::new();
    for inst in pool {
        let Some(m) = master(inst) else { continue };
        if m.prefix != "NFO" || &*m.underlying != symbol || m.expiry != Some(expiry) {
            continue;
        }
        let kind = match m.option_type.as_deref() {
            Some("CE") => Kind::Upper,
            Some("PE") => Kind::Lower,
            _ => continue,
        };
        if let Some(k) = m.strike {
            out.insert((expiry, strike_key(k), kind), inst.clone());
        }
    }
    out
}

fn num(x: f64) -> Value {
    if finite(x) {
        json!(x)
    } else {
        Value::Null
    }
}

/// What the page needs to describe the chain besides its rows.
pub struct ChainHeader<'a> {
    pub symbol: &'a str,
    pub name: &'a str,
    pub spot: f64,
    pub expiry: NaiveDate,
    pub expiries: &'a [NaiveDate],
    pub lot_size: Option<f64>,
    /// "indstocks" or "simulated"
    pub source: &'a str,
    pub ts: &'a Dt,
}

/// The page's view of one expiry of a stock's chain: a row per strike (low to high) with its call and put, each
/// carrying the instrument a simulator trade is opened on.
pub fn chain_view(h: &ChainHeader<'_>, rows: &[ChainRow], extra: &ChainExtra, instrument_of: &dyn Fn(f64, Kind) -> Option<Value>) -> Value {
    let mut by_strike: BTreeMap<i64, (f64, Option<&ChainRow>, Option<&ChainRow>)> = BTreeMap::new();
    for r in rows.iter().filter(|r| r.expiry == h.expiry && finite(r.strike)) {
        let ent = by_strike.entry(strike_key(r.strike)).or_insert((r.strike, None, None));
        match r.kind {
            Kind::Upper => ent.1 = Some(r),
            Kind::Lower => ent.2 = Some(r),
        }
    }
    let side = |r: Option<&ChainRow>, strike: f64, kind: Kind| -> Value {
        let Some(r) = r else { return Value::Null };
        let key = (strike_key(strike), kind);
        let prev = extra.prev_close.get(&key).copied().unwrap_or(f64::NAN);
        let prev_oi = extra.prev_oi.get(&key).copied().unwrap_or(f64::NAN);
        let change = if finite(prev) && prev > 0.0 && finite(r.ltp) { r.ltp - prev } else { f64::NAN };
        let mut inst = instrument_of(strike, kind).unwrap_or(Value::Null);
        if let (Some(m), Some(lot)) = (inst.as_object_mut(), h.lot_size) {
            m.insert("lot_size".into(), json!(lot));
        }
        json!({
            "ltp": num(r.ltp), "bid": num(r.bid), "ask": num(r.ask), "volume": num(r.volume), "oi": num(r.oi),
            "iv": num(r.iv), "prev_close": num(prev), "change": num(change),
            "change_pct": num(if finite(change) { change / prev * 100.0 } else { f64::NAN }),
            "oi_change": num(if finite(prev_oi) { r.oi - prev_oi } else { f64::NAN }),
            "instrument": inst,
        })
    };
    let atm = by_strike.values().map(|v| v.0).min_by(|a, b| (a - h.spot).abs().total_cmp(&(b - h.spot).abs()));
    let out_rows: Vec<Value> = by_strike
        .values()
        .map(|(k, ce, pe)| json!({"strike": k, "ce": side(*ce, *k, Kind::Upper), "pe": side(*pe, *k, Kind::Lower)}))
        .collect();
    json!({
        "symbol": h.symbol,
        "name": h.name,
        "spot": num(h.spot),
        "expiry": date_iso(h.expiry),
        "expiries": h.expiries.iter().map(|e| date_iso(*e)).collect::<Vec<_>>(),
        "lot_size": h.lot_size,
        "atm_strike": atm,
        "source": h.source,
        "ts": dt_iso(h.ts),
        "rows": out_rows,
    })
}

// ---- simulated chains --------------------------------------------------------------------------------------

/// A strike gap close to NSE's for a stock at this price (used when no instrument master gives the real one).
pub fn sim_strike_step(price: f64) -> f64 {
    match price {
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

/// The real strike gap from a set of strikes: the most common gap between neighbours.
pub fn strike_step_of(strikes: &[f64]) -> Option<f64> {
    let mut ks: Vec<f64> = strikes.iter().copied().filter(|k| finite(*k)).collect();
    ks.sort_by(f64::total_cmp);
    ks.dedup();
    let mut counts: BTreeMap<i64, usize> = BTreeMap::new();
    for w in ks.windows(2) {
        *counts.entry(((w[1] - w[0]) * 100.0).round() as i64).or_default() += 1;
    }
    counts.into_iter().max_by_key(|(gap, n)| (*n, -gap)).map(|(gap, _)| gap as f64 / 100.0).filter(|g| *g > 0.0)
}

fn last_weekday_of_month(year: i32, month: u32, wd: Weekday) -> NaiveDate {
    let next = if month == 12 { NaiveDate::from_ymd_opt(year + 1, 1, 1) } else { NaiveDate::from_ymd_opt(year, month + 1, 1) };
    let mut d = next.expect("valid month") - Duration::days(1);
    while d.weekday() != wd {
        d -= Duration::days(1);
    }
    d
}

/// The next `n` monthly stock option expiries as NSE sets them (the month's last Tuesday; exchange holidays are
/// not known here) on or after `today`.
pub fn sim_monthly_expiries(today: NaiveDate, n: usize) -> Vec<NaiveDate> {
    let (mut y, mut m) = (today.year(), today.month());
    let mut out = vec![];
    while out.len() < n {
        let e = last_weekday_of_month(y, m, Weekday::Tue);
        if e >= today {
            out.push(e);
        }
        if m == 12 {
            y += 1;
            m = 1;
        } else {
            m += 1;
        }
    }
    out
}

/// A simulated contract's code (see the module notes).
pub fn sim_code(symbol: &str, expiry: NaiveDate, strike: f64, kind: Kind, spot: f64, iv: f64) -> String {
    let opt = if kind == Kind::Upper { "CE" } else { "PE" };
    format!("SIMSTK:{symbol}:{}:{}:{opt}:{}:{}", date_iso(expiry), trim_num(strike), trim_num(spot), trim_num(iv))
}

fn trim_num(x: f64) -> String {
    let s = format!("{:.4}", x);
    let s = s.trim_end_matches('0').trim_end_matches('.');
    s.to_string()
}

/// A simulated contract's parts: (symbol, expiry, strike, kind, spot, iv).
pub fn parse_sim_code(code: &str) -> Option<(String, NaiveDate, f64, Kind, f64, f64)> {
    let p: Vec<&str> = code.trim().split(':').collect();
    if p.len() != 7 || p[0] != "SIMSTK" || p[1].is_empty() {
        return None;
    }
    let expiry = NaiveDate::parse_from_str(p[2], "%Y-%m-%d").ok()?;
    let strike: f64 = p[3].parse().ok()?;
    let kind = match p[4] {
        "CE" => Kind::Upper,
        "PE" => Kind::Lower,
        _ => return None,
    };
    let spot: f64 = p[5].parse().ok()?;
    let iv: f64 = p[6].parse().ok()?;
    if !(strike > 0.0 && spot > 0.0 && iv > 0.0 && iv < 5.0) {
        return None;
    }
    Some((p[1].to_string(), expiry, strike, kind, spot, iv))
}

/// The volatility the simulator gives a strike: the at-the-money one with a mild smile and a put skew.
pub fn sim_iv(atm_iv: f64, spot: f64, strike: f64) -> f64 {
    let m = (strike / spot).ln();
    (atm_iv * (1.0 + 1.5 * m * m - 0.25 * m)).clamp(0.05, 3.0)
}

fn round_tick(x: f64) -> f64 {
    ((x / 0.05).round() * 0.05 * 100.0).round() / 100.0
}

/// The simulated price (rounded to the 0.05 tick, never below it) of a contract at `now`.
pub fn sim_price(spot: f64, strike: f64, kind: Kind, expiry: NaiveDate, atm_iv: f64, now: &Dt, cfg: &Settings) -> f64 {
    let tau = tau_years(now, expiry, cfg);
    let iv = sim_iv(atm_iv, spot, strike);
    let v = if tau <= 0.0 { quant::pricing::intrinsic(kind, spot, strike) } else { quant::pricing::black_scholes_value(spot, strike, tau, iv, cfg.carry_rate, 0.0, kind) };
    round_tick(v).max(0.05)
}

/// The quote of a simulated contract, as `/data/quote` gives one.
pub fn sim_quote(code: &str, now: &Dt, cfg: &Settings) -> Option<Value> {
    let (sym, expiry, strike, kind, spot, iv) = parse_sim_code(code)?;
    let px = sim_price(spot, strike, kind, expiry, iv, now, cfg);
    let (bid, ask) = sim_spread(px);
    let mut inst = sim_instrument(&sym, expiry, strike, kind, spot, iv);
    let m = inst.as_object_mut()?;
    for (k, v) in [("ltp", json!(px)), ("bid", json!(bid)), ("ask", json!(ask)), ("ts", json!(dt_iso(now))), ("stream", json!("simulated"))] {
        m.insert(k.into(), v);
    }
    Some(inst)
}

fn sim_spread(px: f64) -> (f64, f64) {
    let half = round_tick((px * 0.01).max(0.05));
    (round_tick((px - half).max(0.05)), round_tick(px + half))
}

/// The instrument dict of a simulated contract (what a simulator trade keeps).
pub fn sim_instrument(symbol: &str, expiry: NaiveDate, strike: f64, kind: Kind, spot: f64, iv: f64) -> Value {
    let code = sim_code(symbol, expiry, strike, kind, spot, iv);
    let opt = if kind == Kind::Upper { "CE" } else { "PE" };
    let mut m = Map::new();
    let sym = format!("{symbol} {} {} {opt}", expiry.format("%d %b %Y"), trim_num(strike));
    for (k, v) in [
        ("id", json!(code)),
        ("symbol", json!(sym)),
        ("name", json!(format!("{sym} (simulated)"))),
        ("underlying", json!(symbol)),
        ("segment", json!("SIMULATED")),
        ("exchange", json!("SIM")),
        ("instrument_type", json!("OPT")),
        ("expiry", json!(date_iso(expiry))),
        ("strike", json!(strike)),
        ("option_type", json!(opt)),
        ("ws_code", json!(code)),
        ("rest_code", json!(code)),
    ] {
        m.insert(k.into(), v);
    }
    Value::Object(m)
}

/// What a simulated chain is drawn from.
pub struct SimChainArgs<'a> {
    pub symbol: &'a str,
    pub name: &'a str,
    pub spot: f64,
    /// at-the-money volatility as a fraction (0.3 = 30%)
    pub iv: f64,
    pub expiry: NaiveDate,
    pub expiries: &'a [NaiveDate],
    pub each_side: i64,
    pub step: f64,
    pub lot_size: Option<f64>,
}

/// A simulated chain of one expiry around `spot`, priced by Black-Scholes.
pub fn simulated_chain(a: &SimChainArgs<'_>, now: &Dt, cfg: &Settings) -> Value {
    let step = if a.step > 0.0 { a.step } else { sim_strike_step(a.spot) };
    let centre = (a.spot / step).round() * step;
    let n = a.each_side.clamp(1, 50);
    let mut rows = vec![];
    for i in -n..=n {
        let k = ((centre + i as f64 * step) * 100.0).round() / 100.0;
        if k <= 0.0 {
            continue;
        }
        for kind in [Kind::Upper, Kind::Lower] {
            let px = sim_price(a.spot, k, kind, a.expiry, a.iv, now, cfg);
            let (bid, ask) = sim_spread(px);
            let mut r = ChainRow::new(a.expiry, k, kind);
            r.ltp = px;
            r.bid = bid;
            r.ask = ask;
            r.iv = sim_iv(a.iv, a.spot, k);
            r.oi = f64::NAN;
            r.volume = f64::NAN;
            rows.push(r);
        }
    }
    let h = ChainHeader { symbol: a.symbol, name: a.name, spot: a.spot, expiry: a.expiry, expiries: a.expiries, lot_size: a.lot_size, source: "simulated", ts: now };
    let (sym, spot, iv, exp) = (a.symbol, a.spot, a.iv, a.expiry);
    let mut view = chain_view(&h, &rows, &ChainExtra::default(), &|k, kind| Some(sim_instrument(sym, exp, k, kind, spot, iv)));
    if let Some(m) = view.as_object_mut() {
        m.insert("sim_iv".into(), json!(a.iv));
        m.insert("strike_step".into(), json!(step));
    }
    view
}
