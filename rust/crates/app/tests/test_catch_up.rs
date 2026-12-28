//! After a stretch without prices (a token entered at 12:00, a server that was off): the algo loop as the desk runs it,
//! with a stand-in for the broker's history and chain. What was reached meanwhile closes at the prices of now and is
//! reported once; nothing opens at an old price.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;

use app::algo_kit::DeskRankKit;
use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use dcore::clock::{date_iso, localize_naive, Dt};
use dcore::gaps;
use dcore::model::{ChainFrame, ChainRow, Kind};
use dcore::num::py_round0;
use dcore::Settings;
use opening::algo_auto::{AlgoAuto, AlgoDesk, Quote, GAP_KEY};
use opening::catch_up::Contract;
use opening::algo_live as al;
use opening::option_estimator::{OptionEstimator, TauClock, TradingClock};
use parking_lot::Mutex;
use serde_json::{json, Value};
use store::history_days::BrokerGet;
use store::telemetry::TelemetryStore;

const IST: i64 = 19_800;

/// a Monday; the weekly expiry is the next day
fn day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 14).unwrap()
}

fn t(h: u32, m: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(h, m, 0).unwrap()
}

fn at(d: NaiveDate, h: u32, m: u32) -> Dt {
    localize_naive(d.and_time(t(h, m)) + Duration::seconds(5), &Settings::default())
}

fn sessions(n: usize, end: NaiveDate) -> Vec<NaiveDate> {
    let (mut out, mut d) = (vec![], end);
    while out.len() < n {
        if d.weekday().num_days_from_monday() < 5 {
            out.push(d);
        }
        d -= Duration::days(1);
    }
    out.reverse();
    out
}

struct World {
    est: OptionEstimator,
    clock: TradingClock,
}

impl World {
    fn new() -> World {
        World { est: OptionEstimator::load().expect("the trained estimator"), clock: TradingClock::with_days(&sessions(330, day() - Duration::days(1))) }
    }
    /// The index at a minute: quiet around 24,000, except on the Monday, when it jumps 450 points at 10:40 and is back at
    /// 10:50, and on the Wednesday after the expiry, when it is 700 higher.
    fn spot(&self, at: NaiveDateTime) -> f64 {
        let k = at.and_utc().timestamp().div_euclid(60) as f64;
        let calm = 24_000.0 + 12.0 * (k / 41.0).sin() + 5.0 * (k / 7.0).cos();
        let jump = at.date() == day() && at.time() >= t(10, 40) && at.time() < t(10, 50);
        calm + if jump { 450.0 } else { 0.0 } + if at.date() > day() + Duration::days(1) { 700.0 } else { 0.0 }
    }
    fn option(&self, at: NaiveDateTime, e: NaiveDate, x: f64, call: bool) -> f64 {
        self.est.price(self.spot(at), x, self.clock.tau(at, e), 14.0, call).max(0.05)
    }
}

/// The broker and the desk around the loop.
struct Fake {
    w: Arc<World>,
    store: TelemetryStore,
    db: String,
    now: Mutex<NaiveDateTime>,
    token: Arc<AtomicBool>,
    asked: Arc<Mutex<Vec<String>>>,
    told: Mutex<Vec<(String, String)>>,
    /// a price that never moves, as on a closed day
    frozen: AtomicBool,
    /// strikes each side of the money in the chain (40, or 20 as on the desk)
    reach: AtomicI64,
    /// the desk prices options beyond the chain for the open trades
    far: AtomicBool,
}

struct Feed {
    w: Arc<World>,
    now: NaiveDateTime,
    asked: Arc<Mutex<Vec<String>>>,
    frozen: bool,
}

impl BrokerGet for Feed {
    fn get_json(&self, path: &str, params: &[(&str, String)], _timeout: f64) -> Result<Value, String> {
        self.asked.lock().push(format!("{path} {}", params[0].1));
        let step: i64 = path.rsplit('/').next().unwrap().trim_end_matches("minute").parse().map_err(|_| format!("no answer for {path}"))?;
        let ms = |k: usize| params[k].1.parse::<i64>().unwrap() / 1000;
        let last = self.now.and_utc().timestamp() - IST;
        let mut data = serde_json::Map::new();
        for code in params[0].1.split(',') {
            let mut rows = vec![];
            let mut ts = ms(1);
            while ts < ms(2) - 60 && ts <= last {
                let wall = chrono::DateTime::from_timestamp(ts + IST, 0).unwrap().naive_utc();
                if self.frozen && wall.date() == self.now.date() {
                    break;
                }
                let px = match code.strip_prefix("NFO_") {
                    // NFO_20261215_24500_CE
                    Some(c) => {
                        let p: Vec<&str> = c.split('_').collect();
                        let e = NaiveDate::parse_from_str(p[0], "%Y%m%d").unwrap();
                        self.w.option(wall, e, p[1].parse().unwrap(), p[2] == "CE")
                    }
                    None if step == 5 => 14.0,
                    None => self.w.spot(wall),
                };
                rows.push(json!({"ts": ts, "o": px, "h": px * 1.00005, "l": px * 0.99995, "c": px, "v": 100}));
                ts += 60 * step;
            }
            data.insert(code.into(), json!({"candles": rows}));
        }
        Ok(json!({"data": data}))
    }
}

impl AlgoDesk for Fake {
    fn store(&self) -> Option<&TelemetryStore> {
        Some(&self.store)
    }
    fn background(&self) -> bool {
        true
    }
    fn history_feed(&self) -> Option<Arc<dyn BrokerGet + Send + Sync>> {
        self.token.load(Ordering::SeqCst).then(|| {
            Arc::new(Feed { w: self.w.clone(), now: *self.now.lock(), asked: self.asked.clone(), frozen: self.frozen.load(Ordering::SeqCst) }) as Arc<dyn BrokerGet + Send + Sync>
        })
    }
    fn has_fno_contracts(&self) -> bool {
        true
    }
    fn fno_code(&self, e: NaiveDate, x: f64, kind: Kind) -> Option<String> {
        Some(format!("NFO_{}_{x}_{}", e.format("%Y%m%d"), if kind == Kind::Upper { "CE" } else { "PE" }))
    }
    fn live_frame(&self) -> opening::util::PyResult<Option<ChainFrame>> {
        if !self.token.load(Ordering::SeqCst) {
            return Err(opening::util::PyErr::new("TokenExpiredError", "the token has expired"));
        }
        let now = *self.now.lock();
        let priced = if self.frozen.load(Ordering::SeqCst) { sessions(2, now.date())[0].and_time(t(15, 29)) } else { now };
        let spot = self.w.spot(priced);
        let mut f = ChainFrame::new(localize_naive(now, &Settings::default()), spot);
        f.vix = 14.0;
        for k in 0..4 {
            let e = day() + Duration::days(1 + 7 * k);
            if e < now.date() {
                continue;
            }
            let centre = py_round0(spot / 50.0) * 50.0;
            let reach = self.reach.load(Ordering::SeqCst);
            for n in -reach..=reach {
                let x = centre + 50.0 * n as f64;
                for call in [true, false] {
                    let p = self.w.option(priced, e, x, call);
                    let mut r = ChainRow::new(e, x, if call { Kind::Upper } else { Kind::Lower });
                    (r.ltp, r.bid, r.ask, r.volume) = (p, p * 0.995, p * 1.005, 1000.0);
                    f.rows.push(r);
                }
            }
        }
        Ok(Some(f))
    }
    fn held_quotes(&self, wanted: &[Contract]) -> std::collections::HashMap<Contract, Quote> {
        if !self.far.load(Ordering::SeqCst) {
            return Default::default();
        }
        let now = *self.now.lock();
        wanted.iter().map(|c| (*c, Quote::mid(self.w.option(now, c.0, f64::from_bits(c.1), c.2)))).collect()
    }
    fn notify(&self, _kind: &str, text: &str, key: &str) -> Result<(), String> {
        self.told.lock().push((key.into(), text.into()));
        Ok(())
    }
    fn db_path(&self) -> Option<String> {
        Some(self.db.clone())
    }
}

struct Desk {
    fake: Arc<Fake>,
    dir: std::path::PathBuf,
}

impl Drop for Desk {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Desk {
    fn new(tag: &str) -> Desk {
        let dir = std::env::temp_dir().join(format!("catch-up-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("desk.db").to_string_lossy().into_owned();
        let store = TelemetryStore::open(Some(&db), &Settings::default()).unwrap();
        // the day rules are other tests' business
        misc::day_rules::save(&dir.join("shared"), &misc::day_rules::DayRules { enabled: false, ..Default::default() }).unwrap();
        let w = Arc::new(World::new());
        {
            let c = store.conn();
            for (k, d) in sessions(330, day() - Duration::days(1)).iter().enumerate() {
                let x = 24_000.0 * (1.0 + 0.03 * (k as f64 / 23.0).sin() + 0.004 * (k as f64 * 1.7).sin());
                c.execute(
                    "INSERT INTO daily_bars (day, open, high, low, close, vix_close, source) VALUES (?, ?, ?, ?, ?, 14.0, 'broker')",
                    rusqlite::params![date_iso(*d), x * 0.999, x * 1.006, x * 0.994, x],
                )
                .unwrap();
            }
        }
        let fake = Fake {
            w,
            store,
            db,
            now: Mutex::new(day().and_time(t(9, 15))),
            token: Arc::new(AtomicBool::new(true)),
            asked: Default::default(),
            told: Default::default(),
            frozen: AtomicBool::new(false),
            reach: AtomicI64::new(40),
            far: AtomicBool::new(true),
        };
        Desk { fake: Arc::new(fake), dir }
    }
    /// A program just started on this database.
    fn start(&self) -> Arc<AlgoAuto> {
        let a = Arc::new(AlgoAuto::new(Settings::default(), None));
        a.set_rank_kit(Arc::new(DeskRankKit));
        a
    }
    /// One minute's step at `now`; the desk says it is alive.
    fn run(&self, a: &AlgoAuto, d: NaiveDate, h: u32, m: u32) {
        let now = at(d, h, m);
        *self.fake.now.lock() = now.naive_local();
        gaps::alive(&self.fake.store.conn(), now.timestamp()).unwrap();
        let state: Arc<dyn AlgoDesk> = self.fake.clone();
        a.run(&state, &now);
        assert_ne!(a.live_status()["state"], "error", "{}", a.live_status());
    }
    /// A sold strangle of the multi-day kind for Profile 2, opened at 10:00 on the Monday: 65 of each, its stop and
    /// target in rupees. Returns its id.
    fn strangle(&self, stop: f64, target: f64, expiry: NaiveDate) -> i64 {
        let start = day().and_time(t(10, 0));
        let w = &self.fake.w;
        let legs: Vec<Value> = [(24_400.0, true), (23_600.0, false)]
            .iter()
            .map(|(x, call)| {
                let p = w.option(start, expiry, *x, *call);
                json!({"q": -65, "k": if *call { "CE" } else { "PE" }, "x": x, "e": date_iso(expiry), "in": p, "mid0": p, "mult": 65})
            })
            .collect();
        let c = self.fake.store.conn();
        c.execute_batch(al::SCHEMA).unwrap();
        for (col, kind) in al::REPORT_COLUMNS {
            let _ = c.execute(&format!("ALTER TABLE live_trades ADD COLUMN {col} {kind}"), []);
        }
        let entry = at(day(), 10, 0).timestamp();
        c.execute(
            "INSERT INTO live_trades (sim, piece, style, kind, side, name, legs, lots, entry_ts, spot_in, risk, margin, target_r, trail, expiry, last_ts, \
             checked_ts, mark, status, best, mfe, mae, vix_in, pnl_target, pnl_stop, costs_in) VALUES ('p2', 'multiday', 'multiday', 'strategy', 0, \
             'short_strangle', ?, 1, ?, 24000, 2500, 150000, 2, 0, ?, ?, ?, 0, 'open', 24000, 0, 0, 14, ?, ?, 100)",
            rusqlite::params![json!(legs).to_string(), entry, date_iso(expiry), at(expiry, 15, 27).timestamp(), entry, target, stop],
        )
        .unwrap();
        c.last_insert_rowid()
    }
    fn trade(&self, id: i64) -> Value {
        let c = self.fake.store.conn();
        c.query_row("SELECT status, reason, exit_ts, net, why_out, mae FROM live_trades WHERE id = ?", [id], |r| {
            Ok(json!({"status": r.get::<_, String>(0)?, "reason": r.get::<_, Option<String>>(1)?, "exit": r.get::<_, Option<i64>>(2)?, "net": r.get::<_, Option<f64>>(3)?,
                      "why": r.get::<_, Option<String>>(4)?, "mae": r.get::<_, Option<f64>>(5)?}))
        })
        .unwrap()
    }
    fn opened_since(&self, ts: i64) -> i64 {
        self.fake.store.conn().query_row("SELECT COUNT(*) FROM live_trades WHERE entry_ts >= ?", [ts], |r| r.get(0)).unwrap()
    }
    fn reports(&self) -> Vec<Value> {
        gaps::recent(&self.fake.store.conn(), 0).unwrap()
    }
}

#[test]
fn a_token_entered_at_noon() {
    let d = Desk::new("noon");
    let a = d.start();
    d.run(&a, day(), 10, 1);
    let hit = d.strangle(-2500.0, 1e9, day() + Duration::days(1));
    let calm = d.strangle(-1e9, 1e9, day() + Duration::days(8));
    d.run(&a, day(), 10, 2);
    assert_eq!((d.trade(hit)["status"].as_str(), d.reports().len()), (Some("open"), 0));

    // the token dies at 10:03: the desk runs on, blind
    d.fake.token.store(false, Ordering::SeqCst);
    let blind = d.start();
    for k in 0..118 {
        let t = at(day(), 10, 3) + Duration::minutes(k);
        gaps::alive(&d.fake.store.conn(), t.timestamp()).unwrap();
        if k % 15 == 0 {
            d.run(&blind, day(), t.hour(), t.minute());
        }
    }
    assert_eq!(d.trade(hit)["status"], "open");
    let marked = gaps::marked(&d.fake.store.conn(), GAP_KEY).unwrap().unwrap();
    assert_eq!(marked, at(day(), 10, 2).timestamp(), "looking without prices is not looking");

    // it is entered at 12:00
    d.fake.token.store(true, Ordering::SeqCst);
    d.fake.told.lock().clear();
    d.fake.asked.lock().clear();
    let back = d.start();
    d.run(&back, day(), 12, 1);
    let now = at(day(), 12, 1).timestamp();

    // the jump of 10:40 would have stopped the first trade: it is closed now, at the price of now
    let got = d.trade(hit);
    assert_eq!((got["status"].as_str(), got["reason"].as_str(), got["exit"].as_i64()), (Some("closed"), Some("stop"), Some(now)), "{got}");
    assert!(got["why"].as_str().unwrap().contains("at 10:41, while the desk had no prices"), "{got}");
    assert!(got["net"].as_f64().unwrap() > -2500.0 && got["mae"].as_f64().unwrap() < -2500.0, "{got}");
    assert_eq!(d.trade(calm)["status"], "open");

    // one report, with what it would have made then and what it made now
    let r = d.reports();
    assert_eq!(r.len(), 1, "{r:?}");
    let r = &r[0];
    assert_eq!((r["part"].as_str(), r["cause"].as_str(), r["minutes"].as_i64(), r["checked"].as_i64()), (Some("algo"), Some("prices"), Some(118), Some(2)), "{r}");
    let late = &r["late"][0];
    assert_eq!((r["late"].as_array().unwrap().len(), late["book"].as_str(), late["at"].as_i64()), (1, Some("Profile 2"), Some(at(day(), 10, 41).timestamp() - 5)));
    assert!(late["then"].as_f64().unwrap() < -2500.0 && late["now"].as_f64().unwrap() > -2500.0, "{late}");
    assert_eq!(r["unsure"], json!([]), "{r}");
    // the 11:00 decision is made again on fresh prices; nothing is opened as of an older time
    let again = r["again"].to_string();
    assert!(again.contains("11:00 multi-day decision, made at 12:01"), "{r}");
    let old: i64 = d.fake.store.conn().query_row("SELECT COUNT(*) FROM live_trades WHERE entry_ts > ? AND entry_ts < ?", [marked, now], |r| r.get(0)).unwrap();
    assert_eq!(old, 0);
    // no message of its own for the trade: the desk's one summary has it
    let told = d.fake.told.lock().clone();
    assert!(told.iter().all(|x| !x.0.starts_with("live-close")), "{told:?}");
    // a few calls to the broker, not one per trade and minute
    let options = d.fake.asked.lock().iter().filter(|x| x.contains("NFO_")).count();
    assert!(options <= 2, "{:?}", d.fake.asked.lock());

    // the next minute is an ordinary one
    d.run(&back, day(), 12, 2);
    assert_eq!((d.reports().len(), d.trade(calm)["status"].as_str()), (1, Some("open")));
}

#[test]
fn a_server_that_was_off_in_mid_session() {
    let d = Desk::new("off");
    let a = d.start();
    d.run(&a, day(), 10, 1);
    let id = d.strangle(-15_000.0, 1e9, day() + Duration::days(8));
    d.run(&a, day(), 10, 30);
    drop(a);
    // up again at 11:15
    let b = d.start();
    let before = d.opened_since(0);
    d.run(&b, day(), 11, 15);
    let r = d.reports();
    let last = r.last().unwrap();
    assert_eq!((last["cause"].as_str(), last["minutes"].as_i64()), (Some("off"), Some(44)), "{last}");
    // the jump cost less than this trade's stop: the trade is open and was looked through
    assert_eq!((d.trade(id)["status"].as_str(), last["checked"].as_i64()), (Some("open"), Some(before)), "{last}");
}

#[test]
fn options_that_expired_meanwhile_settle_at_their_own_close() {
    let d = Desk::new("expired");
    let a = d.start();
    d.run(&a, day(), 10, 1);
    let id = d.strangle(-1e9, 1e9, day() + Duration::days(1));
    d.run(&a, day(), 10, 2);
    // off from Monday morning to Wednesday, after the Tuesday expiry
    let wed = day() + Duration::days(2);
    let b = d.start();
    d.run(&b, wed, 10, 0);
    let got = d.trade(id);
    assert_eq!((got["status"].as_str(), got["reason"].as_str()), (Some("closed"), Some("expiry")), "{got}");
    // both ended worthless on Tuesday, though the index stands 700 higher on Wednesday
    assert!(got["net"].as_f64().unwrap() > 0.0, "{got}");
    assert!(got["why"].as_str().unwrap().contains("expired on 15 Dec"), "{got}");
}

#[test]
fn a_closed_day_the_calendar_does_not_know() {
    let d = Desk::new("frozen");
    let a = d.start();
    d.fake.frozen.store(true, Ordering::SeqCst);
    d.run(&a, day(), 9, 18);
    let id = d.strangle(-1.0, 1.0, day() + Duration::days(8));
    for (h, m) in [(9, 21), (9, 22), (11, 1), (15, 21)] {
        d.run(&a, day(), h, m);
    }
    assert!(a.live_status()["message"].as_str().unwrap().contains("have not moved"), "{}", a.live_status());
    assert!(a.frozen_on(day()));
    assert_eq!(d.opened_since(0), 1, "nothing opens");
    assert_eq!(d.trade(id)["status"], "open", "and nothing closes");
}

// ---- an option the index has moved away from -----------------------------------------------------------------------

impl Desk {
    /// One option sold at 10:00 on the Monday, multi-day kind.
    fn sold(&self, x: f64, call: bool, expiry: NaiveDate, stop: f64, target: f64) -> i64 {
        let id = self.strangle(stop, target, expiry);
        let p = self.fake.w.option(day().and_time(t(10, 0)), expiry, x, call);
        let leg = json!([{"q": -65, "k": if call { "CE" } else { "PE" }, "x": x, "e": date_iso(expiry), "in": p, "mid0": p, "mult": 65}]);
        self.fake.store.conn().execute("UPDATE live_trades SET name = 'short_call', legs = ? WHERE id = ?", rusqlite::params![leg.to_string(), id]).unwrap();
        id
    }
    fn row(&self, id: i64) -> Value {
        let c = self.fake.store.conn();
        c.query_row("SELECT mark, priced_ts, legs, status FROM live_trades WHERE id = ?", [id], |r| {
            Ok(json!({"mark": r.get::<_, Option<f64>>(0)?, "priced": r.get::<_, Option<i64>>(1)?, "legs": serde_json::from_str::<Value>(&r.get::<_, String>(2)?).unwrap(), "status": r.get::<_, String>(3)?}))
        })
        .unwrap()
    }
}

/// 22 strikes above the money: outside a chain of 20 each side, inside it only while the index is 450 higher.
const FAR: f64 = 25_100.0;

#[test]
fn an_option_outside_the_chain_is_priced_and_stopped() {
    let d = Desk::new("far");
    d.fake.reach.store(20, Ordering::SeqCst);
    let a = d.start();
    d.run(&a, day(), 10, 1);
    let e = day() + Duration::days(8);
    let (calm, near) = (d.sold(FAR, true, e, -1e9, 1e9), d.sold(24_200.0, true, e, -1e9, 1e9));
    d.run(&a, day(), 10, 20);
    let now = at(day(), 10, 20);
    for id in [calm, near] {
        let r = d.row(id);
        let g = &r["legs"][0];
        let px = d.fake.w.option(now.naive_local(), e, g["x"].as_f64().unwrap(), true);
        assert_eq!(r["priced"].as_i64(), Some(now.timestamp()), "{r}");
        assert!((g["now"].as_f64().unwrap() - px).abs() < 1e-6, "the leg shows its own price: {r}, {px}");
        assert!((r["mark"].as_f64().unwrap() - (-65.0) * (px - g["in"].as_f64().unwrap())).abs() < 1e-6, "{r}");
    }

    // without a price for it the trade keeps the old numbers and says since when; the others go on
    d.fake.far.store(false, Ordering::SeqCst);
    d.run(&a, day(), 10, 35);
    assert_eq!(d.row(calm)["priced"].as_i64(), Some(now.timestamp()));
    assert_eq!(d.row(near)["priced"].as_i64(), Some(at(day(), 10, 35).timestamp()));
    let state: Arc<dyn AlgoDesk> = d.fake.clone();
    let view = a.live_view(&*state).unwrap();
    let book = view["sims"].as_array().unwrap().iter().find(|s| s["id"] == "p2").unwrap();
    let card = |id: i64| book["positions"].as_array().unwrap().iter().find(|p| p["id"] == id).unwrap().clone();
    assert_eq!((card(calm)["stale"].as_i64(), card(near)["stale"].is_null()), (Some(now.timestamp()), true), "{book}");

    // its target is reached at once when there is a price again
    d.fake.store.conn().execute("UPDATE live_trades SET pnl_target = -1e8 WHERE id = ?", [calm]).unwrap();
    d.run(&a, day(), 10, 36);
    assert_eq!(d.trade(calm)["status"], "open");
    d.fake.far.store(true, Ordering::SeqCst);
    d.run(&a, day(), 10, 37);
    assert_eq!((d.trade(calm)["status"].as_str(), d.trade(calm)["reason"].as_str()), (Some("closed"), Some("target")));
}

#[test]
fn a_far_option_ends_on_its_last_day() {
    let d = Desk::new("last-day");
    d.fake.reach.store(20, Ordering::SeqCst);
    let a = d.start();
    d.run(&a, day(), 10, 1);
    let e = day() + Duration::days(1);
    let id = d.sold(FAR, true, e, -1e9, 1e9);
    // above Rs 1 so that only its time ends it
    d.fake.store.conn().execute("UPDATE live_trades SET last_ts = ? WHERE id = ?", rusqlite::params![at(day(), 10, 30).timestamp(), id]).unwrap();
    d.run(&a, day(), 10, 31);
    assert_eq!(d.trade(id)["status"], "closed", "{}", d.trade(id));
}

#[test]
fn the_unseen_minutes_are_gone_through_once_and_only_when_asked() {
    let d = Desk::new("unseen");
    d.fake.reach.store(20, Ordering::SeqCst);
    d.fake.far.store(false, Ordering::SeqCst);
    let a = d.start();
    d.run(&a, day(), 10, 1);
    let e = day() + Duration::days(8);
    let entry = d.fake.w.option(day().and_time(t(10, 0)), e, FAR, true);
    // the 450 points of 10:40 to 10:50 bring the strike back into the chain: the books saw those minutes themselves
    let jump = -65.0 * (d.fake.w.option(day().and_time(t(10, 41)), e, FAR, true) - entry);
    let seen = d.sold(FAR, true, e, jump * 0.5, 1e9);
    // a put that far below is out of sight all along, and the jump takes it to its target
    let put = 22_800.0;
    let p0 = d.fake.w.option(day().and_time(t(10, 0)), e, put, false);
    let made = 65.0 * (p0 - d.fake.w.option(day().and_time(t(10, 41)), e, put, false));
    assert!(made > 5.0, "{made}");
    let hit = d.sold(put, false, e, -1e9, made * 0.9);
    d.run(&a, day(), 11, 30);
    assert_eq!((d.trade(seen)["status"].as_str(), d.trade(hit)["status"].as_str()), (Some("open"), Some("open")));

    // asked for: the put is closed at the minute it was reached and at the price of then
    let shared = d.dir.join("shared");
    std::fs::write(shared.join(opening::unseen::ASK), "").unwrap();
    d.run(&a, day(), 12, 0);
    let got = d.trade(hit);
    assert_eq!((got["status"].as_str(), got["reason"].as_str(), got["exit"].as_i64()), (Some("closed"), Some("target"), Some(at(day(), 10, 41).timestamp() - 5)), "{got}");
    assert!((got["net"].as_f64().unwrap() - (made - 100.0)).abs() < 1.0, "{got} {made}");
    assert!(got["why"].as_str().unwrap().contains("too far from the index"), "{got}");
    assert_eq!(d.trade(seen)["status"], "open", "a stop crossed while the option was in sight is the books' own business");
    let list: Value = serde_json::from_str(&std::fs::read_to_string(shared.join("replay_unseen_nifty.json")).unwrap()).unwrap();
    assert_eq!((list.as_array().unwrap().len(), list[0]["id"].as_i64()), (1, Some(hit)), "{list}");

    // once: a second trade of the same kind is not touched
    let later = d.sold(put, false, e, -1e9, made * 0.9);
    d.run(&a, day(), 12, 2);
    assert_eq!(d.trade(later)["status"], "open");
}

#[test]
fn no_target_asks_for_more_than_a_sold_option_can_make() {
    use strat::strategies::{build, FULL_LIBRARY};
    let d = Desk::new("reachable");
    let mut frame = d.fake.live_frame().unwrap().unwrap();
    let e = day() + Duration::days(1);
    for (px, taken) in [(162.0, true), (51.5, true), (50.5, false), (30.0, false)] {
        for r in frame.rows.iter_mut().filter(|r| r.expiry == e) {
            (r.ltp, r.bid, r.ask) = (px, px, px);
        }
        let cfg = Settings::default();
        let priced = quant::pricing::price_chain_arc(Arc::new(frame.clone()), &cfg, Some(frame.ts), "black-76").unwrap();
        let b = build(&FULL_LIBRARY["short_call"], &priced, Some(e), 1, Some(65), "mid", &cfg).unwrap();
        let got = al::rr_exit(&b, 2.0).unwrap();
        assert_eq!(got.is_some(), taken, "sold at {px}: {got:?}");
        if let Some((loss, target)) = got {
            assert!(target <= (px - 1.0) * 65.0 && (loss - target / 2.0).abs() < 1e-6, "sold at {px}: {loss} {target}");
        }
    }
}
