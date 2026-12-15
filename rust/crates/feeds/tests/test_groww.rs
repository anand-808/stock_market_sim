//! tests/test_groww.py (the trader itself; the DeskState routes and order gating belong to the desk crate).
mod common;

use common::*;
use feeds::feeds::FeedResult;
use feeds::groww::*;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;

const SAMPLE_CSV: &str = "exchange,exchange_token,trading_symbol,groww_symbol,name,instrument_type,segment,series,isin,underlying_symbol,underlying_exchange_token,expiry_date,strike_price,lot_size,tick_size,freeze_quantity,is_reserved,buy_allowed,sell_allowed
NSE,10001,NIFTY08DEC25750CE,NSE-NIFTY-08Dec26-25750-CE,NIFTY CE,CE,FNO,,,NIFTY,,2026-12-08,25750,75,0.05,1800,0,1,1
NSE,10002,NIFTY08DEC25750PE,NSE-NIFTY-08Dec26-25750-PE,NIFTY PE,PE,FNO,,,NIFTY,,2026-12-08,25750,75,0.05,1800,0,1,1
NSE,10003,NIFTY08DEC26050CE,NSE-NIFTY-08Dec26-26050-CE,NIFTY CE,CE,FNO,,,NIFTY,,2026-12-08,26050,75,0.05,1800,0,1,1
NSE,10004,NIFTY08DEC25450PE,NSE-NIFTY-08Dec26-25450-PE,NIFTY PE,PE,FNO,,,NIFTY,,2026-12-08,25450,75,0.05,1800,0,1,1
";

type Calls = Arc<Mutex<Vec<(String, String, Option<Value>)>>>;

/// `_mock_groww_transport(fail_buy)`: (transport, calls, orders).
fn mock_transport(fail_buy: bool, low_balance: bool) -> (Arc<dyn GrowwHttp>, Calls, Arc<Mutex<Vec<Value>>>) {
    let calls: Calls = Arc::new(Mutex::new(vec![]));
    let orders = Arc::new(Mutex::new(Vec::<Value>::new()));
    let (c2, o2) = (calls.clone(), orders.clone());
    let http = move |method: &str,
                     url: &str,
                     _h: &[(String, String)],
                     _p: Option<&[(String, Value)]>,
                     body: Option<&Value>,
                     _t: f64|
          -> FeedResult<(u16, Map<String, Value>)> {
        c2.lock().push((method.to_string(), url.to_string(), body.cloned()));
        let ok = |v: Value| Ok((200u16, v.as_object().unwrap().clone()));
        if url.ends_with("/token/api/access") {
            return ok(json!({"status": "SUCCESS", "payload": {"token": "groww-tok-exchanged"}}));
        }
        if url.ends_with("/margins/detail/user") {
            if low_balance {
                return ok(json!({"status": "SUCCESS", "payload": {"clear_cash": 10000.0, "fno_margin_details": {"option_sell_balance_available": 10000.0}}}));
            }
            return ok(json!({"status": "SUCCESS", "payload": {"clear_cash": 125000.0, "net_margin_used": 0.0, "collateral_available": 20000.0,
                "fno_margin_details": {"net_fno_margin_used": 0.0, "option_sell_balance_available": 125000.0}}}));
        }
        if url.ends_with("/margins/detail/orders") {
            return ok(json!({"status": "SUCCESS", "payload": {"total_requirement": 91534.0}}));
        }
        if url.ends_with("/order/create") {
            let body = body.unwrap();
            if fail_buy && body["transaction_type"] == "BUY" {
                return Ok((400, json!({"status": "FAILURE", "error": {"message": "Insufficient funds for BUY wing"}}).as_object().unwrap().clone()));
            }
            let mut o = o2.lock();
            let oid = format!("GMK{:06}", o.len() + 1);
            let mut rec = body.clone();
            rec["groww_order_id"] = json!(oid);
            rec["order_status"] = json!("OPEN");
            o.push(rec);
            return ok(json!({"status": "SUCCESS", "payload": {"groww_order_id": oid, "order_status": "OPEN"}}));
        }
        if url.ends_with("/order/list") {
            return ok(json!({"status": "SUCCESS", "payload": *o2.lock()}));
        }
        Ok((404, json!({"status": "FAILURE", "message": "not found"}).as_object().unwrap().clone()))
    };
    (Arc::new(http), calls, orders)
}

fn trader(dir: &TempDir, sub: &str, http: Arc<dyn GrowwHttp>, token: Option<&str>) -> FeedResult<GrowwTrader> {
    GrowwTrader::new(GrowwOptions {
        access_token: token.map(String::from),
        cache_dir: Some(dir.path().join(sub)),
        http_request: Some(http),
        http_get_text: Some(Arc::new(|_: &str| Ok(SAMPLE_CSV.to_string()))),
        ..GrowwOptions::default()
    })
}

fn legs(v: Value) -> Vec<Map<String, Value>> {
    v.as_array().unwrap().iter().map(|l| l.as_object().unwrap().clone()).collect()
}

#[test]
fn checksum_and_token_exchange() {
    assert_eq!(generate_checksum("sec", "1700000000"), misc::util::hex(&Sha256::digest(b"sec1700000000")));
    let (http, calls, _) = mock_transport(false, false);
    let dir = TempDir::new("groww-token");
    let t = GrowwTrader::new(GrowwOptions {
        api_key: Some("key-1".into()),
        api_secret: Some("sec-1".into()),
        cache_dir: Some(dir.path().join("inst")),
        http_request: Some(http),
        http_get_text: Some(Arc::new(|_: &str| Ok(SAMPLE_CSV.to_string()))),
        ..GrowwOptions::default()
    })
    .unwrap();
    assert_eq!(t.token_status(None), "active");
    assert_eq!(t.access_token(), "groww-tok-exchanged");
    assert!(calls.lock()[0].1.ends_with("/token/api/access"));
}

#[test]
fn basket_buy_first_and_abort_before_sell_on_buy_failure() {
    // legs given SELL first; the hedge BUY wings go out before the SELL legs
    let legs = legs(json!([
        {"side": "inverse", "kind": "U", "strike": 25750, "expiry": "2026-12-08", "units": 1, "entry": 155.0},
        {"side": "inverse", "kind": "L", "strike": 25750, "expiry": "2026-12-08", "units": 1, "entry": 156.45},
        {"side": "direct", "kind": "U", "strike": 26050, "expiry": "2026-12-08", "units": 1, "entry": 46.6},
        {"side": "direct", "kind": "L", "strike": 25450, "expiry": "2026-12-08", "units": 1, "entry": 54.25},
    ]));
    let dir = TempDir::new("groww-basket");
    let (http, calls, orders) = mock_transport(false, false);
    let t = trader(&dir, "inst1", http, Some("tok-live")).unwrap();
    let res = t.place_basket(&legs, &BasketOptions::default()).unwrap();
    assert_eq!(res["ok"], true);
    assert_eq!(res["placed_count"], 4);
    let txns: Vec<Value> =
        calls.lock().iter().filter(|(_, u, _)| u.ends_with("/order/create")).map(|(_, _, b)| b.as_ref().unwrap()["transaction_type"].clone()).collect();
    assert_eq!(txns, vec![json!("BUY"), json!("BUY"), json!("SELL"), json!("SELL")]);
    assert_eq!(orders.lock()[0]["trading_symbol"], "NIFTY08DEC26050CE");
    assert_eq!(orders.lock()[2]["trading_symbol"], "NIFTY08DEC25750CE");
    assert_eq!(t.list_orders("FNO", 0, 100).unwrap().len(), 4);

    // a failed BUY leg sends no SELL leg at all
    let (http, calls, _) = mock_transport(true, false);
    let t = trader(&dir, "inst2", http, Some("tok-live")).unwrap();
    let aborted = t.place_basket(&legs, &BasketOptions::default()).unwrap();
    assert_eq!(aborted["ok"], false);
    assert_eq!(aborted["aborted_before_sell"], true);
    assert!(!calls.lock().iter().any(|(_, u, b)| u.ends_with("/order/create") && b.as_ref().unwrap()["transaction_type"] == "SELL"));
}

#[test]
fn margin_summary_blocks_when_funds_insufficient() {
    let dir = TempDir::new("groww-margin");
    let (http, _, _) = mock_transport(false, true);
    let t = trader(&dir, "inst", http, Some("tok-low")).unwrap();
    let prev = t
        .preview_basket(
            &legs(json!([
                {"side": "inverse", "kind": "U", "strike": 25750, "expiry": "2026-12-08", "units": 1, "entry": 155.0},
                {"side": "direct", "kind": "U", "strike": 26050, "expiry": "2026-12-08", "units": 1, "entry": 46.6},
            ])),
            &BasketOptions::default(),
        )
        .unwrap();
    let ms = &prev["margin_summary"];
    assert_eq!(ms["sufficient"], false);
    assert_eq!(ms["available_amount"], 10000.0);
    assert_eq!(ms["required_amount"], 91534.0);
    assert!(approx(ms["shortfall"].as_f64().unwrap(), 81534.0));
    assert!(ms["reason"].as_str().unwrap().contains("Insufficient Groww funds"));
}

#[test]
fn missing_token_is_refused_before_any_call() {
    let dir = TempDir::new("groww-none");
    let (http, calls, _) = mock_transport(false, false);
    let t = trader(&dir, "inst", http, None).unwrap();
    let err = t.user_margin().unwrap_err();
    assert!(err.is_token_expired(), "{err:?}");
    assert!(calls.lock().is_empty());
    assert_eq!(t.status()["token_status"], "missing");
}

#[test]
fn real_transport_against_a_local_server() {
    // UreqGrowwHttp: JSON body as `requests` writes json=, status and dict back, over the host's persistent agent
    let server = LocalHttp::start(Arc::new(|req: &SeenRequest| {
        let echo = json!({"status": "SUCCESS", "payload": {"method": req.method, "target": req.target,
            "body": String::from_utf8_lossy(&req.body), "auth": req.header("authorization"), "type": req.header("content-type")}});
        (201, vec![("Content-Type".into(), "application/json".into())], echo.to_string().into_bytes())
    }));
    let http = UreqGrowwHttp;
    let headers = vec![("Authorization".to_string(), "Bearer t-1".to_string()), ("Content-Type".to_string(), "application/json".to_string())];
    let params = vec![("segment".to_string(), json!("FNO"))];
    let body = json!({"trading_symbol": "X", "quantity": 75, "price": 10.5});
    let (status, data) = http.request("POST", &server.url("/v1/order/create"), &headers, Some(&params), Some(&body), 5.0).unwrap();
    assert_eq!(status, 201);
    let p = &data["payload"];
    assert_eq!(p["method"], "POST");
    assert_eq!(p["target"], "/v1/order/create?segment=FNO");
    assert_eq!(p["body"], "{\"trading_symbol\": \"X\", \"quantity\": 75, \"price\": 10.5}");
    assert_eq!(p["auth"], "Bearer t-1");
    assert_eq!(p["type"], "application/json");
}
