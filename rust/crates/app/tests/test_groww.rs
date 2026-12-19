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

/// `_mock_groww_transport()`: the transport and the URLs it was called with.
fn mock_transport() -> (Arc<dyn GrowwHttp>, Calls) {
    let calls: Calls = Arc::default();
    let orders = Arc::new(Mutex::new(Vec::<Value>::new()));
    let c2 = calls.clone();
    let http = move |_m: &str, url: &str, _h: &[(String, String)], _p: Option<&[(String, Value)]>, body: Option<&Value>, _t: f64| -> FeedResult<(u16, Map<String, Value>)> {
        c2.lock().unwrap().push(url.to_string());
        let ok = |v: Value| Ok((200u16, v.as_object().unwrap().clone()));
        let mut orders = orders.lock().unwrap();
        if url.ends_with("/token/api/access") {
            return ok(json!({"status": "SUCCESS", "payload": {"token": "groww-tok-exchanged"}}));
        }
        if url.ends_with("/margins/detail/user") {
            return ok(json!({"status": "SUCCESS", "payload": {"clear_cash": 125000.0, "net_margin_used": 0.0, "collateral_available": 20000.0,
                "fno_margin_details": {"net_fno_margin_used": 0.0, "option_sell_balance_available": 125000.0}}}));
        }
        if url.ends_with("/margins/detail/orders") {
            return ok(json!({"status": "SUCCESS", "payload": {"total_requirement": 91534.0}}));
        }
        if url.ends_with("/order/create") {
            let oid = format!("GMK{:06}", orders.len() + 1);
            let mut rec = body.unwrap().clone();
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
    (Arc::new(http), calls)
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
    let d = desk_with(&dir, 7, DeskOptions { skip_broker_restore: true, groww_factory: Some(factory(http)), live_orders: true, ..Default::default() });
    // connecting Groww leaves the market data broker on INDstocks
    let snap = post(&d, "/data/groww", &json!({"action": "connect", "access_token": "tok-groww"}));
    assert!(snap["status"]["connected"] == true && snap["margin"]["clear_cash"] == 125000.0, "{snap}");
    assert_eq!(get(&d, "/data/broker")["broker"], "indstocks");

    let prev = post(&d, "/data/groww", &json!({"action": "preview_basket", "legs": legs()}));
    let sides: Vec<&str> = prev["orders"].as_array().unwrap().iter().map(|o| s(&o["transaction_type"])).collect();
    assert_eq!(sides, ["BUY", "SELL"]);
    assert_eq!(prev["required_margin"]["total_requirement"], 91534.0);
    let ms = &prev["margin_summary"];
    assert!(ms["sufficient"] == true && ms["available_amount"] == 125000.0 && ms["required_amount"] == 91534.0);
    assert!(approx(f(&ms["surplus"]), 33466.0));

    let placed = post(&d, "/data/groww", &json!({"action": "place_basket", "confirm": true, "legs": legs()}));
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
    let on = desk_with(&dir, 7, DeskOptions { skip_broker_restore: true, groww_factory: Some(factory(http)), live_orders: true, ..Default::default() });
    post(&on, "/data/groww", &json!({"action": "connect", "access_token": "tok-groww"}));
    let (status, err) = refused(&on, "POST", "/data/groww", Some(&json!({"action": "place_basket", "legs": one})));
    assert!(status == 400 && err.contains("not confirmed"), "{err}");
    assert!(!order_calls(&calls));
    assert_eq!(post(&on, "/data/groww", &json!({"action": "place_basket", "confirm": true, "legs": one}))["execution"]["ok"], true);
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
