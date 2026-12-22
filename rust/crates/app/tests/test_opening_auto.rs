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

#[test]
fn the_page_knows_the_next_run_and_when_trying_again_makes_sense() {
    let dir = TmpDir::new("opening-next");
    let clock = TestClock::new(at(2026, 12, 22, 8, 0));
    let state = desk_with(&dir, 7, DeskOptions { skip_broker_restore: true, ..clock.options() });
    let auto = |s: &app::state::DeskState| get(s, "/data/opening")["auto"].clone();
    let a = auto(&state);
    assert_eq!((a["next_run"].as_str(), a["can_retry"].as_bool(), a["at"].as_str()), (Some("2026-12-22T09:10:00"), Some(false), Some("09:10")), "{a}");
    clock.advance_minutes(71); // 9:11, still nothing made: trying again is a forecast
    assert_eq!(auto(&state)["can_retry"], true);
    clock.advance_minutes(10); // after the open it would not be one
    let a = auto(&state);
    assert_eq!((a["next_run"].as_str(), a["can_retry"].as_bool()), (Some("2026-12-23T09:10:00"), Some(false)), "{a}");
    state.close();
}
