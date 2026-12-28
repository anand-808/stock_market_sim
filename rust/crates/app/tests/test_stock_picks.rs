//! The stock options picker on the desk: the scan over the broker's F&O stocks from their daily candles, an option
//! trade and size for each pick, the stock options book's limits, trades into the simulator and the settings.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use app::feed::DeskFeed;
use app::state::DeskOptions;
use chrono::{Duration, NaiveDate};
use common::*;
use dcore::clock::Dt;
use dcore::model::ChainFrame;
use feeds::feeds::{FeedResult, SyntheticFeed, SyntheticOptions};
use serde_json::{json, Value};

/// (symbol, code, price, lot, last day's move in ATRs, volume multiple on the last day)
const STOCKS: [(&str, &str, f64, f64, f64, f64); 4] = [
    ("BREAK", "NSE_101", 1000.0, 25.0, 2.8, 4.0),
    ("DROP", "NSE_102", 1000.0, 2000.0, -2.5, 3.0),
    ("QUIET", "NSE_103", 800.0, 100.0, 0.0, 1.0),
    ("PENNY", "NSE_104", 30.0, 5000.0, 3.0, 4.0),
];

struct PickFeed {
    frame: ChainFrame,
    /// a live chain of BREAK: (the stock's price, each option's price, the volatility the broker gives with it)
    chain: Option<(f64, f64, f64)>,
}

fn eq_inst(sym: &str, code: &str) -> feeds::feeds::Instrument {
    let id = code.trim_start_matches("NSE_");
    feeds::feeds::Instrument::Dict(
        json!({"id": id, "symbol": sym, "name": format!("{sym} LTD"), "segment": "EQUITY", "exchange": "NSE",
               "ws_code": format!("NSE:{id}"), "rest_code": code})
        .as_object()
        .unwrap()
        .clone(),
    )
}

impl DeskFeed for PickFeed {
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
    fn fno_stocks(&self) -> Option<FeedResult<Vec<feeds::stock_chain::FnoStock>>> {
        let expiries: std::collections::BTreeSet<NaiveDate> =
            [NaiveDate::from_ymd_opt(2026, 12, 29).unwrap(), NaiveDate::from_ymd_opt(2027, 1, 26).unwrap()].into_iter().collect();
        Some(Ok(STOCKS
            .iter()
            .map(|(sym, code, _, lot, _, _)| feeds::stock_chain::FnoStock {
                symbol: sym.to_string(),
                key: sym.to_string(),
                equity: Arc::new(eq_inst(sym, code)),
                expiries: expiries.clone(),
                lot_size: Some(*lot),
            })
            .collect()))
    }
    // with no live stock chains the picker falls back to simulated ones
    fn stock_chain(&self, symbol: &str, expiry: Option<NaiveDate>, _each_side: i64) -> Option<FeedResult<Value>> {
        let (spot, price, iv) = self.chain.filter(|_| symbol == "BREAK")?;
        let leg = |k: f64, opt: &str| json!({"ltp": price, "bid": price - 0.1, "ask": price + 0.1, "oi": 1e6, "iv": iv,
            "instrument": {"symbol": format!("BREAK-{k}-{opt}"), "underlying": "BREAK", "exchange": "NFO", "instrument_type": "OPTION", "strike": k, "option_type": opt,
                "expiry": expiry.map(|e| e.to_string()), "ws_code": format!("NFO:{k}{opt}"), "lot_size": 25}});
        let rows: Vec<Value> = [spot - 10.0, spot, spot + 10.0].iter().map(|k| json!({"strike": k, "ce": leg(*k, "CE"), "pe": leg(*k, "PE")})).collect();
        Some(Ok(json!({"spot": spot, "expiry": expiry.map(|e| e.to_string()), "lot_size": 25.0, "rows": rows})))
    }
}

/// Daily candles: a seeded walk, then the last day's move of each stock.
struct Candles {
    calls: AtomicUsize,
}

fn candles_for(code: &str) -> Vec<Value> {
    let (_, _, price, _, jump, vmul) = STOCKS.iter().find(|s| s.1 == code).copied().unwrap();
    let mut seed: u64 = code.bytes().map(|b| b as u64).sum::<u64>() * 7919;
    let mut rnd = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((seed >> 33) as f64 / (1u64 << 31) as f64) - 0.5
    };
    let start = NaiveDate::from_ymd_opt(2026, 8, 3).unwrap();
    let mut out = vec![];
    let mut c = price;
    let mut day = start;
    let mut n = 0;
    let vol = 1_000_000.0 * (1000.0 / price);
    while day <= NaiveDate::from_ymd_opt(2026, 12, 18).unwrap() {
        use chrono::Datelike;
        if day.weekday().num_days_from_monday() < 5 {
            let o = c;
            c *= 1.0 + 0.012 * rnd();
            let (h, l) = (o.max(c) * (1.0 + 0.004 * (rnd() + 0.5)), o.min(c) * (1.0 - 0.004 * (rnd() + 0.5)));
            out.push((day, o, h, l, c, vol * (1.0 + 0.2 * rnd())));
            n += 1;
        }
        day += Duration::days(1);
    }
    assert!(n > 80);
    // the last bar: a move of `jump` ATRs on `vmul` times the volume, closing at its extreme
    let k = out.len() - 1;
    let atr: f64 = (k - 14..k).map(|i| (out[i].2 - out[i].3).max((out[i].2 - out[i - 1].4).abs()).max((out[i].3 - out[i - 1].4).abs())).sum::<f64>() / 14.0;
    let prev = out[k - 1].4;
    let close = prev + jump * atr;
    let open = prev + 0.1 * jump.signum() * atr;
    out[k] = (out[k].0, open, open.max(close) + 0.02 * atr, open.min(close) - 0.02 * atr, close, vol * vmul);
    out.iter()
        .map(|(d, o, h, l, c, v)| {
            let ts = d.and_hms_opt(3, 45, 0).unwrap().and_utc().timestamp() * 1000;
            json!({"ts": ts, "o": o, "h": h, "l": l, "c": c, "v": v})
        })
        .collect()
}

impl store::history_days::BrokerGet for Candles {
    fn get_json(&self, path: &str, params: &[(&str, String)], _timeout: f64) -> Result<Value, String> {
        assert_eq!(path, "/market/historical/1day");
        self.calls.fetch_add(1, Ordering::SeqCst);
        let codes = &params.iter().find(|p| p.0 == "scrip-codes").unwrap().1;
        assert!(codes.split(',').count() <= 5, "INDstocks refuses more than five codes");
        let mut data = serde_json::Map::new();
        for code in codes.split(',') {
            data.insert(code.to_string(), json!({"candles": candles_for(code)}));
        }
        Ok(json!({"status": "success", "data": data}))
    }
}

fn pick<'a>(v: &'a Value, sym: &str) -> Option<&'a Value> {
    v["picks"].as_array().unwrap().iter().find(|p| p["symbol"] == sym)
}

#[test]
fn picks_size_book_and_simulator_trades() {
    let dir = TmpDir::new("stock-picks");
    let clock = TestClock::new(at(2026, 12, 21, 18, 0)); // after the close: candles kept until the next session
    let d = desk_with(&dir, 7, DeskOptions { skip_broker_restore: true, ..clock.options() });

    // this test is about the size and room rules: with every pick taken (the default) they are off, see below
    post(&d, "/data/stock_picks", &json!({"action": "settings", "every_pick": 0}));
    // no broker: nothing to scan, and the page is told why
    let v = get(&d, "/data/stock_picks");
    assert_eq!(v["live"], false);
    assert!(v["hint"].as_str().unwrap().contains("INDstocks"));
    assert_eq!(v["settings"]["bucket"], 250000.0);

    let frame = SyntheticFeed::new(SyntheticOptions { spot: 24000.0, seed: 7, ..Default::default() }).frame(&d.now());
    d.with_inner(|g| g.live_feed = Some(Arc::new(PickFeed { frame, chain: None })));
    let candles = Arc::new(Candles { calls: AtomicUsize::new(0) });
    *d.history_feed_override.lock() = Some(candles.clone());

    let v = get(&d, "/data/stock_picks");
    assert_eq!((v["live"].as_bool(), v["listed"].as_i64(), v["scanned"].as_i64()), (Some(true), Some(4), Some(4)), "{v}");
    assert_eq!(candles.calls.load(Ordering::SeqCst), 1, "four codes go in one call");
    assert_eq!(v["filtered"], 1, "PENNY is under Rs 50");
    assert!(pick(&v, "QUIET").is_none() && pick(&v, "PENNY").is_none());
    assert!(v["not_checked"].as_array().unwrap().iter().any(|x| x.as_str().unwrap().contains("ban")));

    let b = pick(&v, "BREAK").expect("BREAK is picked").clone();
    assert_eq!((b["rank"].as_i64(), b["direction"].as_str(), b["sector"].as_str()), (Some(1), Some("up"), Some("Unmapped")));
    // December's expiry is too close to hold and close before expiry week: January is chosen
    assert_eq!((b["expiry"].as_str(), b["chain"].as_str()), (Some("2027-01-26"), Some("simulated")));
    assert_eq!(b["choice"]["trade"], "long_call", "{b}");
    assert_eq!(b["choice"]["legs"][0]["option_type"], "CE");
    assert!(b["choice"]["legs"][0]["instrument"]["ws_code"].as_str().unwrap().starts_with("SIMSTK:BREAK:2027-01-26:"));
    assert!(b["size"]["lots"].as_i64().unwrap() >= 1 && f(&b["size"]["risk"]) <= 1250.0 + 1e-6, "{b}");
    assert_eq!(b["can_trade"], true);
    assert!(b["why"].as_str().unwrap().contains("ATR today"));
    assert!(f(&b["stock_target"]) > f(&b["close"]) && f(&b["stock_stop"]) < f(&b["close"]));

    // a 2,000-share lot does not fit 0.5% of Rs 2.5 lakh at risk
    let dr = pick(&v, "DROP").expect("DROP is picked").clone();
    assert_eq!((dr["direction"].as_str(), dr["choice"]["trade"].as_str()), (Some("down"), Some("long_put")), "{dr}");
    assert_eq!((dr["size"]["lots"].as_i64(), dr["can_trade"].as_bool()), (Some(0), Some(false)));
    assert!(dr["blocked"][0].as_str().unwrap().contains("above the 0.50% per trade"), "{dr}");

    // the candles are kept after the close; refresh fetches again
    get(&d, "/data/stock_picks");
    assert_eq!(candles.calls.load(Ordering::SeqCst), 1);
    get(&d, "/data/stock_picks?refresh=1");
    assert_eq!(candles.calls.load(Ordering::SeqCst), 2);

    // a pick that cannot trade, and a stock that is not a pick, are refused
    let (status, msg) = refused(&d, "POST", "/data/stock_picks", Some(&json!({"action": "trade", "symbol": "DROP"})));
    assert!(status == 400 && msg.contains("fits"), "{msg}");
    let (status, msg) = refused(&d, "POST", "/data/stock_picks", Some(&json!({"action": "trade", "symbol": "QUIET"})));
    assert!(status == 400 && msg.contains("not in the latest picks"), "{msg}");

    // BREAK into the simulator: one bought call with the option's prices at the stock's stop and target
    let r = post(&d, "/data/stock_picks", &json!({"action": "trade", "symbol": "break"}));
    assert_eq!(r["opened"].as_array().unwrap().len(), 1, "{r}");
    let p = &r["outrights"]["positions"][0];
    assert!(p["title"].as_str().unwrap().starts_with("Picker · BREAK · Unmapped · long call"), "{p}");
    assert_eq!((p["side"].as_str(), p["price_source"].as_str(), p["status"].as_str()), (Some("buy"), Some("sim"), Some("open")));
    assert!(approx(f(&p["qty"]), 25.0 * b["size"]["lots"].as_f64().unwrap()));
    assert!(f(&p["sl_price"]) < f(&p["entry"]) && f(&p["target_price"]) > f(&p["entry"]), "{p}");
    assert_eq!(p["advice"]["via"], "picker");

    // now the book holds BREAK: a second trade on it is blocked, on the page and on the request
    let v = get(&d, "/data/stock_picks");
    assert_eq!(v["book"]["open"][0]["symbol"], "BREAK");
    let b2 = pick(&v, "BREAK").unwrap();
    assert_eq!(b2["can_trade"], false);
    assert!(b2["blocked"][0].as_str().unwrap().contains("already open"));
    let (status, msg) = refused(&d, "POST", "/data/stock_picks", Some(&json!({"action": "trade", "symbol": "BREAK"})));
    assert!(status == 400 && msg.contains("No room"), "{msg}");

    // settings: a bigger risk per trade lets DROP's big lot fit
    let (status, msg) = refused(&d, "POST", "/data/stock_picks", Some(&json!({"action": "settings", "risk_pct": 50})));
    assert!(status == 400 && msg.contains("at most 10"), "{msg}");
    let (status, _) = refused(&d, "POST", "/data/stock_picks", Some(&json!({"action": "settings", "nonsense": 1})));
    assert_eq!(status, 400);
    let r = post(&d, "/data/stock_picks", &json!({"action": "settings", "risk_pct": "8", "max_open": 4}));
    assert_eq!((r["settings"]["risk_pct"].as_f64(), r["settings"]["max_open"].as_i64()), (Some(8.0), Some(4)));
    let v = get(&d, "/data/stock_picks");
    assert_eq!(v["settings"]["risk_pct"], 8.0);
    let dr = pick(&v, "DROP").unwrap();
    assert!(dr["size"]["lots"].as_i64().unwrap() >= 1, "{dr}");
    assert_eq!(dr["can_trade"], true, "{dr}");
}

/// The evening job's picks of the learned ranking, as `recorder::stocks` logs them.
fn log_evening(d: &app::state::DeskState, day: &str) {
    use recorder::predlog::{self, Is, Prediction};
    let c = predlog::open(&recorder::db::folder(&d.db_path)).unwrap();
    let mut p = Prediction::new(day, recorder::stocks::FORECASTER, "BREAK", "close_up_chance", Is::Chance, 0.3);
    p.sessions = Some(5);
    predlog::log(&c, &p).unwrap();
    for (model, sym, rank, side, conf) in [("picker_rule", "DROP", 1, -1, 0.95), ("picker_learned", "BREAK", 1, 1, f64::NAN), ("picker_learned", "GONE", 2, 1, f64::NAN)] {
        let mut p = Prediction::new(day, model, sym, "pick_r", Is::Class, f64::NAN);
        (p.sessions, p.label, p.confidence) = (Some(5), Some("top 5".into()), conf);
        p.extra = json!({"rank": rank, "side": side, "score": 0.4, "close": 1000.0, "atr": 12.0});
        predlog::log(&c, &p).unwrap();
    }
}

#[test]
fn the_learned_ranking_runs_beside_the_rule() {
    let dir = TmpDir::new("learned-picks");
    let clock = TestClock::new(at(2026, 12, 21, 18, 0));
    let d = desk_with(&dir, 7, DeskOptions { skip_broker_restore: true, ..clock.options() });
    let frame = SyntheticFeed::new(SyntheticOptions { spot: 24000.0, seed: 7, ..Default::default() }).frame(&d.now());
    d.with_inner(|g| g.live_feed = Some(Arc::new(PickFeed { frame, chain: None })));
    *d.history_feed_override.lock() = Some(Arc::new(Candles { calls: AtomicUsize::new(0) }));

    // before its first evening the rule works as ever, and the page is told why there is nothing beside it
    let v = get(&d, "/data/stock_picks");
    assert!(pick(&v, "BREAK").is_some());
    assert_eq!(v["learned"]["ready"], false);
    assert!(v["learned"]["why"].as_str().unwrap().contains("not run"), "{}", v["learned"]);
    let ask = json!({"action": "trade", "symbol": "BREAK", "ranking": "learned"});
    assert!(refused(&d, "POST", "/data/stock_picks", Some(&ask)).1.contains("not in the latest picks"));

    log_evening(&d, "2026-12-21");
    let v = get(&d, "/data/stock_picks");
    let l = &v["learned"];
    assert_eq!((l["ready"].as_bool(), l["day"].as_str()), (Some(true), Some("2026-12-21")), "{l}");
    // a stock that left the F&O list is dropped; the other gets the trade the rule's own pick gets
    assert_eq!(l["picks"].as_array().unwrap().len(), 1);
    let (a, b) = (pick(l, "BREAK").unwrap(), pick(&v, "BREAK").unwrap());
    assert_eq!((&a["close"], &a["atr"], &a["expiry"], &a["choice"]["trade"]), (&b["close"], &b["atr"], &b["expiry"], &b["choice"]["trade"]));
    assert_eq!((a["confidence"].as_f64(), a["can_trade"].as_bool()), (Some(0.95), Some(true)), "{a}");

    // each ranking has a book of its own: a trade on one leaves the other's room alone
    let r = post(&d, "/data/stock_picks", &ask);
    assert!(r["title"].as_str().unwrap().starts_with("Learned picker · BREAK · "), "{r}");
    assert_eq!(r["outrights"]["positions"][0]["advice"]["via"], "learned picker");
    let v = get(&d, "/data/stock_picks");
    assert_eq!(v["learned"]["book"]["open"][0]["symbol"], "BREAK");
    assert_eq!(v["book"]["open"].as_array().unwrap().len(), 0);
    assert_eq!(pick(&v["learned"], "BREAK").unwrap()["can_trade"], false);
    assert_eq!(pick(&v, "BREAK").unwrap()["can_trade"], true);
    assert!(refused(&d, "POST", "/data/stock_picks", Some(&ask)).1.contains("No room"));
    post(&d, "/data/stock_picks", &json!({"action": "trade", "symbol": "BREAK"}));
    assert!(refused(&d, "POST", "/data/stock_picks", Some(&json!({"action": "trade", "symbol": "BREAK", "ranking": "best"}))).1.contains("not rule or learned"));

    // picks of a week ago are not offered as tonight's
    let old = TmpDir::new("learned-old");
    let d = desk_with(&old, 7, DeskOptions { skip_broker_restore: true, ..clock.options() });
    let frame = SyntheticFeed::new(SyntheticOptions { spot: 24000.0, seed: 7, ..Default::default() }).frame(&d.now());
    d.with_inner(|g| g.live_feed = Some(Arc::new(PickFeed { frame, chain: None })));
    *d.history_feed_override.lock() = Some(Arc::new(Candles { calls: AtomicUsize::new(0) }));
    log_evening(&d, "2026-12-11");
    assert!(get(&d, "/data/stock_picks")["learned"]["why"].as_str().unwrap().contains("last ran on 2026-12-11"));
}

#[test]
fn every_pick_opens_by_itself_and_closes_after_its_sessions() {
    let dir = TmpDir::new("every-pick");
    let clock = TestClock::new(at(2026, 12, 22, 9, 21));
    let d = desk_with(&dir, 7, DeskOptions { skip_broker_restore: true, ..clock.options() });
    let frame = SyntheticFeed::new(SyntheticOptions { spot: 24000.0, seed: 7, ..Default::default() }).frame(&d.now());
    d.with_inner(|g| g.live_feed = Some(Arc::new(PickFeed { frame, chain: None })));
    *d.history_feed_override.lock() = Some(Arc::new(Candles { calls: AtomicUsize::new(0) }));

    // no lists yet: it says so and opens nothing
    assert!(d.open_every_pick().unwrap()[0].contains("nothing was opened"));

    // the evening's picks open one lot each in their own books, a lot too big for the old limits too
    log_evening(&d, "2026-12-21");
    let lines = d.open_every_pick().unwrap();
    assert!(lines[0].contains("today's rule") && lines[0].contains("DROP") && lines[1].contains("BREAK"), "{lines:?}");
    let v = d.with_inner(|g| g.simlab.outrights_view());
    let titles: Vec<&str> = v["positions"].as_array().unwrap().iter().map(|p| p["title"].as_str().unwrap()).collect();
    assert_eq!(titles.len(), 2, "{titles:?}");
    assert!(titles.iter().any(|t| t.starts_with("Picker · DROP")) && titles.iter().any(|t| t.starts_with("Learned picker · BREAK")));
    let qty = |t: &str| f(&v["positions"].as_array().unwrap().iter().find(|p| p["title"].as_str().unwrap().contains(t)).unwrap()["qty"]);
    assert_eq!((qty("DROP"), qty("BREAK")), (2000.0, 25.0));

    // asked twice, it opens nothing twice
    assert!(d.open_every_pick().unwrap().iter().all(|l| l.contains("nothing opened") && l.contains("already open")));

    // a stock in the ban list or with results due is left out, and the page says why
    let c = recorder::db::open(&recorder::db::folder(&d.db_path)).unwrap();
    c.execute_batch("INSERT INTO ban_days VALUES('2026-12-22', 1, '2026-12-21T20:00:00+05:30', 'nse'); INSERT INTO ban_list VALUES('2026-12-22', 'BREAK');").unwrap();
    let b = pick(&get(&d, "/data/stock_picks"), "BREAK").unwrap().clone();
    assert!(b["can_trade"] == false && b["blocked"].to_string().contains("ban list"), "{b}");

    // four sessions later they are still held; after the fifth they close
    clock.set(at(2026, 12, 28, 15, 21));
    assert!(d.close_old_picks().is_empty());
    clock.set(at(2026, 12, 29, 15, 21));
    let out = d.close_old_picks();
    assert!(out.len() == 2 && out.iter().all(|l| l.contains("closed after its 5 sessions")), "{out:?}");
    assert_eq!(d.with_inner(|g| g.simlab.outrights_view())["open_count"], 0);
}

/// Seen on 24 Dec 2026: an option bought while the broker's volatility made it worth more than that even at the
/// stock's stop. The stop was refused as "above the entry" and the trade stayed open with none.
#[test]
fn a_pick_whose_price_does_not_fit_its_stop_gets_one_on_the_stock() {
    let dir = TmpDir::new("pick-stops");
    let clock = TestClock::new(at(2026, 12, 22, 9, 21));
    let d = desk_with(&dir, 7, DeskOptions { skip_broker_restore: true, ..clock.options() });
    let frame = SyntheticFeed::new(SyntheticOptions { spot: 24000.0, seed: 7, ..Default::default() }).frame(&d.now());
    let feed = |price: f64, iv: f64| Arc::new(PickFeed { frame: frame.clone(), chain: Some((1000.0, price, iv)) });
    // an old price of the stock, read days ago for another trade
    d.with_inner(|g| {
        g.live_feed = Some(feed(10.0, 0.36));
        g.simlab.set_stock_spot("BREAK", 1100.0);
    });
    log_evening(&d, "2026-12-21"); // BREAK, up, a normal day is 12

    let lines = d.open_every_pick().unwrap();
    assert!(lines[1].contains("one lot each of BREAK opened") && lines[1].contains("stop and target of BREAK are on the stock's price"), "{lines:?}");
    let look = |d: &app::state::DeskState| {
        d.with_inner(|g| {
            let p = g.simlab.outrights.iter().find(|p| p.title.starts_with("Learned picker · BREAK")).unwrap().clone();
            (p, g.simlab.stocks.exit_gtts.clone())
        })
    };
    let (p, exits) = look(&d);
    assert_eq!((p.sl_price, p.target_price, p.spot_at_entry), (None, None, Some(1000.0)), "the stock's price now, not the old one");
    let on: Vec<(&str, f64)> = exits.iter().filter(|g| g.trade_id == p.trade_id).map(|g| (g.trigger_type.as_str(), g.trigger_value)).collect();
    assert_eq!(on, [("spot_below", 988.0), ("spot_above", 1024.0)]);

    // above the stop nothing happens; at it the trade closes and the target goes
    let read = |x: f64| d.with_inner(|g| { g.simlab.set_stock_spot("BREAK", x); g.simlab.check_stocks(); });
    read(988.5);
    assert_eq!(look(&d).0.status, "open");
    read(987.9);
    let (p, exits) = look(&d);
    assert_eq!((p.status.as_str(), p.exit_reason.as_str()), ("closed", "gtt"));
    assert!(exits.iter().all(|g| g.status != "pending"), "{exits:?}");

    // a price that fits the volatility keeps its levels on the option, as before
    let fair = TmpDir::new("pick-stops-fair");
    let d = desk_with(&fair, 7, DeskOptions { skip_broker_restore: true, ..clock.options() });
    d.with_inner(|g| g.live_feed = Some(feed(20.0, 0.14)));
    log_evening(&d, "2026-12-21");
    let lines = d.open_every_pick().unwrap();
    assert!(!lines[1].contains("on the stock's price"), "{lines:?}");
    let (p, exits) = look(&d);
    assert!(p.sl_price.is_some_and(|x| x < p.entry) && p.target_price.is_some_and(|x| x > p.entry) && exits.is_empty(), "{p:?}");
}
