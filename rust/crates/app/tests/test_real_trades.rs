//! Real trades against a stand-in Groww that fills orders and keeps positions and waiting orders like the real one: the
//! lock on entries, the stop that waits at Groww, part fills, closing, a refusal, and what was open before an outage.
//! Nothing leaves this process.
mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use app::feed::DeskFeed;
use app::real_trades::{plan, PlanLeg};
use app::state::{DeskOptions, DeskState, GrowwFactory};
use chrono::{NaiveDate, Timelike};
use common::*;
use dcore::clock::Dt;
use dcore::model::{ChainFrame, ChainRow, Kind};
use feeds::feeds::{BrokerError, FeedResult};
use feeds::groww::{GrowwOptions, GrowwTrader};
use serde_json::{json, Map, Value};
use server::Desk;

const CSV: &str = "exchange,exchange_token,trading_symbol,groww_symbol,name,instrument_type,segment,series,isin,underlying_symbol,underlying_exchange_token,expiry_date,strike_price,lot_size,tick_size,freeze_quantity,is_reserved,buy_allowed,sell_allowed
NSE,1,NIFTY26DEC24100CE,a,NIFTY CE,CE,FNO,,,NIFTY,,2026-12-29,24100,75,0.05,1800,0,1,1
NSE,2,NIFTY26DEC23900PE,b,NIFTY PE,PE,FNO,,,NIFTY,,2026-12-29,23900,75,0.05,1800,0,1,1
NSE,3,NIFTY26DEC24300CE,c,NIFTY CE,CE,FNO,,,NIFTY,,2026-12-29,24300,75,0.05,1800,0,1,1
NSE,4,NIFTY26DEC23700PE,d,NIFTY PE,PE,FNO,,,NIFTY,,2026-12-29,23700,75,0.05,1800,0,1,1
NSE,2885,RELIANCE,NSE-RELIANCE,Reliance Industries,EQ,CASH,EQ,INE002A01018,,,,,1,0.05,,0,1,1
";

fn expiry() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 29).unwrap()
}

#[derive(Default)]
struct Groww {
    orders: Vec<Value>,
    /// (name, product) → pieces
    positions: BTreeMap<(String, String), i64>,
    smart: Vec<Value>,
    /// how much of an order fills at once
    fills: Option<i64>,
    refuse_smart: Option<String>,
    /// the answer to a waiting order gets lost although it arrived
    lose_answer: bool,
    refuse_positions: bool,
    calls: Vec<String>,
}

impl Groww {
    fn fill(&mut self, i: usize, n: i64) {
        let o = &mut self.orders[i];
        let was = o["filled_quantity"].as_i64().unwrap();
        o["filled_quantity"] = json!(n);
        o["order_status"] = json!(if n == o["quantity"].as_i64().unwrap() { "EXECUTED" } else { "OPEN" });
        let d = if o["transaction_type"] == "BUY" { 1 } else { -1 };
        let k = (o["trading_symbol"].as_str().unwrap().to_string(), o["product"].as_str().unwrap().to_string());
        *self.positions.entry(k).or_default() += d * (n - was);
    }
    fn active(&self) -> Vec<&Value> {
        self.smart.iter().filter(|s| s["status"] == "ACTIVE").collect()
    }
    fn answer(&mut self, m: &str, url: &str, body: Option<&Value>) -> FeedResult<(u16, Map<String, Value>)> {
        let path = url.split("/v1").nth(1).unwrap_or("").to_string();
        self.calls.push(format!("{m} {path}"));
        let ok = |v: Value| Ok((200u16, json!({"status": "SUCCESS", "payload": v}).as_object().unwrap().clone()));
        let no = |t: &str| Ok((400u16, json!({"status": "FAILURE", "error": {"message": t}}).as_object().unwrap().clone()));
        let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        match parts[..] {
            ["order", "create"] => {
                let mut o = body.unwrap().clone();
                let id = format!("G{}", self.orders.len() + 1);
                o["groww_order_id"] = json!(id);
                o["filled_quantity"] = json!(0);
                o["order_status"] = json!("OPEN");
                let q = o["quantity"].as_i64().unwrap();
                self.orders.push(o);
                let n = self.fills.unwrap_or(q).min(q);
                self.fill(self.orders.len() - 1, n);
                ok(json!({"groww_order_id": id, "order_status": "OPEN"}))
            }
            ["order", "detail", id] => ok(self.orders.iter().find(|o| o["groww_order_id"] == id).cloned().unwrap()),
            ["order", "list"] => ok(json!({"order_list": self.orders})),
            ["positions", "user"] if self.refuse_positions => no("try later"),
            ["positions", "user"] => ok(json!({"positions": self.positions.iter().map(|((s, p), q)| json!({"trading_symbol": s, "product": p, "quantity": q})).collect::<Vec<_>>()})),
            ["holdings", "user"] => ok(json!({"holdings": []})),
            ["margins", "detail", "user"] => ok(json!({"clear_cash": 900000.0, "equity_margin_details": {"cnc_balance_available": 900000.0, "mis_balance_available": 900000.0}, "fno_margin_details": {"option_sell_balance_available": 900000.0, "option_buy_balance_available": 900000.0}})),
            ["margins", "detail", "orders"] => ok(json!({"total_requirement": 100.0})),
            ["order-advance", "create"] => {
                if let Some(t) = &self.refuse_smart {
                    return no(&t.clone());
                }
                let mut o = body.unwrap().clone();
                // as Groww checks it
                let r = o["reference_id"].as_str().unwrap().to_string();
                assert!((8..=20).contains(&r.len()) && r.matches('-').count() <= 2 && r.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'), "{r}");
                if self.smart.iter().any(|s| s["reference_id"] == r.as_str()) {
                    return no("duplicate reference id");
                }
                let q = o["quantity"].as_i64().unwrap();
                if o["smart_order_type"] == "OCO" {
                    let k = (o["trading_symbol"].as_str().unwrap().to_string(), o["product_type"].as_str().unwrap().to_string());
                    let net = self.positions.get(&k).copied().unwrap_or(0);
                    if net != o["net_position_quantity"].as_i64().unwrap() || q > net.abs() {
                        return no("the position is not there");
                    }
                    assert!(o["target"]["trigger_price"].is_string() && o["stop_loss"]["price"].is_string());
                } else {
                    assert!(o["trigger_price"].is_string() && o["order"]["price"].is_string());
                }
                let id = format!("s{}", self.smart.len() + 1);
                o["smart_order_id"] = json!(id);
                o["status"] = json!("ACTIVE");
                self.smart.push(o);
                if self.lose_answer {
                    self.lose_answer = false;
                    return Err(BrokerError::Broker("timed out".into()));
                }
                ok(json!({"smart_order_id": id, "status": "ACTIVE"}))
            }
            ["order-advance", "modify", id] => {
                let s = self.smart.iter_mut().find(|s| s["smart_order_id"] == id).unwrap();
                s["quantity"] = body.unwrap()["quantity"].clone();
                ok(json!({"smart_order_id": id}))
            }
            ["order-advance", "cancel", _, _, id] => {
                let s = self.smart.iter_mut().find(|s| s["smart_order_id"] == id).unwrap();
                if s["status"] != "ACTIVE" {
                    return no("not active");
                }
                s["status"] = json!("CANCELLED");
                ok(json!({"smart_order_id": id, "status": "CANCELLED"}))
            }
            ["order-advance", "status", _, _, "internal", id] => ok(self.smart.iter().find(|s| s["smart_order_id"] == id).cloned().unwrap()),
            ["order-advance", "list"] => ok(json!({"orders": self.active()})),
            _ => no(&format!("no {path}")),
        }
    }
}

/// The desk's live prices: an index that moves (or stands still), and one share.
struct Feed {
    clock: TestClock,
    still: Arc<std::sync::atomic::AtomicBool>,
}

fn price(strike: f64, call: bool) -> f64 {
    let d = if call { 24_000.0 - strike } else { strike - 24_000.0 };
    120.0 * (0.4 * d / 100.0).exp().min(4.0)
}

impl DeskFeed for Feed {
    fn name(&self) -> String {
        "indstocks".into()
    }
    fn fetch_frame(&self, now: &Dt) -> FeedResult<ChainFrame> {
        let still = self.still.load(std::sync::atomic::Ordering::SeqCst);
        let mut f = ChainFrame::new(*now, 24_000.0 + if still { 0.0 } else { (now.minute() % 5) as f64 + now.second() as f64 / 60.0 });
        f.vix = 14.0;
        for n in -10..=10 {
            let x = 24_000.0 + 100.0 * n as f64;
            for kind in [Kind::Upper, Kind::Lower] {
                let p = price(x, kind == Kind::Upper);
                let mut r = ChainRow::new(expiry(), x, kind);
                (r.ltp, r.bid, r.ask, r.volume) = (p, p, p, 1000.0);
                f.rows.push(r);
            }
        }
        Ok(f)
    }
    fn status(&self) -> Value {
        json!({})
    }
    fn token_status(&self) -> Option<String> {
        Some("active".into())
    }
    fn is_token_expired(&self) -> Option<bool> {
        Some(false)
    }
    fn fetch_quote(&self, instrument: &Value) -> FeedResult<Value> {
        let _ = &self.clock;
        let mut q = instrument.clone();
        q["ltp"] = json!(1400.0);
        Ok(q)
    }
}

struct Bench {
    dir: TmpDir,
    clock: TestClock,
    g: Arc<Mutex<Groww>>,
    still: Arc<std::sync::atomic::AtomicBool>,
}

impl Bench {
    fn new(tag: &str) -> Bench {
        private_files();
        std::env::set_var("OPTIONSELLING_BROKER_STEM", tag);
        let b = Bench { dir: TmpDir::new(tag), clock: TestClock::new(at(2026, 12, 21, 10, 0)), g: Arc::default(), still: Arc::default() };
        dcore::calendar::install(&b.dir.join("shared"));
        b
    }
    fn start(&self) -> Arc<DeskState> {
        let (g, c) = (self.g.clone(), self.clock.clone());
        let make: GrowwFactory = Arc::new(move |mut o: GrowwOptions| {
            let (g, c) = (g.clone(), c.clone());
            o.http_request = Some(Arc::new(move |m: &str, url: &str, _h: &[(String, String)], _p: Option<&[(String, Value)]>, b: Option<&Value>, _t: f64| g.lock().unwrap().answer(m, url, b)));
            o.http_get_text = Some(Arc::new(|_: &str| Ok(CSV.to_string())));
            o.clock = Some(Arc::new(move || c.now()));
            GrowwTrader::new(o).map(Arc::new)
        });
        let c = self.clock.clone();
        let base = self.clock.base;
        let mono: app::state::TimeFn = Arc::new(move || 1000.0 + (c.now() - base).num_seconds() as f64);
        let d = desk_with(&self.dir, 7, DeskOptions { skip_broker_restore: true, groww_factory: Some(make), live_orders: true, mono: Some(mono), ..self.clock.options() });
        d.with_inner(|g| g.live_feed = Some(Arc::new(Feed { clock: self.clock.clone(), still: self.still.clone() })));
        d.groww_action_impl(&json!({"action": "connect", "access_token": "g", "verify": false})).unwrap();
        // the first look, then prices that have moved
        let _ = get(&d, "/data/upkeep/real");
        self.clock.advance_minutes(1);
        d
    }
    /// One minute later, one look.
    fn round(&self, d: &DeskState) {
        self.clock.advance_minutes(1);
        d.real_round().unwrap();
    }
    fn waiting(&self) -> Vec<Value> {
        self.g.lock().unwrap().active().into_iter().cloned().collect()
    }
    fn sent(&self) -> usize {
        self.g.lock().unwrap().orders.len()
    }
}

fn leg(kind: &str, side: &str, strike: i64) -> Value {
    json!({"side": side, "kind": kind, "strike": strike, "expiry": "2026-12-29", "units": 1, "entry": (price(strike as f64, kind == "U") * 100.0).round() / 100.0})
}

fn basket(legs: Value, stop: Value, target: Value) -> Value {
    json!({"action": "place_basket", "confirm": true, "legs": legs, "stop": stop, "target": target, "product": "NRML", "order_type": "MARKET", "title": "A trade"})
}

fn no(d: &DeskState, b: &Value) -> String {
    let (code, text) = refused(d, "POST", "/data/groww", Some(b));
    assert_eq!(code, 400, "{text}");
    text
}

fn away(d: &DeskState) -> Vec<String> {
    d.with_inner(|g| g.away_log.iter().map(|e| e["text"].as_str().unwrap_or("").to_string()).filter(|t| t.starts_with("Real trade")).collect())
}

fn end(d: Arc<DeskState>) {
    d.close();
    std::env::remove_var("OPTIONSELLING_BROKER_STEM");
}

#[test]
fn nothing_opens_unless_everything_is_in_order() {
    let _s = serial();
    let b = Bench::new("real_lock");
    b.clock.set(at(2026, 12, 25, 10, 0)); // Christmas
    let d = b.start();
    let buy = basket(json!([leg("U", "direct", 24100)]), json!(3000), Value::Null);
    let t = no(&d, &buy);
    assert!(t.contains("The market is closed. It opens Mon 28 Dec at 09:15.") && t.contains("Nothing was sent"), "{t}");

    // a session day, but prices stand still (Groww's token ends at 06:00 every day)
    b.clock.set(at(2026, 12, 28, 9, 0));
    assert!(refused(&d, "POST", "/data/groww", Some(&buy)).1.contains("daily token expired"));
    d.groww_action_impl(&json!({"action": "connect", "access_token": "g", "verify": false})).unwrap();
    b.still.store(true, std::sync::atomic::Ordering::SeqCst);
    b.clock.set(at(2026, 12, 28, 9, 30));
    assert!(no(&d, &buy).contains("Prices have not moved yet today"));
    b.still.store(false, std::sync::atomic::Ordering::SeqCst);
    b.clock.set(at(2026, 12, 28, 9, 33));
    // no stop, a stop too close, an old price on the page, no Groww answer, no INDstocks token
    let mut q = basket(json!([leg("U", "inverse", 24100)]), Value::Null, Value::Null);
    assert!(no(&d, &q).contains("Set a stop loss first"));
    q["stop"] = json!(3);
    assert!(no(&d, &q).contains("The stop is too close"));
    q["stop"] = json!(3000);
    q["legs"][0]["entry"] = json!(300.0);
    assert!(no(&d, &q).contains("check the trade again"));
    let ok = basket(json!([leg("U", "inverse", 24100)]), json!(3000), Value::Null);
    b.g.lock().unwrap().refuse_positions = true;
    assert!(refused(&d, "POST", "/data/groww", Some(&ok)).1.contains("try later"));
    b.g.lock().unwrap().refuse_positions = false;
    let single = json!({"action": "place_order", "confirm": true, "trading_symbol": "NIFTY26DEC24100CE", "quantity": 75, "transaction_type": "SELL"});
    assert!(no(&d, &single).contains("goes through the order box"));
    let feed = d.with_inner(|g| g.live_feed.take());
    assert!(no(&d, &ok).contains("The INDstocks token is missing"));
    d.with_inner(|g| g.live_feed = feed);
    assert_eq!(b.sent(), 0);
    let p = post(&d, "/data/groww", &{ let mut p = ok.clone(); p["action"] = json!("preview_basket"); p });
    assert!(p["lock"].as_array().unwrap().is_empty() && p["stops"][0]["transaction_type"] == "BUY" && f(&p["stops"][0]["trigger"]) > 100.0, "{p}");
    assert_eq!(post(&d, "/data/groww", &ok)["execution"]["ok"], true);
    assert_eq!(b.sent(), 1);
    end(d);
}

#[test]
fn a_bought_option_with_stop_and_target_filled_in_parts() {
    let _s = serial();
    let b = Bench::new("real_parts");
    let d = b.start();
    let mut l = leg("U", "direct", 24100);
    l["units"] = json!(2);
    b.g.lock().unwrap().fills = Some(75);
    post(&d, "/data/groww", &basket(json!([l]), json!(3000), json!(6000)));
    b.round(&d);
    let w = b.waiting();
    let entry = (price(24100.0, true) * 100.0).round() / 100.0;
    assert_eq!((w.len(), w[0]["smart_order_type"].as_str(), w[0]["quantity"].as_i64(), w[0]["transaction_type"].as_str()), (1, Some("OCO"), Some(75), Some("SELL")), "{w:?}");
    // 3,000 rupees on 150 pieces are 20 a piece; the target 40
    assert!((w[0]["stop_loss"]["trigger_price"].as_str().unwrap().parse::<f64>().unwrap() - (entry - 20.0)).abs() < 0.06, "{w:?}");
    assert!((w[0]["target"]["trigger_price"].as_str().unwrap().parse::<f64>().unwrap() - (entry + 40.0)).abs() < 0.06, "{w:?}");
    // the rest fills: one stop for all of it
    b.g.lock().unwrap().fill(0, 150);
    b.round(&d);
    let w = b.waiting();
    assert_eq!((w.len(), w[0]["quantity"].as_i64()), (1, Some(150)), "{w:?}");
    b.round(&d);
    assert_eq!(b.g.lock().unwrap().smart.len(), 2);

    b.g.lock().unwrap().fills = None;
    // closed from the desk: the stop is taken back before the closing order goes
    post(&d, "/data/groww", &json!({"action": "square_off", "confirm": true, "trading_symbol": "NIFTY26DEC24100CE", "quantity": 150, "product": "NRML"}));
    {
        let g = b.g.lock().unwrap();
        let at = |w: &str| g.calls.iter().rposition(|c| c.contains(w)).unwrap();
        assert!(at("/order-advance/cancel") < at("/order/create"));
        assert_eq!(g.positions.values().sum::<i64>(), 0);
    }
    assert!(b.waiting().is_empty());
    b.round(&d);
    b.round(&d);
    let v = get(&d, "/data/upkeep/real");
    assert_eq!(v["trades"][0]["open"], false, "{v}");
    assert!(b.waiting().is_empty());
    end(d);
}

#[test]
fn two_trades_in_one_contract_keep_a_stop_each() {
    let _s = serial();
    let b = Bench::new("real_two");
    let d = b.start();
    post(&d, "/data/groww", &basket(json!([leg("U", "direct", 24100)]), json!(3000), json!(6000)));
    b.round(&d);
    post(&d, "/data/groww", &basket(json!([leg("U", "direct", 24100)]), json!(1500), json!(3000)));
    b.round(&d);
    let w = b.waiting();
    assert_eq!(w.iter().map(|x| (x["quantity"].as_i64(), x["net_position_quantity"].as_i64())).collect::<Vec<_>>(), [(Some(75), Some(75)), (Some(75), Some(150))], "{w:?}");
    // one of them is closed: one stop is left, for one lot
    {
        let mut g = b.g.lock().unwrap();
        g.positions.insert(("NIFTY26DEC24100CE".into(), "NRML".into()), 75);
    }
    b.round(&d);
    b.round(&d);
    assert_eq!(b.waiting().len(), 1);
    end(d);
}

#[test]
fn an_iron_condor_and_what_groww_does_meanwhile() {
    let _s = serial();
    let b = Bench::new("real_condor");
    let d = b.start();
    let legs = json!([leg("U", "inverse", 24100), leg("L", "inverse", 23900), leg("U", "direct", 24300), leg("L", "direct", 23700)]);
    let out = post(&d, "/data/groww", &basket(legs, json!(2500), json!(3000)));
    assert_eq!(out["execution"]["placed_count"], 4, "{out}");
    b.round(&d);
    let w = b.waiting();
    // the two sold ones are bought back; the bought ones need nothing
    let names: Vec<&str> = w.iter().map(|x| x["trading_symbol"].as_str().unwrap()).collect();
    assert_eq!(names, ["NIFTY26DEC24100CE", "NIFTY26DEC23900PE"]);
    assert!(w.iter().all(|x| x["smart_order_type"] == "GTT" && x["trigger_direction"] == "UP" && x["order"]["transaction_type"] == "BUY" && x["quantity"] == 75), "{w:?}");

    // the call's stop is reached at Groww: bought back there, the other stop goes on waiting
    {
        let mut g = b.g.lock().unwrap();
        g.smart[0]["status"] = json!("TRIGGERED");
        g.positions.insert(("NIFTY26DEC24100CE".into(), "NRML".into()), 0);
    }
    b.round(&d);
    b.round(&d);
    assert_eq!(b.waiting().len(), 1);
    let t = away(&d).join("\n");
    assert!(t.contains("The stop at Groww was reached for NIFTY26DEC24100CE") && t.contains("NIFTY26DEC24100CE (A trade) is closed at Groww"), "{t}");

    // the put is closed in Groww's own app: its stop is taken back; one empty answer alone does nothing
    b.g.lock().unwrap().positions.insert(("NIFTY26DEC23900PE".into(), "NRML".into()), 0);
    b.round(&d);
    assert_eq!(b.waiting().len(), 1, "one look may have come short");
    b.round(&d);
    assert!(b.waiting().is_empty());
    let v = get(&d, "/data/upkeep/real");
    assert_eq!(v["trades"][0]["open"], true, "the two bought ones are still there");
    // the desk itself never sent an order beyond the four
    assert_eq!(b.sent(), 4);
    end(d);
}

#[test]
fn a_refused_stop_and_a_lost_answer() {
    let _s = serial();
    let b = Bench::new("real_refused");
    let d = b.start();
    b.g.lock().unwrap().refuse_smart = Some("limit reached".into());
    post(&d, "/data/groww", &basket(json!([leg("U", "inverse", 24100)]), json!(3000), Value::Null));
    b.round(&d);
    b.round(&d);
    let t = away(&d);
    assert!(t.len() == 1 && t[0].contains("has no stop at Groww: ") && t[0].contains("limit reached") && t[0].contains("Put one in Groww's own app"), "{t:?}");
    {
        let mut g = b.g.lock().unwrap();
        g.refuse_smart = None;
        g.lose_answer = true;
    }
    // it arrived although the answer was lost: found in Groww's list, not put there twice
    b.round(&d);
    b.round(&d);
    assert_eq!((b.waiting().len(), b.g.lock().unwrap().smart.len()), (1, 1));
    assert!(away(&d).last().unwrap().contains("is at Groww now"));
    // Groww can't be read: nothing is touched
    b.g.lock().unwrap().refuse_positions = true;
    b.clock.advance_minutes(1);
    assert!(d.real_round().is_err() && d.real_round().is_err() && d.real_round().is_err());
    assert_eq!(b.waiting().len(), 1);
    end(d);
}

#[test]
fn the_desk_was_off_with_real_trades_open() {
    let _s = serial();
    let b = Bench::new("real_off");
    let d = b.start();
    post(&d, "/data/groww", &basket(json!([leg("U", "inverse", 24100)]), json!(3000), Value::Null));
    post(&d, "/data/groww", &basket(json!([leg("L", "inverse", 23900)]), json!(3000), Value::Null));
    b.round(&d);
    assert_eq!(b.waiting().len(), 2);
    d.close();
    drop(d);
    // while it is off the call's stop is reached at Groww, and the put's was cancelled in Groww's app
    {
        let mut g = b.g.lock().unwrap();
        g.smart[0]["status"] = json!("COMPLETED");
        g.smart[1]["status"] = json!("CANCELLED");
        g.positions.insert(("NIFTY26DEC24100CE".into(), "NRML".into()), 0);
        g.positions.insert(("NIFTY26DEC24300CE".into(), "NRML".into()), 75);
    }
    b.clock.set(at(2026, 12, 21, 12, 0));
    let d = b.start();
    let orders = b.sent();
    b.round(&d);
    let r = get(&d, "/data/upkeep/gaps_here")["reports"].clone();
    let r = r.as_array().unwrap().iter().find(|r| r["part"] == "real").expect("a report").clone();
    let lines: Vec<&str> = r["real"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
    assert!(lines.iter().any(|l| l.contains("NIFTY26DEC24100CE: no longer open at Groww")), "{lines:?}");
    assert!(lines.iter().any(|l| l.contains("NIFTY26DEC23900PE: 75 open, stop at Groww at")), "{lines:?}");
    assert!(lines.iter().any(|l| l.contains("NIFTY26DEC24300CE: 75 open, not placed from the desk")), "{lines:?}");
    // the missing stop is there again, and no order was sent
    assert_eq!((b.waiting().len(), b.sent()), (1, orders));
    let (card, _) = app::catch_up::summary(&[r], &b.clock.now()).unwrap();
    assert!(card.contains("Real trades, checked with Groww"), "{card}");
    end(d);
}

#[test]
fn what_waits_at_groww_for_each_kind_of_trade() {
    let years = 8.0 / 365.0;
    let o = |call, k: f64, buy, entry: f64| PlanLeg { symbol: format!("{k}{call}"), option: Some((call, k, years)), buy, qty: 75, entry, tick: 0.05 };
    let share = |buy| PlanLeg { symbol: "RELIANCE".into(), option: None, buy, qty: 100, entry: 1400.0, tick: 0.05 };
    let spot = Some(24_000.0);
    // shares: held overnight only the stop, of the day both; sold short the other way round
    let p = plan(&[share(true)], Some(2000.0), Some(4000.0), None, "CNC").unwrap();
    assert!(p.stops[0].trigger == 1380.0 && p.stops[0].target.is_none() && p.notes[0].contains("target is yours"), "{p:?}");
    let p = plan(&[share(false)], Some(2000.0), Some(4000.0), None, "MIS").unwrap();
    assert!(p.stops[0].trigger == 1420.0 && p.stops[0].limit > 1420.0 && p.stops[0].target == Some((1360.0, 1360.0)), "{p:?}");
    assert!(plan(&[share(true)], None, None, None, "CNC").unwrap_err().contains("Set a stop loss first"));
    // a bought option whose premium is less than the stop can't lose more
    let p = plan(&[o(true, 24100.0, true, 100.0)], Some(8000.0), None, spot, "NRML").unwrap();
    assert!(p.stops.is_empty() && p.notes[0].contains("7,500"), "{p:?}");
    // a credit spread: the whole trade has lost the stop when the sold call is bought back
    let legs = [o(true, 24100.0, false, 150.0), o(true, 24300.0, true, 80.0)];
    let p = plan(&legs, Some(3000.0), None, spot, "NRML").unwrap();
    assert!(p.stops.len() == 1 && p.stops[0].leg == 0 && p.stops[0].trigger > 190.0, "{p:?}");
    // its most is 200 points less the 70 taken: 9,750
    let p = plan(&legs, Some(12_000.0), None, spot, "NRML").unwrap();
    assert!(p.stops.is_empty() && p.notes[0].contains("9,750"), "{p:?}");
    // a debit spread loses the other way: nothing to buy back in time
    let p = plan(&[o(true, 24000.0, true, 200.0), o(true, 24200.0, false, 110.0)], Some(2000.0), None, spot, "NRML").unwrap();
    assert!(p.stops.is_empty() && p.notes[0].contains("6,750") && p.notes[0].contains("watch it yourself"), "{p:?}");
    // sold on both sides: each has its own price, further away than when it loses alone
    let p = plan(&[o(true, 24200.0, false, 110.0), o(false, 23800.0, false, 105.0)], Some(4500.0), None, spot, "NRML").unwrap();
    assert!(p.stops.len() == 2 && p.stops.iter().all(|s| s.trigger > 160.0), "{p:?}");
    // no spot: by its own loss alone
    let p = plan(&[o(true, 24200.0, false, 110.0), o(false, 23800.0, false, 105.0)], Some(4500.0), None, None, "NRML").unwrap();
    assert_eq!((p.stops[0].trigger, p.stops[1].trigger), (170.0, 165.0));
    assert!(plan(&[o(true, 24200.0, false, 110.0), o(false, 23800.0, false, 105.0)], None, None, spot, "NRML").is_err());
}
