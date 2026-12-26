//! What keeps the desk going by itself, over its own beat: the market calendar and special sessions, and the simulators
//! after a stretch without prices. The broker is a stand-in whose prices follow the test's clock.
mod common;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use app::feed::{DeskFeed, FnoMap};
use app::state::{DeskOptions, DeskState};
use chrono::{NaiveDate, Timelike};
use common::*;
use dcore::calendar;
use dcore::clock::{date_iso, Dt};
use dcore::model::{strike_key, ChainFrame, ChainRow, Kind};
use feeds::feeds::{BrokerError, FeedResult};
use serde_json::{json, Value};
use server::Desk;
use store::history_days::BrokerGet;

/// The calendar is one for the whole program, so these tests take turns.
static ONE: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

const EXPIRY: (i32, u32, u32) = (2026, 12, 29);

fn expiry() -> NaiveDate {
    NaiveDate::from_ymd_opt(EXPIRY.0, EXPIRY.1, EXPIRY.2).unwrap()
}

/// The index: quiet, but 300 points up from 10:40 to 10:50 on 22 December.
fn spot(t: Dt) -> f64 {
    let m = t.hour() * 60 + t.minute();
    24_000.0 + (m % 7) as f64 + if date_iso(t.date_naive()) == "2026-12-22" && (640..650).contains(&m) { 300.0 } else { 0.0 }
}

/// A made-up premium: it moves half a rupee a point near the money.
fn premium(t: Dt, strike: f64, call: bool) -> f64 {
    let d = if call { spot(t) - strike } else { strike - spot(t) };
    (120.0 + 0.5 * d).max(2.0)
}

fn share() -> Value {
    json!({"id": "2885", "symbol": "RELIANCE", "name": "RELIANCE INDUSTRIES LTD", "segment": "EQUITY", "exchange": "NSE", "ws_code": "NSE:2885", "rest_code": "NSE_2885"})
}

/// Reliance: 2,955, and 20 rupees lower from 11:10 to 11:12.
fn reliance(t: Dt) -> f64 {
    let m = t.hour() * 60 + t.minute();
    2955.0 + (m % 3) as f64 * 0.5 - if (670..672).contains(&m) { 20.0 } else { 0.0 }
}

struct Feed {
    clock: TestClock,
    token: Arc<AtomicBool>,
    calls: Arc<AtomicUsize>,
}

fn price_of(code: &str, t: Dt) -> f64 {
    match code.replace([':', '_'], " ").split(' ').collect::<Vec<_>>()[..] {
        ["NFO", id] => {
            let id: i64 = id.parse().unwrap();
            premium(t, (id / 2) as f64, id % 2 == 0)
        }
        ["NSE", _] => reliance(t),
        ["NIDX", "40000107"] => 14.0,
        _ => spot(t),
    }
}

impl BrokerGet for Feed {
    fn get_json(&self, path: &str, params: &[(&str, String)], _timeout: f64) -> Result<Value, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if !path.contains("/market/historical/1minute") {
            return Err(format!("no answer for {path}"));
        }
        let (a, b) = (params[1].1.parse::<i64>().unwrap() / 1000, params[2].1.parse::<i64>().unwrap() / 1000);
        let now = self.clock.now().timestamp();
        let mut data = serde_json::Map::new();
        for code in params[0].1.split(',') {
            let rows: Vec<Value> = (a..b - 60)
                .step_by(60)
                .filter(|t| *t <= now)
                .map(|ts| {
                    let px = price_of(code, chrono::DateTime::from_timestamp(ts, 0).unwrap().with_timezone(&ist()));
                    json!({"ts": ts, "o": px, "h": px, "l": px, "c": px, "v": 5})
                })
                .collect();
            data.insert(code.into(), json!({"candles": rows}));
        }
        Ok(json!({"data": data}))
    }
}

impl DeskFeed for Feed {
    fn name(&self) -> String {
        "indstocks".into()
    }
    fn fetch_frame(&self, now: &Dt) -> FeedResult<ChainFrame> {
        if !self.token.load(Ordering::SeqCst) {
            return Err(BrokerError::TokenExpired("the token has expired".into()));
        }
        let mut f = ChainFrame::new(*now, spot(*now));
        f.vix = 14.0;
        for n in -20..=20 {
            let x = 24_000.0 + 50.0 * n as f64;
            for kind in [Kind::Upper, Kind::Lower] {
                let p = premium(*now, x, kind == Kind::Upper);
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
        Some(if self.token.load(Ordering::SeqCst) { "active" } else { "expired" }.into())
    }
    fn is_token_expired(&self) -> Option<bool> {
        Some(!self.token.load(Ordering::SeqCst))
    }
    fn fetch_quote(&self, instrument: &Value) -> FeedResult<Value> {
        if !self.token.load(Ordering::SeqCst) {
            return Err(BrokerError::TokenExpired("the token has expired".into()));
        }
        let code = instrument["ws_code"].as_str().or(instrument.as_str()).unwrap_or("").to_string();
        let mut q = if instrument.is_object() { instrument.clone() } else { json!({}) };
        q["ltp"] = json!(price_of(&code, self.clock.now()));
        Ok(q)
    }
    fn fno_contracts(&self) -> Option<Arc<FnoMap>> {
        let mut m = FnoMap::new();
        for n in -20..=20i64 {
            let x = 24_000 + 50 * n;
            for (kind, odd) in [(Kind::Upper, 0), (Kind::Lower, 1)] {
                m.insert((expiry(), strike_key(x as f64), kind), json!({"rest_code": format!("NFO_{}", 2 * x + odd), "ws_code": format!("NFO:{}", 2 * x + odd)}));
            }
        }
        Some(Arc::new(m))
    }
    fn broker_get(&self) -> Option<Arc<dyn BrokerGet + Send + Sync>> {
        Some(Arc::new(Feed { clock: self.clock.clone(), token: self.token.clone(), calls: self.calls.clone() }))
    }
    fn fno_stocks(&self) -> Option<FeedResult<Vec<feeds::stock_chain::FnoStock>>> {
        let equity = Arc::new(feeds::feeds::Instrument::Dict(share().as_object().unwrap().clone()));
        Some(Ok(vec![feeds::stock_chain::FnoStock { symbol: "RELIANCE".into(), key: "RELIANCE".into(), equity, expiries: [expiry()].into_iter().collect(), lot_size: Some(500.0) }]))
    }
}

struct Bench {
    dir: TmpDir,
    clock: TestClock,
    token: Arc<AtomicBool>,
    calls: Arc<AtomicUsize>,
    wall: std::cell::Cell<f64>,
}

impl Bench {
    fn new(tag: &str, start: Dt) -> Bench {
        let b = Bench { dir: TmpDir::new(tag), clock: TestClock::new(start), token: Arc::new(AtomicBool::new(true)), calls: Default::default(), wall: std::cell::Cell::new(1000.0) };
        calendar::install(&b.dir.join("shared"));
        b
    }
    /// The program starts: a desk on this folder's database, with its saved session when there is one.
    fn start(&self) -> Arc<DeskState> {
        let c = self.clock.clone();
        let base = self.clock.base;
        let mono: app::state::TimeFn = Arc::new(move || 1000.0 + (c.now() - base).num_seconds() as f64);
        let d = desk_with(&self.dir, 7, DeskOptions { skip_broker_restore: true, mono: Some(mono), ..self.clock.options() });
        d.with_inner(|g| g.live_feed = Some(Arc::new(Feed { clock: self.clock.clone(), token: self.token.clone(), calls: self.calls.clone() })));
        d
    }
    /// One beat a minute from the clock's time until `end`.
    fn until(&self, d: &DeskState, end: Dt) {
        while self.clock.now() < end {
            self.clock.advance_minutes(1);
            self.beat(d);
        }
    }
    fn beat(&self, d: &DeskState) {
        self.wall.set(self.wall.get() + 60.0);
        d.background_tick_at(Some(self.wall.get())).unwrap();
        for _ in 0..400 {
            if d.outright_check_idle() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        // the beats in between: here one, a second later
        d.background_tick_at(Some(self.wall.get() + 1.0)).unwrap();
    }
}

fn session(b: &Bench) -> std::path::PathBuf {
    b.dir.join("desk.session.pickle")
}

/// A sold call and put of the desk's own chain, stopped at −`stop` rupees; and 1,000 shares with a stop 10 rupees below.
fn open_trades(d: &DeskState, stop: f64) -> (String, String) {
    assert_eq!(post_view(d, json!({"source": {"mode": "live"}}))["mode"], "live");
    let leg = |k: &str, x: i64| json!({"kind": k, "side": "inverse", "strike": x, "expiry": date_iso(expiry()), "units": 1});
    let s = post(d, "/data/simlab", &json!({"action": "execute", "title": "Short strangle", "legs": [leg("U", 24_100), leg("L", 23_900)], "source_mode": "live", "live_mode": true, "sl_gd": -stop, "target_gd": 1_000_000.0, "trailing_sl": false}));
    let fno = s["positions"][0]["trade_id"].as_str().unwrap_or_else(|| panic!("{s}")).to_string();
    let q = json!({"action": "execute", "book": "stocks", "title": "Buy RELIANCE", "legs": [{"instrument": share(), "side": "buy", "qty": 1000, "entry": 2955.0}], "sl_gd": -10_000, "target_gd": 1_000_000});
    let s = post(d, "/data/simlab?book=stocks", &q);
    (fno, s["trade_id"].as_str().unwrap().to_string())
}

fn fno<'a>(v: &'a Value, id: &str) -> &'a Value {
    v["positions"].as_array().unwrap().iter().find(|p| p["trade_id"] == id).unwrap()
}

#[test]
fn a_token_entered_at_noon_and_the_simulators() {
    let _one = ONE.lock();
    let b = Bench::new("up-noon", at(2026, 12, 22, 10, 0));
    let d = b.start();
    d.set_background(true);
    b.beat(&d);
    let (short, shares) = open_trades(&d, 5000.0);
    b.until(&d, at(2026, 12, 22, 10, 5));
    assert_eq!(fno(&get(&d, "/data/simlab"), &short)["status"], "open");
    assert!(get(&d, "/data/upkeep/gaps_here")["reports"].as_array().unwrap().is_empty());

    // no token from 10:06 to 12:00
    b.token.store(false, Ordering::SeqCst);
    b.until(&d, at(2026, 12, 22, 12, 0));
    let (lab, stocks) = (get(&d, "/data/simlab"), get(&d, "/data/simlab?book=stocks"));
    assert_eq!((fno(&lab, &short)["status"].as_str(), fno(&stocks, &shares)["status"].as_str()), (Some("open"), Some("open")), "nobody could see them");

    b.token.store(true, Ordering::SeqCst);
    b.calls.store(0, Ordering::SeqCst);
    b.until(&d, at(2026, 12, 22, 12, 2));
    let (lab, stocks) = (get(&d, "/data/simlab"), get(&d, "/data/simlab?book=stocks"));
    let (p, q) = (fno(&lab, &short), fno(&stocks, &shares));
    // both reached their stop in between and are closed at the prices of noon, a small loss or gain, not the one of 10:40
    assert_eq!((p["status"].as_str(), q["status"].as_str()), (Some("exited"), Some("exited")), "{p}\n{q}");
    assert!(f(&p["total_pnl"]).abs() < 500.0 && f(&q["total_pnl"]).abs() < 1500.0, "{} {}", p["total_pnl"], q["total_pnl"]);
    assert!(p["sl_note"].as_str().unwrap().contains("SL reached at 10:41, while the desk had no prices"), "{}", p["sl_note"]);

    let r = get(&d, "/data/upkeep/gaps_here")["reports"].clone();
    let r = r.as_array().unwrap().iter().find(|r| r["part"] == "simulator").expect("its report").clone();
    assert_eq!((r["cause"].as_str(), r["checked"].as_i64(), r["late"].as_array().unwrap().len()), (Some("prices"), Some(2), 2), "{r}");
    let then: Vec<f64> = r["late"].as_array().unwrap().iter().map(|l| f(&l["then"])).collect();
    assert!(then.iter().all(|x| *x < -5000.0), "{r}");
    assert!(b.calls.load(Ordering::SeqCst) < 30, "{}", b.calls.load(Ordering::SeqCst));

    // told once, a few minutes after prices are back
    assert_eq!(d.tell_gaps().unwrap(), None, "the other desks may still be at it");
    b.until(&d, at(2026, 12, 22, 12, 7));
    let text = d.tell_gaps().unwrap().expect("the message");
    assert!(text.contains("No prices 10:05 to 12:01") && text.contains("2 had to close, at the prices of now") && text.contains("Stop hit at 10:41"), "{text}");
    assert_eq!(d.tell_gaps().unwrap(), None);
    // and the next minutes are ordinary ones
    assert_eq!(get(&d, "/data/upkeep/gaps_here")["reports"].as_array().unwrap().iter().filter(|r| r["part"] == "simulator").count(), 1);
    d.close();
}

#[test]
fn a_restart_in_mid_session() {
    let _one = ONE.lock();
    let b = Bench::new("up-restart", at(2026, 12, 22, 10, 0));
    let d = b.start();
    d.set_background(true);
    b.beat(&d);
    let (short, shares) = open_trades(&d, 60_000.0);
    b.until(&d, at(2026, 12, 22, 10, 35));
    assert!(d.save_session( &session(&b)));
    d.close();
    drop(d);
    // the server is down until 11:20
    b.clock.set(at(2026, 12, 22, 11, 20));
    let d = b.start();
    d.set_background(true);
    assert!(d.restore_session( &session(&b), &|_| Ok(())));
    b.until(&d, at(2026, 12, 22, 11, 22));
    let (lab, stocks) = (get(&d, "/data/simlab"), get(&d, "/data/simlab?book=stocks"));
    assert_eq!((fno(&lab, &short)["status"].as_str(), fno(&stocks, &shares)["status"].as_str()), (Some("open"), Some("exited")), "only the shares reached their stop");
    let r = get(&d, "/data/upkeep/gaps_here")["reports"].clone();
    let r = r.as_array().unwrap().iter().find(|r| r["part"] == "simulator").expect("its report").clone();
    assert_eq!((r["cause"].as_str(), r["minutes"].as_i64(), r["late"][0]["book"].as_str()), (Some("off"), Some(45), Some("Stock simulator")), "{r}");
    d.close();
}

/// Holidays, a Muhurat day and an own entry, as the desk and its page see them.
#[test]
fn market_days() {
    let _one = ONE.lock();
    let b = Bench::new("up-days", at(2027, 1, 26, 11, 0));
    let d = b.start();
    d.set_background(true);
    // Republic Day: closed, and no trade is looked at
    let v = get(&d, "/data/upkeep/days");
    assert_eq!((v["today"]["kind"].as_str(), v["today"]["name"].as_str(), v["next_open"].as_str()), (Some("closed"), Some("Republic Day"), Some("2027-01-27T09:15:00+05:30")), "{v}");
    b.until(&d, at(2027, 1, 26, 11, 3));
    let snaps = |d: &DeskState| -> i64 { d.store.conn().query_row("SELECT COUNT(*) FROM snapshots", [], |r| r.get(0)).unwrap_or(0) };
    assert_eq!(snaps(&d), 0);

    // Muhurat: its hours are entered on the page
    let pending = v["days"].as_array().unwrap().iter().find(|x| x["day"] == "2027-10-29").unwrap().clone();
    assert_eq!((pending["kind"].as_str(), pending["pending"].as_bool()), (Some("closed"), Some(true)));
    let v = post(&d, "/data/upkeep/days", &json!({"day": "2027-10-29", "kind": "special", "open": "18:15", "close": "19:15", "name": "Muhurat trading"}));
    let m = v["days"].as_array().unwrap().iter().find(|x| x["day"] == "2027-10-29").unwrap().clone();
    assert_eq!((m["short"].as_bool(), m["pending"].as_bool(), m["own"].as_bool()), (Some(true), Some(false), Some(true)));
    for bad in [json!({"day": "soon", "kind": "closed"}), json!({"day": "2027-07-07", "kind": "special", "open": "10:00", "close": "10:05"}), json!({"day": "2027-01-26", "remove": true})] {
        assert_eq!(refused(&d, "POST", "/data/upkeep/days", Some(&bad)).0, 400);
    }
    d.close();
}

#[test]
fn a_muhurat_evening() {
    let _one = ONE.lock();
    let b = Bench::new("up-muhurat", at(2026, 12, 22, 10, 0));
    // a short session of the test's own, on a Sunday evening
    calendar::save(&json!({"day": "2026-12-27", "kind": "special", "open": "18:15", "close": "19:15", "name": "Muhurat trading"}), false).unwrap();
    let d = b.start();
    d.set_background(true);
    b.beat(&d);
    let (short, _) = open_trades(&d, 60_000.0);
    b.until(&d, at(2026, 12, 22, 10, 2));
    b.clock.set(at(2026, 12, 27, 18, 13));
    let open_rows = |d: &DeskState| -> i64 { d.store.conn().query_row("SELECT COUNT(*) FROM live_trades", [], |r| r.get(0)).unwrap_or(0) };
    let before = open_rows(&d);
    b.until(&d, at(2026, 12, 27, 18, 14));
    let seen = |d: &DeskState| d.with_inner(|g| g.live_last_fetch_wall);
    let at_open = seen(&d);
    // its stop is moved so close that the evening's prices cross it
    b.until(&d, at(2026, 12, 27, 18, 20));
    assert!(seen(&d) > at_open, "prices are read in the evening");
    assert_eq!(fno(&get(&d, "/data/simlab"), &short)["status"], "open");
    post(&d, "/data/simlab", &json!({"action": "set_levels", "trade_id": short, "sl_gd": 1.0e6, "target_gd": 2.0e6}));
    b.until(&d, at(2026, 12, 27, 18, 25));
    assert_eq!(fno(&get(&d, "/data/simlab"), &short)["status"], "exited", "stops are watched");
    assert!(d.store.latest_capture_time().unwrap().is_some_and(|t| date_iso(t.with_timezone(&ist()).date_naive()) == "2026-12-27"), "and prices are recorded");
    assert_eq!(open_rows(&d), before, "the algo opens nothing");
    // the evening before a special session is over the desk sleeps again
    b.clock.set(at(2026, 12, 27, 20, 0));
    let last = seen(&d);
    b.until(&d, at(2026, 12, 27, 20, 3));
    assert_eq!(seen(&d), last);
    d.close();
}
