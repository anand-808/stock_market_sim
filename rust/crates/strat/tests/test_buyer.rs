//! Port of the tests of tests/test_buyer.py that call the step 20 rules directly. The ones that drive the
//! simulator (premium SL, underlying SL, booking and trailing, time stops, gap plan, the spread) are covered by
//! golden_strat.rs, which replays every call the simulator made to the rules in those scenarios.
mod common;

use chrono::Duration;
use common::*;
use dcore::model::Event;
use strat::buyer::{evaluate_buyer_exits, Action, BuyerExitRules};

fn position(name: &str) -> FakePos {
    pos_from(&inputs()["positions"][name])
}

fn run(pos: &FakePos, mark: &strat::buyer::Mark, when: dcore::clock::Dt, events: &[Event]) -> Vec<Action> {
    evaluate_buyer_exits(pos, mark, when, &cfg(), events, &Default::default())
}

#[test]
fn theta_budget() {
    let pos = position("long_call_btst_decay");
    let mut m = pos.last_mark.clone().unwrap();
    m.gd = 500.0;
    m.decay_per_day = -400.0;
    m.spot = 24100.0;
    m.sessions_held = 1;
    let acts = run(&pos, &m, t0() + Duration::hours(1), &[]);
    let last = acts.last().unwrap();
    assert!(last.kind == "exit" && last.reason == "decay_budget");
    m.decay_per_day = -100.0;
    assert!(!run(&pos, &m, t0() + Duration::hours(1), &[]).iter().any(|a| a.kind == "exit"));
}

#[test]
fn expiry_and_session_close_rules() {
    let pos = position("long_call");
    let mut m = pos.last_mark.clone().unwrap();
    m.spot = 24100.0;
    assert_eq!(run(&pos, &m, at(11, 30, 15, 20), &[])[0].reason, "intraday_close");
    assert_eq!(run(&pos, &m, at(12, 2, 15, 20), &[])[0].reason, "expiry_close");
    let carry = position("long_call_btst");
    let mut m2 = carry.last_mark.clone().unwrap();
    m2.spot = 24100.0;
    assert!(run(&carry, &m2, at(11, 30, 15, 20), &[]).iter().all(|a| a.kind != "exit"));
    assert_eq!(run(&carry, &m2, at(12, 1, 15, 20), &[])[0].reason, "final_day");
    let mut planned = carry.clone();
    planned.buyer_rules = Some(BuyerExitRules { planned_final_day: true, ..carry.buyer_rules.clone().unwrap() });
    assert!(run(&planned, &m2, at(12, 1, 15, 20), &[]).iter().all(|a| a.reason != "final_day"));
}

#[test]
fn event_rules() {
    let t0 = t0();
    let event = Event::new(t0.date_naive(), "rbi", "Policy", 3, chrono::NaiveTime::from_hms_opt(13, 0, 0), "manual").unwrap();
    let one = position("long_call");
    let mut m = one.last_mark.clone().unwrap();
    m.spot = 24050.0;
    let acts = run(&one, &m, t0 + Duration::hours(1), std::slice::from_ref(&event));
    assert!(acts.len() == 1 && acts[0].reason == "event");
    let small = Event::new(event.day, "results", "Minor", 1, chrono::NaiveTime::from_hms_opt(10, 0, 0), "manual").unwrap();
    assert!(run(&one, &m, t0 + Duration::hours(1), &[small]).iter().all(|a| a.reason != "event"));
}

#[test]
fn rules_validate() {
    assert!(BuyerExitRules { premium_sl_pct: 0.0, ..Default::default() }.validated().is_err());
    assert!(BuyerExitRules { gap_plan: "sometimes".into(), ..Default::default() }.validated().is_err());
    assert!(BuyerExitRules::default().validated().is_ok());
}
