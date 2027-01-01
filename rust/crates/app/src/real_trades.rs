//! Real trades at Groww: what may open one, and the stop that waits at Groww for each, so that it works with the desk off.
//!
//! * **The lock** ([`DeskState::real_lock`]): no real trade opens without both brokers' tokens, an open market, prices that
//!   move, and a stop. Closing a position and cancelling an order are never locked.
//! * **The stop** ([`plan`]). One contract or share: its stop, and its target where Groww takes both. Several options:
//!   each sold one gets a buy-back order at the price it would have where the whole trade has lost the stop. A trade that
//!   can't lose more than its stop gets none, and the page says so.
//! * **The round** ([`DeskState::real_round`]), once a minute and a few times right after an order: it reads Groww's own
//!   fills and positions, puts the stop there for what is really held, changes its size with it, and takes it back when
//!   the position is gone. What Groww says counts, never what the desk remembers; when Groww can't be read, nothing is
//!   changed. It never opens or closes a position.

use std::collections::HashMap;
use std::sync::Arc;

use chrono::{Duration, NaiveDate};
use dcore::clock::{date_iso, in_session, Dt};
use dcore::gaps::{self, Gap, Report};
use dcore::model::Kind;
use dcore::tgfmt as tg;
use feeds::feeds::BrokerError;
use feeds::groww::GrowwTrader;
use feeds::smart_orders::SmartOrder;
use quant::pricing::black_76_value;
use rusqlite::params;
use serde_json::{json, Map, Value};
use server::DeskError;

use crate::live::broker_err;
use crate::state::DeskState;

const RATE: f64 = 0.065;
/// How far beyond its trigger a stop may fill: an option can jump, a share seldom does.
const SLIP_OPTION: f64 = 0.10;
const SLIP_SHARE: f64 = 0.02;
/// A page's price this far from the desk's own means it is an old one.
const OLD_PRICE: f64 = 0.20;
const REMIND_MINUTES: i64 = 15;

/// One leg as it goes to Groww.
#[derive(Clone, Debug, PartialEq)]
pub struct PlanLeg {
    pub symbol: String,
    /// (a call, strike, years to expiry); None for shares
    pub option: Option<(bool, f64, f64)>,
    pub buy: bool,
    pub qty: i64,
    pub entry: f64,
    pub tick: f64,
}

/// The order that is to wait at Groww for one leg.
#[derive(Clone, Debug, PartialEq)]
pub struct Stop {
    pub leg: usize,
    pub trigger: f64,
    pub limit: f64,
    pub target: Option<(f64, f64)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    pub stops: Vec<Stop>,
    pub notes: Vec<String>,
}

fn rs(x: f64) -> String {
    tg::rs(x)
}

fn on_tick(x: f64, tick: f64) -> f64 {
    let t = if tick > 0.0 { tick } else { 0.05 };
    ((x / t).round() * t * 100.0).round() / 100.0
}

/// An option's price on a volatility.
pub(crate) fn value(o: (bool, f64, f64), spot: f64, iv: f64) -> f64 {
    let (call, strike, years) = o;
    black_76_value(spot * (RATE * years).exp(), strike, years, iv, RATE, if call { Kind::Upper } else { Kind::Lower })
}

/// The volatility its price holds now.
pub(crate) fn implied(o: (bool, f64, f64), spot: f64, px: f64) -> Option<f64> {
    let (mut lo, mut hi) = (0.02, 4.0);
    if !(px > value(o, spot, lo) && px < value(o, spot, hi)) {
        return None;
    }
    for _ in 0..60 {
        let mid = (lo + hi) / 2.0;
        if value(o, spot, mid) < px { lo = mid } else { hi = mid }
    }
    Some((lo + hi) / 2.0)
}

/// The most a trade of options can lose, held to the expiry (None: there is no limit).
fn worst(legs: &[PlanLeg]) -> Option<f64> {
    let mut ks: Vec<f64> = legs.iter().filter_map(|l| l.option.map(|o| o.1)).collect();
    ks.sort_by(f64::total_cmp);
    let far = ks.last()? * 4.0;
    let sum = |f: &dyn Fn(&PlanLeg) -> f64| legs.iter().map(|l| if l.buy { 1.0 } else { -1.0 } * l.qty as f64 * f(l)).sum::<f64>();
    if sum(&|l| if l.option.is_some_and(|o| o.0) { 1.0 } else { 0.0 }) < 0.0 {
        return None;
    }
    // options that end on different days: a sold one may outlive what covers it
    let ends: Vec<f64> = legs.iter().filter_map(|l| l.option.map(|o| o.2)).collect();
    if ends.iter().any(|t| (t - ends[0]).abs() > 1e-6) {
        return None;
    }
    let at = |s: f64| sum(&|l| l.option.map_or(0.0, |(call, k, _)| if call { (s - k).max(0.0) } else { (k - s).max(0.0) } - l.entry));
    Some([0.0, far].iter().chain(&ks).map(|s| -at(*s)).fold(0.0, f64::max))
}

/// What is left at Groww for a trade: `stop` and `target` are rupees of the whole trade, both above zero. An error is a
/// reason not to send the trade.
pub fn plan(legs: &[PlanLeg], stop: Option<f64>, target: Option<f64>, spot: Option<f64>, product: &str) -> Result<Plan, String> {
    let mut p = Plan::default();
    if legs.is_empty() || legs.iter().any(|l| !(l.entry > 0.0 && l.entry.is_finite()) || l.qty <= 0) {
        return Err("A price is missing: check the trade again on live prices.".into());
    }
    let stop = stop.filter(|s| *s > 0.0 && s.is_finite());
    let most = worst(legs);
    let covered = |s: Option<f64>| most.is_some_and(|m| s.is_none_or(|s| m <= s + 1.0));
    if legs.len() == 1 {
        let l = &legs[0];
        let q = l.qty as f64;
        let slip = if l.option.is_some() { SLIP_OPTION } else { SLIP_SHARE };
        if l.buy && l.option.is_some() && covered(stop) {
            p.notes.push(format!("The most it can lose is {}, what you pay for it. No stop is left at Groww.", rs(most.unwrap_or(0.0))));
            return Ok(p);
        }
        let Some(s) = stop else { return Err("Set a stop loss first: a real trade needs one, and it waits at Groww.".into()) };
        let away = s / q;
        if away < 2.0 * l.tick.max(0.05) {
            return Err(format!("The stop is too close: {} is less than two price steps on {} pieces.", rs(s), l.qty));
        }
        let trigger = on_tick(if l.buy { l.entry - away } else { l.entry + away }, l.tick);
        if trigger <= 0.0 {
            return Err("The stop is more than the whole trade is worth: set a smaller one.".into());
        }
        let limit = on_tick(if l.buy { trigger * (1.0 - slip) } else { trigger * (1.0 + slip) }, l.tick).max(l.tick.max(0.05));
        // Groww keeps a stop and a target together for options held overnight and for shares of the day
        let both = (l.option.is_some() && product == "NRML") || (l.option.is_none() && product == "MIS");
        let goal = target.filter(|t| *t > 0.0 && t.is_finite()).map(|t| on_tick(if l.buy { l.entry + t / q } else { l.entry - t / q }, l.tick));
        let goal = match goal {
            Some(g) if both && g >= l.tick.max(0.05) => Some((g, g)),
            Some(_) => {
                p.notes.push(if both { "The target is below zero, so only the stop waits at Groww." } else { "Groww keeps the stop alone for this product: the target is yours to take." }.into());
                None
            }
            None => None,
        };
        p.stops.push(Stop { leg: 0, trigger, limit, target: goal });
        return Ok(p);
    }

    if stop.is_none() && !covered(None) {
        return Err("Set a stop loss first: a real trade needs one, and it waits at Groww.".into());
    }
    if target.is_some_and(|t| t > 0.0) {
        p.notes.push("Groww can't hold a target for several options together: it is yours to take.".into());
    }
    if covered(stop) {
        p.notes.push(format!("The most it can lose is {}, so no stop is left at Groww.", rs(most.unwrap_or(0.0))));
        return Ok(p);
    }
    let s = stop.unwrap_or(0.0);
    let ivs: Option<Vec<f64>> = spot.filter(|x| *x > 0.0).and_then(|x| legs.iter().map(|l| l.option.and_then(|o| implied(o, x, l.entry))).collect());
    for (i, l) in legs.iter().enumerate().filter(|(_, l)| !l.buy) {
        let Some(o) = l.option else { continue };
        let trigger = match (&ivs, spot) {
            (Some(ivs), Some(now)) => {
                let made = |x: f64| -> f64 { legs.iter().zip(ivs).map(|(l, iv)| if l.buy { 1.0 } else { -1.0 } * l.qty as f64 * (value(l.option.expect("priced above"), x, *iv) - l.entry)).sum() };
                // away from the market on the side where this one loses
                let step = if o.0 { 0.001 } else { -0.001 };
                let Some(n) = (1..=300).find(|n| made(now * (1.0 + step * *n as f64)) <= -s) else { continue };
                let (mut a, mut b) = (now * (1.0 + step * (n - 1) as f64), now * (1.0 + step * n as f64));
                for _ in 0..30 {
                    let m = (a + b) / 2.0;
                    if made(m) <= -s { b = m } else { a = m }
                }
                value(o, b, ivs[i])
            }
            // no model price: when this one alone has lost the stop, which is never later than the trade
            _ => l.entry + s / l.qty as f64,
        };
        let trigger = on_tick(trigger, l.tick);
        if trigger < l.entry + 2.0 * l.tick.max(0.05) {
            return Err(format!("The stop is too close to today's price of {}: set a larger one.", l.symbol));
        }
        p.stops.push(Stop { leg: i, trigger, limit: on_tick(trigger * (1.0 + SLIP_OPTION), l.tick), target: None });
    }
    if p.stops.is_empty() {
        p.notes.push(match most {
            Some(m) => format!("The most it can lose is {}. A stop before that can't wait at Groww for bought options sold together: watch it yourself.", rs(m)),
            None => return Err("No stop could be worked out for this trade, so it isn't sent.".into()),
        });
    } else {
        p.notes.push("When a stop is reached Groww buys back that sold option alone. The others stay open, and the desk tells you.".into());
    }
    Ok(p)
}

// ---- the trades kept ---------------------------------------------------------------------------------------------------

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS real_trades (id INTEGER PRIMARY KEY, open INTEGER NOT NULL, at INTEGER NOT NULL, body TEXT NOT NULL)";

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn whole(v: &Value, k: &str) -> Option<i64> {
    let x = v.get(k)?;
    x.as_f64().or_else(|| x.as_str().and_then(|t| t.trim().parse().ok())).filter(|x| x.is_finite()).map(|x| x.round() as i64)
}

fn dbl(v: &Value, k: &str) -> Option<f64> {
    let x = v.get(k)?;
    x.as_f64().or_else(|| x.as_str().and_then(|t| t.trim().parse().ok())).filter(|x| x.is_finite())
}

/// Groww's net quantity of every contract and share: (name, product) → pieces, below zero when sold.
type Held = HashMap<(String, String), i64>;

fn held(trader: &GrowwTrader, segments: &[String]) -> Result<Held, BrokerError> {
    let mut out: Held = HashMap::new();
    for seg in segments {
        for p in trader.list_positions(seg)? {
            let q = whole(&p, "quantity").or_else(|| whole(&p, "net_quantity")).unwrap_or(0);
            *out.entry((text(&p, "trading_symbol").to_uppercase(), text(&p, "product").to_uppercase())).or_default() += q;
        }
        if seg == "CASH" {
            // bought before today
            for h in trader.list_holdings()? {
                *out.entry((text(&h, "trading_symbol").to_uppercase(), "CNC".into())).or_default() += whole(&h, "quantity").unwrap_or(0);
            }
        }
    }
    Ok(out)
}

fn order_over(status: &str) -> bool {
    ["REJECT", "FAIL", "CANCEL", "EXECUTED", "COMPLETE", "DELIVERY"].iter().any(|w| status.to_uppercase().contains(w))
}

/// "sold 75 NIFTY26DEC24100CE"
fn leg_words(l: &Value) -> String {
    format!("{} {} {}", if l["buy"] == true { "bought" } else { "sold" }, l["qty"], text(l, "symbol"))
}

impl DeskState {
    fn real_load(&self, all_since: Option<i64>) -> Result<Vec<(i64, Value)>, DeskError> {
        let c = self.store.conn();
        c.execute_batch(SCHEMA).map_err(crate::helpers::db_err)?;
        let mut q = c.prepare("SELECT id, body FROM real_trades WHERE open = 1 OR at >= ? ORDER BY id").map_err(crate::helpers::db_err)?;
        let rows = q.query_map([all_since.unwrap_or(i64::MAX)], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))).map_err(crate::helpers::db_err)?;
        rows.map(|r| r.map_err(crate::helpers::db_err).and_then(|(id, t)| Ok((id, serde_json::from_str(&t).map_err(|e| DeskError::internal("ValueError", e.to_string()))?)))).collect()
    }

    fn real_save(&self, id: Option<i64>, t: &Value) -> Result<i64, DeskError> {
        let c = self.store.conn();
        c.execute_batch(SCHEMA).map_err(crate::helpers::db_err)?;
        let open = t["open"] == true;
        match id {
            Some(id) => c.execute("UPDATE real_trades SET open = ?, body = ? WHERE id = ?", params![open, t.to_string(), id]).map(|_| id),
            None => c.execute("INSERT INTO real_trades (open, at, body) VALUES (?, ?, ?)", params![open, t["at"].as_i64().unwrap_or(0), t.to_string()]).map(|_| c.last_insert_rowid()),
        }
        .map_err(crate::helpers::db_err)
    }

    // ---- the lock ------------------------------------------------------------------------------------------------------

    /// Notes whether the index has moved since the open: on a closed day nobody entered, and with a feed that stands
    /// still, it has not.
    pub(crate) fn note_moves(&self) {
        let now = self.now();
        if !in_session(&now, &self.cfg, &self.holidays()) {
            return;
        }
        let Some(spot) = self.inner.lock().live_frame.as_ref().filter(|f| (now - f.ts).num_seconds().abs() < 120).map(|f| f.spot).filter(|s| s.is_finite()) else { return };
        let mut u = self.upkeep.lock();
        let day = now.date_naive();
        match &mut u.moved {
            Some((d, first, moved)) if *d == day => *moved |= spot != *first,
            m => *m = Some((day, spot, false)),
        }
    }

    /// Why no real trade can open now; empty when one can.
    pub(crate) fn real_lock(&self) -> Vec<String> {
        let now = self.now();
        let mut why = vec![];
        if !self.live_orders {
            why.push("Real orders are off on this desk.".to_string());
        }
        if Self::is_engine() {
            // the stops are kept by the main desk alone
            why.push("Real trades go from the Nifty desk's pages.".into());
        }
        let ind = self.token_state("indstocks");
        if ind != "active" {
            why.push(format!("The INDstocks token is {ind}: there are no live prices to go by."));
        }
        let gr = self.token_state("groww");
        if gr != "active" {
            why.push(format!("The Groww token is {gr}."));
        }
        if !in_session(&now, &self.cfg, &self.holidays()) {
            let next = dcore::calendar::next_session(&now, &self.cfg, &self.holidays());
            let what = if dcore::clock::after_orders(&now, &self.cfg, &self.holidays()) { "New orders end at 15:30 on this desk. They start again" } else { "The market is closed. It opens" };
            why.push(format!("{what} {}.", next.format("%a %-d %b at %H:%M")));
        } else if ind == "active" {
            match self.ensure_live_frame_for_simlab() {
                Err(e) => why.push(format!("No live prices came: {e}.")),
                Ok(f) if (now - f.ts).num_seconds() > 60 => why.push("The live prices are more than a minute old.".into()),
                Ok(_) => {
                    self.note_moves();
                    if !self.upkeep.lock().moved.is_some_and(|(d, _, m)| d == now.date_naive() && m) {
                        why.push("Prices have not moved yet today. Try again in a minute.".into());
                    }
                }
            }
        }
        why
    }

    /// The desk's own price of a leg now: from the live chain for the index, asked for a stock.
    fn price_now(&self, leg: &Value, stocks: bool) -> Option<f64> {
        if stocks {
            return self.outright_quote(leg.get("instrument")?).map(|q| q.0);
        }
        let g = self.inner.lock();
        let f = g.live_frame.as_ref()?;
        let kind = if feeds::groww::kind_to_option_type(leg.get("kind")?).ok()? == "CE" { Kind::Upper } else { Kind::Lower };
        let expiry = dcore::clock::parse_date(text(leg, "expiry").get(..10)?)?;
        let strike = dbl(leg, "strike")?;
        let r = f.rows.iter().find(|r| r.expiry == expiry && r.kind == kind && (r.strike - strike).abs() < 1e-6)?;
        Some(if r.bid > 0.0 && r.ask > 0.0 { (r.bid + r.ask) / 2.0 } else { r.ltp }).filter(|x| x.is_finite() && *x > 0.0)
    }

    /// What a trade would leave at Groww, from the orders Groww would get and the legs as the page sent them.
    fn real_plan(&self, orders: &[Value], b: &Value, stocks: bool) -> Result<(Vec<PlanLeg>, Plan), String> {
        let raw = b["legs"].as_array().cloned().unwrap_or_default();
        let now = self.now();
        let mut used = vec![false; raw.len()];
        let mut legs = vec![];
        for o in orders {
            let call = match text(o, "option_type") {
                "CE" => Some(true),
                "PE" => Some(false),
                _ => None,
            };
            let expiry = dcore::clock::parse_date(text(o, "expiry").get(..10).unwrap_or(""));
            let buy = text(o, "transaction_type") == "BUY";
            // the page's own leg behind this order, for its price
            let mine = |l: &Value| {
                let i = if stocks { &l["instrument"] } else { l };
                (feeds::groww::side_to_txn(l.get("side").filter(|v| !v.is_null()).unwrap_or(&l["action"])).ok() == Some("BUY")) == buy
                    && (call.is_none() || (dbl(i, "strike").zip(dbl(o, "strike")).is_some_and(|(a, c)| (a - c).abs() < 1e-6) && text(i, "expiry").get(..10) == text(o, "expiry").get(..10)))
                    && (stocks || feeds::groww::kind_to_option_type(&l["kind"]).ok() == Some(text(o, "option_type")))
                    && (!stocks || call.is_none() || text(i, "option_type").to_uppercase() == text(o, "option_type"))
            };
            let at = raw.iter().enumerate().position(|(i, l)| !used[i] && mine(l));
            let l = at.map(|i| {
                used[i] = true;
                &raw[i]
            });
            let shown = dbl(o, "price").or_else(|| l.and_then(|l| dbl(l, "entry"))).unwrap_or(0.0);
            if let Some(px) = l.and_then(|l| self.price_now(l, stocks)) {
                if shown > 0.0 && (px - shown).abs() > (OLD_PRICE * px).max(2.0) {
                    return Err(format!("{} is at {px:.2} now, not {shown:.2}: check the trade again.", text(o, "trading_symbol")));
                }
            } else if self.live_orders && in_session(&now, &self.cfg, &self.holidays()) {
                return Err(format!("There is no live price for {}.", text(o, "trading_symbol")));
            }
            let years = expiry.map_or(0.0, |e| {
                let close = dcore::clock::session_bounds(e, &self.cfg).1;
                ((close - now).num_minutes() as f64 / 1440.0).max(0.02) / 365.0
            });
            legs.push(PlanLeg {
                symbol: text(o, "trading_symbol").into(),
                option: call.zip(dbl(o, "strike")).map(|(c, k)| (c, k, years)),
                buy,
                qty: whole(o, "quantity").unwrap_or(0),
                entry: shown,
                tick: dbl(o, "tick_size").unwrap_or(0.05),
            });
        }
        let spot = match stocks {
            false => self.inner.lock().live_frame.as_ref().map(|f| f.spot),
            true => {
                let names: Vec<String> = orders.first().map(|o| text(o, "underlying").to_uppercase()).into_iter().collect();
                if legs.len() > 1 { self.stock_equities(&names).first().and_then(|(_, i)| self.outright_quote(i)).map(|q| q.0) } else { None }
            }
        };
        let product = orders.first().map_or("", |o| text(o, "product"));
        let abs = |k: &str| dbl(b, k).map(f64::abs).filter(|x| *x > 0.0);
        let p = plan(&legs, abs("stop"), abs("target"), spot, product)?;
        Ok((legs, p))
    }

    /// Whether these orders only close what is held at Groww: they are never locked and need no stop.
    fn only_closes(&self, trader: &GrowwTrader, orders: &[Value]) -> Result<bool, DeskError> {
        let seg = orders.first().map(|o| text(o, "segment").to_string()).unwrap_or_default();
        if seg == "CASH" && orders.iter().all(|o| text(o, "transaction_type") == "SELL" && text(o, "product") == "CNC") {
            return Ok(true);
        }
        let have = held(trader, &[seg]).map_err(broker_err)?;
        Ok(orders.iter().all(|o| {
            let net = have.get(&(text(o, "trading_symbol").to_uppercase(), text(o, "product").to_uppercase())).copied().unwrap_or(0);
            let q = whole(o, "quantity").unwrap_or(0);
            if text(o, "transaction_type") == "BUY" { net < 0 && q <= -net } else { net > 0 && q <= net }
        }))
    }

    /// An order action of the page: the lock and the stops around `groww_orders`.
    pub(crate) fn real_action(&self, trader: &Arc<GrowwTrader>, action: &str, b: &Map<String, Value>, segment: &str) -> Result<Value, DeskError> {
        let body = Value::Object(b.clone());
        let go = || crate::groww_orders::groww_order_action(trader, action, b, segment);
        let stocks = text(&body, "book") == "stocks";
        match action {
            "preview_basket" => {
                let mut out = go()?;
                let orders = out["orders"].as_array().cloned().unwrap_or_default();
                let exit = self.only_closes(trader, &orders).unwrap_or(false);
                out["closes"] = json!(exit);
                let mut why = if exit { vec![] } else { self.real_lock() };
                if !exit {
                    match self.real_plan(&orders, &body, stocks) {
                        Ok((legs, p)) => {
                            out["stops"] = json!(p.stops.iter().map(|s| stop_view(&legs[s.leg], s)).collect::<Vec<_>>());
                            out["stop_notes"] = json!(p.notes);
                        }
                        Err(e) => why.push(e),
                    }
                }
                out["lock"] = json!(why);
                Ok(out)
            }
            "place_basket" => {
                let _turn = self.real_turn.lock();
                // the very orders that will go, looked at before any goes
                let orders = crate::groww_orders::orders_of(trader, &body)?;
                if self.only_closes(trader, &orders)? {
                    self.release_stops(trader, &orders)?;
                    let out = go();
                    drop(_turn);
                    self.follow_fills();
                    return out;
                }
                let why = self.real_lock();
                if !why.is_empty() {
                    return Err(DeskError::bad(format!("{} Nothing was sent to Groww.", why.join(" "))));
                }
                let (legs, p) = self.real_plan(&orders, &body, stocks).map_err(|e| DeskError::bad(format!("{e} Nothing was sent to Groww.")))?;
                // what was open before must be known as it is at Groww now
                self.real_look(trader).map_err(|e| DeskError::bad(format!("Groww's positions could not be compared ({e}). Nothing was sent.")))?;
                let mut out = go()?;
                let sent = out["execution"]["results"].as_array().cloned().unwrap_or_default();
                let trade = self.real_new(&legs, &p, &orders, &sent, &body);
                if trade["legs"].as_array().is_some_and(|l| !l.is_empty()) {
                    let id = self.real_save(None, &trade).map_err(|e| {
                        self.tell_real(&["A real order went to Groww, but the desk could not keep it, so its stop is not watched. Put a stop in Groww's own app.".to_string()], true);
                        e
                    })?;
                    out["real_trade"] = json!(id);
                }
                drop(_turn);
                self.follow_fills();
                Ok(out)
            }
            "place_order" => {
                let one = json!({"trading_symbol": text(&body, "trading_symbol"), "transaction_type": text(&body, "transaction_type").to_uppercase(), "quantity": body["quantity"], "segment": segment,
                                 "product": if text(&body, "product").is_empty() { "NRML" } else { text(&body, "product") }});
                let _turn = self.real_turn.lock();
                if !self.only_closes(trader, std::slice::from_ref(&one))? {
                    return Err(DeskError::bad("A new real trade goes through the order box, which leaves its stop at Groww. Nothing was sent to Groww."));
                }
                self.release_stops(trader, std::slice::from_ref(&one))?;
                let out = go();
                drop(_turn);
                self.follow_fills();
                out
            }
            "square_off" => {
                let one = json!({"trading_symbol": text(&body, "trading_symbol"), "product": if text(&body, "product").is_empty() { "NRML" } else { text(&body, "product") }});
                let _turn = self.real_turn.lock();
                self.release_stops(trader, &[one])?;
                let out = go();
                drop(_turn);
                self.follow_fills();
                out
            }
            "cancel_order" | "modify_order" => {
                let out = go();
                self.follow_fills();
                out
            }
            _ => go(),
        }
    }

    fn real_new(&self, legs: &[PlanLeg], p: &Plan, orders: &[Value], sent: &[Value], b: &Value) -> Value {
        let now = self.now();
        let rows: Vec<Value> = sent
            .iter()
            .filter(|r| r["ok"] == true)
            .filter_map(|r| {
                let o = &r["order"];
                let i = orders.iter().position(|x| x["trading_symbol"] == o["trading_symbol"] && x["transaction_type"] == o["transaction_type"])?;
                let l = &legs[i];
                let stop = p.stops.iter().find(|s| s.leg == i).map_or(Value::Null, |s| json!({"trigger": s.trigger, "limit": s.limit, "target": s.target.map(|t| json!([t.0, t.1])), "id": null, "qty": 0, "state": "waiting for the fill", "fails": 0}));
                Some(json!({"symbol": l.symbol, "exchange": o["exchange"], "buy": l.buy, "qty": l.qty, "entry": l.entry, "order_id": r["groww_order_id"], "filled": 0, "order_over": false, "seen": false, "zero": 0, "closed": false, "held": 0, "stop": stop}))
            })
            .collect();
        let title = match text(b, "title") {
            "" => rows.iter().map(leg_words).collect::<Vec<_>>().join(", "),
            t => t.chars().take(120).collect(),
        };
        json!({"at": now.timestamp(), "open": true, "title": title, "segment": orders.first().map(|o| o["segment"].clone()), "product": orders.first().map(|o| o["product"].clone()),
               "max_loss": dbl(b, "stop").map(f64::abs), "target": dbl(b, "target").map(f64::abs), "notes": p.notes, "legs": rows})
    }

    // ---- the round -----------------------------------------------------------------------------------------------------

    /// Before a position is closed from here its waiting orders are taken back: left there they would open a new one.
    fn release_stops(&self, trader: &GrowwTrader, orders: &[Value]) -> Result<(), DeskError> {
        for (id, mut t) in self.real_load(None)? {
            let (seg, product) = (text(&t, "segment").to_string(), text(&t, "product").to_uppercase());
            let mut changed = false;
            for l in t["legs"].as_array_mut().into_iter().flatten() {
                let hit = orders.iter().any(|o| text(o, "trading_symbol").eq_ignore_ascii_case(text(l, "symbol")) && text(o, "product").to_uppercase() == product);
                let sid = text(&l["stop"], "id").to_string();
                if !hit || sid.is_empty() {
                    continue;
                }
                let kind = if l["stop"]["target"].is_null() { "GTT" } else { "OCO" };
                if trader.smart_status(&seg, kind, &sid).map_err(broker_err)? == "ACTIVE" {
                    trader.cancel_smart(&seg, kind, &sid).map_err(|e| DeskError::bad(format!("The stop waiting at Groww could not be taken back ({e}), so the position was left open: closing it now could open a new one later.")))?;
                }
                l["stop"]["id"] = Value::Null;
                l["stop"]["state"] = json!("taken back");
                changed = true;
            }
            if changed {
                self.real_save(Some(id), &t)?;
            }
        }
        Ok(())
    }

    /// A few looks right after an order, until it is filled and its stop is there.
    fn follow_fills(&self) {
        let me = self.me.clone();
        let run = move || {
            for wait in [2u64, 4, 8, 15, 30] {
                std::thread::sleep(std::time::Duration::from_secs(wait));
                let Some(d) = me.upgrade() else { return };
                if d.closed.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                let _ = d.real_round();
            }
        };
        if let Err(e) = std::thread::Builder::new().name("fills".into()).spawn(run) {
            log::error!("fills: {e}");
        }
    }

    /// Compares every open real trade with Groww and sees to its stop. Does nothing with real orders off.
    pub fn real_round(&self) -> Result<(), DeskError> {
        if !self.live_orders || Self::is_engine() || self.token_state("groww") != "active" {
            return Ok(());
        }
        let Some(trader) = self.inner.lock().groww_trader.clone() else { return Ok(()) };
        let _turn = self.real_turn.lock();
        self.real_look(&trader)
    }

    /// A position of an open real trade was not there at the last look.
    pub(crate) fn real_doubt(&self) -> bool {
        self.live_orders && self.real_load(None).is_ok_and(|v| v.iter().any(|(_, t)| t["legs"].as_array().is_some_and(|l| l.iter().any(|l| l["closed"] != true && l["zero"] == 1))))
    }

    /// The round itself; the caller holds `real_turn`.
    fn real_look(&self, trader: &GrowwTrader) -> Result<(), DeskError> {
        let trades = self.real_load(None)?;
        let now = self.now();
        let mut said: Vec<String> = vec![];
        let mut alarms: Vec<String> = vec![];
        if !trades.is_empty() {
            let mut segs: Vec<String> = trades.iter().map(|(_, t)| text(t, "segment").to_string()).collect();
            segs.sort();
            segs.dedup();
            // an answer that didn't come is not an empty one: nothing below runs without it
            let all = held(trader, &segs).map_err(broker_err)?;
            let mut left = all.clone();
            for (id, mut t) in trades {
                let before = t.clone();
                self.look_at(trader, &mut t, (&all, &mut left), &now, &mut said, &mut alarms);
                if t != before {
                    self.real_save(Some(id), &t)?;
                }
            }
            self.after_real_gap(&now, &left)?;
        }
        gaps::mark(&self.store.conn(), "real", now.timestamp()).map_err(crate::helpers::db_err)?;
        if !said.is_empty() {
            self.tell_real(&said, false);
        }
        if !alarms.is_empty() {
            self.tell_real(&alarms, true);
        }
        Ok(())
    }

    fn look_at(&self, trader: &GrowwTrader, t: &mut Value, (all, left): (&Held, &mut Held), now: &Dt, said: &mut Vec<String>, alarms: &mut Vec<String>) {
        let (seg, product, title) = (text(t, "segment").to_string(), text(t, "product").to_uppercase(), text(t, "title").to_string());
        let at = t["at"].as_i64().unwrap_or(0);
        let age = now.timestamp() - at;
        let placed_today = chrono::DateTime::from_timestamp(at, 0).is_some_and(|x| x.with_timezone(&now.timezone()).date_naive() == now.date_naive());
        for l in t["legs"].as_array_mut().into_iter().flatten().filter(|l| l["closed"] != true) {
            let symbol = text(l, "symbol").to_string();
            if l["order_over"] != true {
                match trader.order_detail(text(l, "order_id"), &seg) {
                    Ok(d) => {
                        let q = whole(&d, "filled_quantity").unwrap_or(0);
                        l["filled"] = json!(q);
                        // an order of the day is over with the day
                        l["order_over"] = json!(q >= l["qty"].as_i64().unwrap_or(0) || order_over(text(&d, "order_status")) || !placed_today);
                        if q == 0 && l["order_over"] == true {
                            l["closed"] = json!(true);
                            l["stop"]["state"] = json!("not filled");
                            said.push(format!("{symbol} was not filled at Groww ({}).", text(&d, "order_status").to_lowercase()));
                            continue;
                        }
                    }
                    Err(e) => {
                        l["error"] = json!(e.to_string());
                        continue;
                    }
                }
            }
            let filled = l["filled"].as_i64().unwrap_or(0);
            let dir = if l["buy"] == true { 1 } else { -1 };
            let slot = left.entry((symbol.to_uppercase(), product.clone())).or_default();
            let have = (*slot * dir).max(0).min(filled);
            *slot -= have * dir;
            l["held"] = json!(have);
            if have > 0 {
                l["seen"] = json!(true);
                l["zero"] = json!(0);
            } else if filled > 0 && (l["seen"] == true || age > 300) {
                l["zero"] = json!(l["zero"].as_i64().unwrap_or(0) + 1);
            }
            // two looks in a row without it: gone, not a list that came short once
            let gone = l["zero"].as_i64().unwrap_or(0) >= 2;
            if l["stop"].is_null() {
                if gone {
                    l["closed"] = json!(true);
                    said.push(format!("{symbol} is closed at Groww."));
                }
                continue;
            }
            let trade_words = if title.contains(&symbol) { symbol.clone() } else { format!("{symbol} ({title})") };
            let net = all.get(&(symbol.to_uppercase(), product.clone())).copied().unwrap_or(0);
            self.look_at_stop(trader, l, &seg, &product, (have, net, gone), &trade_words, now, said, alarms);
        }
        let done = t["legs"].as_array().is_some_and(|v| v.iter().all(|l| l["closed"] == true));
        if done {
            t["open"] = json!(false);
            t["closed_at"] = json!(now.timestamp());
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn look_at_stop(&self, trader: &GrowwTrader, l: &mut Value, seg: &str, product: &str, (have, net, gone): (i64, i64, bool), name: &str, now: &Dt, said: &mut Vec<String>, alarms: &mut Vec<String>) {
        let s = &l["stop"];
        let kind = if s["target"].is_null() { "GTT" } else { "OCO" };
        let id = text(s, "id").to_string();
        let mut order = SmartOrder {
            reference_id: String::new(),
            segment: seg.into(),
            exchange: text(l, "exchange").into(),
            trading_symbol: text(l, "symbol").into(),
            product: product.into(),
            quantity: have,
            net,
            buy: l["buy"] != true,
            trigger: dbl(s, "trigger").unwrap_or(0.0),
            limit: dbl(s, "limit").unwrap_or(0.0),
            target: s["target"].as_array().and_then(|a| Some((a.first()?.as_f64()?, a.get(1)?.as_f64()?))),
        };
        let what = if order.target.is_some() { "stop and target" } else { "stop" };
        let mut active = false;
        if !id.is_empty() {
            match trader.smart_status(seg, kind, &id) {
                Err(e) => {
                    l["stop"]["error"] = json!(e.to_string());
                    return;
                }
                Ok(st) => {
                    l["stop"]["error"] = Value::Null;
                    match st.as_str() {
                        "ACTIVE" => active = true,
                        "TRIGGERED" | "COMPLETED" => {
                            if l["stop"]["state"] != "reached" {
                                l["stop"]["state"] = json!("reached");
                                l["stop"]["reached_at"] = json!(now.timestamp());
                                said.push(format!("The {what} at Groww was reached for {name}."));
                            }
                        }
                        other => {
                            l["stop"]["id"] = Value::Null;
                            l["stop"]["state"] = json!(other.to_lowercase());
                            if have > 0 {
                                said.push(format!("The {what} for {name} was {} at Groww. It is put there again.", other.to_lowercase()));
                            }
                        }
                    }
                }
            }
        }
        if have == 0 {
            if !gone {
                return;
            }
            if active {
                if let Err(e) = trader.cancel_smart(seg, kind, &id) {
                    l["stop"]["error"] = json!(e.to_string());
                    if self.remind(l, now) {
                        alarms.push(format!("{name} is closed, but its {what} still waits at Groww ({e}). Cancel it in Groww's app, or it opens a new position when its price is reached."));
                    }
                    return;
                }
                l["stop"]["state"] = json!("taken back");
                said.push(format!("{name} is closed at Groww. Its {what} was taken back."));
            } else {
                said.push(format!("{name} is closed at Groww."));
            }
            l["closed"] = json!(true);
            return;
        }
        if l["stop"]["state"] == "reached" {
            let since = l["stop"]["reached_at"].as_i64().unwrap_or(0);
            let that_day = chrono::DateTime::from_timestamp(since, 0).map(|t| t.with_timezone(&now.timezone()).date_naive());
            if that_day == Some(now.date_naive()) {
                // its order is at the exchange now: a second one could close twice
                if now.timestamp() - since > 120 && self.remind(l, now) {
                    alarms.push(format!("The {what} for {name} was reached, but {have} are still open. Look at it in Groww's app now."));
                }
                return;
            }
            // that order ended with its day
            l["stop"]["id"] = Value::Null;
            l["stop"]["state"] = json!("again");
        }
        let qty = l["stop"]["qty"].as_i64().unwrap_or(0);
        if active && qty == have {
            return;
        }
        if active && kind == "GTT" {
            match trader.resize_gtt(&id, &order) {
                Ok(()) => {
                    l["stop"]["qty"] = json!(have);
                    return;
                }
                Err(e) => {
                    l["stop"]["error"] = json!(e.to_string());
                    if self.remind(l, now) {
                        alarms.push(format!("The stop for {name} is for {qty} and {have} are open: Groww refused the change ({e})."));
                    }
                    return;
                }
            }
        }
        if active {
            if let Err(e) = trader.cancel_smart(seg, kind, &id) {
                l["stop"]["error"] = json!(e.to_string());
                return;
            }
            l["stop"]["id"] = Value::Null;
        }
        // the same reference until it is known to be there: asked twice it is one order at Groww
        let reference = match text(&l["stop"], "reference") {
            r if !r.is_empty() && l["stop"]["asked"] == json!([have, date_iso(now.date_naive())]) && l["stop"]["fails"].as_i64().unwrap_or(0) > 0 => r.to_string(),
            _ => format!("SD-{:08}-{:04}", now.timestamp().rem_euclid(100_000_000), self.real_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % 10_000),
        };
        order.reference_id = reference.clone();
        l["stop"]["reference"] = json!(reference);
        l["stop"]["asked"] = json!([have, date_iso(now.date_naive())]);
        match trader.create_smart(&order) {
            Ok(new) => {
                l["stop"]["id"] = json!(new);
                l["stop"]["qty"] = json!(have);
                l["stop"]["state"] = json!("at Groww");
                l["stop"]["error"] = Value::Null;
                if l["stop"]["fails"].as_i64().unwrap_or(0) > 0 {
                    said.push(format!("The {what} for {name} is at Groww now."));
                }
                l["stop"]["fails"] = json!(0);
                l["reminded"] = Value::Null;
            }
            Err(e) => {
                l["stop"]["fails"] = json!(l["stop"]["fails"].as_i64().unwrap_or(0) + 1);
                l["stop"]["state"] = json!("refused");
                l["stop"]["error"] = json!(e.to_string());
                if self.remind(l, now) {
                    alarms.push(format!("{name} has no stop at Groww: {e}. Put one in Groww's own app at {:.2}, or close it. The desk goes on trying.", order.trigger));
                }
            }
        }
    }

    fn remind(&self, l: &mut Value, now: &Dt) -> bool {
        let due = l["reminded"].as_i64().is_none_or(|t| now.timestamp() - t >= REMIND_MINUTES * 60);
        if due {
            l["reminded"] = json!(now.timestamp());
        }
        due
    }

    /// The first look after a stretch without one goes into the report of what was missed.
    fn after_real_gap(&self, now: &Dt, left: &Held) -> Result<(), DeskError> {
        let holidays = self.holidays();
        let (gap, off) = {
            let conn = self.store.conn();
            let last = gaps::marked(&conn, "real").map_err(crate::helpers::db_err)?;
            let Some(gap) = Gap::since(last, now, &self.cfg, &holidays) else { return Ok(()) };
            (gap, gaps::was_off(&conn, &gap))
        };
        let mut r = Report::new("real", gap, off);
        for (_, t) in self.real_load(Some(now.timestamp()))? {
            for l in t["legs"].as_array().into_iter().flatten() {
                if l["filled"].as_i64().unwrap_or(0) == 0 {
                    continue;
                }
                let s = &l["stop"];
                let state = match (l["held"].as_i64().unwrap_or(0), s.is_null(), text(s, "state")) {
                    (0, _, _) => "no longer open at Groww".to_string(),
                    (n, true, _) => format!("{n} open"),
                    (n, _, "at Groww") => format!("{n} open, stop at Groww at {:.2}", dbl(s, "trigger").unwrap_or(0.0)),
                    (n, _, "reached") => format!("{n} still open though its stop was reached"),
                    (n, _, _) => format!("{n} open WITHOUT a stop at Groww"),
                };
                r.real.push(format!("{}: {state}", text(l, "symbol")));
            }
        }
        for ((s, _), q) in left.iter().filter(|((_, p), q)| **q != 0 && p != "CNC") {
            r.real.push(format!("{s}: {q} open, not placed from the desk, so the desk keeps no stop for it"));
        }
        gaps::save(&self.store.conn(), &r).map_err(crate::helpers::db_err)?;
        Ok(())
    }

    fn tell_real(&self, lines: &[String], alarm: bool) {
        let now = self.now();
        let mut c = if alarm { tg::Card::new("🚨", &tg::b("Real trade: look at it now")) } else { tg::Card::new("💼", &tg::b("Real trade")) };
        for l in lines {
            c = c.text(l);
        }
        self.inner.lock().note(&now, if alarm { "error" } else { "algo" }, &format!("Real trade: {}", lines.join(" ")), vec![]);
        self.mark_dirty();
        self.notify_text("alerts", &c.foot("Groww").foot(&now.format("%H:%M").to_string()).html(), Some(&format!("real-{}-{}", now.timestamp(), alarm)), None);
    }

    /// GET /data/upkeep/real: what may open, and the real trades of the last week with what waits at Groww for them.
    pub(crate) fn real_view(&self) -> Result<Value, DeskError> {
        let since = (self.now() - Duration::days(7)).timestamp();
        let rows: Vec<Value> = self
            .real_load(Some(since))?
            .into_iter()
            .rev()
            .map(|(id, mut t)| {
                t["id"] = json!(id);
                t
            })
            .collect();
        Ok(json!({"live_orders": self.live_orders, "lock": if self.live_orders { self.real_lock() } else { vec!["Real orders are off on this desk.".into()] }, "trades": rows}))
    }
}

/// One waiting order as the page shows it before anything is sent.
fn stop_view(l: &PlanLeg, s: &Stop) -> Value {
    json!({"trading_symbol": l.symbol, "transaction_type": if l.buy { "SELL" } else { "BUY" }, "quantity": l.qty, "trigger": s.trigger, "limit": s.limit, "target": s.target.map(|t| t.0)})
}

/// Days that a contract still runs, for the tests.
pub fn years_to(expiry: NaiveDate, now: &Dt) -> f64 {
    let close = dcore::clock::session_bounds(expiry, &dcore::Settings::default()).1;
    ((close - *now).num_minutes() as f64 / 1440.0).max(0.02) / 365.0
}
