//! The expiry picked on the Strategies page, on a live desk: it is in the strategy, its price, its margin, the simulator's
//! trade and what the broker is asked for, and the broker is asked for no more expiries than someone looks at.

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;

use app::feed::DeskFeed;
use app::live::strategy_expiries;
use app::state::{DeskOptions, DeskState};
use chrono::NaiveDate;
use common::*;
use dcore::{ChainFrame, Dt};
use feeds::feeds::{FeedResult, SyntheticFeed, SyntheticOptions};
use parking_lot::Mutex;
use serde_json::{json, Value};

/// A broker with eight expiries that sends the nearest two and what it is asked for, as INDstocks does.
struct Broker {
    all: ChainFrame,
    extra: Mutex<BTreeSet<NaiveDate>>,
    /// what each fetch brought
    sent: Mutex<Vec<Vec<NaiveDate>>>,
    /// an expiry it has no chain for
    silent: Mutex<Option<NaiveDate>>,
}

impl DeskFeed for Broker {
    fn name(&self) -> String {
        "indstocks".into()
    }
    fn fetch_frame(&self, now: &Dt) -> FeedResult<ChainFrame> {
        let (all, extra, silent) = (self.all.expiries(), self.extra.lock().clone(), *self.silent.lock());
        let send: Vec<NaiveDate> = all.iter().enumerate().filter(|(i, e)| (*i < 2 || extra.contains(e)) && Some(**e) != silent).map(|x| *x.1).collect();
        let rows = self.all.rows.iter().filter(|r| send.contains(&r.expiry)).cloned().collect();
        self.sent.lock().push(send);
        Ok(ChainFrame { ts: *now, rows, ..self.all.clone() })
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
        Some(Ok(self.all.expiries()))
    }
}

fn day(m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(if m == 12 { 2026 } else { 2027 }, m, d).unwrap()
}

/// The desk at 10:00 on Monday 28 Dec 2026 (its clock, and the seconds it counts by), with that broker.
struct Try {
    d: Arc<DeskState>,
    b: Arc<Broker>,
    secs: Arc<Mutex<f64>>,
    clock: TestClock,
    _dir: TmpDir,
}

impl Try {
    fn new(tag: &str) -> Try {
        let (dir, clock) = (TmpDir::new(tag), TestClock::new(at(2026, 12, 28, 10, 0)));
        let secs = Arc::new(Mutex::new(1000.0));
        let s = secs.clone();
        let d = desk_with(&dir, 7, DeskOptions { skip_broker_restore: true, mono: Some(Arc::new(move || *s.lock())), ..clock.options() });
        let expiries = vec![day(12, 29), day(1, 5), day(1, 12), day(1, 19), day(1, 25), day(2, 2), day(2, 23), day(3, 30), day(6, 29)];
        let all = SyntheticFeed::new(SyntheticOptions { spot: 25300.0, expiries: Some(expiries), ..Default::default() }).frame(&clock.now());
        let b = Arc::new(Broker { all, extra: Default::default(), sent: Default::default(), silent: Default::default() });
        d.with_inner(|g| g.live_feed = Some(b.clone()));
        Try { d, b, secs, clock, _dir: dir }
    }
    fn view(&self, picked: Option<NaiveDate>) -> Value {
        let v = post_view(&self.d, json!({"source": {"mode": "live"}, "strategy_expiry": picked}));
        assert_eq!(v["live_ready"], true, "{}", v["error"]);
        v
    }
    fn wait(&self, s: i64) {
        *self.secs.lock() += s as f64;
        self.clock.set(self.clock.now() + chrono::Duration::seconds(s));
    }
    fn sim(&self, body: Value) -> Value {
        post(&self.d, "/data/simlab", &body)
    }
    fn fetches(&self) -> usize {
        self.b.sent.lock().len()
    }
    fn last_sent(&self) -> Vec<NaiveDate> {
        self.b.sent.lock().last().unwrap().clone()
    }
}

fn legs_of(v: &Value, key: &str) -> Vec<Value> {
    let s = v["strategies"].as_array().unwrap().iter().find(|s| s["key"] == key).unwrap();
    s["legs"].as_array().unwrap_or_else(|| panic!("{key}: {}", s["error"])).clone()
}

#[test]
fn the_picked_expiry_goes_from_the_strategy_to_the_trade() {
    let t = Try::new("expiry-path");
    for (key, expiry) in [("long_straddle", day(1, 5)), ("bull_call_spread", day(1, 19)), ("iron_condor", day(1, 5))] {
        let v = t.view(Some(expiry));
        let iso = expiry.to_string();
        assert_eq!(v["strategy_expiry"], iso.as_str());
        let legs = legs_of(&v, key);
        assert!(legs.iter().all(|l| l["expiry"] == iso.as_str()), "{key}: {legs:?}");
        // the basket and the order window: priced on that expiry's own quotes
        let own = |l: &Value| t.b.all.rows.iter().find(|r| r.expiry == expiry && r.strike == f(&l["strike"]) && r.kind.value() == s(&l["kind"])).unwrap().mid();
        let q = t.sim(json!({"action": "quote_legs", "legs": legs, "source_mode": "live"}));
        for (l, x) in legs.iter().zip(q["legs"].as_array().unwrap()) {
            assert!((f(&x["price"]) - own(l)).abs() < 0.006, "{key} {l}: {x}");
        }
        // the margin is that expiry's: the same strikes on another day need another sum
        let margin = |on: &str| {
            let moved: Vec<Value> = legs.iter().map(|l| { let mut l = l.clone(); l["expiry"] = json!(on); l }).collect();
            f(&t.sim(json!({"action": "preview_basket", "legs": moved, "source_mode": "live"}))["margin_required"])
        };
        if key == "iron_condor" {
            assert!((margin(&iso) - margin("2026-12-29")).abs() > 1.0);
        }
        let out = t.sim(json!({"action": "execute", "title": key, "legs": legs, "source_mode": "live", "live_mode": true}));
        let trade = out["positions"].as_array().unwrap().iter().find(|p| p["title"] == key).unwrap();
        assert_eq!(trade["legs"].as_array().unwrap().len(), legs.len());
        assert!(trade["legs"].as_array().unwrap().iter().all(|l| l["expiry"] == iso.as_str()), "{trade}");
    }
}

#[test]
fn a_basket_of_two_expiries_keeps_both() {
    let t = Try::new("expiry-calendar");
    let (near, far) = (legs_of(&t.view(None), "long_call"), legs_of(&t.view(Some(day(2, 2))), "long_call"));
    let mut sold = near[0].clone();
    sold["side"] = json!("inverse");
    let legs = json!([sold, far[0]]);
    t.wait(200);   // nobody has looked at 2 Feb for a while: the order's own legs ask for it
    let q = t.sim(json!({"action": "quote_legs", "legs": legs, "source_mode": "live"}));
    assert!(q["legs"].as_array().unwrap().iter().all(|l| l["price"].is_number()), "{q}");
    assert!(f(&t.sim(json!({"action": "preview_basket", "legs": legs, "source_mode": "live"}))["margin_required"]) > 0.0);
    let out = t.sim(json!({"action": "execute", "title": "Calendar", "legs": legs, "source_mode": "live", "live_mode": true}));
    let days: Vec<&str> = out["positions"][0]["legs"].as_array().unwrap().iter().map(|l| s(&l["expiry"])).collect();
    assert_eq!(days, ["2026-12-29", "2027-02-02"]);
}

#[test]
fn only_what_someone_looks_at_is_fetched() {
    let t = Try::new("expiry-calls");
    let v = t.view(None);
    let offered: Vec<&str> = v["strategy_expiries"].as_array().unwrap().iter().map(s).collect();
    assert_eq!(offered, ["2026-12-29", "2027-01-05", "2027-01-12", "2027-01-19", "2027-01-25", "2027-02-02", "2027-02-23", "2027-03-30"]);
    assert_eq!(t.last_sent().len(), 2, "offering them asks for none of them");
    t.view(Some(day(12, 29)));
    t.view(Some(day(1, 5)));
    assert_eq!(t.fetches(), 1, "both came with the first fetch");
    t.view(Some(day(1, 19)));
    assert_eq!((t.fetches(), t.last_sent()), (2, vec![day(12, 29), day(1, 5), day(1, 19)]));
    // a second page on another expiry: both are fetched together, and the two pages do not make each other fetch again
    t.view(Some(day(2, 2)));
    for _ in 0..5 {
        for e in [day(1, 19), day(2, 2)] {
            assert_eq!(t.view(Some(e))["strategy_expiry"], e.to_string().as_str());
        }
    }
    assert_eq!((t.fetches(), t.last_sent().len()), (3, 4));
    // clicking through all of them keeps the one on show and the last two before it
    for e in t.b.all.expiries() {
        t.view(Some(e));
    }
    t.wait(20);
    t.view(Some(day(1, 12)));
    assert!(t.last_sent().len() <= 5, "{:?}", t.last_sent());
    // and once nobody looks any more, the nearest two are left
    t.wait(130);
    t.view(None);
    assert_eq!(t.last_sent(), [day(12, 29), day(1, 5)]);
}

#[test]
fn an_open_trade_keeps_its_expiry_priced() {
    let t = Try::new("expiry-open");
    let legs = legs_of(&t.view(Some(day(2, 23))), "long_call");
    t.sim(json!({"action": "execute", "title": "Feb", "legs": legs, "source_mode": "live", "live_mode": true}));
    t.wait(600);
    get(&t.d, "/data/simlab?source_mode=live");
    assert!(t.last_sent().contains(&day(2, 23)), "{:?}", t.last_sent());
    let mark = t.d.with_inner(|g| g.simlab.positions[0].legs[0].live_mark);
    assert!(mark.is_some());
}

#[test]
fn an_expiry_the_broker_has_no_prices_for_is_told_and_not_asked_for_at_every_look() {
    let t = Try::new("expiry-silent");
    *t.b.silent.lock() = Some(day(1, 12));
    for _ in 0..4 {
        // the page compares this with its pick and shows nothing as 12 Jan's
        assert_eq!(t.view(Some(day(1, 12)))["strategy_expiry"], "2026-12-29");
    }
    assert!(t.fetches() <= 2, "{}", t.fetches());
    *t.b.silent.lock() = None;
    t.wait(20);
    assert_eq!(t.view(Some(day(1, 12)))["strategy_expiry"], "2027-01-12");
}

#[test]
fn the_offered_expiries_are_the_next_hundred_days_and_at_least_four() {
    let bank = [day(12, 29), day(1, 25), day(2, 23), day(3, 30), day(6, 29), day(9, 28)];
    assert_eq!(strategy_expiries(&bank, day(12, 28)), &bank[..4]);
    assert_eq!(strategy_expiries(&bank[3..], day(3, 29)), &bank[3..], "never more than there are");
    assert_eq!(strategy_expiries(&bank, day(12, 1)).len(), 4);
    assert!(strategy_expiries(&[], day(12, 1)).is_empty());
}

#[test]
fn the_practice_paper_places_on_the_picked_expiry_or_not_at_all() {
    let dir = TmpDir::new("expiry-paper");
    let d = desk(&dir, 7);
    let look = |sim: Value| post_view(&d, json!({"source": {"mode": "synthetic", "action": "none"}, "simulator": sim}));
    let later = s(&look(Value::Null)["expiries"][1]).to_string();
    let v = look(json!({"action": "place", "key": "bull_call_spread", "units": 1, "holding": "intraday", "expiry": later}));
    let said = s(&v["simulator"]["message"]).to_string();
    let open = v["simulator"]["positions"].as_array().or(v["simulator"]["open"].as_array()).cloned().unwrap_or_default();
    assert!(said.starts_with("Placed") || said.starts_with("Refused"), "{said}");
    if said.starts_with("Placed") {
        assert!(open.iter().any(|p| p.to_string().contains(&later)), "{open:?}");
    }
    let (code, why) = view_error(&d, json!({"source": {"mode": "synthetic", "action": "none"}, "simulator": {"action": "place", "key": "long_call", "units": 1, "expiry": "2031-01-01"}}));
    assert!(code == 400 && why.contains("2031-01-01"), "{why}");
}
