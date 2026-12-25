//! The simulators after a stretch without prices (`dcore::gaps`).
//!
//! A copy of the session is taken through the minutes nobody saw with the very checks the live one uses (trailing
//! stops, stops and targets, exit GTTs, baskets). What closes in the copy is only noted ([`Rehearsal`]): the real trade
//! takes over the levels the copy ended with, and what was reached is closed at the next live price, since nobody could
//! have traded at the old one. A waiting order that would have opened a trade meanwhile opens nothing.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use chrono::{DateTime, NaiveDate};
use dcore::clock::{market_zone, session_bounds, Dt};
use dcore::gaps::{Minutes, CARRY_MINUTES};
use dcore::model::{ChainFrame, ChainRow, Kind};
use serde_json::Value;

use quant::pricing::intrinsic;

use crate::simlab::{outright_codes, LegStatus, SimulationSession};
use crate::stocklab::is_stock_trade;

/// The prices of the gap: the index, the contracts of its option chain, every other instrument by its broker code, and
/// the shares behind stock options by name.
#[derive(Default)]
pub struct Prices {
    pub index: Minutes,
    pub contracts: HashMap<(NaiveDate, u64, Kind), Minutes>,
    pub others: HashMap<String, Minutes>,
    pub shares: HashMap<String, Minutes>,
}

/// One trade (or some of its legs) that reached its end in the copy.
#[derive(Clone, Debug, PartialEq)]
pub struct End {
    pub trade: String,
    pub title: String,
    /// a trade on stocks or another instrument, not on the desk's own option chain
    pub outright: bool,
    /// its legs that close: leg ids, or trade ids of a stock basket
    pub legs: Vec<String>,
    /// "stop" | "target" | "gtt" | "expiry"
    pub reason: String,
    pub at: i64,
    /// the trade's P and L in the copy when that happened
    pub then: f64,
    /// what options that expired meanwhile settled at, by leg
    pub settled: Option<(Vec<(String, f64)>, f64)>,
}

#[derive(Default)]
pub struct Rehearsal {
    pub checked: usize,
    pub ends: Vec<End>,
    /// waiting orders that reached their price: (when, words)
    pub orders: Vec<(i64, String)>,
    /// trades none of whose prices could be read back
    pub unseen: Vec<String>,
}

fn carried(m: &Minutes, t: i64) -> Option<f64> {
    m.range(t - CARRY_MINUTES * 60..=t).next_back().map(|x| x.1.close)
}

impl SimulationSession {
    /// Codes of the open trades on other instruments and of the waiting stock orders, for reading their minutes.
    pub fn codes_open(&self) -> Vec<String> {
        let mut out: Vec<String> = vec![];
        let open = self.outrights.iter().filter(|p| p.status == "open").map(|p| &p.instrument);
        for i in open.chain(self.stocks.gtts.iter().filter(|g| g.status == "pending").map(|g| &g.instrument)) {
            if let Some(c) = history_code(i).filter(|c| !out.contains(c)) {
                out.push(c);
            }
        }
        out
    }

    /// The contracts of the open positions on the desk's own chain.
    pub fn contracts_open(&self) -> Vec<(NaiveDate, f64, Kind)> {
        let mut out = vec![];
        for l in self.positions.iter().flat_map(|p| &p.legs).filter(|l| l.status == LegStatus::Open) {
            if !out.contains(&(l.expiry, l.strike, l.kind)) {
                out.push((l.expiry, l.strike, l.kind));
            }
        }
        out
    }

    /// Takes a copy through the minutes from `from` to `to` and takes over the levels it ended with.
    pub fn rehearse(&mut self, prices: &Prices, from: i64, to: i64) -> Rehearsal {
        let tz = market_zone(&self.cfg);
        let when = |t: i64| -> Dt { DateTime::from_timestamp(t, 0).unwrap_or_default().with_timezone(&tz) };
        let mut out = Rehearsal::default();
        let open_pos: Vec<String> = if self.live_mode { self.positions.iter().filter(|p| p.is_open()).map(|p| p.trade_id.clone()).collect() } else { vec![] };
        let open_out: Vec<String> = self.outrights.iter().filter(|p| p.status == "open" && p.price_source != "sim").map(|p| p.trade_id.clone()).collect();
        out.checked = open_pos.len() + if open_out.is_empty() { 0 } else { self.baskets_of(&open_out) };
        self.settle_expired(prices, &open_pos, &when(to), &mut out);
        let settled: Vec<String> = out.ends.iter().map(|e| e.trade.clone()).collect();

        let mut c = self.clone();
        c.guarded.clear();
        c.gtts.clear();
        let orders: Vec<(String, String)> = c.stocks.gtts.iter().filter(|g| g.status == "pending").map(|g| (g.gtt_id.clone(), g.title.clone())).collect();
        let mut index_orders: Vec<_> = self.gtts.iter().filter(|g| g.status == "pending" && g.trigger_type.starts_with("spot")).cloned().collect();
        for (key, m) in &prices.contracts {
            if m.is_empty() {
                out.unseen.extend(self.positions.iter().filter(|p| open_pos.contains(&p.trade_id) && p.legs.iter().any(|l| l.status == LegStatus::Open && (l.expiry, (l.strike + 0.0).to_bits(), l.kind) == *key)).map(|p| p.title.clone()));
            }
        }
        for p in self.outrights.iter().filter(|p| open_out.contains(&p.trade_id)) {
            if history_code(&p.instrument).and_then(|c| prices.others.get(&c)).is_none_or(|m| m.is_empty()) {
                out.unseen.push(p.title.clone());
            }
        }
        out.unseen.sort();
        out.unseen.dedup();

        let mut at: BTreeSet<i64> = prices.index.range(from..to).map(|x| *x.0).collect();
        for m in prices.contracts.values().chain(prices.others.values()).chain(prices.shares.values()) {
            at.extend(m.range(from..to).map(|x| *x.0));
        }
        let mut closed: Vec<String> = vec![]; // leg ids (or trade ids of outrights) already noted
        for t in at {
            let now = when(t + 60);
            c.clock = Some(Arc::new(move || now));
            if !open_pos.is_empty() {
                if let Some(spot) = carried(&prices.index, t) {
                    let mut f = ChainFrame::new(now, spot);
                    f.vix = c.sim_vix;
                    for ((e, x, kind), m) in &prices.contracts {
                        if let Some(px) = carried(m, t) {
                            let mut r = ChainRow::new(*e, f64::from_bits(*x), *kind);
                            (r.ltp, r.bid, r.ask) = (px, px, px);
                            f.rows.push(r);
                        }
                    }
                    index_orders.retain(|g| {
                        let hit = if g.trigger_type == "spot_above" { spot >= g.trigger_value } else { spot <= g.trigger_value };
                        if hit {
                            out.orders.push((t + 60, format!("GTT {} ({})", g.gtt_id, g.title)));
                        }
                        !hit
                    });
                    if c.sync_live_frame(Arc::new(f), None).is_err() {
                        break;
                    }
                }
            }
            for (name, m) in &prices.shares {
                if let Some(px) = carried(m, t) {
                    c.set_stock_spot(name, px);
                }
            }
            for (code, m) in &prices.others {
                let Some(k) = m.get(&t) else { continue };
                c.mark_stock_gtt(code, k.close);
                // a stop or target that is the price of one instrument is reached inside the minute, not only at its end
                let edge = c.outrights.iter().find(|p| p.status == "open" && outright_codes(&p.instrument).contains(code)).and_then(|p| {
                    let (bad, good) = if p.side == "sell" { (k.high, k.low) } else { (k.low, k.high) };
                    if p.hit(bad).is_some_and(|h| h.0 == "stop") { Some(bad) } else { p.hit(good).is_some_and(|h| h.0 == "target").then_some(good) }
                });
                c.mark_outright(code, edge.unwrap_or(k.close), "live");
            }
            c.check_stocks();
            self.note_ends(&c, &open_pos, &open_out, &settled, t + 60, &mut closed, &mut out);
        }
        for (id, title) in orders {
            if let Some(g) = c.stocks.gtts.iter().find(|g| g.gtt_id == id && g.status == "triggered") {
                let t = g.triggered_at.map_or(to, |t| t.timestamp());
                out.orders.push((t, format!("stock GTT {id} ({title})")));
            }
        }
        out.orders.sort();
        self.take_levels(&c, &open_pos, &open_out);
        out
    }

    fn baskets_of(&self, ids: &[String]) -> usize {
        let b: BTreeSet<&str> = self.outrights.iter().filter(|p| ids.contains(&p.trade_id)).map(|p| if p.basket.is_empty() { p.trade_id.as_str() } else { p.basket.as_str() }).collect();
        b.len()
    }

    /// Positions whose options expired in the gap: settled at the index's close of that day.
    fn settle_expired(&mut self, prices: &Prices, open: &[String], now: &Dt, out: &mut Rehearsal) {
        let today = now.date_naive();
        for p in self.positions.iter().filter(|p| open.contains(&p.trade_id)) {
            let gone: Vec<_> = p.legs.iter().filter(|l| l.status == LegStatus::Open && l.expiry < today).collect();
            let Some(first) = gone.iter().map(|l| l.expiry).min() else { continue };
            let end = |e: NaiveDate| {
                let c = session_bounds(e, &self.cfg).1.timestamp();
                prices.index.range(c - 1800..c).next_back().map(|x| x.1.close)
            };
            let fills: Option<Vec<(String, f64)>> = gone.iter().map(|l| Some((l.leg_id.clone(), intrinsic(l.kind, end(l.expiry)?, l.strike)))).collect();
            let (Some(fills), Some(spot)) = (fills, end(first)) else {
                out.unseen.push(p.title.clone());
                continue;
            };
            let then = p.legs.iter().map(|l| {
                let px = fills.iter().find(|f| f.0 == l.leg_id).map(|f| f.1).or(l.exit_price).or(l.live_mark).unwrap_or(l.entry);
                (l.side * l.units * p.multiple) as f64 * (px - l.entry)
            });
            out.ends.push(End {
                trade: p.trade_id.clone(),
                title: p.title.clone(),
                outright: false,
                legs: fills.iter().map(|f| f.0.clone()).collect(),
                reason: "expiry".into(),
                at: session_bounds(first, &self.cfg).1.timestamp(),
                then: then.sum(),
                settled: Some((fills, spot)),
            });
        }
    }

    /// What closed in the copy at this minute.
    #[allow(clippy::too_many_arguments)]
    fn note_ends(&self, c: &SimulationSession, pos: &[String], outs: &[String], settled: &[String], t: i64, closed: &mut Vec<String>, out: &mut Rehearsal) {
        for p in c.positions.iter().filter(|p| pos.contains(&p.trade_id) && !settled.contains(&p.trade_id)) {
            let mine = self.positions.iter().find(|x| x.trade_id == p.trade_id);
            let was_open = |id: &str| mine.is_some_and(|m| m.legs.iter().any(|l| l.leg_id == id && l.status == LegStatus::Open));
            let gone: Vec<String> = p.legs.iter().filter(|l| l.status != LegStatus::Open && was_open(&l.leg_id) && !closed.contains(&l.leg_id)).map(|l| l.leg_id.clone()).collect();
            if gone.is_empty() {
                continue;
            }
            let reason = match p.level_status.as_str() {
                "sl_hit" => "stop",
                "target_hit" => "target",
                _ => "gtt",
            };
            closed.extend(gone.iter().cloned());
            out.ends.push(End { trade: p.trade_id.clone(), title: p.title.clone(), outright: false, legs: gone, reason: reason.into(), at: t, then: c.position_pnl(p), settled: None });
        }
        let gone: Vec<usize> = (0..c.outrights.len()).filter(|&i| c.outrights[i].status == "closed" && outs.contains(&c.outrights[i].trade_id) && !closed.contains(&c.outrights[i].trade_id)).collect();
        for i in gone {
            let p = &c.outrights[i];
            closed.push(p.trade_id.clone());
            let basket = if p.basket.is_empty() { p.trade_id.clone() } else { p.basket.clone() };
            // the legs of a basket that closed together are one end
            match out.ends.iter_mut().find(|e| e.outright && e.trade == basket && e.at == t) {
                Some(e) => {
                    e.legs.push(p.trade_id.clone());
                    e.then += p.pnl();
                }
                None => out.ends.push(End {
                    trade: basket.clone(),
                    title: self.outrights.iter().find(|x| x.trade_id == basket).map_or(p.title.clone(), |x| x.title.clone()),
                    outright: true,
                    legs: vec![p.trade_id.clone()],
                    reason: p.exit_reason.clone(),
                    at: t,
                    then: p.pnl(),
                    settled: None,
                }),
            }
        }
    }

    /// The trailing stops as they stand after the gap, and the exit GTTs that fired in it.
    fn take_levels(&mut self, c: &SimulationSession, pos: &[String], outs: &[String]) {
        for p in self.positions.iter_mut().filter(|p| pos.contains(&p.trade_id)) {
            let Some(q) = c.positions.iter().find(|q| q.trade_id == p.trade_id) else { continue };
            (p.peak_gd, p.trail_peak, p.sl_gd) = (q.peak_gd, q.trail_peak, q.sl_gd);
            if q.is_open() {
                p.sl_note = q.sl_note.clone();
            }
        }
        for p in self.outrights.iter_mut().filter(|p| outs.contains(&p.trade_id)) {
            if let Some(q) = c.outrights.iter().find(|q| q.trade_id == p.trade_id) {
                (p.sl_price, p.target_price) = (q.sl_price, q.target_price);
            }
        }
        let baskets: Vec<String> = self.outrights.iter().filter(|p| outs.contains(&p.trade_id) && is_stock_trade(p)).map(|p| p.basket.clone()).collect();
        for b in baskets {
            if let Some(x) = c.stocks.baskets.get(&b) {
                self.stocks.baskets.insert(b, x.clone());
            }
        }
        for g in self.exit_gtts.iter_mut().filter(|g| g.status == "pending") {
            if let Some(q) = c.exit_gtts.iter().find(|q| q.gtt_id == g.gtt_id && q.status == "triggered") {
                *g = q.clone();
            }
        }
        for g in self.stocks.exit_gtts.iter_mut().filter(|g| g.status == "pending") {
            if let Some(q) = c.stocks.exit_gtts.iter().find(|q| q.gtt_id == g.gtt_id && q.status == "triggered") {
                *g = q.clone();
            }
        }
    }

    /// Closes what a rehearsal ended, at the prices the trades have now. None while one of its legs has no price from
    /// after `since`; `Some(None)` when it is closed already; else its P and L.
    pub fn end_now(&mut self, e: &End, since: &Dt, frame_after: bool) -> Option<Option<f64>> {
        let why = match e.reason.as_str() {
            "stop" => "SL",
            "target" => "Target",
            "expiry" => "Expiry",
            _ => "GTT exit",
        };
        if e.outright {
            let on: Vec<usize> = (0..self.outrights.len()).filter(|&i| e.legs.contains(&self.outrights[i].trade_id) && self.outrights[i].status == "open").collect();
            if on.is_empty() {
                return Some(None);
            }
            if on.iter().any(|&i| self.outrights[i].last_ts.is_none_or(|t| t < *since)) {
                return None;
            }
            let pnl = on.iter().map(|&i| self.outrights[i].pnl()).sum();
            self.close_outrights_late(&on, &e.trade, &e.reason);
            return Some(Some(pnl));
        }
        let Some(pi) = self.positions.iter().position(|p| p.trade_id == e.trade) else { return Some(None) };
        let targets: Vec<(usize, usize)> = (0..self.positions[pi].legs.len()).filter(|&li| e.legs.contains(&self.positions[pi].legs[li].leg_id) && self.positions[pi].legs[li].status == LegStatus::Open).map(|li| (pi, li)).collect();
        if targets.is_empty() {
            return Some(None);
        }
        let at = DateTime::from_timestamp(e.at, 0)?.with_timezone(&since.timezone());
        let text = if at.date_naive() == since.date_naive() { at.format("%H:%M").to_string() } else { at.format("%-d %b %H:%M").to_string() };
        match &e.settled {
            Some((fills, spot)) => {
                let fills = fills.iter().cloned().collect();
                self.exit_legs(&targets, false, Some(&fills), Some(*spot), Some(at));
                self.positions[pi].sl_note = format!("expired {text} while the desk had no prices");
            }
            None if !frame_after => return None,
            None => {
                self.exit_legs(&targets, false, None, None, None);
                let p = &mut self.positions[pi];
                p.sl_note = format!("{why} reached at {text}, while the desk had no prices");
                p.level_status = match e.reason.as_str() {
                    "stop" => "sl_hit",
                    "target" => "target_hit",
                    _ => "ok",
                }
                .into();
            }
        }
        let p = &self.positions[pi];
        Some(Some(self.position_pnl(p)))
    }
}

/// The code the broker's history takes for an instrument (None for a simulated one).
pub fn history_code(inst: &Value) -> Option<String> {
    let c = inst.get("rest_code").and_then(Value::as_str).filter(|c| !c.is_empty())?;
    (!c.to_uppercase().starts_with("SIM")).then(|| c.to_string())
}
