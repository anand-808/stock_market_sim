//! What moves the index: each of its stocks with its weight today, its move since the last close and the points of the
//! index that makes (GET /data/index_map?index=nifty, the map on Today; INDEX_MAP.md).
//!
//! points = the index's last close x the stock's weight at that close x the stock's move. The weights come from the last
//! full list of an index fund and move with each stock's price since. Added up they give the index's own move to a fraction
//! of a point; what is left over is sent as `rest`, never spread over the stocks. It explains the move so far and says
//! nothing about the next one. No trade, algo or order reads it.
//!
//! Sensex is made from BSE's prices, and a share's last close there can be 1% away from NSE's, so its stocks are read on
//! BSE too. Where BSE has no believable price, NSE's stands in and the answer names the stock.
//!
//! The broker is asked only while a page shows the map: one quotes call for every stock of every index here, at most
//! every [`EVERY`] seconds however many pages are open.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use dcore::clock::dt_iso_seconds;
use parking_lot::Mutex;
use serde_json::{json, Value};
use server::pystd::Query;
use server::DeskError;

use crate::state::DeskState;

/// The indices with a weight list: key, the page's name, the broker's code.
const INDICES: [(&str, &str, &str); 5] = [
    ("nifty", "Nifty", "NIDX_40000001"),
    ("banknifty", "Bank Nifty", "NIDX_40000003"),
    ("sensex", "Sensex", "BIDX_40000006"),
    ("finnifty", "Fin Nifty", "NIDX_40000100"),
    ("midcpnifty", "Midcap Select", "NIDX_40000093"),
];
/// Seconds between two readings while prices move, and once they have stopped.
pub const EVERY: u64 = 5;
const EVERY_CLOSED: u64 = 600;
const GUEST_EVERY: u64 = 15;
/// After a failed reading the broker is left alone this long.
const AFTER_FAILURE: u64 = 10;
/// A list's price this many times off today's is a changed share (a split, a bonus), not a move: the weight stays the list's.
const SPLIT: (f64, f64) = (0.6, 1.7);
/// A move this big in a day is a last close from before a split, not a move: that price is left out.
const ODD: f64 = 0.3;
/// BSE's and NSE's price of one share are never this far apart: a BSE price outside it is another share's or an old one.
const APART: f64 = 0.03;
/// Under this share of the weight with a price the map is not drawn.
const ENOUGH: f64 = 0.9;

/// Closing prices on the day of each index's last list.
const CLOSES: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../python/optionselling/trained/stocks/index_weight_closes.csv"));

/// BSE's own code of every Sensex stock, which the broker uses too ("BSE_500325").
const BSE_CODES: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../python/optionselling/trained/stocks/bse_codes.csv"));

/// The last close and the price now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Px {
    pub prev: f64,
    pub last: f64,
}

/// One reading of the broker: every stock and every index, by symbol (an index by its key, a stock's BSE price as
/// "BSE:SYMBOL").
#[derive(Clone, Debug)]
pub struct Reading {
    pub at: String,
    pub open: bool,
    pub px: BTreeMap<String, Px>,
}

/// The newest reading and when it was made; the last failure and when that was.
#[derive(Default)]
pub struct Kept {
    have: Option<(Instant, Reading)>,
    failed: Option<(Instant, String)>,
}

#[derive(Default)]
pub struct IndexMap {
    pub(crate) kept: Mutex<Kept>,
    /// held while the broker is asked
    pub(crate) asking: Mutex<()>,
}

/// A share's close on the day of the weight list.
fn list_close(day: &str, symbol: &str) -> Option<f64> {
    CLOSES.lines().skip(1).find_map(|l| {
        let mut p = l.split(',');
        (p.next()? == day && p.next()? == symbol).then(|| p.next()?.trim().parse().ok())?
    })
}

/// The price an index counts a stock at, and whether NSE's had to stand in for BSE's.
fn price(key: &str, symbol: &str, r: &Reading) -> Option<(Px, bool)> {
    let nse = r.px.get(symbol).copied().filter(|p| (p.last / p.prev - 1.0).abs() < ODD);
    if key != "sensex" {
        return nse.map(|p| (p, false));
    }
    let bse = r.px.get(&format!("BSE:{symbol}")).copied().filter(|p| (p.last / p.prev - 1.0).abs() < ODD);
    let near = |a: f64, b: f64| (a / b - 1.0).abs() < APART;
    match (bse, nse) {
        (Some(b), Some(n)) if near(b.last, n.last) && near(b.prev, n.prev) => Some((b, false)),
        (_, Some(n)) => Some((n, true)),
        (b, None) => b.map(|b| (b, false)),
    }
}

fn tenth(x: f64) -> f64 {
    let v = (x * 10.0).round() / 10.0;
    if v == 0.0 { 0.0 } else { v }
}

/// The map of one index from one reading; Err says in plain words why there is none.
pub fn draw(key: &str, label: &str, r: &Reading) -> Result<Value, String> {
    let (day, list) = opening::stock_forecaster::last_list(key).ok_or_else(|| format!("The desk has no stock weights for {label} yet."))?;
    let index = r.px.get(key).ok_or_else(|| format!("The broker gave no price for {label}."))?;
    let (iso, sectors) = (day.to_string(), opening::stock_forecaster::sectors());
    let (mut missing, mut from_nse) = (vec![], vec![]);
    // today's weight before scaling: the list's, moved with the price from the list's day to the last close
    let mut raw: Vec<(&str, f64, Px)> = vec![];
    let (mut all, mut priced) = (0.0, 0.0);
    for (s, w) in &list {
        all += w;
        let Some((p, stand_in)) = price(key, s, r) else {
            missing.push(s.as_str());
            continue;
        };
        if stand_in {
            from_nse.push(s.as_str());
        }
        let since = list_close(&iso, s).map_or(1.0, |c| p.prev / c);
        raw.push((s, w * if (SPLIT.0..SPLIT.1).contains(&since) { since } else { 1.0 }, p));
        priced += w;
    }
    if priced < ENOUGH * all {
        return Err(format!("The broker gave prices for only {} of {label}'s {} stocks.", raw.len(), list.len()));
    }
    // stocks without a price keep their list weight, so the others' are not blown up
    let total: f64 = raw.iter().map(|x| x.1).sum::<f64>() + (all - priced);
    let mut stocks: Vec<(f64, Value)> = raw
        .iter()
        .map(|(s, w, p)| {
            let (share, step) = (w / total, p.last / p.prev - 1.0);
            let points = index.prev * share * step;
            (points, json!({"symbol": s, "sector": sectors.get(*s), "weight": share * 100.0, "pct": step * 100.0, "points": tenth(points), "last": p.last}))
        })
        .collect();
    stocks.sort_by(|a, b| b.1["weight"].as_f64().unwrap_or(0.0).total_cmp(&a.1["weight"].as_f64().unwrap_or(0.0)));
    // the page adds up what it shows, so the sums are of the rounded points
    let side = |up: bool| tenth(stocks.iter().map(|s| tenth(s.0)).filter(|p| (*p > 0.0) == up).sum());
    let (up, down, change) = (side(true), side(false), index.last - index.prev);
    Ok(json!({
        "ready": true, "index": key, "label": label, "at": r.at, "open": r.open, "every": EVERY, "list_day": iso,
        "last": index.last, "change": change, "pct": change / index.prev * 100.0,
        "up": up, "down": down, "rest": tenth(change - up - down), "missing": missing,
        "exchange": if key == "sensex" { "BSE" } else { "NSE" }, "from_nse": from_nse,
        "stocks": stocks.into_iter().map(|s| s.1).collect::<Vec<_>>(),
    }))
}

impl DeskState {
    /// The newest reading, from the broker when the kept one is too old.
    fn index_reading(&self) -> Result<Reading, String> {
        let now = self.now();
        let open = self.prices_open_at(&now);
        if dcore::guest::on() {
            return self.index_reading_for_guest(&now, open);
        }
        let every = Duration::from_secs(if open { EVERY } else { EVERY_CLOSED });
        let kept = |fresh_only: bool| -> Option<Result<Reading, String>> {
            let k = self.index_map.kept.lock();
            match &k.have {
                Some((at, r)) if r.open == open && at.elapsed() < every => return Some(Ok(r.clone())),
                _ => {}
            }
            match (&k.failed, &k.have) {
                (Some((at, _)), Some((_, r))) if at.elapsed().as_secs() < AFTER_FAILURE => return Some(Ok(r.clone())),
                (Some((at, e)), None) if at.elapsed().as_secs() < AFTER_FAILURE => return Some(Err(e.clone())),
                _ => {}
            }
            (!fresh_only).then(|| k.have.as_ref().map(|(_, r)| Ok(r.clone()))).flatten()
        };
        if let Some(r) = kept(true) {
            return r;
        }
        // one page asks the broker; the others get the last reading, or wait when there is none yet
        let _turn = match self.index_map.asking.try_lock() {
            Some(t) => t,
            None => {
                if let Some(r) = kept(false) {
                    return r;
                }
                self.index_map.asking.lock()
            }
        };
        if let Some(r) = kept(true) {
            return r;
        }
        let got = self.read_index_stocks().map(|px| Reading { at: dt_iso_seconds(&now), open, px });
        let mut k = self.index_map.kept.lock();
        match got {
            Ok(r) => {
                *k = Kept { have: Some((Instant::now(), r.clone())), failed: None };
                Ok(r)
            }
            Err(e) => {
                k.failed = Some((Instant::now(), e.clone()));
                k.have.as_ref().map(|(_, r)| r.clone()).ok_or(e)
            }
        }
    }

    /// A guest's map: the reading there is, a new one every [`GUEST_EVERY`] seconds when nobody else makes one. One that fails
    /// is not held against the desk's own pages.
    fn index_reading_for_guest(&self, now: &dcore::clock::Dt, open: bool) -> Result<Reading, String> {
        let have = self.index_map.kept.lock().have.clone();
        let every = if open { GUEST_EVERY } else { EVERY_CLOSED };
        if let Some((_, r)) = have.as_ref().filter(|(at, r)| r.open == open && at.elapsed().as_secs() < every) {
            return Ok(r.clone());
        }
        match self.read_index_stocks() {
            Ok(px) => {
                let r = Reading { at: dt_iso_seconds(now), open, px };
                self.index_map.kept.lock().have = Some((Instant::now(), r.clone()));
                Ok(r)
            }
            Err(e) => have.map(|(_, r)| r).ok_or(e),
        }
    }

    /// Every stock of the indices here, Sensex's on BSE as well, and the indices, in one call.
    fn read_index_stocks(&self) -> Result<BTreeMap<String, Px>, String> {
        let feed = self.active_feed().ok_or("Connect INDstocks in Settings to see which stocks move the index.")?;
        let mut names: Vec<String> = INDICES.iter().filter_map(|i| opening::stock_forecaster::last_list(i.0)).flat_map(|l| l.1.into_keys()).collect();
        names.sort();
        names.dedup();
        let shares = self.stock_equities(&names);
        if shares.is_empty() {
            return Err("The broker's list of shares could not be read.".into());
        }
        let (mut keys, mut ask): (Vec<String>, Vec<Value>) = shares.into_iter().unzip();
        for (symbol, code) in BSE_CODES.lines().skip(1).filter_map(|l| l.trim().split_once(',')) {
            let key = format!("BSE:{symbol}");
            // the whole code as the id: the bare number could be the id of an option on NSE
            ask.push(json!({"id": format!("BSE_{code}"), "symbol": key, "ws_code": format!("BSE:{code}"), "rest_code": format!("BSE_{code}")}));
            keys.push(key);
        }
        for (key, _, code) in INDICES {
            keys.push(key.into());
            ask.push(json!({"id": code.trim_start_matches("NIDX_"), "symbol": key, "ws_code": code.replace('_', ":"), "rest_code": code}));
        }
        let got = match feed.fetch_quotes(&ask) {
            Ok(Some(g)) => g,
            Ok(None) => return Err(format!("{} cannot send many prices at once.", feed.name())),
            Err(e) => {
                log::warn!("the index map's prices: {e}");
                return Err("The broker did not answer. The desk asks again in a few seconds.".into());
            }
        };
        let n = |q: &Value, k: &str| q.get(k).and_then(Value::as_f64).filter(|x| x.is_finite() && *x > 0.0);
        Ok(keys.into_iter().zip(got).filter_map(|(k, q)| q.and_then(|q| Some((k, Px { prev: n(&q, "prev_close")?, last: n(&q, "ltp")? })))).collect())
    }

    pub fn index_map_impl(&self, query: &Query) -> Result<Value, DeskError> {
        let key = query.first("index").unwrap_or("nifty").to_ascii_lowercase();
        let Some((key, label, _)) = INDICES.iter().find(|i| i.0 == key) else {
            // an index the desk trades but has no weights for
            return Ok(json!({"ready": false, "no_weights": true}));
        };
        Ok(self.index_reading().and_then(|r| draw(key, label, &r)).unwrap_or_else(|why| json!({"ready": false, "why": why})))
    }
}
