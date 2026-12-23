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

/// A feed whose one quote the test sets, and which counts how often it is asked.
struct QuoteFeed {
    frame: ChainFrame,
    quote: Arc<parking_lot::Mutex<Value>>,
    asked: Arc<std::sync::atomic::AtomicUsize>,
}

impl DeskFeed for QuoteFeed {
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
        self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let q = self.quote.lock().clone();
        if q.is_null() {
            return Err(feeds::feeds::BrokerError::NotImplemented("no quote".into()));
        }
        let mut out = if instrument.is_object() { instrument.clone() } else { json!({"ws_code": instrument}) };
        for (k, v) in q.as_object().unwrap() {
            out[k] = v.clone();
        }
        Ok(out)
    }
}

fn reliance_call() -> Value {
    json!({"id": "80006", "name": "RELIANCE 2960 CE", "segment": "FNO", "exchange": "NSE", "instrument_type": "OPT", "expiry": "2026-12-29",
           "strike": 2960.0, "option_type": "CE", "ws_code": "NFO:80006", "rest_code": "NFO_80006", "lot_size": 500.0})
}

type Quoted = (Arc<app::state::DeskState>, Arc<parking_lot::Mutex<Value>>, Arc<std::sync::atomic::AtomicUsize>);

fn quoted_desk(dir: &TmpDir, clock: &TestClock, quote: Value) -> Quoted {
    let d = desk_with(dir, 7, DeskOptions { skip_broker_restore: true, ..clock.options() });
    let quote = Arc::new(parking_lot::Mutex::new(quote));
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let feed = QuoteFeed { frame: practice_frame(&d), quote: quote.clone(), asked: asked.clone() };
    d.with_inner(|g| g.live_feed = Some(Arc::new(feed)));
    (d, quote, asked)
}

#[test]
fn the_order_box_gets_the_servers_time_and_whether_the_market_is_open() {
    let dir = TmpDir::new("order-quote");
    let clock = TestClock::new(at(2026, 12, 22, 10, 0));
    let (d, _, _) = quoted_desk(&dir, &clock, json!({"ltp": 31.5, "bid": 31.2, "ask": 31.8}));
    let q = get(&d, "/data/quote?code=NFO%3A80006");
    assert_eq!((q["ltp"].as_f64(), q["market_open"].as_bool()), (Some(31.5), Some(true)), "{q}");
    assert!(q["now"].as_str().unwrap().starts_with("2026-12-22T10:00"), "{q}");
    clock.advance_minutes(8 * 60);
    assert_eq!(get(&d, "/data/quote?code=NFO%3A80006")["market_open"], false);
}

#[test]
fn a_trade_opens_at_the_middle_price_or_at_the_price_typed() {
    let dir = TmpDir::new("order-price");
    let clock = TestClock::new(at(2026, 12, 22, 10, 0));
    // the last trade is old and far off: the buying and selling prices are what it trades at
    let (d, quote, _) = quoted_desk(&dir, &clock, json!({"ltp": 40.0, "bid": 31.2, "ask": 31.8}));
    let order = |extra: Value| {
        let mut b = json!({"action": "outright_execute", "instrument": reliance_call(), "side": "buy", "qty": 1000, "price": 30.0});
        for (k, v) in extra.as_object().unwrap() {
            b[k] = v.clone();
        }
        b
    };
    let find = |s: &Value| s["outrights"]["positions"].as_array().unwrap().iter().find(|p| p["trade_id"] == s["trade_id"]).unwrap().clone();

    let s = post(&d, "/data/simlab", &order(json!({"sl_rs": 5000, "target_rs": 10000})));
    let p = find(&s);
    assert_eq!((f(&p["entry"]), p["price_source"].as_str()), (31.5, Some("live")), "{p}");
    // rupees on the whole order, worked out on the price it opened at
    assert_eq!((f(&p["sl_price"]), f(&p["target_price"])), (26.5, 41.5), "{p}");
    assert_eq!(p["instrument"]["lot_size"], 500.0);

    let p = find(&post(&d, "/data/simlab", &order(json!({"price_typed": true, "sl_rs": 5000}))));
    assert_eq!((f(&p["entry"]), f(&p["sl_price"])), (30.0, 25.0), "a typed price is kept: {p}");
    // a stop past a price of zero can never be reached, so there is none
    let p = find(&post(&d, "/data/simlab", &order(json!({"sl_rs": 40000}))));
    assert!(p["sl_price"].is_null(), "{p}");
    // sold: the stop sits above
    let p = find(&post(&d, "/data/simlab", &order(json!({"side": "sell", "sl_rs": 5000, "target_rs": 10000}))));
    assert_eq!((f(&p["sl_price"]), f(&p["target_price"])), (36.5, 21.5), "{p}");
    // no feed answer: the price sent is the entry, and says so
    *quote.lock() = Value::Null;
    let p = find(&post(&d, "/data/simlab", &order(json!({}))));
    assert_eq!((f(&p["entry"]), p["price_source"].as_str()), (30.0, Some("manual")), "{p}");
}

#[test]
fn the_server_watches_stops_on_its_own_and_never_on_yesterdays_close() {
    let dir = TmpDir::new("order-watch");
    let clock = TestClock::new(at(2026, 12, 22, 10, 0));
    let (d, quote, asked) = quoted_desk(&dir, &clock, json!({"ltp": 31.5, "bid": 31.2, "ask": 31.8}));
    post(&d, "/data/simlab", &json!({"action": "outright_execute", "instrument": reliance_call(), "side": "buy", "qty": 500, "price": 31.5, "sl_rs": 2500}));
    let first = |d: &app::state::DeskState| d.with_inner(|g| g.simlab.outrights[0].clone());
    let beat = |wall: f64| {
        d.background_tick_at(Some(wall)).unwrap();
        for _ in 0..200 {
            std::thread::sleep(std::time::Duration::from_millis(5));
            if d.outright_check_idle() {
                break;
            }
        }
    };
    let n = || asked.load(std::sync::atomic::Ordering::SeqCst);

    // only the previous close is known: it is not a price today, so the stop waits
    *quote.lock() = json!({"ltp": 20.0, "stream": "close"});
    beat(1000.0);
    assert_eq!((first(&d).status.as_str(), first(&d).last), ("open", 31.5));

    // not asked again within the 15 seconds
    let before = n();
    beat(1005.0);
    assert_eq!(n(), before);

    *quote.lock() = json!({"ltp": 26.0, "bid": 25.9, "ask": 26.3});
    beat(1016.0);
    let p = first(&d);
    assert_eq!((p.status.as_str(), p.exit_reason.as_str(), p.exit_price), ("closed", "stop", Some(26.1)));
    let log = get(&d, "/data/simlab");
    assert_eq!(log["outrights"]["open_count"], 0);

    // nothing open: nothing asked
    let before = n();
    beat(1100.0);
    assert_eq!(n(), before);
}

/// A feed that prices many instruments in one call; asking for them one by one is a fault here.
struct BatchFeed {
    frame: ChainFrame,
    calls: Arc<parking_lot::Mutex<Vec<usize>>>,
}

impl DeskFeed for BatchFeed {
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
    fn fetch_quotes(&self, instruments: &[Value]) -> FeedResult<Option<Vec<Option<Value>>>> {
        self.calls.lock().push(instruments.len());
        // each strike's own price, and nothing for the first
        Ok(Some(instruments.iter().map(|i| i["strike"].as_f64().filter(|k| *k > 2900.0).map(|k| json!({"ltp": k / 100.0}))).collect()))
    }
}

#[test]
fn a_big_book_is_priced_in_one_call_and_every_stop_is_read_each_time() {
    let dir = TmpDir::new("order-batch");
    let clock = TestClock::new(at(2026, 12, 22, 10, 0));
    let d = desk_with(&dir, 7, DeskOptions { skip_broker_restore: true, ..clock.options() });
    let calls = Arc::new(parking_lot::Mutex::new(vec![]));
    for i in 0..30 {
        let mut inst = reliance_call();
        (inst["id"], inst["ws_code"], inst["rest_code"]) = (json!(format!("{}", 80100 + i)), json!(format!("NFO:{}", 80100 + i)), json!(format!("NFO_{}", 80100 + i)));
        inst["strike"] = json!(2900.0 + 10.0 * i as f64);
        // the last one's stop, 5 rupees under 36, is crossed by its price of 31.9
        post(&d, "/data/simlab", &json!({"action": "outright_execute", "instrument": inst, "side": "buy", "qty": 500, "price": 36.0, "sl_rs": if i == 29 { 2050 } else { 0 }}));
    }
    d.with_inner(|g| g.live_feed = Some(Arc::new(BatchFeed { frame: practice_frame(&d), calls: calls.clone() })));
    d.background_tick_at(Some(1000.0)).unwrap();
    for _ in 0..400 {
        std::thread::sleep(std::time::Duration::from_millis(5));
        if d.outright_check_idle() {
            break;
        }
    }
    assert_eq!(*calls.lock(), [30], "one call for the whole book");
    let v = d.with_inner(|g| g.simlab.outrights.iter().map(|p| (p.last, p.status.clone())).collect::<Vec<_>>());
    let find = |x: f64| v.iter().filter(|p| approx(p.0, x)).count();
    assert_eq!((find(36.0), find(29.1), find(31.0)), (1, 1, 1), "{v:?}");
    assert_eq!(v.iter().filter(|p| p.1 == "closed").count(), 1, "{v:?}");
}

/// INDstocks' candles as it gives them: flat 100 a share, up a paisa each candle, from Jan 2024 on, weekdays only. A call
/// for more than its most in one go is refused, as the real one's page says.
struct Broker {
    calls: parking_lot::Mutex<Vec<(String, i64, i64)>>,
}

impl store::history_days::BrokerGet for Broker {
    fn get_json(&self, path: &str, params: &[(&str, String)], _t: f64) -> Result<Value, String> {
        let get = |k: &str| params.iter().find(|p| p.0 == k).unwrap().1.clone();
        let interval = path.rsplit('/').next().unwrap().to_string();
        let (a, b) = (get("start_time").parse::<i64>().unwrap() / 1000, get("end_time").parse::<i64>().unwrap() / 1000);
        self.calls.lock().push((interval.clone(), a, b));
        let (most, step) = match interval.as_str() {
            "1minute" => (7, 60),
            "15minute" => (7, 900),
            "60minute" => (15, 3600),
            "1week" => (365, 7 * 86400),
            _ => (365, 86400),
        };
        if b - a > most * 86400 {
            return Err(format!("{interval}: more than {most} days"));
        }
        let born = at(2024, 1, 1, 0, 0).timestamp();
        let mut c = vec![];
        let mut t = a.max(born).div_euclid(step) * step;
        while t < b {
            let ist = chrono::DateTime::from_timestamp(t + 19800, 0).unwrap();
            let (min, week) = (chrono::Timelike::num_seconds_from_midnight(&ist) as i64 / 60, chrono::Datelike::weekday(&ist).num_days_from_monday());
            if t >= a.max(born) && week < 5 && (step >= 86400 || (555..930).contains(&min)) {
                let x = 100.0 + (t - born) as f64 / 1e6;
                c.push(json!({"ts": t, "o": x, "h": x + 1.0, "l": x - 1.0, "c": x}));
            }
            t += step;
        }
        Ok(json!({"success": true, "data": {get("scrip-codes"): {"candles": if c.is_empty() { Value::Null } else { json!(c) }}}}))
    }
}

#[test]
fn a_stock_pages_graph_is_read_in_the_brokers_windows() {
    let dir = TmpDir::new("stock-graph");
    let clock = TestClock::new(at(2026, 12, 21, 11, 0)); // a Monday
    let d = desk_with(&dir, 7, DeskOptions { skip_broker_restore: true, ..clock.options() });
    // no broker: an empty graph and what it needs
    let v = get(&d, "/data/stock_chart?symbol=RELIANCE&range=1D");
    assert!(v["bars"] == json!([]) && v["connected"] == false && s(&v["note"]).contains("INDstocks"), "{v}");

    let frame = practice_frame(&d);
    d.with_inner(|g| g.live_feed = Some(Arc::new(StockFeed { frame })));
    let b = Arc::new(Broker { calls: Default::default() });
    *d.history_feed_override.lock() = Some(b.clone());
    let ask = |r: &str| {
        b.calls.lock().clear();
        let v = get(&d, &format!("/data/stock_chart?symbol=RELIANCE&range={r}"));
        assert_eq!(v["note"], "", "{r}: {v}");
        (v, b.calls.lock().len())
    };
    // the day so far, measured from Friday's last price
    let (v, n) = ask("1D");
    assert_eq!((s(&v["code"]), s(&v["day"]), s(&v["from"]), n), ("NSE_2885", "2026-12-21", "2026-12-21", 1));
    let bars = v["bars"].as_array().unwrap();
    assert_eq!(bars.len(), 105);
    assert!(f(&v["prev_close"]) < f(&bars[0][4]) && v["has_options"] == true && f(&v["lot_size"]) == 500.0);
    // asked again at once, the broker is left alone
    assert_eq!(ask("1D").1, 0);
    let (v, n) = ask("1W");
    assert_eq!((s(&v["from"]), n), ("2026-12-15", 2));
    assert_eq!(ask("1M").1, 3);
    assert_eq!(ask("1Y").1, 1);
    // everything: back to the first price the broker has, and one window more to know it
    let (v, n) = ask("ALL");
    assert!(s(&v["from"]).starts_with("2024-01") && n == 4, "{} in {n}", v["from"]);
    // an option on it by its code, and what isn't a range
    let v = get(&d, "/data/stock_chart?code=NFO:80006&name=RELIANCE%202960%20CE&range=1D");
    assert!(v["name"] == "RELIANCE 2960 CE" && v["code"] == "NFO_80006" && !v["bars"].as_array().unwrap().is_empty());
    assert_eq!(call(&d, "GET", "/data/stock_chart?symbol=RELIANCE&range=5Y", None).0, 400);
    assert_eq!(call(&d, "GET", "/data/stock_chart?code=NSE%201;drop&range=1D", None).0, 400);
}
