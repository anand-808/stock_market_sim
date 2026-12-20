//! One broker token for both desks: the Nifty and Bank Nifty desks read one shared broker file, a token entered on
//! either desk reaches the other without a restart, and a desk with no working token says so once a trading day.

mod common;

use std::sync::{Arc, Mutex};

use app::feed::{DeskFeed, FeedFactory, FeedRequest};
use app::state::DeskOptions;
use common::*;
use dcore::{ChainFrame, Dt};
use feeds::feeds::{BrokerError, FeedResult};
use serde_json::{json, Value};

/// A market data feed that is "active" when it was given a token.
struct TokenFeed(String);

impl DeskFeed for TokenFeed {
    fn name(&self) -> String {
        "indstocks".into()
    }
    fn fetch_frame(&self, _now: &Dt) -> FeedResult<ChainFrame> {
        Err(BrokerError::Config("offline in tests".into()))
    }
    fn status(&self) -> Value {
        json!({"broker": "indstocks", "label": "Indstocks", "connected": !self.0.is_empty(),
               "token_present": !self.0.is_empty(), "token_masked": self.0.clone(),
               "token_status": self.token_status()})
    }
    fn token_status(&self) -> Option<String> {
        Some(if self.0.is_empty() { "missing" } else { "active" }.into())
    }
    fn is_token_expired(&self) -> Option<bool> {
        Some(self.0.is_empty())
    }
}

fn factory(seen: Arc<Mutex<Vec<String>>>) -> FeedFactory {
    Arc::new(move |req: &FeedRequest| -> FeedResult<Arc<dyn DeskFeed>> {
        let token = req.credentials.get("token").and_then(Value::as_str).unwrap_or("").to_string();
        seen.lock().unwrap().push(token.clone());
        Ok(Arc::new(TokenFeed(token)) as Arc<dyn DeskFeed>)
    })
}

fn errors(d: &app::state::DeskState) -> Vec<String> {
    d.with_inner(|g| {
        g.away_log.iter().filter(|e| e["kind"] == "error").map(|e| e["text"].as_str().unwrap_or("").to_string()).collect()
    })
}

#[test]
fn one_token_entry_covers_both_desks() {
    let _s = serial();
    private_files();
    // the deploy sets this on the Bank Nifty units; here both desks share the stem "shared_desk"
    std::env::set_var("OPTIONSELLING_BROKER_STEM", "shared_desk");
    let clock = TestClock::new(at(2026, 12, 17, 8, 50)); // a Thursday, before the market opens
    let (da, db) = (TmpDir::new("token-a"), TmpDir::new("token-b"));
    let seen = Arc::new(Mutex::new(vec![]));
    let opts = || DeskOptions { feed_factory: Some(factory(seen.clone())), ..clock.options() };
    let nifty = desk_with(&da, 1, opts());
    let bank = desk_with(&db, 2, opts());

    // nothing saved yet: both desks need a token, and neither has warned before 09:00
    assert_eq!(bank.broker_status_view()["status"]["token_status"], "missing");
    bank.warn_if_no_token();
    assert!(errors(&bank).is_empty());

    // 09:05 with no token: the Bank Nifty desk says so once, and points at either desk
    clock.set(at(2026, 12, 17, 9, 5));
    bank.warn_if_no_token();
    bank.warn_if_no_token();
    let errs = errors(&bank);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].contains("no broker token for today") && errs[0].contains("every index"), "{}", errs[0]);

    // today's token entered once, on the Nifty desk
    std::thread::sleep(std::time::Duration::from_millis(20));
    let out = nifty.configure_broker_impl(&json!({"broker": "indstocks", "credentials": {"token": "tok-thursday"}, "verify": false})).unwrap();
    assert_eq!(out["status"]["token_status"], "active");
    assert_eq!(out["status"]["token_shared"], true);

    // the Bank Nifty desk picks it up on its next look, without a restart
    assert!(bank.sync_shared_broker_files());
    let st = bank.broker_status_view();
    assert_eq!(st["status"]["token_status"], "active");
    assert_eq!(st["status"]["token_masked"], "tok-thursday");
    assert!(!bank.sync_shared_broker_files(), "nothing new: no second reconnect");
    // the Nifty desk does not reconnect on its own write
    assert!(!nifty.sync_shared_broker_files());

    // a token entered on the Bank Nifty desk reaches the Nifty desk the same way
    std::thread::sleep(std::time::Duration::from_millis(20));
    bank.configure_broker_impl(&json!({"broker": "indstocks", "credentials": {"token": "tok-from-bank"}, "verify": false})).unwrap();
    assert_eq!(nifty.broker_status_view()["status"]["token_masked"], "tok-from-bank");
    assert!(seen.lock().unwrap().iter().any(|t| t == "tok-from-bank"));

    // with a working token there is nothing to warn about the next day
    clock.set(at(2026, 12, 18, 9, 5));
    let before = errors(&nifty).len();
    nifty.warn_if_no_token();
    assert_eq!(errors(&nifty).len(), before);
    std::env::remove_var("OPTIONSELLING_BROKER_STEM");
}
