//! Port of tests/test_algo_auto.py: the paper loop must trade like the backtests, the book takes only passed
//! sources inside the limits, events keep the book out, the desk's checks and alerts, switched off.
//! The backtest itself (optionselling.backtest.simulate) is not ported here: its trades on the same bars are
//! stored by gen_opening.py and the shadows are compared with them.
mod common;

use chrono::{Duration, NaiveDate};
use common::*;
use dcore::clock::{localize_naive, Dt};
use misc::algo_risk::RiskLimits;
use opening::algo_auto::{AlgoAuto, AlgoDesk};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use store::history_days::BrokerGet;
use store::telemetry::TelemetryStore;

fn utc_ist(epoch: i64) -> chrono::NaiveDateTime {
    ist(epoch)
}

#[test]
fn shadow_trades_match_the_backtest() {
    let m = minutes("m4");
    let bt = golden()["algo_auto"]["backtest"].as_array().unwrap();
    assert!(bt.len() >= 3);
    let eng = run_engine(&m, source_for("ema_cross_5m", false, 0.0), None, &[], None);
    let live = eng.rows("shadow = 1", &[]).unwrap();
    assert_eq!(live.len(), bt.len());
    for (b, r) in bt.iter().zip(&live) {
        let entry = utc_ist(r["entry_ts"].as_i64().unwrap());
        let entry = entry - Duration::seconds(entry.and_utc().timestamp() % 60);
        assert_eq!(entry, naive(s(&b["entry_ts"])));
        assert_eq!(r["side"].as_i64(), b["side"].as_i64());
        assert_eq!(r["kind"], b["kind"]);
        assert_eq!(r["status"], "closed");
        assert!((f(&r["spot_in"]) - f(&b["spot_in"])).abs() < 1e-9);
        assert!((f(&r["prem_in"]) - f(&b["prem_in"])).abs() < 1e-9);
        assert_eq!(r["reason"], b["reason"]);
        let out = utc_ist(r["exit_ts"].as_i64().unwrap());
        let out = out - Duration::seconds(out.and_utc().timestamp() % 60);
        let lag = (out - naive(s(&b["exit_ts"]))).num_minutes();
        // the backtest fills a stop or target inside the bar that touches it; live acts when that bar closes
        assert_eq!(lag, if b["reason"] == "time" { 0 } else { 1 }, "{}", b["reason"]);
        if b["reason"] == "time" {
            assert!((f(&r["prem_out"]) - f(&b["prem_out"])).abs() < 1e-9);
        }
    }
}

#[test]
fn book_takes_only_passed_sources_and_respects_the_limits() {
    let m = minutes("m3");
    let eng = run_engine(&m, source_for("ema_cross_5m", false, 0.3), None, &[], None);
    assert!(eng.rows("shadow = 0", &[]).unwrap().is_empty()); // not passed: shadow only
    let eng = run_engine(&m, source_for("ema_cross_5m", true, 0.3), None, &[], None);
    let book = eng.rows("shadow = 0", &[]).unwrap();
    let shadow = eng.rows("shadow = 1", &[]).unwrap();
    assert!(!book.is_empty() && book.len() <= shadow.len());
    let lim = RiskLimits::default();
    let budget = lim.risk_per_trade * lim.capital;
    for r in &book {
        // sized on the loss at the nearer of the Nifty stop and the premium stop
        let loss_unit = (f(&r["delta"]).abs() * f(&r["stop_dist"])).min(0.5 * f(&r["prem_in_mid"]));
        assert!(r["lots"].as_i64().unwrap() >= 1 && loss_unit * f(&r["qty"]) <= budget + 1e-6);
    }
    let mut per_day: BTreeMap<NaiveDate, i64> = BTreeMap::new();
    for r in &book {
        let d = chrono::DateTime::from_timestamp(r["entry_ts"].as_i64().unwrap(), 0).unwrap().date_naive();
        *per_day.entry(d).or_default() += 1;
    }
    assert!(per_day.values().max().copied().unwrap() <= lim.max_intraday_trades);
    // a tiny daily loss limit stops the book after its first losing trade of the day
    let tight = RiskLimits { max_daily_loss: 0.0001, ..RiskLimits::default() };
    let eng = run_engine(&m, source_for("ema_cross_5m", true, 0.3), Some(tight), &[], None);
    let mut days: BTreeMap<NaiveDate, Vec<Value>> = BTreeMap::new();
    for r in eng.rows("shadow = 0", &[]).unwrap() {
        let d = chrono::DateTime::from_timestamp(r["entry_ts"].as_i64().unwrap(), 0).unwrap().date_naive();
        days.entry(d).or_default().push(Value::Object(r));
    }
    for trades in days.values() {
        let losses: Vec<usize> = trades.iter().enumerate().filter(|(_, t)| t["net"].as_f64().unwrap_or(0.0) < 0.0).map(|(k, _)| k).collect();
        if let Some(first) = losses.first() {
            assert_eq!(*first, trades.len() - 1); // nothing opened after the first loss
        }
    }
}

#[test]
fn events_keep_the_book_out_but_not_the_shadows() {
    let m = minutes("m3");
    let src = source_for("ema_cross_5m", true, 0.3);
    let plain = run_engine(&m, src.clone(), None, &[], None);
    let first = plain.rows("shadow = 0", &[]).unwrap()[0].clone();
    let at = ist(first["entry_ts"].as_i64().unwrap()) + Duration::minutes(30); // the first book trade falls in the hour before it
    let ev = misc::algo_risk::EventTime { at, title: "RBI policy".into(), importance: 3 };
    let blocked = run_engine(&m, src, None, &[ev], None);
    assert_eq!(blocked.rows("shadow = 1", &[]).unwrap().len(), plain.rows("shadow = 1", &[]).unwrap().len());
    for r in blocked.rows("shadow = 0", &[]).unwrap() {
        let (t, until) = (ist(r["entry_ts"].as_i64().unwrap()), ist(r["last_ts"].as_i64().unwrap()));
        assert!(!(at - Duration::minutes(60) <= t && t <= at + Duration::minutes(30)));
        assert!(!(t < at && at <= until));
    }
    assert!(!blocked.rows("shadow = 0", &[]).unwrap().iter().any(|r| r["entry_ts"] == first["entry_ts"]));
    let conn = blocked.conn.lock();
    let mut st = conn.prepare("SELECT text FROM algo_events WHERE kind = 'decision'").unwrap();
    let logged: Vec<String> = st.query_map([], |r| r.get(0)).unwrap().map(|x| x.unwrap()).collect();
    assert!(logged.iter().any(|t| t.contains("event blackout: RBI policy")));
}

#[test]
fn a_trade_has_the_lot_of_its_own_expiry() {
    let m = minutes("m4");
    let run = |lots: &[(NaiveDate, i64)]| {
        run_engine_lots(&m, source_for("ema_cross_5m", false, 0.0), None, &[], None, lots.iter().copied().collect()).rows("shadow = 1", &[]).unwrap()
    };
    let (table, listed, other) = (run(&[]), run(&[(expiry(), 80)]), run(&[(expiry() + Duration::days(7), 80)]));
    assert!(!table.is_empty() && table.len() == listed.len());
    assert_eq!(table, other); // another expiry's lot is nothing to it
    for (a, b) in table.iter().zip(&listed) {
        assert_eq!((a["qty"].as_i64(), b["qty"].as_i64()), (Some(65), Some(80)));
        assert!((f(&b["risk"]) - f(&a["risk"]) * 80.0 / 65.0).abs() < 1e-6);
        assert_eq!((&a["entry_ts"], &a["exit_ts"], &a["strike"]), (&b["entry_ts"], &b["exit_ts"], &b["strike"]));
    }
}

/// Just enough of the desk for AlgoAuto's checks and alerts.
struct FakeDesk {
    store: TelemetryStore,
    db: String,
    told: Mutex<Vec<(String, String, String)>>,
}

impl FakeDesk {
    fn new(dir: &TempDir) -> FakeDesk {
        let db = dir.db("desk.db");
        FakeDesk { store: TelemetryStore::open(Some(&db), &cfg()).unwrap(), db, told: Mutex::new(vec![]) }
    }
}

impl AlgoDesk for FakeDesk {
    fn store(&self) -> Option<&TelemetryStore> {
        Some(&self.store)
    }
    fn background(&self) -> bool {
        true
    }
    fn history_feed(&self) -> Option<Arc<dyn BrokerGet + Send + Sync>> {
        None
    }
    fn live_frame(&self) -> opening::util::PyResult<Option<dcore::model::ChainFrame>> {
        Ok(None)
    }
    fn notify(&self, kind: &str, text: &str, key: &str) -> Result<(), String> {
        self.told.lock().push((kind.into(), text.into(), key.into()));
        Ok(())
    }
    fn db_path(&self) -> Option<String> {
        Some(self.db.clone())
    }
}

#[test]
fn preopen_check_reports_a_missing_token() {
    let dir = TempDir::new("preopen");
    let fake = Arc::new(FakeDesk::new(&dir));
    let desk: Arc<dyn AlgoDesk> = fake.clone();
    let auto = AlgoAuto::new(cfg(), None);
    let now = localize_naive(naive("2026-12-14T09:00:05"), &cfg());
    auto.run_preopen(&desk, &now);
    let pre = auto.preopen().unwrap();
    assert_eq!(pre["ok"], false);
    assert!(s(&pre["problems"][0]).contains("INDstocks token"));
    {
        let told = fake.told.lock();
        assert_eq!(told.len(), 1);
        assert_eq!(told[0].0, "algo");
        assert!(told[0].1.contains("pre-open"));
    }
    let view = auto.view(desk.as_ref()).unwrap();
    assert!(!view["preopen"]["problems"].as_array().unwrap().is_empty() && view["playbook"]["sources"].as_i64().unwrap() >= 1);
}

#[test]
fn first_report_after_a_restart_finishes() {
    // A fresh AlgoAuto has no live simulators yet: building them inside the report used to lock the engine a
    // second time on the same thread and freeze the desk (every later Algo request waited on it).
    let dir = TempDir::new("report-restart");
    let fake = Arc::new(FakeDesk::new(&dir));
    let desk: Arc<dyn AlgoDesk> = fake.clone();
    let auto = Arc::new(AlgoAuto::new(cfg(), None));
    let now = localize_naive(naive("2026-12-14T15:40:05"), &cfg());
    let (tx, rx) = std::sync::mpsc::channel();
    {
        let (auto, desk) = (auto.clone(), desk.clone());
        std::thread::spawn(move || {
            auto.report(desk.as_ref(), &now);
            let _ = tx.send(());
        });
    }
    rx.recv_timeout(std::time::Duration::from_secs(60)).expect("the report deadlocked");
    assert!(auto.live_made());
    let told = fake.told.lock();
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].2, "algo-report-2026-12-14");
    drop(told);
    // and the Algo page still answers
    auto.view(desk.as_ref()).unwrap();
}

/// Runs `jobs` side by side; panics when they are not all done in a minute (a deadlock).
fn side_by_side(what: &str, jobs: Vec<Box<dyn FnOnce() + Send>>) {
    let n = jobs.len();
    let (tx, rx) = std::sync::mpsc::channel();
    for job in jobs {
        let tx = tx.clone();
        std::thread::spawn(move || {
            job();
            let _ = tx.send(());
        });
    }
    drop(tx);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    for _ in 0..n {
        let left = until.saturating_duration_since(std::time::Instant::now());
        rx.recv_timeout(left).unwrap_or_else(|e| panic!("{what}: {e}"));
    }
}

#[test]
fn the_page_and_the_half_minute_check_do_not_wait_for_each_other() {
    // 31 Dec 2026, 13:49:30: the timer held the loop's state and asked for the books, the Algo page held the books and
    // asked for the loop's state. The Fin Nifty engine answered nothing after that.
    let dir = TempDir::new("page-half");
    let desk: Arc<dyn AlgoDesk> = Arc::new(FakeDesk::new(&dir));
    let now = Arc::new(Mutex::new(localize_naive(naive("2026-12-14T09:20:35"), &cfg())));
    let clock = now.clone();
    let auto = Arc::new(AlgoAuto::new(cfg(), Some(Box::new(move || *clock.lock()))));
    auto.live_view(desk.as_ref()).unwrap(); // the books are there
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut jobs: Vec<Box<dyn FnOnce() + Send>> = vec![];
    for _ in 0..2 {
        let (auto, desk, done) = (auto.clone(), desk.clone(), done.clone());
        jobs.push(Box::new(move || {
            while !done.load(std::sync::atomic::Ordering::SeqCst) {
                auto.live_view(desk.as_ref()).unwrap();
            }
        }));
    }
    jobs.push(Box::new(move || {
        for m in 0..120 {
            *now.lock() = localize_naive(naive("2026-12-14T09:20:35"), &cfg()) + Duration::minutes(m);
            for _ in 0..3 {
                auto.tick(&desk).unwrap(); // the minute's step, then its half-minute check
                while auto.busy() {
                    std::thread::sleep(std::time::Duration::from_micros(200));
                }
            }
        }
        done.store(true, std::sync::atomic::Ordering::SeqCst);
    }));
    side_by_side("the page and the timer", jobs);
}

#[test]
fn the_page_and_a_changed_setting_do_not_wait_for_each_other() {
    // the page holds the engine and reads the database; a changed setting must not hold the database and ask for the engine
    let dir = TempDir::new("page-settings");
    let fake = Arc::new(FakeDesk::new(&dir));
    let auto = Arc::new(AlgoAuto::new(cfg(), None));
    auto.view(fake.as_ref()).unwrap();
    let (a, f1) = (auto.clone(), fake.clone());
    side_by_side(
        "the page and the settings",
        vec![
            Box::new(move || (0..300).for_each(|_| drop(a.view(f1.as_ref()).unwrap()))),
            Box::new(move || (0..300).for_each(|i| drop(auto.save_settings(&fake.store.shared_conn(), Some(i % 2 == 0), None, None).unwrap()))),
        ],
    );
}

#[test]
fn stale_bars_alert_once_a_day() {
    let dir = TempDir::new("stale");
    let desk = FakeDesk::new(&dir);
    let auto = AlgoAuto::new(cfg(), None);
    let at = |h: u32, m: u32| -> Dt { localize_naive(ymd(2026, 12, 14).and_time(hms(h, m, 4)), &cfg()) };
    auto.watch_stale(&desk, &at(9, 40), Some("2026-12-14T09:39")); // fresh
    for m in 41..47 {
        auto.watch_stale(&desk, &at(9, m), Some("2026-12-14T09:39")); // stale from 09:42 (3 minutes old)
    }
    assert!(desk.told.lock().is_empty());
    auto.watch_stale(&desk, &at(9, 47), Some("2026-12-14T09:39")); // 5 minutes stale
    assert_eq!(desk.told.lock().len(), 1);
    assert!(desk.told.lock()[0].1.starts_with("⚠️ <b>Algo paused: no fresh Nifty 50 bars for 5 min</b>"), "{}", desk.told.lock()[0].1);
    for m in 48..59 {
        auto.watch_stale(&desk, &at(9, m), None);
    }
    assert_eq!(desk.told.lock().len(), 1); // once a day
    auto.watch_stale(&desk, &at(15, 45), None); // after the close: nothing
    assert_eq!(desk.told.lock().len(), 1);
}

#[test]
fn switched_off_opens_nothing_but_still_exits() {
    let m = minutes("m3");
    let src = source_for("ema_cross_5m", false, 0.0);
    let plain = run_engine(&m, src.clone(), None, &[], None);
    let first = plain.rows("1 = 1", &[]).unwrap()[0].clone();
    let off_at = ist(first["entry_ts"].as_i64().unwrap() + 60); // just after the first entry
    let eng = run_engine(&m, src, None, &[], Some(off_at));
    let rows = eng.rows("1 = 1", &[]).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["status"], "closed"); // nothing new, and the open one exited
    assert_eq!(rows[0]["reason"], first["reason"]);
    assert_eq!(rows[0]["exit_ts"], first["exit_ts"]);
}

#[test]
fn switched_off_loop_still_reads_the_bars_for_the_live_books() {
    // The step reads the bars and the quotes before it looks at the switch (the profile books run every day):
    // switched off with no minutes is "no data", not "off", and the live books' status says the same.
    let dir = TempDir::new("offstep");
    let fake = Arc::new(FakeDesk::new(&dir));
    let desk: Arc<dyn AlgoDesk> = fake.clone();
    let auto = AlgoAuto::new(cfg(), None);
    assert_eq!(auto.live_status(), json!({"state": "waiting", "message": "runs on trading days from 09:16"}));
    assert!(!auto.live_made());
    // the page makes the books on first use: every profile's, empty, with the loop's status
    let view = auto.live_view(desk.as_ref()).unwrap();
    assert!(auto.live_made());
    assert_eq!(view["sims"].as_array().unwrap().len(), opening::algo_live::sims().len());
    assert_eq!(view["status"], auto.live_status());
    assert_eq!(view["models"], Value::Null);
    auto.save_settings(&fake.store.shared_conn(), Some(false), None, None).unwrap();
    let now = localize_naive(naive("2026-12-14T10:05:04"), &cfg());
    auto.run(&desk, &now);
    let st = auto.status();
    assert_eq!(st["state"], "no data");
    assert_eq!(st["at"], "2026-12-14T10:05:04+05:30");
    assert_eq!(auto.live_status(), st);
    assert!(auto.frame().is_none());
    let view = auto.live_view(desk.as_ref()).unwrap();
    assert_eq!(view["status"], st);
    assert!(view["sims"].as_array().unwrap().iter().all(|s| s["trades"] == 0 && s["open"] == 0));
    let rep = auto.live_report(desk.as_ref(), "p5m", &serde_json::Map::new()).unwrap();
    assert_eq!(rep["id"], "p5m");
    assert_eq!(rep["trades"], json!([]));
    // an unknown book is a ValueError (the page gets a 400)
    let err = auto.live_report(desk.as_ref(), "zz9", &serde_json::Map::new()).unwrap_err();
    assert_eq!(err.described(), "ValueError: no simulator 'zz9'");
    let lines = auto.live_report_lines(desk.as_ref(), &now);
    assert_eq!(lines[0], "Profile simulators (paper):");
    assert_eq!(lines[1], "Profile 1: 0 opened today, today Rs +0, open 0 (Rs +0), total Rs +0");
    assert_eq!(lines.len(), 1 + opening::algo_live::sims().len());
}

#[test]
fn day_report_covers_every_index_with_the_total_first() {
    use opening::algo_auto::{day_report_text, IndexDay};
    let lo = 1_000;
    let nifty = IndexDay::from_view(
        "Nifty 50",
        &json!({"book": {"trades": 2, "net": 2800, "wins": 1, "by_source": {}}, "shadow": {"trades": 5, "net": 1900, "wins": 3}, "open": 0}),
        &json!({"sims": [
            {"name": "Profile 1", "today": 800, "open": 1, "open_pnl": 450, "closed": [{"exit_ts": 2000}, {"exit_ts": 10}]},
            {"name": "Profile 2", "today": 0, "open": 0, "open_pnl": 0, "closed": []}
        ]}),
        lo,
    );
    let bank = IndexDay::from_view(
        "Bank Nifty",
        &json!({"book": {"trades": 1, "net": -600, "wins": 0}, "shadow": {"trades": 0, "net": 0}, "open": 0}),
        &json!({"sims": [{"name": "Profile 1", "today": -300, "open": 0, "open_pnl": 0, "closed": [{"exit_ts": 1500}]}]}),
        lo,
    );
    let sensex = IndexDay::missing("Sensex", "its desk did not answer (connection refused)");
    assert_eq!(nifty.net(), 3600.0);
    assert_eq!(nifty.trades(), 3);
    let text = day_report_text(&[nifty, bank, sensex], "Mon 21 Dec");
    let want = "🟢 <b>Today +₹2,700</b> · 5 trades\n\
Algo book +₹2,200 · 3 trades, 1 won\n\
Profiles +₹500 · 2 trades\n\
Held overnight: 1 position · open P&amp;L +₹450\n\
\n\
<b>By index</b>\n\
🟢 Nifty 50 <b>+₹3,600</b> · 3 trades · 1 open\n\
🔴 Bank Nifty <b>−₹900</b> · 2 trades\n\
⚠️ Sensex: its desk did not answer (connection refused)\n\
\n\
<b>Profiles</b>\n\
🟢 Profile 1 <b>+₹500</b> · 2 trades · 1 open\n\
\n\
<i>Shadow, not traded: 5 trades · +₹1,900</i>\n\
<i>Day report · Mon 21 Dec · all paper</i>";
    assert_eq!(text, want);
    let quiet = day_report_text(&[IndexDay::from_view("Nifty 50", &json!({"book": {"trades": 0, "net": 0}}), &json!({"sims": []}), lo)], "Tue 22 Dec");
    assert!(quiet.starts_with("📊 <b>No trades closed today</b>\nAlgo book ₹0 · 0 trades"), "{quiet}");
}

#[test]
fn a_book_says_when_its_index_has_no_model() {
    use opening::algo_live::{has_model, mark_gaps, sims};
    let books = sims();
    let fresh = || json!({"sims": books.iter().map(|s| json!({"id": s.id})).collect::<Vec<_>>()});
    let u = |k: &str| dcore::underlyings::get(k).unwrap();
    // in a sentence, a stop names its own index
    assert_eq!((u("nifty").spoken(), u("banknifty").spoken(), u("sensex").spoken()), ("Nifty", "Bank Nifty", "Sensex"));
    // an index with nothing on file
    let mut v = fresh();
    mark_gaps(&mut v, &books, u("sensex"), &|_| false);
    assert_eq!(v["no_model"]["title"], "Sensex has no trade model");
    assert!(s(&v["no_model"]["text"]).contains("can't decide or trade here") && s(&v["no_model"]["text"]).contains("strategy reviewer"));
    assert!(v["sims"].as_array().unwrap().iter().all(|x| x["gap"]["stuck"] == true));
    // Next 50 is left out by choice, and the words go when a model is there
    mark_gaps(&mut v, &books, u("niftynxt50"), &|_| false);
    assert!(s(&v["no_model"]["text"]).contains("left out of trading by choice"));
    mark_gaps(&mut v, &books, u("niftynxt50"), &|p| p == "intraday");
    assert_eq!(v["no_model"], Value::Null);
    // every model but the second BTST one
    mark_gaps(&mut v, &books, u("banknifty"), &|p| p != "btst2");
    assert_eq!((&v["no_model"], &v["missing"]), (&Value::Null, &json!(["btst2"])));
    let gap = |id: &str| v["sims"].as_array().unwrap().iter().find(|x| x["id"] == id).unwrap()["gap"].clone();
    assert_eq!(gap("p5v")["text"], "Bank Nifty has no BTST v2 model, so this book can't decide or trade here.");
    assert_eq!(gap("p2v2")["stuck"], false);
    assert_eq!(gap("p2"), Value::Null);
    // Nifty, from the real files
    mark_gaps(&mut v, &books, u("nifty"), &has_model);
    assert_eq!((&v["no_model"], &v["missing"]), (&Value::Null, &json!([])));
    let text = opening::algo_auto::no_rules_text("Bank Nifty", true);
    assert!(text.contains("older rule book") && text.contains("carry on"));
}

#[test]
fn paper_digest_sums_the_half_hour_on_every_index() {
    use opening::algo_auto::digest_text;
    let (lo, hi) = (1_000, 2_800);
    let nifty = json!({
        "open": [{"shadow": 0, "entry_ts": 1_500, "open_pnl": 300}, {"shadow": 1, "entry_ts": 1_600, "open_pnl": 999}],
        "closed": [{"shadow": 0, "entry_ts": 100, "exit_ts": 2_000, "net": 1_800}, {"shadow": 1, "entry_ts": 1_100, "exit_ts": 1_200, "net": 5_000}],
        "live": {"sims": [
            {"name": "Profile 1", "positions": [{"entry_ts": 1_200, "mark": -100}], "closed": [{"entry_ts": 50, "exit_ts": 900, "net": 700}]},
            {"name": "Profile 2", "positions": [], "closed": [{"entry_ts": 1_300, "exit_ts": 2_500, "net": -400}]}
        ]}
    });
    let bank = json!({"open": [], "closed": [], "live": {"sims": [{"name": "Profile 1", "positions": [], "closed": [{"entry_ts": 10, "exit_ts": 2_700, "net": -560}]}]}});
    let quiet = json!({"open": [], "closed": [], "live": {"sims": []}});
    let parts = vec![("Nifty 50".to_string(), nifty), ("Bank Nifty".to_string(), bank), ("Sensex".to_string(), quiet.clone())];
    let text = digest_text(&parts, lo, hi, "10:00–10:30").unwrap();
    // Nifty: book +1,800 closed, profile -400 closed; opened: book 1 (shadow left out), Profile 1 one, Profile 2 one
    let want = "🟢 <b>Paper 10:00–10:30: +₹840</b> · 3 closed, 3 opened\n\
🟢 Nifty 50 <b>+₹1,400</b> · 2 closed, 3 opened\n\
🔴 Bank Nifty <b>−₹560</b> · 1 closed\n\
Open now: 2 · open P&amp;L +₹200\n\
<i>Paper digest, every 30 min · details on the Algo page</i>";
    assert_eq!(text, want);
    assert!(digest_text(&[("Sensex".to_string(), quiet)], lo, hi, "10:00–10:30").is_none());
}
