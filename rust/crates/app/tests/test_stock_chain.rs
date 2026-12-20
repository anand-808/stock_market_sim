//! The stock option chain on the desk: simulated without a broker, live through a feed that can fetch one, and
//! orders from it opening simulator trades priced by their own quotes.

mod common;

use std::sync::Arc;

use app::feed::DeskFeed;
use chrono::NaiveDate;
use app::state::DeskOptions;
use common::*;
use dcore::clock::Dt;
use dcore::model::ChainFrame;
use feeds::feeds::{FeedResult, SyntheticFeed, SyntheticOptions};
use serde_json::{json, Value};

/// A live feed whose stock chain is a fixed answer (the desk's own frame is the practice market's).
struct StockFeed {
    frame: ChainFrame,
}

impl DeskFeed for StockFeed {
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
        let mut q = instrument.clone();
        q["ltp"] = json!(if instrument["segment"] == "EQUITY" { 2955.0 } else { 31.5 });
        Ok(q)
    }
    fn fno_stocks(&self) -> Option<FeedResult<Vec<feeds::stock_chain::FnoStock>>> {
        let eq = feeds::feeds::Instrument::Dict(
            json!({"id": "2885", "symbol": "RELIANCE", "name": "RELIANCE INDUSTRIES LTD", "segment": "EQUITY", "exchange": "NSE",
                   "ws_code": "NSE:2885", "rest_code": "NSE_2885"})
            .as_object()
            .unwrap()
            .clone(),
        );
        let expiries = [NaiveDate::from_ymd_opt(2026, 12, 29).unwrap(), NaiveDate::from_ymd_opt(2027, 1, 26).unwrap()].into_iter().collect();
        Some(Ok(vec![feeds::stock_chain::FnoStock { symbol: "RELIANCE".into(), key: "RELIANCE".into(), equity: Arc::new(eq), expiries, lot_size: Some(500.0) }]))
    }
    fn stock_chain(&self, symbol: &str, expiry: Option<NaiveDate>, each_side: i64) -> Option<FeedResult<Value>> {
        let inst = json!({"id": "80006", "symbol": "RELIANCE-2026-12-29-2960-CE", "name": "RELIANCE 2960 CE", "segment": "FNO",
                          "exchange": "NSE", "instrument_type": "OPT", "expiry": "2026-12-29", "strike": 2960.0, "option_type": "CE",
                          "ws_code": "NFO:80006", "rest_code": "NFO_80006", "lot_size": 500.0});
        Some(Ok(json!({"symbol": symbol, "expiry": expiry.map(|e| e.to_string()), "each_side": each_side, "source": "indstocks",
                       "rows": [{"strike": 2960.0, "ce": {"ltp": 31.5, "instrument": inst}, "pe": null}]})))
    }
}

fn practice_frame(d: &app::state::DeskState) -> ChainFrame {
    SyntheticFeed::new(SyntheticOptions { spot: 24000.0, seed: 7, ..Default::default() }).frame(&d.now())
}

#[test]
fn simulated_chain_without_a_broker_and_orders_from_it() {
    let dir = TmpDir::new("stock-chain-sim");
    let clock = TestClock::new(at(2026, 12, 21, 10, 0));
    let d = desk_with(&dir, 7, DeskOptions { skip_broker_restore: true, ..clock.options() });

    let list = get(&d, "/data/fno_stocks");
    assert_eq!((list["live"].as_bool(), list["stocks"].as_array().map(Vec::len)), (Some(false), Some(0)));
    assert!(list["hint"].as_str().unwrap().contains("simulated"));

    // no price typed and no broker: the page is told to type one; a live chain is refused with the way out
    let (status, msg) = refused(&d, "GET", "/data/stock_chain?symbol=RELIANCE", None);
    assert_eq!(status, 400);
    assert!(msg.contains("price"), "{msg}");
    let (status, msg) = refused(&d, "GET", "/data/stock_chain?symbol=RELIANCE&mode=live", None);
    assert!(status == 400 && msg.contains("Simulated"), "{msg}");
    let (status, _) = refused(&d, "GET", "/data/stock_chain?symbol=REL%3BIANCE&spot=10", None);
    assert_eq!(status, 400);

    let v = get(&d, "/data/stock_chain?symbol=reliance&spot=2955&iv=25&strikes=10");
    assert_eq!((v["mode"].as_str(), v["source"].as_str(), v["symbol"].as_str()), (Some("sim"), Some("simulated"), Some("RELIANCE")));
    assert_eq!(v["expiry"], "2026-12-29");
    assert_eq!(v["expiries_from"], "estimated");
    assert_eq!(v["rows"].as_array().unwrap().len(), 21);
    assert!(approx(f(&v["sim_iv"]), 0.25));
    let atm = v["rows"].as_array().unwrap().iter().find(|r| r["strike"] == v["atm_strike"]).unwrap().clone();
    let ce = atm["ce"].clone();

    // the quote of a simulated contract is its chain price
    let code = ce["instrument"]["ws_code"].as_str().unwrap().to_string();
    let q = get(&d, &format!("/data/quote?code={}", code.replace(':', "%3A")));
    assert_eq!(q["ltp"], ce["ltp"]);

    // an order from the chain opens a simulator trade at that price, marked as simulated
    let s = post(&d, "/data/simlab", &json!({"action": "outright_execute", "instrument": ce["instrument"], "side": "sell", "qty": 500, "title": "Sell RELIANCE CE"}));
    let p = &s["outrights"]["positions"][0];
    assert_eq!((p["status"].as_str(), p["price_source"].as_str(), p["side"].as_str()), (Some("open"), Some("sim"), Some("sell")), "{p}");
    assert_eq!(p["entry"], ce["ltp"]);

    // a week on, the refresh reprices it by time alone: the sold call is worth less
    clock.advance_minutes(6 * 24 * 60);
    let s = post(&d, "/data/simlab", &json!({"action": "outright_refresh"}));
    let p = &s["outrights"]["positions"][0];
    assert!(f(&p["last"]) < f(&ce["ltp"]) && f(&p["pnl"]) > 0.0, "{p}");
    assert_eq!(p["price_source"], "sim");
}

#[test]
fn live_chain_through_the_feed_and_simulated_on_its_stock_list() {
    let dir = TmpDir::new("stock-chain-live");
    let clock = TestClock::new(at(2026, 12, 21, 10, 0));
    let d = desk_with(&dir, 7, DeskOptions { skip_broker_restore: true, ..clock.options() });
    let frame = practice_frame(&d);
    d.with_inner(|g| g.live_feed = Some(Arc::new(StockFeed { frame })));

    let list = get(&d, "/data/fno_stocks");
    assert_eq!((list["live"].as_bool(), list["count"].as_i64()), (Some(true), Some(1)));
    assert_eq!(list["stocks"][0]["symbol"], "RELIANCE");
    assert_eq!(list["stocks"][0]["lot_size"], 500.0);

    // with a feed that fetches stock chains, live is the default
    let v = get(&d, "/data/stock_chain?symbol=RELIANCE&expiry=2027-01-26&strikes=20");
    assert_eq!((v["mode"].as_str(), v["expiry"].as_str(), v["each_side"].as_i64()), (Some("live"), Some("2027-01-26"), Some(20)));
    let inst = v["rows"][0]["ce"]["instrument"].clone();
    let s = post(&d, "/data/simlab", &json!({"action": "outright_execute", "instrument": inst, "side": "buy", "qty": 500}));
    let p = &s["outrights"]["positions"][0];
    assert_eq!((p["price_source"].as_str(), f(&p["entry"])), (Some("live"), 31.5), "{p}");

    // simulated on the broker's stock list: its spot, expiries and lot size
    let v = get(&d, "/data/stock_chain?symbol=RELIANCE&mode=sim");
    assert_eq!((v["mode"].as_str(), v["spot_from"].as_str(), v["expiries_from"].as_str()), (Some("sim"), Some("live"), Some("broker")));
    assert!(approx(f(&v["spot"]), 2955.0));
    assert_eq!(v["expiries"], json!(["2026-12-29", "2027-01-26"]));
    assert_eq!(v["rows"][0]["ce"]["instrument"]["lot_size"], 500.0);
}
