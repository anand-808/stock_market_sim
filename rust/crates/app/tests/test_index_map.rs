//! What moves the index: the sums against real closes, one call to the broker for all pages, and what is said when a
//! price, a weight list or the broker is missing.

mod common;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use app::feed::DeskFeed;
use app::index_map::{draw, Px, Reading};
use app::state::{DeskOptions, DeskState};
use common::*;
use dcore::{ChainFrame, Dt};
use feeds::feeds::{BrokerError, FeedResult, Instrument};
use serde_json::{json, Value};

/// NSE closes of every stock and four indices on three days running (tests/index_map_closes.csv).
const REAL: &str = include_str!("index_map_closes.csv");
/// BSE closes of the Sensex stocks and Sensex on 23 and 24 Dec 2026. The 24th's are BSE's; the 23rd's are worked out from
/// BSE's published change in %, to 0.01%.
const BSE: &str = include_str!("index_map_bse_closes.csv");
/// The stocks of all five indices.
const STOCKS: usize = 88;

fn on(text: &str, d: &str) -> BTreeMap<String, f64> {
    text.lines().skip(1).filter_map(|l| l.split_once(',')).filter(|l| l.0 == d).filter_map(|l| l.1.rsplit_once(',')).map(|(s, c)| (s.to_string(), c.parse().unwrap())).collect()
}

/// Sensex on 24 Dec 2026: each stock on BSE, and an NSE price beside it that is `off` times that.
fn sensex(off: f64) -> Reading {
    let (a, b) = (on(BSE, "2026-12-23"), on(BSE, "2026-12-24"));
    assert!(a.len() == 31 && b.len() == 31);
    let mut px = BTreeMap::new();
    for (s, prev) in a {
        let p = Px { prev, last: b[&s] };
        if s == "sensex" {
            px.insert(s, p);
        } else {
            px.insert(format!("BSE:{s}"), p);
            px.insert(s, Px { prev: p.prev * off, last: p.last * off });
        }
    }
    Reading { at: "2026-12-24T15:20:00+05:30".into(), open: true, px }
}

fn real(prev: &str, last: &str) -> Reading {
    let (a, b) = (on(REAL, prev), on(REAL, last));
    assert!(a.len() == STOCKS + 4 && b.len() == STOCKS + 4, "{} {}", a.len(), b.len());
    Reading { at: format!("{last}T15:20:00+05:30"), open: true, px: a.into_iter().map(|(s, p)| (s.clone(), Px { prev: p, last: b[&s] })).collect() }
}

#[test]
fn the_points_add_up_to_the_index_on_real_days() {
    for (a, b, nifty, bank, fin, mid) in [("2026-12-09", "2026-12-10", -243.9, -426.35, -252.2, -112.15), ("2026-12-10", "2026-12-11", 202.4, 683.3, 395.3, 67.4)] {
        let r = real(a, b);
        for (key, label, n, moved) in [("nifty", "Nifty", 50, nifty), ("banknifty", "Bank Nifty", 14, bank), ("finnifty", "Fin Nifty", 20, fin), ("midcpnifty", "Midcap Select", 25, mid)] {
            let v = draw(key, label, &r).unwrap();
            let stocks = v["stocks"].as_array().unwrap();
            assert_eq!((stocks.len(), v["missing"].as_array().unwrap().len()), (n, 0));
            assert!((f(&v["change"]) - moved).abs() < 0.11, "{key} {b}: {}", v["change"]);
            let sum: f64 = stocks.iter().map(|s| f(&s["points"])).sum();
            // the page's rounding to a tenth on each of 50 stocks is all that is left
            assert!((sum - moved).abs() < 1.6 && f(&v["rest"]).abs() < 1.6, "{key} {b}: stocks {sum}, index {moved}");
            assert!((f(&v["up"]) + f(&v["down"]) - sum).abs() < 1e-6 && f(&v["up"]) >= 0.0 && f(&v["down"]) <= 0.0);
            let exact: f64 = stocks.iter().map(|s| f(&s["weight"]) / 100.0 * f(&s["pct"]) / 100.0 * r.px[key].prev).sum();
            assert!((exact - f(&v["change"])).abs() < 0.4, "{key} {b}: {exact}");
            assert!((stocks.iter().map(|s| f(&s["weight"])).sum::<f64>() - 100.0).abs() < 1e-9);
            assert!(stocks.windows(2).all(|w| f(&w[0]["weight"]) >= f(&w[1]["weight"])), "heaviest first");
        }
    }
}

#[test]
fn sensex_adds_up_on_bse_prices() {
    let v = draw("sensex", "Sensex", &sensex(1.002)).unwrap();
    let stocks = v["stocks"].as_array().unwrap();
    assert_eq!((stocks.len(), &v["exchange"], &v["from_nse"], &v["missing"]), (30, &json!("BSE"), &json!([]), &json!([])));
    assert!((f(&v["change"]) + 786.13).abs() < 0.01 && f(&v["rest"]).abs() < 3.0, "{} {}", v["change"], v["rest"]);
    assert!(stocks.iter().any(|s| s["symbol"] == "SHRIRAMFIN") && !stocks.iter().any(|s| s["symbol"] == "TRENT"), "the change of 21 December");
    // no BSE price, or another share's: NSE's stands in and is named
    let mut r = sensex(1.002);
    r.px.remove("BSE:INFY");
    r.px.insert("BSE:ITC".into(), Px { prev: 900.0, last: 905.0 });
    let v = draw("sensex", "Sensex", &r).unwrap();
    assert_eq!((&v["from_nse"], &v["missing"]), (&json!(["INFY", "ITC"]), &json!([])));
    assert!(f(&v["rest"]).abs() < 3.0, "{}", v["rest"]);
    assert_eq!(draw("nifty", "Nifty", &real("2026-12-09", "2026-12-10")).unwrap()["exchange"], "NSE");
}

#[test]
fn every_stock_of_the_last_lists_has_its_close_of_that_day() {
    let closes = include_str!("../../../../python/optionselling/trained/stocks/index_weight_closes.csv");
    let (codes, sectors) = (include_str!("../../../../python/optionselling/trained/stocks/bse_codes.csv"), opening::stock_forecaster::sectors());
    for (key, n) in [("nifty", 50), ("banknifty", 14), ("sensex", 30), ("finnifty", 20), ("midcpnifty", 25)] {
        let (day, list) = opening::stock_forecaster::last_list(key).unwrap();
        assert!(list.len() == n && (list.values().sum::<f64>() - 100.0).abs() < 0.2, "{key}: {} stocks, {}%", list.len(), list.values().sum::<f64>());
        for s in list.keys() {
            assert!(closes.contains(&format!("\n{day},{s},")), "a new weight list needs {s}'s close of {day} in index_weight_closes.csv");
            assert!(sectors.contains_key(s), "{s} has no sector");
            assert!(key != "sensex" || codes.contains(&format!("\n{s},")), "a Sensex stock needs its BSE code in bse_codes.csv: {s}");
        }
    }
}

#[test]
fn a_missing_price_is_named_and_a_split_is_no_move() {
    let mut r = real("2026-12-09", "2026-12-10");
    let whole = draw("nifty", "Nifty", &r).unwrap();
    r.px.remove("INFY");
    r.px.insert("TITAN".into(), Px { prev: 4000.0, last: 2000.0 });
    let v = draw("nifty", "Nifty", &r).unwrap();
    assert_eq!(v["missing"], json!(["INFY", "TITAN"]));
    let of = |v: &Value, s: &str| v["stocks"].as_array().unwrap().iter().find(|x| x["symbol"] == s).cloned().unwrap();
    assert!((f(&of(&v, "HDFCBANK")["points"]) - f(&of(&whole, "HDFCBANK")["points"])).abs() < 0.3, "the others keep their size");
    // half the price since the list and no move today: the weight stays about the list's
    let p = r.px["ITC"];
    r.px.insert("ITC".into(), Px { prev: p.prev / 2.0, last: p.last / 2.0 });
    let w = draw("nifty", "Nifty", &r).unwrap();
    assert!((f(&of(&w, "ITC")["weight"]) / f(&of(&whole, "ITC")["weight"]) - 1.0).abs() < 0.12, "{} {}", of(&w, "ITC"), of(&whole, "ITC"));
    for s in ["HDFCBANK"] {
        r.px.remove(s);
    }
    assert!(draw("nifty", "Nifty", &r).unwrap_err().contains("only 47 of Nifty's 50"));
    r.px.remove("nifty");
    assert!(draw("nifty", "Nifty", &r).unwrap_err().contains("no price for Nifty"));
}

struct Broker {
    frame: ChainFrame,
    px: BTreeMap<String, Px>,
    calls: AtomicUsize,
    asked: AtomicUsize,
    down: AtomicBool,
}

impl DeskFeed for Broker {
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
    fn fetch_quote(&self, _i: &Value) -> FeedResult<Value> {
        panic!("one at a time");
    }
    fn fetch_quotes(&self, ask: &[Value]) -> FeedResult<Option<Vec<Option<Value>>>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.asked.store(ask.len(), Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(60));
        if self.down.load(Ordering::SeqCst) {
            return Err(BrokerError::Broker("Indstocks /market/quotes/full failed: HTTP 429 Too many requests".into()));
        }
        Ok(Some(ask.iter().map(|i| self.px.get(s(&i["symbol"])).map(|p| json!({"ltp": p.last, "prev_close": p.prev}))).collect()))
    }
    fn fno_stocks(&self) -> Option<FeedResult<Vec<feeds::stock_chain::FnoStock>>> {
        let one = |x: &String| {
            let eq = Instrument::Dict(json!({"id": x, "symbol": x, "name": x, "segment": "EQUITY", "exchange": "NSE", "ws_code": format!("NSE:{x}"), "rest_code": format!("NSE_{x}")}).as_object().unwrap().clone());
            feeds::stock_chain::FnoStock { symbol: x.clone(), key: x.clone(), equity: Arc::new(eq), expiries: Default::default(), lot_size: None }
        };
        Some(Ok(self.px.keys().filter(|k| k.chars().all(|c| !c.is_lowercase() && c != ':')).map(one).collect()))
    }
}

fn live(dir: &TmpDir, clock: &TestClock, down: bool) -> (Arc<DeskState>, Arc<Broker>) {
    let d = desk_with(dir, 7, DeskOptions { skip_broker_restore: true, ..clock.options() });
    let frame = d.with_inner(|g| (*g.frame).clone());
    let b = Arc::new(Broker { frame, px: real("2026-12-09", "2026-12-10").px, calls: AtomicUsize::new(0), asked: AtomicUsize::new(0), down: AtomicBool::new(down) });
    d.with_inner(|g| g.live_feed = Some(b.clone()));
    (d, b)
}

#[test]
fn all_pages_share_one_call_for_every_index() {
    let (dir, clock) = (TmpDir::new("index-map"), TestClock::new(at(2026, 12, 22, 10, 0)));
    let (d, b) = live(&dir, &clock, false);
    let all: Vec<Value> = std::thread::scope(|sc| {
        let t: Vec<_> = (0..8).map(|i| { let d = &d; sc.spawn(move || get(d, ["/data/index_map", "/data/index_map?index=banknifty", "/data/index_map?index=finnifty", "/data/index_map?index=midcpnifty"][i % 4])) }).collect();
        t.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert!(all.iter().all(|v| v["ready"] == true && v["open"] == true && v["every"] == 5), "{}", all[0]);
    assert_eq!(all[..4].iter().map(|v| s(&v["label"])).collect::<Vec<_>>(), ["Nifty", "Bank Nifty", "Fin Nifty", "Midcap Select"]);
    assert_eq!(b.calls.load(Ordering::SeqCst), 1);
    // Sensex has no price of its own in this broker
    assert!(s(&get(&d, "/data/index_map?index=sensex")["why"]).contains("no price for Sensex"));
    assert_eq!(b.asked.load(Ordering::SeqCst), STOCKS + 30 + 5, "every stock, Sensex's on BSE too, and five indices");
    // an index with no weights asks nothing
    assert_eq!(get(&d, "/data/index_map?index=niftynxt50"), json!({"ready": false, "no_weights": true}));
    // the market closes: the kept reading was of moving prices, so the last ones are read once more, and then kept
    clock.set(at(2026, 12, 22, 16, 0));
    assert_eq!(get(&d, "/data/index_map")["open"], false);
    get(&d, "/data/index_map");
    assert_eq!(b.calls.load(Ordering::SeqCst), 2);
}

#[test]
fn a_broker_that_refuses_is_left_alone_for_a_while() {
    let (dir, clock) = (TmpDir::new("index-map-down"), TestClock::new(at(2026, 12, 22, 10, 0)));
    let (d, b) = live(&dir, &clock, true);
    for _ in 0..3 {
        let v = get(&d, "/data/index_map");
        assert!(v["ready"] == false && s(&v["why"]).contains("did not answer") && !v.to_string().contains("429"), "{v}");
    }
    assert_eq!(b.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn without_a_broker_it_says_what_to_do() {
    let dir = TmpDir::new("index-map-none");
    let d = desk(&dir, 7);
    assert!(s(&get(&d, "/data/index_map")["why"]).contains("Settings"));
}
