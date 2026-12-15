//! The desk parts of tests/test_track_record.py: the desk saves the day's forecasts after the close, once a day,
//! and saves them again when the broker's official bar replaces its own. (Skipped, as in Python, without the
//! trained gap model.)

mod common;

use std::sync::Arc;

use app::feed::DeskFeed;
use app::state::DeskOptions;
use chrono::NaiveDate;
use common::*;
use dcore::clock::Dt;
use dcore::model::ChainFrame;
use dcore::Settings;
use feeds::feeds::{DayBar, FeedResult};
use serde_json::{json, Value};
use server::Desk;
use store::telemetry::TelemetryStore;

fn has_text(d: &app::state::DeskState, text: &str) -> bool {
    d.with_inner(|g| g.away_log.iter().any(|e| e["text"].as_str().unwrap_or("").contains(text)))
}

fn at_day(day: &str, h: u32) -> Dt {
    let day = NaiveDate::parse_from_str(day, "%Y-%m-%d").unwrap();
    at(day.year_ce().1 as i32, day.month0() + 1, day.day0() + 1, h, 0)
}

use chrono::Datelike;

#[test]
fn desk_saves_forecasts_after_the_close() {
    if dcore::trained::load_model_json("gap").is_none() {
        return;
    }
    let dir = TmpDir::new("track-save");
    let db = dir.join("desk.db").to_string_lossy().into_owned();
    let st = TelemetryStore::open(Some(&db), &Settings::default()).unwrap();
    store::trained_seed::seed_daily_bars(&st).unwrap();
    store::trained_seed::seed_events_and_cues(&st).unwrap();
    let last = st.daily_bars(None, None).unwrap().last().unwrap().day.clone();
    st.close();
    let clock = TestClock::new(at_day(&last, 16));
    let d = desk_with(&dir, 7, DeskOptions { skip_broker_restore: true, ..clock.options() });
    d.record_track_forecast().unwrap();
    d.record_track_forecast().unwrap(); // once a day
    let page = get(&d, "/data/track_record");
    assert!(page["forecasts"] == 1 && page["recent"][0]["source"] == "live", "{}", page["forecasts"]);
    assert!(page["recent"][0]["day"] == last.as_str() && page["recent"][0]["gap"]["actual"].is_null()); // pending
    assert!(has_text(&d, "Track record"));
    d.close();
}

/// A broker that gives the day's official bar.
struct BarFeed(DayBar);

impl DeskFeed for BarFeed {
    fn name(&self) -> String {
        "kite".into()
    }
    fn fetch_frame(&self, _now: &Dt) -> FeedResult<ChainFrame> {
        unreachable!()
    }
    fn status(&self) -> Value {
        json!({})
    }
    fn fetch_day_bar(&self) -> FeedResult<Option<DayBar>> {
        Ok(Some(self.0.clone()))
    }
}

#[test]
fn desk_takes_the_brokers_bar_and_resaves_the_forecast() {
    if dcore::trained::load_model_json("gap").is_none() {
        return;
    }
    let dir = TmpDir::new("track-broker");
    let db = dir.join("desk.db").to_string_lossy().into_owned();
    let st = TelemetryStore::open(Some(&db), &Settings::default()).unwrap();
    store::trained_seed::seed_daily_bars(&st).unwrap();
    let last = st.daily_bars(None, None).unwrap().last().unwrap().clone();
    st.conn().execute("UPDATE daily_bars SET source = 'own' WHERE day = ?", [&last.day]).unwrap();
    st.close();
    let clock = TestClock::new(at_day(&last.day, 19));
    let d = desk_with(&dir, 7, DeskOptions { skip_broker_restore: true, ..clock.options() });
    d.record_track_forecast().unwrap(); // from the desk's own bar
    let first = get(&d, "/data/track_record")["recent"][0].clone();
    let official = DayBar {
        open: last.open.unwrap() - 50.0,
        high: last.high.unwrap() + 20.0,
        low: last.low.unwrap() - 60.0,
        close: last.close.unwrap() + 30.0,
        prev_close: f64::NAN,
        vix_close: 15.0,
    };
    d.with_inner(|g| g.live_feed = Some(Arc::new(BarFeed(official.clone()))));
    d.own_daily_bar().unwrap();
    let st = TelemetryStore::open(Some(&db), &Settings::default()).unwrap();
    let bar = st.daily_bars(None, None).unwrap().last().unwrap().clone();
    assert!(bar.source.as_deref() == Some("broker") && bar.close == Some(official.close), "{:?}", bar.source);
    st.close();
    d.with_inner(|g| {
        g.track_day = None;
        g.track_try = 0.0;
    });
    d.record_track_forecast().unwrap(); // the bar changed: saved again from it
    let page = get(&d, "/data/track_record");
    assert!(page["forecasts"] == 1 && page["recent"][0]["day"] == first["day"]);
    assert!(has_text(&d, "again, the day bar changed"));
    d.with_inner(|g| g.live_feed = None);
    d.close();
}
