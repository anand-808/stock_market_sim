//! The opening model asks the broker for more expiries than the live page shows. On a feed that fetches later
//! expiries only when asked (INDstocks), it used to get the nearest two; now it gets what it asked for.

use std::collections::BTreeSet;
use std::sync::Arc;

use app::feed::{DeskFeed, OpeningFeed};
use chrono::NaiveDate;
use dcore::{ChainFrame, Dt};
use feeds::feeds::{BrokerError, FeedResult};
use parking_lot::Mutex;
use serde_json::{json, Value};

struct ExtraFeed {
    running: Vec<NaiveDate>,
    extra: Mutex<BTreeSet<NaiveDate>>,
    seen: Mutex<Vec<BTreeSet<NaiveDate>>>,
}

impl DeskFeed for ExtraFeed {
    fn name(&self) -> String {
        "fake".into()
    }
    fn fetch_frame(&self, _now: &Dt) -> FeedResult<ChainFrame> {
        self.seen.lock().push(self.extra.lock().clone());
        Err(BrokerError::Broker("no chain in this test".into()))
    }
    fn status(&self) -> Value {
        json!({})
    }
    fn extra_expiries(&self) -> Option<BTreeSet<NaiveDate>> {
        Some(self.extra.lock().clone())
    }
    fn set_extra_expiries(&self, wanted: BTreeSet<NaiveDate>) {
        *self.extra.lock() = wanted;
    }
    fn available_expiries(&self, _now: &Dt) -> Option<FeedResult<Vec<NaiveDate>>> {
        Some(Ok(self.running.clone()))
    }
}

fn d(day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, day).unwrap()
}

#[test]
fn the_opening_model_gets_the_expiries_it_asks_for() {
    let page_pick: BTreeSet<NaiveDate> = [d(29)].into_iter().collect();
    let feed = Arc::new(ExtraFeed {
        running: vec![d(15), d(22), d(29), NaiveDate::from_ymd_opt(2027, 1, 5).unwrap(), NaiveDate::from_ymd_opt(2027, 1, 12).unwrap()],
        extra: Mutex::new(page_pick.clone()),
        seen: Mutex::new(vec![]),
    });
    let of = OpeningFeed::new(feed.clone());
    let now = dcore::clock::now_local(&dcore::Settings::default());
    let _ = opening::opening_auto::fetch_live(&of, &now, 4);
    let seen = feed.seen.lock().clone();
    assert_eq!(seen.len(), 1);
    // the first four running expiries were in the request
    for e in &feed.running[..4] {
        assert!(seen[0].contains(e), "{seen:?}");
    }
    // and afterwards the feed holds only what the live page had picked
    assert_eq!(*feed.extra.lock(), page_pick);
    // an ordinary fetch is left alone
    let _ = opening::opening_auto::LiveFeed::fetch_frame(&of, &now);
    assert_eq!(feed.seen.lock()[1], page_pick);
}
