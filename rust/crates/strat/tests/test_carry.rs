//! Port of tests/test_carry.py (the backtest against buying at every close needs the harness, a later crate).
mod common;

use common::*;
use dcore::model::Event;
use quant::util::Bar;
use strat::buyer::{RiskBook, RiskLimits};
use strat::carry::*;

/// The module fixture: 200 days of history ending in a gentle five-day rise into 24,000 (stored by gen_strat.py).
fn bars() -> Vec<Bar> {
    bars_from(&inputs()["carry_bars"])
}

fn strong_today(spot: f64) -> Bar {
    Bar { day: "today".into(), open: spot * 0.995, high: spot * 1.0005, low: spot * 0.994, close: spot, vix_close: None, source: String::new() }
}

fn quick() -> CarryRules {
    CarryRules { paths: 200, ..Default::default() }
}

fn decide(rules: CarryRules, today: &Bar, inp: CarryInputs) -> CarryDecision {
    let _lock = CALIBRATION.lock();
    carry_decision(&priced(), &bars(), today, now(), &cfg(), &rules, &inp)
}

#[test]
fn close_strength_and_bins() {
    assert!(approx(close_strength(110.0, 100.0, 109.0), 0.9));
    assert!(strength_bin(0.9) == "strong" && strength_bin(0.1) == "weak" && strength_bin(0.5) == "mid");
}

#[test]
fn gap_model_conditions_and_odds() {
    let bars = bars();
    let gm = GapModel::new(15, None, true, true).fit(&bars, None, &[], None);
    assert_eq!(gm.n(), bars.len() - 1);
    let cond = GapCond { strength: "strong".into(), long_break: true, ..Default::default() };
    let (gaps, basis) = gm.conditional(&cond, true);
    assert!(gaps.len() >= 15 || basis == "all");
    let odds = gm.probabilities(1, 0.0025, &GapCond { strength: "strong".into(), ..Default::default() });
    assert!(approx(odds.favourable + odds.adverse + odds.flat, 1.0));
    assert!(odds.n > 0);
}

#[test]
fn skip_without_clear_direction() {
    let spot = priced().frame.spot;
    let mid = Bar { day: "today".into(), open: 24000.0, high: 24100.0, low: 23900.0, close: spot, vix_close: None, source: String::new() };
    let d = decide(quick(), &mid, CarryInputs::default());
    assert!(!d.carry && d.reasons.last().unwrap().contains("no clear direction"));
}

#[test]
fn skip_before_a_scheduled_event() {
    let spot = priced().frame.spot;
    let ev = Event::new(now().date_naive() + chrono::Duration::days(1), "rbi", "Policy", 3, None, "manual").unwrap();
    let events = [ev];
    let d = decide(quick(), &strong_today(spot), CarryInputs { events: &events, ..Default::default() });
    assert!(!d.carry && d.reasons.last().unwrap().contains("scheduled event ahead"));
    let allowed = decide(CarryRules { allow_event: true, min_ev_points: -1e9, ..quick() }, &strong_today(spot),
                         CarryInputs { events: &events, ..Default::default() });
    assert!(allowed.carry);
}

#[test]
fn carry_with_plan_size_and_rules() {
    let spot = priced().frame.spot;
    let rules = CarryRules { min_ev_points: -1e9, default_units: 2, ..quick() };
    let d = decide(rules.clone(), &strong_today(spot), CarryInputs::default());
    assert!(d.carry && d.direction == 1 && d.kind == Some("U") && d.holding == "btst");
    assert!(d.build.as_ref().unwrap().legs[0].units == 2 && d.units == 2);
    assert!(approx(d.sl_gd.unwrap(), -0.35 * d.premium.unwrap() * 2.0 * cfg().unit_multiple as f64));
    assert!(approx(d.target_gd.unwrap(), -d.sl_gd.unwrap()));
    let gaps: Vec<&str> = d.morning_plan.iter().map(|p| p.gap.split(',').next().unwrap()).collect();
    assert_eq!(gaps, ["favourable", "flat", "adverse"]);
    assert_eq!(d.buyer_rules.as_ref().unwrap().gap_plan, "exit_early");
    let ev = d.ev.unwrap().to_json();
    let keys: Vec<&String> = ev.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["one_night", "two_nights", "until_target"]);
    let high_vix = decide(CarryRules { vix_high: 10.0, ..rules }, &strong_today(spot), CarryInputs::default());
    assert!(high_vix.size_factor == 0.5 && high_vix.units == 1);
}

#[test]
fn size_under_the_risk_cap() {
    let spot = priced().frame.spot;
    let tiny = RiskBook::new(Some(RiskLimits { capital: 50_000.0, risk_per_trade_pct: 0.01, ..Default::default() }), &cfg(), None);
    let d = decide(CarryRules { min_ev_points: -1e9, ..quick() }, &strong_today(spot), CarryInputs { risk: Some(&tiny), ..Default::default() });
    assert!(!d.carry && d.reasons.last().unwrap().contains("size rounds to zero"));
}

#[test]
fn decay_and_ev_filters() {
    let spot = priced().frame.spot;
    let d = decide(CarryRules { max_decay_share: 1e-6, ..quick() }, &strong_today(spot), CarryInputs::default());
    assert!(!d.carry && d.reasons.last().unwrap().contains("theta"));
    let d = decide(CarryRules { min_ev_points: 1e9, ..quick() }, &strong_today(spot), CarryInputs::default());
    assert!(!d.carry && d.reasons.last().unwrap().contains("expected value"));
}

#[test]
fn swing_keeps_clear_of_expiry_and_flags_weekends() {
    let spot = priced().frame.spot;
    let rules = CarryRules { max_sessions: 3, min_ev_points: -1e9, max_decay_share: 1e9, ..quick() };
    let d = decide(rules, &strong_today(spot), CarryInputs::default());
    assert!(d.carry && d.holding == "swing");
    assert!((d.expiry.unwrap() - now().date_naive()).num_days() >= 3 + 2);
    let friday = at(12, 4, 15, 10);
    let fri = priced_at(&friday, 24000.0, 13.0);
    let _lock = CALIBRATION.lock();
    let d = carry_decision(&fri, &bars(), &strong_today(24000.0), friday, &cfg(), &CarryRules { min_ev_points: -1e9, ..quick() },
                           &CarryInputs::default());
    assert!(d.reasons.iter().any(|r| r.contains("non-operating day")));
}
