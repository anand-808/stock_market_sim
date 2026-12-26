//! The desk parts of tests/test_groww.py: the /data/groww routes (connect, margin preview, place and cancel) with
//! the market data broker left alone, real orders off by default and needing confirmation, and the Groww token
//! kept outside the project. Groww's API is an in-process fake (nothing leaves the machine).

mod common;

use std::sync::{Arc, Mutex};

use app::state::{DeskOptions, GrowwFactory};
use common::*;
use feeds::feeds::FeedResult;
use feeds::groww::{GrowwHttp, GrowwOptions, GrowwTrader};
use serde_json::{json, Map, Value};
use server::Desk;

const SAMPLE_CSV: &str = "exchange,exchange_token,trading_symbol,groww_symbol,name,instrument_type,segment,series,isin,underlying_symbol,underlying_exchange_token,expiry_date,strike_price,lot_size,tick_size,freeze_quantity,is_reserved,buy_allowed,sell_allowed
NSE,10001,NIFTY08DEC25750CE,NSE-NIFTY-08Dec26-25750-CE,NIFTY CE,CE,FNO,,,NIFTY,,2026-12-08,25750,75,0.05,1800,0,1,1
NSE,10002,NIFTY08DEC25750PE,NSE-NIFTY-08Dec26-25750-PE,NIFTY PE,PE,FNO,,,NIFTY,,2026-12-08,25750,75,0.05,1800,0,1,1
NSE,10003,NIFTY08DEC26050CE,NSE-NIFTY-08Dec26-26050-CE,NIFTY CE,CE,FNO,,,NIFTY,,2026-12-08,26050,75,0.05,1800,0,1,1
NSE,10004,NIFTY08DEC25450PE,NSE-NIFTY-08Dec26-25450-PE,NIFTY PE,PE,FNO,,,NIFTY,,2026-12-08,25450,75,0.05,1800,0,1,1
";

type Calls = Arc<Mutex<Vec<String>>>;
/// The orders Groww was sent, as they arrived.
type Sent = Arc<Mutex<Vec<Value>>>;

/// `_mock_groww_transport()`: the transport and the URLs it was called with.
fn mock_transport() -> (Arc<dyn GrowwHttp>, Calls) {
    let (http, calls, _) = mock_transport_sent();
    (http, calls)
}

fn mock_transport_sent() -> (Arc<dyn GrowwHttp>, Calls, Sent) {
    let calls: Calls = Arc::default();
    let orders = Arc::new(Mutex::new(Vec::<Value>::new()));
    let c2 = calls.clone();
    let sent: Sent = Arc::default();
    let s2 = sent.clone();
    let http = move |_m: &str, url: &str, _h: &[(String, String)], _p: Option<&[(String, Value)]>, body: Option<&Value>, _t: f64| -> FeedResult<(u16, Map<String, Value>)> {
        c2.lock().unwrap().push(url.to_string());
        let ok = |v: Value| Ok((200u16, v.as_object().unwrap().clone()));
        let mut orders = orders.lock().unwrap();
        if url.ends_with("/token/api/access") {
            return ok(json!({"status": "SUCCESS", "payload": {"token": "groww-tok-exchanged"}}));
        }
        if url.ends_with("/margins/detail/user") {
            return ok(json!({"status": "SUCCESS", "payload": {"clear_cash": 125000.0, "net_margin_used": 0.0, "collateral_available": 20000.0,
                "equity_margin_details": {"cnc_balance_available": 90000.0, "mis_balance_available": 400000.0},
                "fno_margin_details": {"net_fno_margin_used": 0.0, "option_sell_balance_available": 125000.0}}}));
        }
        if url.ends_with("/margins/detail/orders") {
            return ok(json!({"status": "SUCCESS", "payload": {"total_requirement": 91534.0}}));
        }
        if url.ends_with("/order/create") {
            let oid = format!("GMK{:06}", orders.len() + 1);
            let mut rec = body.unwrap().clone();
            s2.lock().unwrap().push(rec.clone());
            rec["groww_order_id"] = json!(oid);
            rec["order_status"] = json!("OPEN");
            rec["filled_quantity"] = json!(0);
            orders.push(rec);
            return ok(json!({"status": "SUCCESS", "payload": {"groww_order_id": oid, "order_status": "OPEN"}}));
        }
        if url.ends_with("/order/modify") || url.ends_with("/order/cancel") {
            let b = body.unwrap();
            let cancel = url.ends_with("/order/cancel");
            for o in orders.iter_mut().filter(|o| o["groww_order_id"] == b["groww_order_id"]) {
                if cancel {
                    o["order_status"] = json!("CANCELLED");
                } else {
                    for k in ["price", "quantity"] {
                        if let Some(v) = b.get(k) {
                            o[k] = v.clone();
                        }
                    }
                }
            }
            return ok(json!({"status": "SUCCESS", "payload": {"groww_order_id": b["groww_order_id"], "order_status": if cancel { "CANCELLED" } else { "OPEN" }}}));
        }
        if url.ends_with("/order/list") {
            return ok(json!({"status": "SUCCESS", "payload": *orders}));
        }
        if url.ends_with("/positions/user") {
            return ok(json!({"status": "SUCCESS", "payload": [{"trading_symbol": "NIFTY08DEC25750CE", "product": "NRML", "segment": "FNO", "exchange": "NSE", "quantity": -75, "realised_pnl": 450.0}]}));
        }
        if url.ends_with("/holdings/user") {
            return ok(json!({"status": "SUCCESS", "payload": [{"trading_symbol": "INFY", "quantity": 10, "average_price": 1500.0}]}));
        }
        Ok((404, json!({"status": "FAILURE", "message": "not found"}).as_object().unwrap().clone()))
    };
    (Arc::new(http), calls, sent)
}

/// An open market for the orders: a Wednesday morning, and live prices that move.
struct Live(TestClock);

impl app::feed::DeskFeed for Live {
    fn name(&self) -> String {
        "indstocks".into()
    }
    fn fetch_frame(&self, now: &dcore::Dt) -> FeedResult<dcore::ChainFrame> {
        use dcore::model::{ChainRow, Kind};
        let mut f = dcore::ChainFrame::new(*now, 25_800.0 + now.timestamp().rem_euclid(3600) as f64 / 60.0);
        f.vix = 14.0;
        for (x, kind, p) in [(25_750.0, Kind::Upper, 155.0), (25_750.0, Kind::Lower, 90.0), (26_050.0, Kind::Upper, 46.6), (25_450.0, Kind::Lower, 30.0)] {
            let mut r = ChainRow::new(chrono::NaiveDate::from_ymd_opt(2026, 12, 8).unwrap(), x, kind);
            (r.ltp, r.bid, r.ask, r.volume) = (p, p, p, 1000.0);
            f.rows.push(r);
        }
        Ok(f)
    }
    fn status(&self) -> Value {
        json!({"broker": "indstocks"})
    }
    fn token_status(&self) -> Option<String> {
        Some("active".into())
    }
    fn is_token_expired(&self) -> Option<bool> {
        Some(false)
    }
    fn fetch_quote(&self, i: &Value) -> FeedResult<Value> {
        let mut q = i.clone();
        q["ltp"] = match i["strike"].as_f64() {
            Some(k) if k > 1420.0 => json!(18.0),
            Some(_) => json!(32.4),
            None => json!(1402.0),
        };
        Ok(q)
    }
}

/// Real orders on, with the market open.
fn open_market(clock: &TestClock) -> DeskOptions {
    let c = clock.clone();
    let base = clock.base;
    DeskOptions { skip_broker_restore: true, live_orders: true, mono: Some(Arc::new(move || 1000.0 + (c.now() - base).num_seconds() as f64)), ..clock.options() }
}

/// Its live prices, seen once and moved since.
fn see_prices(d: &app::state::DeskState, clock: &TestClock) {
    d.with_inner(|g| g.live_feed = Some(Arc::new(Live(clock.clone()))));
    let _ = get(d, "/data/upkeep/real");
    clock.advance_minutes(1);
}

fn morning() -> TestClock {
    TestClock::new(at(2026, 12, 2, 10, 0))
}

fn factory_at(http: Arc<dyn GrowwHttp>, csv: &'static str, clock: &TestClock) -> GrowwFactory {
    let c = clock.clone();
    Arc::new(move |mut o: GrowwOptions| {
        let c = c.clone();
        o.http_request = Some(http.clone());
        o.http_get_text = Some(Arc::new(move |_: &str| Ok(csv.to_string())));
        o.clock = Some(Arc::new(move || c.now()));
        GrowwTrader::new(o).map(Arc::new)
    })
}

fn factory(http: Arc<dyn GrowwHttp>) -> GrowwFactory {
    Arc::new(move |mut o: GrowwOptions| {
        o.http_request = Some(http.clone());
        o.http_get_text = Some(Arc::new(|_: &str| Ok(SAMPLE_CSV.to_string())));
        GrowwTrader::new(o).map(Arc::new)
    })
}

fn order_calls(calls: &Calls) -> bool {
    calls.lock().unwrap().iter().any(|u| u.ends_with("/order/create") || u.ends_with("/order/modify") || u.ends_with("/order/cancel"))
}

fn legs() -> Value {
    json!([{"side": "inverse", "kind": "U", "strike": 25750, "expiry": "2026-12-08", "units": 1, "entry": 155.0},
           {"side": "direct", "kind": "U", "strike": 26050, "expiry": "2026-12-08", "units": 1, "entry": 46.6}])
}

#[test]
fn desk_groww_endpoints_leave_market_data_independent() {
    // the broker files are shared per test process and the desk now reloads them when another desk writes them
    let _turn = serial();
    let dir = TmpDir::new("groww-routes");
    let (http, _) = mock_transport();
    let clock = morning();
    let d = desk_with(&dir, 7, DeskOptions { groww_factory: Some(factory_at(http, SAMPLE_CSV, &clock)), ..open_market(&clock) });
    // connecting Groww leaves the market data broker on INDstocks
    let snap = post(&d, "/data/groww", &json!({"action": "connect", "access_token": "tok-groww"}));
    assert!(snap["status"]["connected"] == true && snap["margin"]["clear_cash"] == 125000.0, "{snap}");
    assert_eq!(get(&d, "/data/broker")["broker"], "indstocks");
    see_prices(&d, &clock);

    let prev = post(&d, "/data/groww", &json!({"action": "preview_basket", "legs": legs()}));
    let sides: Vec<&str> = prev["orders"].as_array().unwrap().iter().map(|o| s(&o["transaction_type"])).collect();
    assert_eq!(sides, ["BUY", "SELL"]);
    assert_eq!(prev["required_margin"]["total_requirement"], 91534.0);
    let ms = &prev["margin_summary"];
    assert!(ms["sufficient"] == true && ms["available_amount"] == 125000.0 && ms["required_amount"] == 91534.0);
    assert!(approx(f(&ms["surplus"]), 33466.0));

    let placed = post(&d, "/data/groww", &json!({"action": "place_basket", "confirm": true, "legs": legs(), "stop": 5000}));
    assert!(placed["execution"]["ok"] == true && placed["orders"].as_array().unwrap().len() == 2, "{placed}");
    let oid = placed["orders"][0]["groww_order_id"].clone();
    let cancelled = post(&d, "/data/groww", &json!({"action": "cancel_order", "confirm": true, "groww_order_id": oid}));
    assert!(cancelled["orders"].as_array().unwrap().iter().any(|o| o["groww_order_id"] == oid && o["order_status"] == "CANCELLED"));
    d.close();
}

#[test]
fn real_orders_off_by_default_and_need_confirming() {
    // the broker files are shared per test process and the desk now reloads them when another desk writes them
    let _turn = serial();
    let (http, calls) = mock_transport();
    let one = json!([{"side": "direct", "kind": "U", "strike": 26050, "expiry": "2026-12-08", "units": 1, "entry": 46.6}]);

    let dir = TmpDir::new("groww-off");
    let off = desk_with(&dir, 7, DeskOptions { skip_broker_restore: true, groww_factory: Some(factory(http.clone())), ..Default::default() });
    post(&off, "/data/groww", &json!({"action": "connect", "access_token": "tok-groww"}));
    assert_eq!(get(&off, "/data/groww")["status"]["live_orders"], false);
    for action in ["cancel_order", "modify_order", "place_basket", "place_order", "square_off"] {
        let (status, err) = refused(&off, "POST", "/data/groww", Some(&json!({"action": action, "confirm": true, "legs": one, "groww_order_id": "X",
                                                                                "trading_symbol": "NIFTY", "quantity": 75})));
        assert!(status == 400 && err.contains("Real orders are off"), "{action}: {err}");
    }
    // reading the account and the margin preview still work
    assert!(!post(&off, "/data/groww", &json!({"action": "preview_basket", "legs": one}))["orders"].as_array().unwrap().is_empty());
    off.close();
    assert!(!order_calls(&calls));

    let dir = TmpDir::new("groww-on");
    let clock = morning();
    let on = desk_with(&dir, 7, DeskOptions { groww_factory: Some(factory_at(http, SAMPLE_CSV, &clock)), ..open_market(&clock) });
    post(&on, "/data/groww", &json!({"action": "connect", "access_token": "tok-groww"}));
    see_prices(&on, &clock);
    let (status, err) = refused(&on, "POST", "/data/groww", Some(&json!({"action": "place_basket", "legs": one})));
    assert!(status == 400 && err.contains("not confirmed"), "{err}");
    assert!(!order_calls(&calls));
    assert_eq!(post(&on, "/data/groww", &json!({"action": "place_basket", "confirm": true, "legs": one, "stop": 4000}))["execution"]["ok"], true);
    on.close();
}

#[test]
fn groww_token_kept_outside_the_project() {
    // the broker files are shared per test process and the desk now reloads them when another desk writes them
    let _turn = serial();
    // (the broker_file half of test_broker_settings_kept_outside_the_project is in the core crate)
    let dir = TmpDir::new("groww-private");
    let (http, _) = mock_transport();
    let d = desk_with(&dir, 7, DeskOptions { skip_broker_restore: true, groww_factory: Some(factory(http)), ..Default::default() });
    post(&d, "/data/groww", &json!({"action": "connect", "access_token": "tok-groww"}));
    d.close();
    let target = dcore::private_files::broker_file(&dir.join("desk.db").to_string_lossy(), "groww").unwrap();
    assert!(target.exists(), "{target:?}");
    let in_project: Vec<_> = std::fs::read_dir(dir.path()).unwrap().filter(|e| e.as_ref().unwrap().path().extension().is_some_and(|x| x == "json")).collect();
    assert!(in_project.is_empty());
}

// ---------------------------------------------------------------- stock orders

const STOCK_CSV: &str = "exchange,exchange_token,trading_symbol,groww_symbol,name,instrument_type,segment,series,isin,underlying_symbol,underlying_exchange_token,expiry_date,strike_price,lot_size,tick_size,freeze_quantity,is_reserved,buy_allowed,sell_allowed
BSE,500325,RELIANCE,BSE-RELIANCE,Reliance Industries,EQ,CASH,A,INE002A01018,,,,,1,0.05,,0,1,1
NSE,2885,RELIANCE,NSE-RELIANCE,Reliance Industries,EQ,CASH,EQ,INE002A01018,,,,,1,0.1,,0,1,1
NSE,2031,M&M,NSE-M&M,Mahindra & Mahindra,EQ,CASH,EQ,INE101A01026,,,,,1,0.05,,0,1,0
NSE,70001,RELIANCE26DEC1400CE,NSE-RELIANCE-29Dec26-1400-CE,RELIANCE CE,CE,FNO,,,RELIANCE,2885,2026-12-29,1400,500,0.05,,0,1,1
NSE,70002,RELIANCE26DEC1440CE,NSE-RELIANCE-29Dec26-1440-CE,RELIANCE CE,CE,FNO,,,RELIANCE,2885,2026-12-29,1440,500,0.05,,0,1,1
NSE,10001,NIFTY08DEC25750CE,NSE-NIFTY-08Dec26-25750-CE,NIFTY CE,CE,FNO,,,NIFTY,,2026-12-08,25750,75,0.05,1800,0,1,1
";

fn stock_desk(dir: &TmpDir, live_orders: bool) -> (Arc<app::state::DeskState>, Calls, Sent) {
    let (http, calls, sent) = mock_transport_sent();
    let clock = morning();
    let d = desk_with(dir, 7, DeskOptions { groww_factory: Some(factory_at(http, STOCK_CSV, &clock)), live_orders, ..open_market(&clock) });
    post(&d, "/data/groww?book=stocks", &json!({"action": "connect", "access_token": "tok-groww"}));
    see_prices(&d, &clock);
    (d, calls, sent)
}

fn option_leg(strike: i64, side: &str, qty: i64, entry: f64) -> Value {
    json!({"side": side, "qty": qty, "entry": entry, "instrument": {"id": format!("8{strike}"), "symbol": format!("RELIANCE-Dec2026-{strike}-CE"), "name": format!("RELIANCE 29 DEC {strike} CALL"), "segment": "FNO",
        "exchange": "NSE", "instrument_type": "OPT", "expiry": "2026-12-29", "strike": strike, "option_type": "CE", "ws_code": format!("NFO:8{strike}"), "lot_size": 500.0}})
}

fn share_leg(symbol: &str, side: &str, qty: i64, entry: f64) -> Value {
    json!({"side": side, "qty": qty, "entry": entry, "instrument": {"id": "2885", "symbol": symbol, "name": "SHARES", "segment": "EQUITY", "exchange": "NSE", "ws_code": "NSE:2885"}})
}

fn stock_ask(action: &str, legs: Value, more: Value) -> Value {
    let mut b = json!({"action": action, "book": "stocks", "legs": legs});
    for (k, v) in more.as_object().unwrap() {
        b[k] = v.clone();
    }
    b
}

/// Real orders are off unless the desk was started for them, and each needs its own yes, for stocks as for the index.
#[test]
fn a_stock_order_waits_for_the_switch_and_the_yes() {
    let _turn = serial();
    let dir = TmpDir::new("groww-stock-off");
    let (d, calls, sent) = stock_desk(&dir, false);
    for legs in [json!([option_leg(1400, "buy", 500, 32.4)]), json!([share_leg("RELIANCE", "buy", 10, 1402.3)])] {
        let (status, err) = refused(&d, "POST", "/data/groww?book=stocks", Some(&stock_ask("place_basket", legs.clone(), json!({"confirm": true}))));
        assert!(status == 400 && err.contains("Real orders are off"), "{err}");
        // the margin check still answers, and places nothing
        assert_eq!(post(&d, "/data/groww?book=stocks", &stock_ask("preview_basket", legs, json!({})))["orders"].as_array().unwrap().len(), 1);
    }
    d.close();
    assert!(!order_calls(&calls) && sent.lock().unwrap().is_empty());

    let dir = TmpDir::new("groww-stock-yes");
    let (d, calls, _) = stock_desk(&dir, true);
    let (status, err) = refused(&d, "POST", "/data/groww?book=stocks", Some(&stock_ask("place_basket", json!([option_leg(1400, "buy", 500, 32.4)]), json!({}))));
    assert!(status == 400 && err.contains("not confirmed"), "{err}");
    d.close();
    assert!(!order_calls(&calls));
}

#[test]
fn a_stock_option_goes_as_groww_knows_it() {
    let _turn = serial();
    let dir = TmpDir::new("groww-stock-option");
    let (d, _, sent) = stock_desk(&dir, true);
    let spread = json!([option_leg(1440, "sell", 500, 18.02), option_leg(1400, "buy", 500, 32.43)]);
    let p = post(&d, "/data/groww?book=stocks", &stock_ask("preview_basket", spread.clone(), json!({})));
    assert!(p["margin_summary"]["sufficient"] == true && p["margin_summary"]["available_amount"] == 125000.0, "{p}");
    let r = post(&d, "/data/groww?book=stocks", &stock_ask("place_basket", spread, json!({"confirm": true, "stop": 8000})));
    assert_eq!(r["execution"]["ok"], true, "{r}");
    let sent = sent.lock().unwrap();
    let of = |i: usize| (s(&sent[i]["trading_symbol"]), s(&sent[i]["transaction_type"]), sent[i]["quantity"].as_i64().unwrap(), f(&sent[i]["price"]), s(&sent[i]["product"]), s(&sent[i]["segment"]));
    // the bought leg first, at the price shown, on the tick
    assert_eq!(of(0), ("RELIANCE26DEC1400CE", "BUY", 500, 32.45, "NRML", "FNO"));
    assert_eq!(of(1), ("RELIANCE26DEC1440CE", "SELL", 500, 18.0, "NRML", "FNO"));
    d.close();
}

#[test]
fn shares_go_to_the_cash_segment_with_their_own_funds() {
    let _turn = serial();
    let dir = TmpDir::new("groww-stock-shares");
    let (d, _, sent) = stock_desk(&dir, true);
    let one = |side: &str| json!([share_leg("RELIANCE", side, 7, 1402.33)]);
    // Groww asks 91,534 here: more than the delivery balance, less than the intraday one
    let p = post(&d, "/data/groww?book=stocks", &stock_ask("preview_basket", one("buy"), json!({"product": "CNC"})));
    assert!(p["margin_summary"]["sufficient"] == false && p["margin_summary"]["available_amount"] == 90000.0, "{p}");
    let p = post(&d, "/data/groww?book=stocks", &stock_ask("preview_basket", one("buy"), json!({"product": "MIS"})));
    assert!(p["margin_summary"]["sufficient"] == true && p["margin_summary"]["available_amount"] == 400000.0, "{p}");
    post(&d, "/data/groww?book=stocks", &stock_ask("place_basket", one("sell"), json!({"confirm": true, "product": "MIS", "stop": 100})));
    let o = sent.lock().unwrap()[0].clone();
    assert!(o["trading_symbol"] == "RELIANCE" && o["exchange"] == "NSE" && o["segment"] == "CASH" && o["product"] == "MIS" && o["quantity"] == 7 && o["price"] == 1402.3, "{o}");
    // not a product for shares, and a share Groww won't sell now
    let bad = |legs: Value, more: Value| refused(&d, "POST", "/data/groww?book=stocks", Some(&stock_ask("preview_basket", legs, more))).1;
    assert!(bad(one("buy"), json!({"product": "NRML"})).contains("CNC or MIS"));
    assert!(bad(json!([share_leg("M&M", "sell", 1, 3000.0)]), json!({})).contains("does not allow M&M to be sold"));
    d.close();
}

#[test]
fn what_groww_would_get_wrong_is_refused_before_it_is_asked() {
    let _turn = serial();
    let dir = TmpDir::new("groww-stock-refused");
    let (d, calls, _) = stock_desk(&dir, true);
    let before = calls.lock().unwrap().len();
    let bad = |legs: Value| refused(&d, "POST", "/data/groww?book=stocks", Some(&stock_ask("place_basket", legs, json!({"confirm": true})))).1;
    // the desk's lot is not Groww's: nothing goes rather than another size
    assert!(bad(json!([option_leg(1400, "buy", 250, 32.4)])).contains("One lot of RELIANCE26DEC1400CE on Groww is 500"));
    assert!(bad(json!([option_leg(1500, "buy", 500, 4.0)])).contains("no RELIANCE 2026-12-29 1500 CE"));
    assert!(bad(json!([option_leg(1400, "buy", 500, 0.0)])).contains("positive price"));
    assert!(bad(json!([option_leg(1400, "buy", 500, 32.0), share_leg("RELIANCE", "buy", 5, 1400.0)])).contains("separate orders"));
    let mut sim = option_leg(1400, "buy", 500, 32.4);
    sim["instrument"]["ws_code"] = json!("SIM:RELIANCE:2026-12-29:1400:CE");
    assert!(bad(json!([sim])).contains("simulated price"));
    let mut index = option_leg(1400, "buy", 75, 100.0);
    index["instrument"] = json!({"id": "1", "symbol": "NIFTY-Dec2026-25750-CE", "name": "NIFTY 8 DEC 25750 CALL", "segment": "FNO", "exchange": "NSE", "instrument_type": "OPT", "expiry": "2026-12-08", "strike": 25750,
        "option_type": "CE", "ws_code": "NFO:1"});
    assert!(bad(json!([index])).contains("not a stock"));
    assert_eq!(calls.lock().unwrap().len(), before);
    d.close();
}

/// Orders to Groww, and those that wait there, are placed in one file each, from the page's own request: no algo, profile, recorder or picker has a way there.
#[test]
fn only_the_page_reaches_groww_orders() {
    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()) {
            if e.is_dir() {
                walk(&e, out);
            } else if e.extension().is_some_and(|x| x == "rs") {
                out.push(e);
            }
        }
    }
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = vec![];
    for c in std::fs::read_dir(crates).unwrap().map(|e| e.unwrap().path().join("src")).filter(|p| p.is_dir()) {
        walk(&c, &mut files);
    }
    let with = |words: &[&str]| -> Vec<String> {
        let mut v: Vec<String> = files.iter().filter(|p| std::fs::read_to_string(p).is_ok_and(|t| words.iter().any(|w| t.contains(w)))).map(|p| p.strip_prefix(crates).unwrap().to_string_lossy().replace('\\', "/")).collect();
        v.sort();
        v
    };
    assert_eq!(with(&[".place_basket(", ".place_stock_orders(", ".place_order(&", ".square_off_position("]), ["app/src/groww_orders.rs", "feeds/src/groww.rs"]);
    assert_eq!(with(&["groww_order_action("]), ["app/src/groww_orders.rs", "app/src/real_trades.rs"]);
    assert_eq!(with(&[".real_action("]), ["app/src/live.rs"]);
    assert_eq!(with(&[".create_smart(", ".cancel_smart(", ".resize_gtt("]), ["app/src/real_trades.rs"]);
    assert_eq!(with(&["groww_action("]), ["app/src/desk_impl.rs", "server/src/webui.rs"]);
}
