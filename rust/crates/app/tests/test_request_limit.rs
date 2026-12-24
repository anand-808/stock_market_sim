//! What the desk asks the broker for when many parts of it want prices at once, and when the broker says "too many
//! requests": one fetch of the chain for all, and no asking one by one after a refusal.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use app::feed::DeskFeed;
use app::state::{DeskOptions, DeskState};
use common::*;
use dcore::{ChainFrame, Dt};
use feeds::feeds::{BrokerError, FeedResult};
use serde_json::{json, Value};

#[derive(Default)]
struct Calls {
    chain: AtomicUsize,
    batch: AtomicUsize,
    single: AtomicUsize,
}

/// A broker that takes a while to answer, or refuses.
struct SlowFeed {
    frame: ChainFrame,
    calls: Arc<Calls>,
    refuses: bool,
}

fn refused(path: &str) -> BrokerError {
    BrokerError::Broker(format!("Indstocks {path} failed: HTTP 429 Too many requests"))
}

impl DeskFeed for SlowFeed {
    fn name(&self) -> String {
        "indstocks".into()
    }
    fn fetch_frame(&self, now: &Dt) -> FeedResult<ChainFrame> {
        self.calls.chain.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(400));
        if self.refuses {
            return Err(refused("/market/option-chain"));
        }
        Ok(ChainFrame { ts: *now, ..self.frame.clone() })
    }
    fn status(&self) -> Value {
        json!({})
    }
    fn token_status(&self) -> Option<String> {
        Some("active".into())
    }
    fn fetch_quote(&self, _i: &Value) -> FeedResult<Value> {
        self.calls.single.fetch_add(1, Ordering::SeqCst);
        Err(refused("/market/quotes/full"))
    }
    fn fetch_quotes(&self, _i: &[Value]) -> FeedResult<Option<Vec<Option<Value>>>> {
        self.calls.batch.fetch_add(1, Ordering::SeqCst);
        Err(refused("/market/quotes/full"))
    }
}

fn practice(d: &DeskState) -> ChainFrame {
    d.with_inner(|g| (*g.frame).clone())
}

fn six_views_at_once(d: &DeskState) -> Vec<Value> {
    std::thread::scope(|s| {
        let all: Vec<_> = (0..6).map(|_| s.spawn(|| post_view(d, json!({"source": {"mode": "live"}})))).collect();
        all.into_iter().map(|t| t.join().unwrap()).collect()
    })
}

fn slow_desk(dir: &TmpDir, clock: &TestClock, refuses: bool) -> (Arc<DeskState>, Arc<Calls>) {
    let d = desk_with(dir, 7, DeskOptions { skip_broker_restore: true, ..clock.options() });
    let (calls, frame) = (Arc::new(Calls::default()), practice(&d));
    d.with_inner(|g| g.live_feed = Some(Arc::new(SlowFeed { frame, calls: calls.clone(), refuses })));
    (d, calls)
}

#[test]
fn pages_that_ask_at_once_share_one_chain() {
    let (dir, clock) = (TmpDir::new("limit-shared"), TestClock::new(at(2026, 12, 22, 10, 0)));
    let (d, calls) = slow_desk(&dir, &clock, false);
    for v in six_views_at_once(&d) {
        assert_eq!(v["live_ready"], true, "{}", v["error"]);
    }
    assert_eq!(calls.chain.load(Ordering::SeqCst), 1);
}

#[test]
fn a_refusal_is_told_to_all_who_waited_and_the_next_one_asks_again() {
    let (dir, clock) = (TmpDir::new("limit-refused"), TestClock::new(at(2026, 12, 22, 10, 0)));
    let (d, calls) = slow_desk(&dir, &clock, true);
    for v in six_views_at_once(&d) {
        assert!(v["live_ready"] == false && s(&v["error"]).contains("HTTP 429"), "{v}");
    }
    assert_eq!(calls.chain.load(Ordering::SeqCst), 1);
    post_view(&d, json!({"source": {"mode": "live"}}));
    assert_eq!(calls.chain.load(Ordering::SeqCst), 2);
}

#[test]
fn a_refused_look_at_the_open_trades_does_not_turn_into_one_call_a_trade() {
    let (dir, clock) = (TmpDir::new("limit-book"), TestClock::new(at(2026, 12, 22, 10, 0)));
    let d = desk_with(&dir, 7, DeskOptions { skip_broker_restore: true, ..clock.options() });
    let frame = practice(&d);
    for i in 0..5 {
        let inst = json!({"id": format!("{}", 80100 + i), "symbol": "RELIANCE", "name": "RELIANCE 29 Dec 2900 CE", "segment": "FNO", "exchange": "NSE", "instrument_type": "OPT", "option_type": "CE", "underlying": "RELIANCE",
                          "ws_code": format!("NFO:{}", 80100 + i), "rest_code": format!("NFO_{}", 80100 + i), "strike": 2900.0 + 10.0 * f64::from(i), "expiry": "2026-12-29", "lot_size": 500});
        let v = post(&d, "/data/simlab", &json!({"action": "outright_execute", "instrument": inst, "side": "buy", "qty": 500, "price": 36.0, "sl_rs": 2000}));
        assert!(v.get("error").is_none(), "{v}");
    }
    let calls = Arc::new(Calls::default());
    d.with_inner(|g| g.live_feed = Some(Arc::new(SlowFeed { frame, calls: calls.clone(), refuses: true })));
    d.background_tick_at(Some(1000.0)).unwrap();
    for _ in 0..400 {
        std::thread::sleep(Duration::from_millis(5));
        if d.outright_check_idle() {
            break;
        }
    }
    assert_eq!((calls.batch.load(Ordering::SeqCst), calls.single.load(Ordering::SeqCst)), (1, 0));
    // nothing was closed on a price that was not read
    let v = d.with_inner(|g| g.simlab.outrights.iter().map(|p| (p.status.clone(), p.last)).collect::<Vec<_>>());
    assert!(v.len() == 5 && v.iter().all(|p| p.0 == "open" && approx(p.1, 36.0)), "{v:?}");
}
