//! The desk parts of tests/test_opening_auto.py: the timer predicts at 09:10 and scores after the open with the
//! real desk (its store, live feed, notes and the opening routes). The batch logic itself is tested in the
//! opening crate.

mod common;

use std::sync::{Arc, Mutex};

use app::background::OpeningAdapter;
use app::feed::DeskFeed;
use app::state::DeskOptions;
use chrono::NaiveDate;
use common::*;
use dcore::clock::Dt;
use dcore::model::ChainFrame;
use dcore::Settings;
use feeds::feeds::{BrokerFeed, FeedResult, SyntheticFeed, SyntheticOptions};
use opening::opening_auto::OpeningAuto;
use serde_json::{json, Value};
use server::Desk;

fn d(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).unwrap()
}

fn open() -> NaiveDate {
    d(2026, 12, 9) // a Wednesday
}

fn stored() -> Vec<NaiveDate> {
    vec![d(2026, 12, 15), d(2026, 12, 22), d(2026, 12, 29)]
}

fn later() -> Vec<NaiveDate> {
    let mut v = stored();
    v.push(d(2027, 1, 26)); // the broker also has a monthly the store never saw
    v
}

fn at_s(day: NaiveDate, h: u32, m: u32, s: u32) -> Dt {
    use chrono::TimeZone;
    ist().from_local_datetime(&day.and_hms_opt(h, m, s).unwrap()).unwrap()
}

fn feed(spot: f64, expiries: Vec<NaiveDate>, seed: i64) -> SyntheticFeed {
    SyntheticFeed::new(SyntheticOptions { spot, expiries: Some(expiries), move_spot: false, seed, cfg: Settings::default(), ..Default::default() })
}

/// `SimpleNamespace(expiries=2, fetch_frame=...)`: a broker whose chain the test swaps.
struct LiveFeed(Arc<Mutex<SyntheticFeed>>);

impl DeskFeed for LiveFeed {
    fn name(&self) -> String {
        "indstocks".into()
    }
    fn fetch_frame(&self, now: &Dt) -> FeedResult<ChainFrame> {
        self.0.lock().unwrap().fetch_frame(now)
    }
    fn status(&self) -> Value {
        json!({})
    }
    fn expiries(&self) -> Option<i64> {
        Some(2)
    }
}

#[test]
fn the_desk_predicts_at_910_and_scores_after_the_open() {
    let dir = TmpDir::new("opening-auto");
    let state = desk(&dir, 7);
    let store = state.read_store().unwrap();
    store.save_frame(&feed(24000.0, stored(), 7).fetch_frame(&at_s(d(2026, 12, 8), 15, 35, 0)).unwrap(), "eod").unwrap();
    let live = Arc::new(Mutex::new(feed(24060.0, later(), 7)));
    state.with_inner(|g| g.live_feed = Some(Arc::new(LiveFeed(live.clone()))));
    let auto = OpeningAuto::new(Settings::default(), None);
    let adapter = OpeningAdapter(state.clone());
    assert_eq!(auto.due(&store, &at_s(open(), 9, 5, 0), false).unwrap(), None); // too early
    let now = at_s(open(), 9, 10, 5);
    assert_eq!(auto.due(&store, &now, false).unwrap(), Some("predict"));
    auto.run(&adapter, "predict", &now);
    assert_eq!(auto.status.lock()["state"], "predicted", "{}", auto.status.lock());
    assert_eq!(auto.due(&store, &now, false).unwrap(), None); // once a day
    let now = at_s(open(), 9, 15, 25);
    assert_eq!(auto.due(&store, &now, false).unwrap(), Some("score"));
    *live.lock().unwrap() = feed(24070.0, later(), 9);
    auto.run(&adapter, "score", &now);
    assert_eq!(auto.status.lock()["state"], "scored", "{}", auto.status.lock());
    assert_eq!(auto.due(&store, &now, false).unwrap(), None);
    assert!(state.with_inner(|g| g.away_log.iter().any(|e| e["kind"] == "opening")));

    let batch_id = auto.status.lock()["batch_id"].clone();
    let shown = post(&state, "/data/opening", &json!({"action": "batch", "batch_id": batch_id}));
    assert!(shown["runs"].as_array().unwrap().len() == 4 && f(&shown["runs"][0]["summary"]["scored"]) > 0.0, "{shown}");
    assert_eq!(get(&state, "/data/opening")["batches"][0]["source"], "auto");
    state.with_inner(|g| g.live_feed = None);
    state.close();
}

/// The error history as the page and the CSV read it, and every first print and score in the database.
fn history(state: &app::state::DeskState) -> (Value, Value, Vec<String>) {
    let store = state.read_store().unwrap();
    let conn = store.conn();
    let mut out = vec![];
    for q in [
        "SELECT run_id || '|' || contract || '|' || actual || '|' || actual_source FROM opening_predictions WHERE actual IS NOT NULL ORDER BY 1",
        "SELECT rowid || '|' || run_id || '|' || scored_at || '|' || contracts || '|' || mae_model FROM opening_scores ORDER BY 1",
        "SELECT batch_id || '|' || COALESCE(scored_at, '-') || '|' || COALESCE(score_source, '-') FROM opening_batches ORDER BY 1",
    ] {
        let mut st = conn.prepare(q).unwrap();
        out.extend(st.query_map([], |r| r.get::<_, String>(0)).unwrap().map(Result::unwrap));
    }
    drop(conn);
    (get(state, "/data/opening")["scores"].clone(), post(state, "/data/opening", &json!({"action": "errors"}))["rows"].clone(), out)
}

#[test]
fn fetch_again_replaces_the_forecast_until_915_and_score_again_saves_nothing() {
    let dir = TmpDir::new("opening-again");
    let clock = TestClock::new(at(2026, 12, 9, 9, 10));
    let state = desk_with(&dir, 7, DeskOptions { skip_broker_restore: true, ..clock.options() });
    let store = state.read_store().unwrap();
    store.save_frame(&feed(24000.0, stored(), 7).fetch_frame(&at_s(d(2026, 12, 8), 15, 35, 0)).unwrap(), "eod").unwrap();
    let auto = state.opening_auto.clone();
    let adapter = OpeningAdapter(state.clone());
    let fetch = json!({"action": "fetch"});

    // no broker: said on the page and by the server
    assert!(get(&state, "/data/opening")["auto"]["no_fetch"].as_str().unwrap().contains("live broker"));
    assert!(refused(&state, "POST", "/data/opening", Some(&fetch)).1.contains("live broker"));
    let live = Arc::new(Mutex::new(feed(24060.0, later(), 7)));
    state.with_inner(|g| g.live_feed = Some(Arc::new(LiveFeed(live.clone()))));

    // the daily run, then a fetch at 9:13 with a new pre-open price: the newest forecast is the day's
    auto.run(&adapter, "predict", &state.now());
    let first = auto.status.lock()["batch_id"].as_i64().unwrap();
    clock.advance_minutes(3);
    assert!(get(&state, "/data/opening")["auto"]["no_fetch"].is_null());
    *live.lock().unwrap() = feed(24120.0, later(), 7);
    let b = post(&state, "/data/opening", &fetch);
    let again = b["batch_id"].as_i64().unwrap();
    assert!(again > first && b["source"] == "again" && b["made_at"] == "2026-12-09T09:13:00", "{b}");
    assert!(f(&b["inputs"]["fut_preopen"]) > 24100.0, "{}", b["inputs"]);
    assert_eq!(auto.due(&store, &state.now(), false).unwrap(), None, "the daily run is not made twice");
    // scoring before the first trades is refused
    assert!(refused(&state, "POST", "/data/opening", Some(&json!({"action": "rescore", "batch_id": again}))).1.contains("too early"));

    // 9:15: closed, on the page and on the server, and nothing is made
    clock.set(at(2026, 12, 9, 9, 15));
    assert!(get(&state, "/data/opening")["auto"]["no_fetch"].as_str().unwrap().contains("Closed at 9:15"));
    let (status, msg) = refused(&state, "POST", "/data/opening", Some(&fetch));
    assert!(status == 400 && msg.contains("Closed at 9:15"), "{msg}");
    // in the evening it does not say the market is open
    clock.set(at(2026, 12, 9, 20, 0));
    let evening = get(&state, "/data/opening")["auto"]["no_fetch"].as_str().unwrap().to_string();
    assert!(evening.contains("Closed at 9:15") && !evening.contains("is open"), "{evening}");
    clock.set(at(2026, 12, 9, 9, 15));
    // pressed in time, answered after the open: not kept either
    assert!(auto.fetch_again(&adapter, &at_s(open(), 9, 14, 58)).unwrap_err().to_string().contains("after 9:15"));
    assert_eq!(get(&state, "/data/opening")["batches"].as_array().unwrap().len(), 2);

    // the one automatic score is the fetched forecast's; the replaced one is never scored, by the catch-up neither
    clock.set(at(2026, 12, 9, 9, 16));
    *live.lock().unwrap() = feed(24130.0, later(), 9);
    auto.run(&adapter, "score", &state.now());
    let st = auto.status();
    assert_eq!((st["state"].as_str(), st["batch_id"].as_i64()), (Some("scored"), Some(again)), "{st}");
    let left = opening::opening_auto::pending_scores(&store.conn(), &state.now(), 7).unwrap();
    assert!(left.iter().all(|p| p.batch_id != first), "{left:?}");
    let before = history(&state);
    assert_eq!(before.0.as_array().unwrap().len(), 4, "one row an expiry, one forecast a day");
    assert!(before.1.as_array().unwrap().len() > 100);

    // score again, five times and at other prices: a new result each time, and the history to the letter as it was
    let saved = post(&state, "/data/opening", &json!({"action": "batch", "batch_id": again}));
    for (k, spot) in [24130.0, 24150.0, 24090.0, 24000.0, 24130.0].into_iter().enumerate() {
        clock.advance_minutes(if k == 0 { 0 } else { 2 });
        *live.lock().unwrap() = feed(spot, later(), 9);
        let r = post(&state, "/data/opening", &json!({"action": "rescore", "batch_id": again}));
        assert!(r["rescored"]["source"].as_str().unwrap().starts_with("live chain at 09:"), "{}", r["rescored"]);
        assert!(f(&r["runs"][0]["summary"]["scored"]) > 0.0);
        if k == 0 {
            assert_eq!(r["runs"][0]["summary"], saved["runs"][0]["summary"], "the same prices give the same score");
        }
        if k == 1 {
            assert_ne!(r["runs"][0]["summary"], saved["runs"][0]["summary"]);
        }
    }
    assert_eq!(history(&state), before);
    assert_eq!(post(&state, "/data/opening", &json!({"action": "batch", "batch_id": again})), saved);

    // not on a day off
    clock.set(at(2026, 12, 12, 9, 10));
    assert!(refused(&state, "POST", "/data/opening", Some(&fetch)).1.contains("trading days"));
    state.with_inner(|g| g.live_feed = None);
    state.close();
}

#[test]
fn a_fetch_before_910_does_not_take_the_daily_runs_place() {
    let dir = TmpDir::new("opening-early");
    let clock = TestClock::new(at(2026, 12, 9, 8, 50));
    let state = desk_with(&dir, 7, DeskOptions { skip_broker_restore: true, ..clock.options() });
    let store = state.read_store().unwrap();
    store.save_frame(&feed(24000.0, stored(), 7).fetch_frame(&at_s(d(2026, 12, 8), 15, 35, 0)).unwrap(), "eod").unwrap();
    state.with_inner(|g| g.live_feed = Some(Arc::new(LiveFeed(Arc::new(Mutex::new(feed(24060.0, later(), 7)))))));
    let fetch = json!({"action": "fetch"});
    assert!(refused(&state, "POST", "/data/opening", Some(&fetch)).1.contains("Works from 9:00"));
    clock.set(at(2026, 12, 9, 9, 4));
    post(&state, "/data/opening", &fetch);
    let auto = state.opening_auto.clone();
    assert_eq!(auto.due(&store, &at_s(open(), 9, 10, 5), false).unwrap(), Some("predict"));
    // the daily run failed and a fetch at 9:12 worked: that one is the day's
    clock.set(at(2026, 12, 9, 9, 12));
    post(&state, "/data/opening", &fetch);
    assert_eq!(auto.due(&store, &at_s(open(), 9, 13, 5), false).unwrap(), None);
    state.with_inner(|g| g.live_feed = None);
    state.close();
}

#[test]
fn the_page_knows_the_next_run() {
    let dir = TmpDir::new("opening-next");
    let clock = TestClock::new(at(2026, 12, 22, 8, 0));
    let state = desk_with(&dir, 7, DeskOptions { skip_broker_restore: true, ..clock.options() });
    let auto = |s: &app::state::DeskState| get(s, "/data/opening")["auto"].clone();
    let a = auto(&state);
    assert_eq!((a["next_run"].as_str(), a["at"].as_str(), a["fetch_left"].as_i64()), (Some("2026-12-22T09:10:00"), Some("09:10"), Some(75 * 60)), "{a}");
    clock.advance_minutes(81); // after the open: tomorrow's
    let a = auto(&state);
    assert_eq!((a["next_run"].as_str(), a["fetch_left"].as_i64(), a["score_from"].as_str()), (Some("2026-12-23T09:10:00"), Some(0), Some("2026-12-22T09:15:20")), "{a}");
    state.close();
}
