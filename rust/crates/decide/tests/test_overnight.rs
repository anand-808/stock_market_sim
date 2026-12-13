//! Port of tests/test_overnight.py (step 14). Positions are the ones the Python simulator placed (stored by
//! gen_decide.py); applying a plan is checked through a recording simulator stand-in. The gap-model and cue
//! tests are in the strat crate; the harness runs (`test_harness_records_every_overnight_move`, the two
//! done-when backtests) need the harness of a later crate.
mod common;

use chrono::NaiveDate;
use common::*;
use decide::overnight::{apply_decision, overnight_decision, protective_legs, NightInputs, OvernightRules};
use std::collections::HashMap;

fn calm() -> NightInputs<'static> {
    NightInputs { regime: Some("calm"), ..Default::default() }
}

#[test]
fn seller_holds_a_quiet_night() {
    let now = decision_time();
    let d = overnight_decision(&position("strangle"), &priced_at(&now, 24000.0), &now, &gap_model("quiet"), &[], &cfg(), &calm())
        .unwrap();
    assert!(d.action == "hold" && d.side == "selling");
    let n = &d.numbers;
    assert!(f(&n["decay_night"]) > 0.0 && f(&n["ev"]) > 0.0 && f(&n["through_sl"]) <= 0.2);
    assert!((f(&n["night_hours"]) - 18.12).abs() <= 0.05); // 15:10 to the 09:17 post-open capture
}

#[test]
fn seller_hedges_or_exits_when_gaps_are_large() {
    let now = decision_time();
    let p = priced_at(&now, 24000.0);
    let pos = position("strangle");
    let d = overnight_decision(&pos, &p, &now, &gap_model("large_stressed"), &[], &cfg(),
                               &NightInputs { regime: Some("stressed"), ..Default::default() })
        .unwrap();
    assert!(d.action == "hedge" || d.action == "exit");
    let all = d.reasons.join(" ");
    assert!(all.contains("tail loss") || all.contains("hedge"));
    let wings = protective_legs(&pos, &p, 4).unwrap();
    let issued: HashMap<_, _> = pos.build.legs.iter().map(|c| (c.kind, c.strike)).collect();
    assert!(wings.len() == 2 && wings.iter().all(|w| w.side == 1));
    for w in &wings {
        assert!(((w.strike - issued[&w.kind]).abs() - 200.0).abs() < 1e-9);
    }
    let defined = position("condor");
    assert!(protective_legs(&defined, &p, 4).unwrap().is_empty()); // already protected: no hedge to add
    let a = overnight_decision(&defined, &p, &now, &gap_model("large"), &[], &cfg(),
                               &NightInputs { regime: Some("stressed"), ..Default::default() })
        .unwrap()
        .action;
    assert!(a == "hold" || a == "exit");
}

#[test]
fn no_naked_hold_into_a_major_event_or_after_a_headline() {
    let now = decision_time();
    let p = priced_at(&now, 24000.0);
    let pos = position("strangle");
    let ev = [event(NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(), "rbi", "Policy", 3, "10:00")];
    let q = gap_model("quiet");
    let d = overnight_decision(&pos, &p, &now, &q, &[], &cfg(), &NightInputs { events: &ev, ..calm() }).unwrap();
    assert!((d.action == "hedge" || d.action == "exit") && d.numbers["event_next"] == "Policy");
    assert!(d.reasons.iter().any(|r| r.contains("major event next session")));
    let rules = OvernightRules { no_naked_hold_into_event: false, ..Default::default() };
    let allowed = overnight_decision(&pos, &p, &now, &q, &[], &cfg(), &NightInputs { events: &ev, rules: Some(&rules), ..calm() }).unwrap();
    assert_eq!(allowed.action, "hold");
    let news = overnight_decision(&pos, &p, &now, &q, &[], &cfg(), &NightInputs { news_alert: Some("Shares plunge"), ..calm() }).unwrap();
    assert!((news.action == "hedge" || news.action == "exit") && news.reasons.iter().any(|r| r.contains("headline")));
    let protected = overnight_decision(&position("condor"), &p, &now, &q, &[], &cfg(), &NightInputs { events: &ev, ..calm() }).unwrap();
    assert_eq!(protected.action, "hold"); // already protected: not a naked hold
}

#[test]
fn buyer_hold_book_part_or_exit() {
    let now = decision_time();
    let p = priced_at(&now, 24000.0);
    let pos = position("carry_btst");
    let fav = overnight_decision(&pos, &p, &now, &gap_model("fav"), &[], &cfg(),
                                 &NightInputs { regime: Some("trending"), ..Default::default() })
        .unwrap();
    assert!(fav.action == "hold" && fav.side == "buying" && f(&fav.numbers["prob_favourable"]) > 0.8);
    let flat = overnight_decision(&pos, &p, &now, &gap_model("q05"), &[], &cfg(), &calm()).unwrap();
    assert!(flat.action == "exit" && f(&flat.numbers["decay_night"]) < 0.0);
    let mut gained = pos.clone();
    gained.last_gd = Some(2000.0);
    let part = overnight_decision(&gained, &p, &now, &gap_model("part"), &[], &cfg(), &calm()).unwrap();
    assert!(part.action == "book_part" && part.book_fraction == 0.5 && f(&part.numbers["ev"]) < 0.0);
}

#[test]
fn trades_without_a_night_get_no_plan() {
    let now = decision_time();
    let q = gap_model("q2");
    let none = NightInputs::default();
    assert_eq!(overnight_decision(&position("intraday_call"), &priced_at(&now, 24000.0), &now, &q, &[], &cfg(), &none).unwrap().action, "none");
    let last_day = at(12, 2, 15, 10);
    let (p, t) = chain("expiry_day");
    assert_eq!(t.date_naive(), last_day.date_naive());
    assert_eq!(overnight_decision(&position("expiring"), &p, &last_day, &q, &[], &cfg(), &none).unwrap().action, "none");
}

#[test]
fn plans_are_applied_and_journaled() {
    let now = decision_time();
    let p = priced_at(&now, 24000.0);
    let pos = position("strangle");
    let rules = OvernightRules { tail_sl_multiple: 50.0, max_through_sl: 0.2, ..Default::default() };
    let mut d = overnight_decision(&pos, &p, &now, &gap_model("large_stressed"), &[], &cfg(),
                                   &NightInputs { regime: Some("stressed"), rules: Some(&rules), ..Default::default() })
        .unwrap();
    d.action = "hedge";
    d.hedge = protective_legs(&pos, &p, 4).unwrap();
    let mut sim = RecSim::new(vec![pos.clone(), position("carry_btst")]);
    apply_decision(&mut sim, &d, &p, &now);
    let kinds: Vec<&str> = sim.calls.iter().map(|c| c[0].as_str().unwrap()).collect();
    assert_eq!(kinds, ["note", "add_legs"]);
    assert_eq!(sim.calls[0][1], "overnight_plan");
    assert_eq!(sim.calls[1][2].as_array().unwrap().len(), 2);
    let mut exit = d.clone();
    exit.action = "exit";
    apply_decision(&mut sim, &exit, &p, &now);
    assert_eq!(sim.calls.last().unwrap()[2], "overnight");
    let mut part = d.clone();
    part.trade_id = position("carry_btst").trade_id;
    part.side = "buying".into();
    part.action = "book_part";
    part.book_fraction = 0.5;
    apply_decision(&mut sim, &part, &p, &now);
    let last = sim.calls.last().unwrap();
    assert!(last[0] == "book" && last[2] == 0.5 && last[3] == "overnight_book");
    // a plan of none, or for a position that is not open, does nothing
    let n = sim.calls.len();
    let mut none = d.clone();
    none.action = "none";
    apply_decision(&mut sim, &none, &p, &now);
    sim.positions[0].status = "exited".into();
    apply_decision(&mut sim, &exit, &p, &now);
    assert_eq!(sim.calls.len(), n);
}

#[test]
fn rules_validate() {
    assert!(OvernightRules { tail_q: 0.7, ..Default::default() }.validate().is_err());
    assert!(OvernightRules { book_fraction: 1.0, ..Default::default() }.validate().is_err());
    assert!(OvernightRules::default().validate().is_ok());
}
