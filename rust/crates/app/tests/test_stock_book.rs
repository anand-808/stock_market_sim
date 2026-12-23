//! The Stocks side's simulator over the desk's HTTP calls: orders at live prices, the gateway's figures, GTTs on the
//! stock's own price, stops watched with no page open, one book whichever index is picked, and the F&O side untouched.
mod common;

use std::collections::HashMap;
use std::sync::Arc;

use app::feed::DeskFeed;
use app::state::{DeskOptions, DeskState};
use chrono::NaiveDate;
use common::*;
use dcore::clock::Dt;
use dcore::model::ChainFrame;
use feeds::feeds::{FeedResult, SyntheticFeed, SyntheticOptions};
use parking_lot::Mutex;
use serde_json::{json, Value};
use server::hosted::{HostedDesks, HostedIndex};
use server::webui::ServerOptions;
use server::Desk;

type Prices = Arc<Mutex<HashMap<String, f64>>>;

/// A live feed whose prices the test sets, by contract. Reliance's share is on its F&O list.
struct Feed {
    frame: ChainFrame,
    prices: Prices,
}

fn share() -> Value {
    json!({"id": "2885", "symbol": "RELIANCE", "name": "RELIANCE INDUSTRIES LTD", "segment": "EQUITY", "exchange": "NSE", "ws_code": "NSE:2885", "rest_code": "NSE_2885"})
}

fn call_at(strike: i64) -> Value {
    json!({"id": format!("8{strike}"), "symbol": format!("RELIANCE-Dec2026-{strike}-CE"), "name": format!("RELIANCE 29 DEC {strike} CALL"), "segment": "FNO", "exchange": "NSE", "instrument_type": "OPT", "expiry": "2026-12-29",
           "strike": strike, "option_type": "CE", "ws_code": format!("NFO:8{strike}"), "rest_code": format!("NFO_8{strike}"), "lot_size": 500.0})
}

fn bank() -> Value {
    json!({"id": "91001", "symbol": "BANKNIFTY-Dec2026-59500-PE", "name": "BANKNIFTY 29 DEC 59500 PUT", "segment": "FNO", "exchange": "NSE", "instrument_type": "OPT", "expiry": "2026-12-29", "strike": 59500, "option_type": "PE",
           "ws_code": "NFO:91001", "rest_code": "NFO_91001"})
}

impl DeskFeed for Feed {
    fn name(&self) -> String {
        "indstocks".into()
    }
    fn fetch_frame(&self, now: &Dt) -> FeedResult<ChainFrame> {
        Ok(ChainFrame { ts: *now, ..self.frame.clone() })
    }
    fn status(&self) -> Value {
        json!({})
    }
    fn token_status(&self) -> Option<String> {
        Some("active".into())
    }
    fn fetch_quote(&self, instrument: &Value) -> FeedResult<Value> {
        let code = instrument["ws_code"].as_str().or(instrument.as_str()).unwrap_or("").to_string();
        let px = self.prices.lock().get(&code).copied().ok_or_else(|| feeds::feeds::BrokerError::NotImplemented("no quote".into()))?;
        let mut q = if instrument.is_object() { instrument.clone() } else { json!({}) };
        q["ltp"] = json!(px);
        Ok(q)
    }
    fn fno_stocks(&self) -> Option<FeedResult<Vec<feeds::stock_chain::FnoStock>>> {
        let equity = Arc::new(feeds::feeds::Instrument::Dict(share().as_object().unwrap().clone()));
        let expiries = [NaiveDate::from_ymd_opt(2026, 12, 29).unwrap()].into_iter().collect();
        Some(Ok(vec![feeds::stock_chain::FnoStock { symbol: "RELIANCE".into(), key: "RELIANCE".into(), equity, expiries, lot_size: Some(500.0) }]))
    }
}

fn live_desk(dir: &TmpDir, clock: &TestClock) -> (Arc<DeskState>, Prices) {
    let d = desk_with(dir, 7, DeskOptions { skip_broker_restore: true, ..clock.options() });
    let frame = SyntheticFeed::new(SyntheticOptions { spot: 24000.0, seed: 7, ..Default::default() }).frame(&d.now());
    let prices: Prices = Arc::new(Mutex::new(HashMap::from([("NSE:2885".to_string(), 2955.0), ("NFO:82960".to_string(), 40.0), ("NFO:83000".to_string(), 22.0), ("NFO:91001".to_string(), 410.0)])));
    d.with_inner(|g| g.live_feed = Some(Arc::new(Feed { frame, prices: prices.clone() })));
    (d, prices)
}

const BOOK: &str = "/data/simlab?book=stocks";

fn act(d: &DeskState, mut body: Value) -> Value {
    body["book"] = json!("stocks");
    post(d, BOOK, &body)
}

fn leg(inst: Value, side: &str, qty: i64, entry: f64) -> Value {
    json!({"instrument": inst, "side": side, "qty": qty, "entry": entry})
}

/// One beat of the background work, and the check it started.
fn beat(d: &DeskState, wall: f64) {
    d.background_tick_at(Some(wall)).unwrap();
    for _ in 0..400 {
        std::thread::sleep(std::time::Duration::from_millis(5));
        if d.outright_check_idle() {
            break;
        }
    }
}

#[test]
fn a_stock_order_opens_in_the_stock_book_and_the_index_book_is_not_touched() {
    let dir = TmpDir::new("stock-book-order");
    let clock = TestClock::new(at(2026, 12, 22, 10, 0));
    let (d, prices) = live_desk(&dir, &clock);
    let fno = get(&d, "/data/simlab");

    let s = act(&d, json!({"action": "execute", "title": "Buy RELIANCE call", "legs": [leg(call_at(2960), "buy", 1000, 39.0)], "sl_gd": -10000, "target_gd": 20000, "trailing_sl": true, "advice": {"via": "gateway"}}));
    let p = &s["positions"][0];
    assert_eq!((p["trade_id"].clone(), p["legs"][0]["entry"].clone(), p["legs"][0]["units"].clone()), (s["trade_id"].clone(), json!(40.0), json!(2.0)), "at the price now, not the one sent");
    assert_eq!((p["sl_gd"].clone(), p["target_gd"].clone(), p["trailing_sl"].clone(), p["spot"].clone()), (json!(-10000.0), json!(20000.0), json!(true), json!(2955.0)));
    assert!(f(&p["net_greeks"]["delta"]) > 100.0, "{}", p["net_greeks"]);

    // the F&O simulator is as it was, and the trade reads the same from both
    let now = get(&d, "/data/simlab");
    assert_eq!((now["positions"].clone(), now["curve"].clone(), now["gtts"].clone()), (fno["positions"].clone(), fno["curve"].clone(), fno["gtts"].clone()));
    assert_eq!(now["outrights"]["positions"][0]["book"], "stocks");
    assert!(!get(&d, BOOK)["positions"].to_string().contains("NIFTY"));

    // an option on an index is refused here, and stays on the F&O side
    let (status, msg) = refused(&d, "POST", BOOK, Some(&json!({"book": "stocks", "action": "execute", "legs": [leg(bank(), "buy", 30, 410.0)]})));
    assert!(status == 400 && msg.contains("F&O side"), "{msg}");
    post(&d, "/data/simlab", &json!({"action": "outright_execute", "instrument": bank(), "side": "sell", "qty": 30}));
    assert_eq!(get(&d, BOOK)["positions"].as_array().unwrap().len(), 1);

    // the F&O side's Clear leaves the stock trade
    post(&d, "/data/simlab", &json!({"action": "clear"}));
    assert_eq!(get(&d, BOOK)["positions"].as_array().unwrap().len(), 1);

    // an exit is made at the price now
    prices.lock().insert("NFO:82960".into(), 45.0);
    let s = act(&d, json!({"action": "exit_position", "trade_id": p["trade_id"]}));
    assert_eq!((s["positions"][0]["status"].clone(), s["positions"][0]["total_pnl"].clone()), (json!("exited"), json!(5000.0)));
    let s = act(&d, json!({"action": "undo_exit"}));
    assert_eq!(s["positions"][0]["status"], "open");
    // an emptied box takes the stop off
    let s = act(&d, json!({"action": "set_levels", "trade_id": p["trade_id"], "sl_gd": "", "target_gd": 30000}));
    assert!(s["positions"][0]["sl_gd"].is_null() && f(&s["positions"][0]["target_gd"]) == 30000.0);
    let (status, msg) = refused(&d, "POST", BOOK, Some(&json!({"book": "stocks", "action": "launch"})));
    assert!(status == 400 && msg.contains("unknown"), "{msg}");
}

#[test]
fn the_gateways_figures_for_a_stock_order() {
    let dir = TmpDir::new("stock-book-preview");
    let clock = TestClock::new(at(2026, 12, 22, 10, 0));
    let (d, _) = live_desk(&dir, &clock);
    let ask = |legs: Vec<Value>, extra: Value| {
        let mut b = json!({"action": "preview", "legs": legs, "holding": "intraday"});
        for (k, v) in extra.as_object().unwrap() {
            b[k] = v.clone();
        }
        act(&d, b)
    };
    let one = ask(vec![leg(call_at(2960), "buy", 500, 40.0)], json!({}));
    assert_eq!((f(&one["max_loss"]), one["max_profit"].is_null(), f(&one["net_premium"])), (-20000.0, true, -20000.0));
    let (sl, target) = (f(&one["sl_gd"]), f(&one["target_gd"]));
    assert!(sl < 0.0 && sl > -20000.0 && target > 0.0, "{one}");
    let l = &one["levels"];
    // a call loses when the stock falls: its stop is below the price now and its target above
    assert!(f(&l["nifty_sl"]) < 2955.0 && f(&l["nifty_target"]) > 2955.0 && f(&l["swing_points"]) > 5.0, "{l}");
    let o = &one["odds"];
    for k in ["prob_profit", "prob_sl", "prob_target"] {
        assert!((0.0..=1.0).contains(&f(&o[k])), "{k}: {o}");
    }
    assert!(f(&o["worst_case"]) < 0.0 && f(&o["worst_case"]) >= -20000.0, "{o}");
    // bought or sold at a fair price, an order comes to about its charges on average
    let sold = ask(vec![leg(call_at(2960), "sell", 500, 40.0)], json!({}));
    for v in [&one, &sold] {
        assert!((f(&v["odds"]["expected_value"]) + f(&v["levels"]["costs"])).abs() < 150.0, "{v}");
    }
    // a stop further away is hit less often
    let far = ask(vec![leg(call_at(2960), "buy", 500, 40.0)], json!({"sl_gd": 2.0 * sl}));
    assert!(f(&far["odds"]["prob_sl"]) < f(&o["prob_sl"]));
    // a longer hold moves more
    let swing = ask(vec![leg(call_at(2960), "buy", 500, 40.0)], json!({"holding": "swing"}));
    assert!(f(&swing["levels"]["swing_points"]) > f(&l["swing_points"]));

    let spread = ask(vec![leg(call_at(2960), "buy", 500, 40.0), leg(call_at(3000), "sell", 500, 22.0)], json!({}));
    assert_eq!((f(&spread["max_loss"]), f(&spread["max_profit"])), (-9000.0, 11000.0));
    let shares = ask(vec![leg(share(), "buy", 10, 2955.0)], json!({}));
    assert_eq!((f(&shares["margin_required"]), shares["levels"]["usual_iv"].clone()), (29550.0, json!(true)));

    // nothing was opened by asking
    assert!(get(&d, BOOK)["positions"].as_array().unwrap().is_empty());
    // the share has no price: the order still has its limits, and says why there are no levels
    let dir = TmpDir::new("stock-book-blind");
    let (d, prices) = live_desk(&dir, &clock);
    prices.lock().remove("NSE:2885");
    let blind = act(&d, json!({"action": "preview", "legs": [leg(call_at(2960), "buy", 500, 40.0)], "holding": "intraday"}));
    assert!(blind["sl_gd"].is_null() && blind["why"].as_str().unwrap().contains("RELIANCE") && f(&blind["max_loss"]) == -20000.0, "{blind}");
    let (status, _) = refused(&d, "POST", BOOK, Some(&json!({"book": "stocks", "action": "preview", "legs": [leg(call_at(2960), "buy", 500, 0.0)]})));
    assert_eq!(status, 400);
}

#[test]
fn stops_and_waiting_orders_are_watched_with_no_page_open() {
    let dir = TmpDir::new("stock-book-watch");
    let clock = TestClock::new(at(2026, 12, 22, 10, 0));
    let (d, prices) = live_desk(&dir, &clock);
    // nothing is open: only the waiting order keeps the watch going, on the share's own price
    let s = act(&d, json!({"action": "place_gtt", "title": "Buy RELIANCE 3000 call", "instrument": call_at(3000), "side": "buy", "qty": 500, "trigger_type": "spot_above", "trigger_value": 2980, "sl_gd": -4000, "target_gd": 9000}));
    assert_eq!(s["gtts"][0]["status"], "pending");
    beat(&d, 1000.0);
    assert!(get(&d, BOOK)["positions"].as_array().unwrap().is_empty());
    prices.lock().extend([("NSE:2885".to_string(), 2985.0), ("NFO:83000".to_string(), 30.0)]);
    clock.advance_minutes(1);
    beat(&d, 1060.0);
    let s = get(&d, BOOK);
    let p = &s["positions"][0];
    assert_eq!((s["gtts"][0]["status"].clone(), p["legs"][0]["entry"].clone(), p["sl_gd"].clone()), (json!("triggered"), json!(30.0), json!(-4000.0)), "{s}");

    // a spread's stop is on the basket
    let id = act(&d, json!({"action": "execute", "title": "Spread", "legs": [leg(call_at(2960), "buy", 500, 40.0), leg(call_at(3000), "sell", 500, 30.0)], "sl_gd": -3000}))["trade_id"].clone();
    prices.lock().insert("NFO:82960".into(), 33.0);
    clock.advance_minutes(1);
    beat(&d, 1120.0);
    let s = get(&d, BOOK);
    let b = s["positions"].as_array().unwrap().iter().find(|x| x["trade_id"] == id).unwrap();
    assert_eq!((b["status"].clone(), b["total_pnl"].clone(), b["level_status"].clone()), (json!("exited"), json!(-3500.0), json!("sl_hit")), "{b}");
    assert_eq!(s["positions"][0]["status"], "open", "the other trade stays");

    // switched off on the Stocks side only
    act(&d, json!({"action": "set_auto_exit", "auto_exit": false}));
    assert_eq!(get(&d, "/data/simlab")["auto_exit_on_levels"], true);
    prices.lock().insert("NFO:83000".into(), 10.0);
    clock.advance_minutes(1);
    beat(&d, 1180.0);
    assert_eq!(get(&d, BOOK)["positions"][0]["status"], "open");
    act(&d, json!({"action": "set_auto_exit", "auto_exit": true}));
    assert_eq!(get(&d, BOOK)["positions"][0]["status"], "exited");
}

#[test]
fn stock_trades_left_in_another_indexs_engine_come_over_once_and_whole() {
    let (dir, dir2) = (TmpDir::new("stock-book-main"), TmpDir::new("stock-book-engine"));
    let clock = TestClock::new(at(2026, 12, 22, 10, 0));
    let (main, _) = live_desk(&dir, &clock);
    let (engine, _) = live_desk(&dir2, &clock);
    act(&main, json!({"action": "execute", "title": "Buy RELIANCE", "legs": [leg(share(), "buy", 10, 2955.0)]}));
    // made the way the program before this one made them, with Bank Nifty picked
    post(&engine, "/data/simlab", &json!({"action": "outright_execute", "instrument": call_at(2960), "side": "buy", "qty": 500, "sl_rs": 5000, "target_rs": 10000, "title": "Buy RELIANCE call"}));
    post(&engine, "/data/simlab", &json!({"action": "outright_execute", "instrument": bank(), "side": "sell", "qty": 30, "title": "Sell BANKNIFTY put"}));
    let was = get(&engine, "/data/simlab")["outrights"]["positions"][0].clone();

    let opts = ServerOptions { internal_key: Some("k".repeat(40)), ..Default::default() };
    let srv = Arc::new(server::make_server(engine.clone(), "127.0.0.1", 0, None, opts).unwrap());
    let port = srv.server_address().port();
    let s2 = srv.clone();
    let thread = std::thread::spawn(move || s2.serve_forever());
    let hosted = |key: &str| HostedDesks { entries: vec![HostedIndex { key: "banknifty".into(), label: "Bank Nifty".into(), host: "127.0.0.1".into(), port }], internal_key: key.into() };

    // a wrong secret: nothing comes, nothing goes
    assert_eq!(main.gather_stock_trades(&hosted("no")), 0);
    let session = dir.join("session.json");
    main.set_session_path(None);
    // not saved here yet, so the engine keeps showing its own
    assert_eq!(main.gather_stock_trades(&hosted(&"k".repeat(40))), 1);
    assert_eq!(get(&engine, BOOK)["positions"].as_array().unwrap().len(), 1);
    main.set_session_path(Some(session.clone()));
    assert_eq!(main.gather_stock_trades(&hosted(&"k".repeat(40))), 0, "already here");
    assert!(get(&engine, BOOK)["positions"].as_array().unwrap().is_empty());
    assert_eq!(main.gather_stock_trades(&hosted(&"k".repeat(40))), 0);

    let s = get(&main, BOOK);
    assert_eq!(s["positions"].as_array().unwrap().len(), 2, "{}", s["positions"]);
    let now = get(&main, "/data/simlab")["outrights"]["positions"][1].clone();
    for k in ["title", "instrument", "side", "qty", "entry", "last", "opened_at", "sl_price", "target_price", "status", "price_source", "advice"] {
        assert_eq!(now[k], was[k], "{k}");
    }
    // the engine's own trade is still there
    let left = get(&engine, "/data/simlab")["outrights"]["positions"].clone();
    assert_eq!((left.as_array().unwrap().len(), left[0]["title"].clone()), (1, json!("Sell BANKNIFTY put")));
    // and a restart of the main desk keeps both
    let again = desk_with(&TmpDir::new("stock-book-again"), 7, DeskOptions { skip_broker_restore: true, ..clock.options() });
    assert!(again.restore_session(&session, &|_| Ok(())));
    assert_eq!(get(&again, BOOK)["positions"].as_array().unwrap().len(), 2);
    srv.shutdown();
    srv.server_close();
    let _ = thread.join();
}

/// The Stocks side's journal is the Stocks simulator and the stock algo, and the F&O side's has none of it.
#[test]
fn each_side_has_its_own_journal() {
    let dir = TmpDir::new("stock-journal");
    let clock = TestClock::new(at(2026, 12, 21, 11, 0));
    let (d, prices) = live_desk(&dir, &clock);
    let buy = |title: &str, advice: Value| {
        let v = post(&d, "/data/simlab?book=stocks", &json!({"action": "execute", "book": "stocks", "title": title, "advice": advice, "legs": [{"instrument": share(), "side": "buy", "qty": 10, "entry": 1400.0}]}));
        s(&v["trade_id"]).to_string()
    };
    let mine = buy("Buy RELIANCE", json!({"why": "breakout"}));
    let pick = buy("Learned picker · RELIANCE · Energy · long call", json!({}));
    assert_eq!(get(&d, "/data/journal?days=7&book=stocks")["entries"], json!([]), "open trades wait");
    prices.lock().insert("NSE:2885".into(), 1420.0);
    for id in [&mine, &pick] {
        post(&d, "/data/simlab?book=stocks", &json!({"action": "exit_position", "book": "stocks", "trade_id": id}));
    }
    post(&d, "/data/simlab?book=stocks", &json!({"action": "journal_note", "book": "stocks", "trade_id": mine, "note": "sold too early"}));
    let j = get(&d, "/data/journal?days=7&book=stocks");
    let e = j["entries"].as_array().unwrap();
    assert_eq!(e.len(), 2, "{j}");
    let a = e.iter().find(|x| x["id"] == mine.as_str()).unwrap();
    assert!(a["why"] == "breakout" && a["note"] == "sold too early" && a["group"] == "own" && a["day"] == "2026-12-21" && a["editable"] == true, "{a}");
    let b = e.iter().find(|x| x["id"] == pick.as_str()).unwrap();
    assert!(b["group"] == "pick" && b["signal"] == "Learned picker", "{b}");
    assert_eq!(f(&j["total"]["net"]), f(&a["net"]) + f(&b["net"]));
    assert!(get(&d, "/data/journal?days=7")["entries"].as_array().unwrap().iter().all(|x| x["source"] != "simulator"));
    // and what happened while away says which side it is on
    post(&d, "/data/simlab?book=stocks", &json!({"action": "remove_position", "book": "stocks", "trade_id": pick}));
    d.with_inner(|g| assert!(g.away_log.last().unwrap()["book"] == "stocks"));
    d.close();
}
