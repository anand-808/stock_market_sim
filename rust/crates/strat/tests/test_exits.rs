//! Port of tests/test_exits.py and of test_exit_manager_fall_rule in tests/test_fall_response.py. The tests
//! that run the exit manager inside the simulator (journal, guardrails, the hedge alert) and the backtests are
//! covered by golden_strat.rs, which replays every call those runs made to the manager.
mod common;

use chrono::{Duration, NaiveTime};
use common::*;
use dcore::model::Event;
use quant::fall_response::{FallResponseTable, FallRules};
use quant::pricing::PricedChain;
use std::sync::Arc;
use strat::buyer::{evaluate_buyer_exits, Action, Mark};
use strat::exits::{ExitManager, ExitManagerRules};

fn placed() -> FakePos {
    pos_from(&inputs()["positions"]["short_strangle"])
}

fn mark(pos: &FakePos) -> Mark {
    pos.last_mark.clone().unwrap()
}

fn kinds(acts: &[Action]) -> Vec<(String, String)> {
    acts.iter().map(|a| (a.kind.clone(), a.reason.clone())).collect()
}

fn has(acts: &[Action], kind: &str, reason: &str) -> bool {
    acts.iter().any(|a| a.kind == kind && a.reason == reason)
}

fn sl_of(acts: &[Action]) -> Option<Action> {
    let found: Vec<&Action> = acts.iter().filter(|a| a.kind == "sl").collect();
    assert!(found.len() <= 1, "only the tightest SL is proposed");
    found.first().map(|a| (*a).clone())
}

fn mgr(rules: Option<ExitManagerRules>) -> ExitManager {
    ExitManager::new(rules, &cfg(), None, None)
}

fn eval(m: &mut ExitManager, pos: &FakePos, mk: &Mark, p: &PricedChain, now: dcore::clock::Dt, events: &[Event]) -> Vec<Action> {
    m.evaluate(pos, mk, p, now, events, &Default::default())
}

fn event(title: &str, importance: i64, day_offset: i64, at: Option<(u32, u32)>, category: &str) -> Event {
    Event::new(t0().date_naive() + Duration::days(day_offset), category, title, importance,
               at.map(|(h, m)| NaiveTime::from_hms_opt(h, m, 0).unwrap()), "manual")
        .unwrap()
}

#[test]
fn exit_before_close_on_expiry_day() {
    let (pos, p0) = (placed(), p0());
    let mut m = mgr(None);
    assert_eq!(pos.build.expiry().unwrap(), day("2026-12-02"));
    let acts = eval(&mut m, &pos, &mark(&pos), &p0, at(12, 2, 14, 50), &[]);
    assert_eq!(kinds(&acts), vec![("exit".into(), "exit_time".into())]);
    assert!(!has(&eval(&mut m, &pos, &mark(&pos), &p0, at(12, 2, 14, 30), &[]), "exit", "exit_time"));
}

#[test]
fn near_expiry_tightens_once() {
    let (mut pos, p0) = (placed(), p0());
    let mut m = mgr(None);
    assert!(sl_of(&eval(&mut m, &pos, &mark(&pos), &p0, at(12, 1, 10, 0), &[])).is_none());
    let acts = eval(&mut m, &pos, &mark(&pos), &p0, at(12, 1, 16, 0), &[]);
    let g = sl_of(&acts).unwrap();
    assert!(g.reason == "near_expiry" && approx(g.value.unwrap(), pos.sl_gd * 0.5));
    assert!(has(&acts, "flag", "near_expiry"));
    pos.flags.insert("near_expiry".into(), true);
    assert!(sl_of(&eval(&mut m, &pos, &mark(&pos), &p0, at(12, 1, 16, 30), &[])).is_none());
}

#[test]
fn sl_to_cost_after_decay() {
    let (pos, p0) = (placed(), p0());
    let mut half_left = mark(&pos);
    half_left.open_value *= 0.4;
    let g = sl_of(&eval(&mut mgr(None), &pos, &half_left, &p0, t0() + Duration::hours(1), &[])).unwrap();
    assert!(g.reason == "sl_to_cost_after_decay" && g.value == Some(0.0));
}

#[test]
fn profit_lock_trails_the_wall() {
    let (pos, p0) = (placed(), p0());
    let mut m = mgr(Some(ExitManagerRules { cost_after_decay: 1.0, ..Default::default() }));
    let mut small = mark(&pos);
    small.gd = 0.3 * pos.max_profit_at_entry;
    assert!(sl_of(&eval(&mut m, &pos, &small, &p0, t0() + Duration::hours(1), &[])).is_none());
    let mut big = mark(&pos);
    big.gd = 0.6 * pos.max_profit_at_entry;
    let g = sl_of(&eval(&mut m, &pos, &big, &p0, t0() + Duration::hours(1), &[])).unwrap();
    assert!(g.reason == "profit_lock" && approx(g.value.unwrap(), 0.3 * pos.max_profit_at_entry));
}

#[test]
fn event_rules() {
    let (pos, p0) = (placed(), p0());
    let now = t0() + Duration::hours(1);
    let policy = [event("Policy", 3, 0, Some((15, 0)), "rbi")];
    let minor = [event("Minor", 1, 0, Some((15, 0)), "results")];
    let tighten = eval(&mut mgr(None), &pos, &mark(&pos), &p0, now, &policy);
    assert!(sl_of(&tighten).unwrap().reason == "event_ahead: Policy" && has(&tighten, "flag", "event_tightened"));
    assert!(sl_of(&eval(&mut mgr(None), &pos, &mark(&pos), &p0, now, &minor)).is_none());
    let exit = eval(&mut mgr(Some(ExitManagerRules { event_action: "exit".into(), ..Default::default() })), &pos, &mark(&pos), &p0, now, &policy);
    assert_eq!(kinds(&exit), vec![("exit".into(), "event".into())]);
    let hedge = eval(&mut mgr(Some(ExitManagerRules { event_action: "hedge".into(), ..Default::default() })), &pos, &mark(&pos), &p0, now, &policy);
    assert!(hedge.iter().any(|a| a.kind == "alert" && a.reason.starts_with("hedge suggested")));
    let later = [event("Later", 3, 3, None, "rbi")];
    assert!(sl_of(&eval(&mut mgr(None), &pos, &mark(&pos), &p0, now, &later)).is_none());
}

#[test]
fn vix_rise_tightens_then_spike_exits() {
    let pos = placed();
    let mut m = mgr(None);
    let now = t0() + Duration::hours(1);
    assert!(sl_of(&eval(&mut m, &pos, &mark(&pos), &priced_at(&now, 24000.0, 13.5), now, &[])).is_none());
    let rise = eval(&mut m, &pos, &mark(&pos), &priced_at(&now, 24000.0, 15.5), now, &[]);
    assert_eq!(sl_of(&rise).unwrap().reason, "vix_rise");
    let spike = eval(&mut m, &pos, &mark(&pos), &priced_at(&now, 24000.0, 17.5), now, &[]);
    assert_eq!(kinds(&spike), vec![("exit".into(), "vix_spike".into())]);
}

#[test]
fn wall_break_exit_tighten_or_off() {
    let (pos, p0) = (placed(), p0());
    let now = t0() + Duration::hours(1);
    let wall = pos.call_wall.unwrap();
    let with_spot = |spot: f64| Mark { spot, ..mark(&pos) };
    let (above, inside) = (with_spot(wall + 10.0), with_spot(wall - 10.0));
    let exit = vec![("exit".to_string(), "wall_break".to_string())];
    assert_eq!(kinds(&eval(&mut mgr(None), &pos, &above, &p0, now, &[])), exit);
    assert!(!has(&eval(&mut mgr(None), &pos, &inside, &p0, now, &[]), "exit", "wall_break"));
    let below = with_spot(pos.put_wall.unwrap() - 10.0);
    assert_eq!(kinds(&eval(&mut mgr(None), &pos, &below, &p0, now, &[])), exit);
    let tight = eval(&mut mgr(Some(ExitManagerRules { wall_break: "tighten".into(), ..Default::default() })), &pos, &above, &p0, now, &[]);
    assert_eq!(sl_of(&tight).unwrap().reason, "wall_break");
    let off = eval(&mut mgr(Some(ExitManagerRules { wall_break: "off".into(), ..Default::default() })), &pos, &above, &p0, now, &[]);
    assert!(off.is_empty());
}

#[test]
fn bought_trades_use_the_step_20_rules() {
    let pos = pos_from(&inputs()["positions"]["long_call"]);
    let p0 = p0();
    let t1 = t0() + Duration::hours(1);
    let m = Mark { spot: 24050.0, ..mark(&pos) };
    let via_manager = eval(&mut mgr(None), &pos, &m, &p0, t1, &[]);
    assert_eq!(via_manager, evaluate_buyer_exits(&pos, &m, t1, &cfg(), &[], &Default::default()));
}

#[test]
fn rules_validate() {
    assert!(ExitManagerRules { event_action: "widen".into(), ..Default::default() }.validated().is_err());
    assert!(ExitManagerRules { wall_break: "sometimes".into(), ..Default::default() }.validated().is_err());
    assert!(ExitManagerRules::default().validated().is_ok());
}

/// tests/test_fall_response.py::test_exit_manager_fall_rule (the table fixture is stored by gen_strat.py).
#[test]
fn exit_manager_fall_rule() {
    let (mut pos, p0) = (placed(), p0());
    let table = Arc::new(FallResponseTable::from_dict(&inputs()["fall_table"]).unwrap());
    let rules = ExitManagerRules { wall_break: "off".into(), cost_after_decay: 1.0, ..Default::default() };
    let now = t0() + Duration::hours(1);
    let spot = mark(&pos).spot;
    let fallen = Mark { spot: spot * 0.978, ..mark(&pos) };
    let yesterday = t0() - Duration::days(3);
    let mut m = ExitManager::new(Some(rules.clone()), &cfg(), Some(table.clone()), None);
    eval(&mut m, &pos, &Mark { ts: yesterday, ..mark(&pos) }, &p0, yesterday, &[]);
    let acts = eval(&mut m, &pos, &fallen, &p0, now, &[]);
    let g: Vec<&Action> = acts.iter().filter(|a| a.kind == "sl").collect();
    assert!(!g.is_empty() && g[0].reason == "fall_response" && approx(g[0].value.unwrap(), pos.sl_gd * 0.5));
    assert!(has(&acts, "flag", "fall_tightened"));
    pos.flags.insert("fall_tightened".into(), true);
    assert!(!eval(&mut m, &pos, &fallen, &p0, now, &[]).iter().any(|a| a.reason == "fall_response"));
    pos.flags.remove("fall_tightened");
    let mut exit = ExitManager::new(Some(rules.clone()), &cfg(), Some(table), Some(FallRules { exit_multiple: 1.1, ..Default::default() }));
    exit.note_close(yesterday.date_naive(), spot);
    assert_eq!(kinds(&eval(&mut exit, &pos, &fallen, &p0, now, &[])), vec![("exit".into(), "fall_response".into())]);
    let small = Mark { spot: spot * 0.998, ..mark(&pos) };
    assert!(!eval(&mut exit, &pos, &small, &p0, now, &[]).iter().any(|a| a.reason == "fall_response"));
    let mut without = ExitManager::new(Some(rules), &cfg(), None, None);
    without.note_close(yesterday.date_naive(), spot);
    assert!(!eval(&mut without, &pos, &fallen, &p0, now, &[]).iter().any(|a| a.reason == "fall_response"));
}

#[test]
/// Not in the Python tests: checks `_seen` trims to the last 10 days once more than 12 are kept (Python ends at 12 here).
fn remembered_closes_are_trimmed_to_ten_days() {
    let (pos, p0) = (placed(), p0());
    let mut m = mgr(None);
    for k in 0..15 {
        let when = dcore::clock::combine(day("2026-11-02") + Duration::days(k), NaiveTime::from_hms_opt(11, 0, 0).unwrap(), &cfg());
        eval(&mut m, &pos, &mark(&pos), &p0, when, &[]);
        assert!(m.last_spots().len() <= 12);
    }
    assert_eq!(m.last_spots().len(), 12);
}
