//! The parts of tests/test_limits.py, test_buyer.py, test_exits.py, test_news.py, test_overnight.py,
//! test_carry.py and test_edge.py that drive the simulator or the backtest harness (the rest of those files is
//! ported with the strat, store and quant crates).
mod common;

use chrono::{Duration, NaiveTime};
use common::*;
use dcore::clock::{Dt, Holidays};
use dcore::model::Event;
use once_cell::sync::Lazy;
use quant::util::bar;
use quant::volatility::BaselineForecaster;
use serde_json::{json, Value};
use sim::harness::*;
use sim::simulator::{SimError, Simulator, SimulatorOptions};
use std::collections::BTreeMap;
use std::sync::Arc;
use store::news::{event_day_loss, make_item, shock_times, synthetic_news, NewsRules, NewsSL};
use strat::buyer::{evaluate_buyer_exits, ClosedRecord, LimitBreach, RiskBook, RiskLimits};
use strat::carry::{CarryRuleBuilder, CarryRules, EveryCloseBuilder};
use strat::edge::{edge_check, EdgeOpts};
use strat::exits::{ExitManager, ExitManagerRules};
use strat::strategies::{StrategyBuild, BUYING_LIBRARY, LIBRARY, MORE_LIBRARY};

// ---- helpers ------------------------------------------------------------------------------------------------

fn sim_with(limits: RiskLimits) -> Simulator {
    Simulator::new(&cfg(), SimulatorOptions { risk: Some(RiskBook::new(Some(limits), &cfg(), None)), ..Default::default() }).unwrap()
}

fn upper(p: &quant::pricing::PricedChain) -> StrategyBuild {
    mk(&BUYING_LIBRARY["long_call"], p)
}

fn lower(p: &quant::pricing::PricedChain) -> StrategyBuild {
    mk(&BUYING_LIBRARY["long_put"], p)
}

fn place(sim: &mut Simulator, b: &StrategyBuild, p: &quant::pricing::PricedChain, now: Dt, holding: &str) -> Result<String, SimError> {
    sim.place(b, p, Some(now), holding, None, None, None)
}

fn breach(r: Result<String, SimError>) -> LimitBreach {
    match r {
        Err(SimError::Limit(b)) => b,
        other => panic!("expected a LimitBreach, got {other:?}"),
    }
}

fn mark_at(sim: &mut Simulator, when: Dt, spot: f64) {
    sim.mark(Some(&priced_at(when, spot)), Some(when), &[]).unwrap();
}

fn loose() -> RiskLimits {
    RiskLimits { risk_per_trade_pct: 0.05, max_premium_per_day: 1e9, max_premium_per_week: 1e9, max_open_risk_pct: 1.0, ..Default::default() }
}

// ---- test_limits.py -----------------------------------------------------------------------------------------

#[test]
fn test_size_above_cap_is_refused() {
    let (t0, p0) = (t0(), p0());
    let mut sim = sim_with(RiskLimits { risk_per_trade_pct: 0.005, ..Default::default() });
    let err = breach(place(&mut sim, &mk_units(&BUYING_LIBRARY["long_call"], &p0, 5), &p0, t0, "intraday"));
    assert!(err.to_string().contains("at most") && err.units_allowed >= 1);
    assert_eq!(sim.journal(None).last().unwrap()["action"], "refused");
}

#[test]
fn test_premium_caps_and_open_carry_trades() {
    let (t0, p0) = (t0(), p0());
    let mut sim = sim_with(RiskLimits { max_premium_per_trade: 5_000.0, ..Default::default() });
    assert!(breach(place(&mut sim, &upper(&p0), &p0, t0, "intraday")).to_string().contains("per-trade maximum"));

    let mut sim = sim_with(RiskLimits { max_premium_per_day: 12_000.0, risk_per_trade_pct: 0.05, max_open_risk_pct: 1.0, ..Default::default() });
    place(&mut sim, &upper(&p0), &p0, t0, "intraday").unwrap();
    assert!(breach(place(&mut sim, &lower(&p0), &p0, t0, "intraday")).to_string().contains("daily premium maximum"));

    let mut sim = sim_with(RiskLimits { max_open_carry_trades: 1, ..loose() });
    place(&mut sim, &upper(&p0), &p0, t0, "btst").unwrap();
    assert!(breach(place(&mut sim, &lower(&p0), &p0, t0, "swing")).to_string().contains("open carry trades"));
    place(&mut sim, &lower(&p0), &p0, t0, "intraday").unwrap();
}

#[test]
fn test_combined_open_risk_counts_all_positions_as_one_bet() {
    let (t0, p0) = (t0(), p0());
    let mut sim = sim_with(RiskLimits { max_open_risk_pct: 0.004, risk_per_trade_pct: 0.05, max_premium_per_day: 1e9, max_premium_per_week: 1e9, ..Default::default() });
    place(&mut sim, &upper(&p0), &p0, t0, "intraday").unwrap();
    assert!(breach(place(&mut sim, &lower(&p0), &p0, t0, "intraday")).to_string().contains("combined open risk"));
}

#[test]
fn test_no_averaging_down() {
    let (t0, p0) = (t0(), p0());
    let mut sim = sim_with(loose());
    let first = place(&mut sim, &upper(&p0), &p0, t0, "intraday").unwrap();
    let t = t0 + Duration::minutes(10);
    let p1 = priced_at(t, 23950.0);
    sim.mark(Some(&p1), Some(t), &[]).unwrap();
    let pos = &sim.positions[&first];
    assert!(pos.status == "open" && pos.last_mark.as_ref().unwrap().gd < 0.0);
    assert!(breach(place(&mut sim, &upper(&p1), &p1, t, "intraday")).to_string().contains("averaging down"));
    place(&mut sim, &lower(&p1), &p1, t, "intraday").unwrap(); // the other direction is not averaging down
}

#[test]
fn test_string_of_losses_stops_new_buys_on_time() {
    let limits = RiskLimits { daily_loss_limit: 8_000.0, cooloff_minutes: 0, ..loose() };
    let mut sim = sim_with(limits.clone());
    let (mut now, mut placed, mut refused) = (t0(), 0usize, None);
    for _ in 0..10 {
        let p = priced_at(now, 24000.0);
        match place(&mut sim, &upper(&p), &p, now, "intraday") {
            Err(SimError::Limit(b)) => {
                refused = Some(b);
                break;
            }
            Err(e) => panic!("{e}"),
            Ok(id) => {
                placed += 1;
                now += Duration::minutes(10);
                mark_at(&mut sim, now, 23850.0);
                assert_eq!(sim.positions[&id].exit_reason.as_deref(), Some("premium_sl"));
                now += Duration::minutes(1);
            }
        }
    }
    let refused = refused.expect("refused");
    assert!(refused.reasons.iter().any(|r| r == "daily loss limit reached"));
    let risk = sim.risk.as_ref().unwrap();
    let realized = risk.realized(&now, false);
    assert!(realized <= -limits.daily_loss_limit);
    let worst_single = risk.closed.iter().map(|r| r.gd).fold(f64::INFINITY, f64::min);
    assert!(realized > -limits.daily_loss_limit + worst_single); // stopped by the first trade past the limit
    assert_eq!(placed, risk.closed.len());
}

#[test]
fn test_cooloff_and_losing_streak() {
    let (t0, p0) = (t0(), p0());
    let limits = RiskLimits { cooloff_minutes: 60, daily_loss_limit: 1e9, weekly_loss_limit: 1e9, streak_length: 3, ..loose() };
    let mut sim = sim_with(limits.clone());
    let full = sim.risk.as_ref().unwrap().max_units(&upper(&p0), "intraday", 0.35);
    place(&mut sim, &upper(&p0), &p0, t0, "intraday").unwrap();
    let mut t = t0 + Duration::minutes(10);
    mark_at(&mut sim, t, 23850.0);
    assert!(breach(place(&mut sim, &upper(&p0), &p0, t + Duration::minutes(5), "intraday")).to_string().contains("cool-off"));
    sim.risk.as_mut().unwrap().limits = RiskLimits { cooloff_minutes: 0, ..limits };
    for _ in 0..2 {
        t += Duration::minutes(5);
        let p = priced_at(t, 24000.0);
        place(&mut sim, &upper(&p), &p, t, "intraday").unwrap();
        t += Duration::minutes(10);
        mark_at(&mut sim, t, 23850.0);
    }
    let risk = sim.risk.as_ref().unwrap();
    assert!(risk.losing_streak() == 3 && risk.size_factor() == 0.5);
    let now_units = risk.max_units(&upper(&p0), "intraday", 0.35);
    assert!(now_units == (full as f64 * 0.5) as i64 || now_units <= full / 2 + 1);
}

#[test]
fn test_weekly_loss_limit() {
    let (t0, p0) = (t0(), p0());
    let mut sim = sim_with(RiskLimits { weekly_loss_limit: 5_000.0, daily_loss_limit: 1e9, ..Default::default() });
    sim.risk.as_mut().unwrap().closed.push(ClosedRecord {
        trade_id: "X".into(),
        ts: t0 - Duration::minutes(30),
        gd: -6_000.0,
        sl_hit: false,
        decay_paid: 0.0,
        holding: "intraday".into(),
    });
    assert!(breach(place(&mut sim, &upper(&p0), &p0, t0, "intraday")).to_string().contains("weekly loss limit"));
}

// ---- test_buyer.py ------------------------------------------------------------------------------------------

#[test]
fn test_bull_call_spread_tracked_and_exited() {
    // The test's own template (ATM-by-delta call bought, a call 4 steps up sold, BUYING_EXIT, intraday expiry)
    // is the library's bull_call_spread.
    let (t0, p0) = (t0(), p0());
    let mut sim = Simulator::basic(&cfg());
    let up = place(&mut sim, &upper(&p0), &p0, t0, "intraday").unwrap();
    let outlay = place(&mut sim, &mk(&MORE_LIBRARY["bull_call_spread"], &p0), &p0, t0, "intraday").unwrap();
    {
        let (u, o) = (&sim.positions[&up], &sim.positions[&outlay]);
        assert!(o.family == "buying" && o.direction == 1);
        assert!(o.premium_paid < u.premium_paid);
    }
    let t = t0 + Duration::minutes(20);
    mark_at(&mut sim, t, 23850.0);
    let (u, o) = (&sim.positions[&up], &sim.positions[&outlay]);
    assert_eq!(u.exit_reason.as_deref(), Some("premium_sl"));
    assert_eq!(o.exit_reason.as_deref(), Some("premium_sl"));
    assert!(o.final_gd.unwrap() > -o.premium_paid - o.costs_paid - 1e-6); // loss capped by the premium
}

// ---- test_exits.py ------------------------------------------------------------------------------------------

fn policy(t0: &Dt) -> Event {
    Event::new(t0.date_naive(), "rbi", "Policy", 3, Some(NaiveTime::from_hms_opt(15, 0, 0).unwrap()), "manual").unwrap()
}

fn with_manager(rules: ExitManagerRules) -> Simulator {
    Simulator::new(&cfg(), SimulatorOptions { exit_manager: Some(ExitManager::new(Some(rules), &cfg(), None, None)), ..Default::default() }).unwrap()
}

#[test]
fn test_simulator_applies_and_journals_with_guardrails() {
    let (t0, p0) = (t0(), p0());
    let mut sim = with_manager(ExitManagerRules { wall_break: "off".into(), ..Default::default() });
    let id = place(&mut sim, &mk(&LIBRARY["short_strangle"], &p0), &p0, t0, "intraday").unwrap();
    let before = sim.positions[&id].sl_gd;
    let event = policy(&t0);
    let t1 = t0 + Duration::hours(1);
    sim.mark(Some(&priced_at(t1, 24000.0)), Some(t1), std::slice::from_ref(&event)).unwrap();
    let pos = &sim.positions[&id];
    assert!(pos.status == "open" && approx(pos.sl_gd, before * 0.5) && pos.flags["event_tightened"]);
    let logged: Vec<&Value> = sim.journal(Some(&id)).into_iter().filter(|x| x["action"] == "sl").collect();
    assert_eq!(logged.last().unwrap()["detail"]["reason"], "event_ahead: Policy");
    let t2 = t0 + Duration::hours(2);
    sim.mark(Some(&priced_at(t2, 24000.0)), Some(t2), std::slice::from_ref(&event)).unwrap(); // one-off
    assert!(approx(sim.positions[&id].sl_gd, before * 0.5));
    let sls: Vec<f64> = sim.journal(Some(&id)).iter().filter(|x| x["action"] == "sl").map(|x| x["detail"]["new"].as_f64().unwrap()).collect();
    let mut prev = before;
    for s in &sls {
        assert!(*s >= prev); // SL only ever tightens
        prev = *s;
    }
    let t3 = at(12, 2, 14, 50);
    mark_at(&mut sim, t3, 24000.0);
    assert_eq!(sim.positions[&id].exit_reason.as_deref(), Some("exit_time"));
}

#[test]
fn test_hedge_suggestion_is_journaled_as_alert() {
    let (t0, p0) = (t0(), p0());
    let mut sim = with_manager(ExitManagerRules { event_action: "hedge".into(), wall_break: "off".into(), ..Default::default() });
    let id = place(&mut sim, &mk(&LIBRARY["short_strangle"], &p0), &p0, t0, "intraday").unwrap();
    let event = policy(&t0);
    let alerts = |sim: &Simulator| sim.journal(Some(&id)).iter().filter(|x| x["action"] == "alert").count();
    let t1 = t0 + Duration::hours(1);
    sim.mark(Some(&priced_at(t1, 24000.0)), Some(t1), std::slice::from_ref(&event)).unwrap();
    assert!(alerts(&sim) == 1 && sim.positions[&id].flags["hedge_suggested"]);
    let t2 = t0 + Duration::hours(2);
    sim.mark(Some(&priced_at(t2, 24000.0)), Some(t2), std::slice::from_ref(&event)).unwrap();
    assert_eq!(alerts(&sim), 1);
}

#[test]
fn test_bought_trades_use_the_step_20_rules() {
    let (t0, p0) = (t0(), p0());
    let mut sim = Simulator::basic(&cfg());
    let id = place(&mut sim, &upper(&p0), &p0, t0, "intraday").unwrap();
    let pos = &sim.positions[&id];
    let t1 = t0 + Duration::hours(1);
    let mut m = pos.last_mark.clone().unwrap();
    m.spot = 24050.0;
    let managed = ExitManager::new(None, &cfg(), None, None).evaluate(pos, &m, &p0, t1, &[], &Holidays::new());
    assert_eq!(managed, evaluate_buyer_exits(pos, &m, t1, &cfg(), &[], &Holidays::new()));
}

static REGIME_WORLDS: Lazy<Vec<PricedHistory>> = Lazy::new(|| {
    [5, 6, 7, 8]
        .iter()
        .map(|&seed| {
            let o = SyntheticHistoryOptions {
                interval_minutes: 60,
                seed,
                strikes_each_side: 10,
                regime_path: Some(synthetic_regime_path(120, seed, 0.93, "calm")),
                ..Default::default()
            };
            price_history(synthetic_history(day(2025, 1, 6), 120, &cfg(), &o), &cfg())
        })
        .collect()
});

fn rule_set_improves(key: &str) {
    let mut fixed_all: Vec<TradeRecord> = vec![];
    let mut managed_all: Vec<TradeRecord> = vec![];
    let mut better = 0;
    let (mut fixed_last, mut managed_last) = (None, None);
    for world in REGIME_WORLDS.iter() {
        let fixed = backtest(&Plan::new("fixed", &LIBRARY[key]), world, &cfg(), BacktestOptions::default()).unwrap();
        let o = BacktestOptions { exit_manager: Some(ExitManager::new(None, &cfg(), None, None)), ..Default::default() };
        let managed = backtest(&Plan::new("managed", &LIBRARY[key]), world, &cfg(), o).unwrap();
        fixed_all.extend(fixed.trades.iter().cloned());
        managed_all.extend(managed.trades.iter().cloned());
        if managed.risk_adjusted(None)["ratio"].as_f64().unwrap() > fixed.risk_adjusted(None)["ratio"].as_f64().unwrap() {
            better += 1;
        }
        fixed_last = Some(fixed);
        managed_last = Some(managed);
    }
    let fr: Vec<&TradeRecord> = fixed_all.iter().collect();
    let mr: Vec<&TradeRecord> = managed_all.iter().collect();
    let f = fixed_last.unwrap().risk_adjusted(Some(&fr));
    let m = managed_last.unwrap().risk_adjusted(Some(&mr));
    let g = |v: &Value, k: &str| v[k].as_f64().unwrap();
    assert!(g(&m, "trades") >= 0.8 * g(&f, "trades"));
    assert!(g(&m, "ratio") > g(&f, "ratio"));
    assert!(g(&m, "tail") > g(&f, "tail"));
    assert!(g(&m, "max_drawdown") < g(&f, "max_drawdown"));
    assert!(better >= 3, "{key}: better in {better} of 4");
}

#[test]
fn test_rule_set_improves_risk_adjusted_results_short_strangle() {
    rule_set_improves("short_strangle");
}

#[test]
fn test_rule_set_improves_risk_adjusted_results_iron_condor() {
    rule_set_improves("iron_condor");
}

// ---- test_news.py -------------------------------------------------------------------------------------------

#[test]
fn test_news_sl_tightens_pauses_and_restores() {
    let (t0, p0) = (t0(), p0());
    let mut sim = Simulator::basic(&cfg());
    let id = place(&mut sim, &mk(&LIBRARY["short_strangle"], &p0), &p0, t0, "intraday").unwrap();
    let t1 = t0 + Duration::minutes(30);
    mark_at(&mut sim, t1, 24020.0);
    let (sl_before, gd) = (sim.positions[&id].sl_gd, sim.positions[&id].last_mark.as_ref().unwrap().gd);
    let alert = make_item(&(t1 - Duration::minutes(5)), "Shares plunge as oil shock hits, panic selloff", "manual", None, None, None, &cfg()).unwrap();
    let noise = make_item(&(t1 - Duration::minutes(10)), "Traders await data", "manual", None, None, None, &cfg()).unwrap();
    let mut sl = NewsSL::new(vec![alert.clone(), noise], Some(NewsRules::default()), &cfg());
    let raised = sl.on_capture(Some(&mut sim), &priced_at(t1, 24020.0), &t1);
    assert!(raised.len() == 1 && raised[0]["lag_minutes"].as_f64() == Some(5.0));
    let pos = &sim.positions[&id];
    assert!(approx(pos.sl_gd, gd - 0.5 * (gd - sl_before)) && pos.status == "open");
    assert!(sl.paused(&(t1 + Duration::minutes(90))) && !sl.paused(&(t1 + Duration::minutes(121))));
    assert_eq!(sl.alert_today(&t1), Some(alert.headline.clone()));
    let tail: Vec<Value> = sim.journal(None).iter().rev().take(2).rev().map(|a| a["action"].clone()).collect();
    assert_eq!(tail, vec![json!("sl"), json!("news_alert")]);
    sl.add(make_item(&(t1 + Duration::minutes(20)), "Shares plunge as oil shock hits again", "manual", None, None, None, &cfg()).unwrap());
    let t2 = t1 + Duration::minutes(30);
    let tight = sim.positions[&id].sl_gd;
    sl.on_capture(Some(&mut sim), &priced_at(t2, 24020.0), &t2);
    assert_eq!(sim.positions[&id].sl_gd, tight); // tightened once a session
    let t3 = t2 + Duration::hours(3);
    mark_at(&mut sim, t3, 24020.0);
    sl.on_capture(Some(&mut sim), &priced_at(t3, 24020.0), &t3);
    assert!(approx(sim.positions[&id].sl_gd, sl_before)); // window over: back to the SL before the alert
    assert!(sim.journal(None).last().unwrap()["detail"]["widen_rule"].as_str().unwrap().starts_with("news alert window over"));
}

#[test]
fn test_news_sl_can_exit_open_risk_only() {
    let (t0, p0) = (t0(), p0());
    let mut sim = Simulator::basic(&cfg());
    let open_risk = place(&mut sim, &mk(&LIBRARY["short_strangle"], &p0), &p0, t0, "intraday").unwrap();
    let defined = place(&mut sim, &mk(&LIBRARY["iron_condor"], &p0), &p0, t0, "intraday").unwrap();
    let item = make_item(&t0, "Shares plunge as oil shock hits", "manual", None, None, None, &cfg()).unwrap();
    let mut sl = NewsSL::new(vec![item], Some(NewsRules { exit_open_risk: true, ..Default::default() }), &cfg());
    sl.on_capture(Some(&mut sim), &p0, &(t0 + Duration::minutes(1)));
    assert_eq!(sim.positions[&open_risk].exit_reason.as_deref(), Some("news"));
    assert_eq!(sim.positions[&defined].status, "open");
}

fn news_shocks(shocks: &BTreeMap<usize, Shock>) -> Vec<(usize, store::news::Shock)> {
    shocks.iter().map(|(i, s)| (*i, store::news::Shock { size: s.size, category: s.category.clone(), at: s.at })).collect()
}

#[test]
fn test_news_rules_reduce_losses_on_event_days() {
    let (mut base_loss, mut news_loss) = (0.0, 0.0);
    let (mut lower, mut alerts, mut paused) = (0, 0, 0);
    for seed in [5, 6, 7, 8] {
        let shocks = synthetic_shocks(120, seed, 8, 3.0, 0.4, 0.0, NaiveTime::from_hms_opt(12, 30, 0).unwrap());
        let o = SyntheticHistoryOptions { interval_minutes: 30, seed, strikes_each_side: 10, realized_ratio: 0.6, shocks: Some(shocks.clone()), ..Default::default() };
        let raw = synthetic_history(day(2025, 1, 6), 120, &cfg(), &o);
        let stamps: Vec<Dt> = raw.iter().map(|(t, _)| *t).collect();
        let ns = news_shocks(&shocks);
        let items = synthetic_news(&stamps, &ns, &cfg(), seed, (0.0, 40.0), 1.5, 0.03, 0.15).unwrap();
        let hit: Vec<_> = shock_times(&stamps, &ns, &cfg()).keys().copied().collect();
        let world = price_history(raw, &cfg());
        for key in ["short_strangle", "iron_condor"] {
            let plan = Plan { entry_times: vec![hm(10, 0), hm(13, 30)], ..Plan::new(key, &LIBRARY[key]) };
            let base = backtest(&plan, &world, &cfg(), BacktestOptions::default()).unwrap();
            let mut news = NewsSL::new(items.clone(), Some(NewsRules::default()), &cfg());
            let with_news = backtest(&plan, &world, &cfg(), BacktestOptions { news: Some(&mut news), ..Default::default() }).unwrap();
            let (b, n) = (event_day_loss(&base.trades, &hit), event_day_loss(&with_news.trades, &hit));
            let (bl, nl) = (b["loss"].as_f64().unwrap(), n["loss"].as_f64().unwrap());
            base_loss += bl;
            news_loss += nl;
            lower += (nl < bl) as i32;
            alerts += with_news.news_alerts.len();
            paused += with_news.skipped.iter().filter(|s| s.reason.contains("news pause")).count();
        }
    }
    assert!(news_loss < 0.95 * base_loss, "{news_loss} vs {base_loss}");
    assert!(lower >= 6, "lower {lower}");
    assert!(alerts > 0 && paused > 0);
}

// ---- test_overnight.py --------------------------------------------------------------------------------------

#[test]
fn test_harness_records_every_overnight_move() {
    let o = SyntheticHistoryOptions { interval_minutes: 60, seed: 3, ..Default::default() };
    let world = price_history(synthetic_history(day(2026, 1, 5), 12, &cfg(), &o), &cfg());
    let res = backtest(&Plan::new("hold", &LIBRARY["iron_condor"]), &world, &cfg(), BacktestOptions::default()).unwrap();
    let m = res.overnight_metrics(None);
    assert!(m["nights"].as_u64().unwrap() as usize == res.overnight.len() && !res.overnight.is_empty());
    assert!(approx(m["net"].as_f64().unwrap(), m["profit"].as_f64().unwrap() - m["loss"].as_f64().unwrap()));
    assert!(res.overnight.iter().all(|x| x.family == "selling"));
    assert!(res.overnight_decisions.is_empty());
}

// ---- test_carry.py ------------------------------------------------------------------------------------------

#[test]
fn test_carry_rule_beats_buying_at_every_close() {
    let o = SyntheticHistoryOptions { interval_minutes: 60, seed: 6, strikes_each_side: 10, gap_bias: 2.0, ..Default::default() };
    let hist = price_history(synthetic_history(day(2025, 1, 6), 120, &cfg(), &o), &cfg());
    let limits = RiskLimits {
        risk_per_trade_pct: 0.05,
        max_open_risk_pct: 1.0,
        max_premium_per_trade: 30_000.0,
        max_premium_per_day: 60_000.0,
        max_premium_per_week: 300_000.0,
        ..Default::default()
    };
    let base = Plan { entry_times: vec![hm(15, 10)], holding: "btst".into(), ..Plan::new("rule", &BUYING_LIBRARY["long_call"]) };
    let rule_builder = CarryRuleBuilder::new(&cfg(), Some(CarryRules { paths: 300, ..Default::default() }), 30, 20);
    let rule_plan = base.clone().with_builder(CarryPlanBuilder::new(rule_builder, None));
    let every_plan = Plan { name: "every close".into(), ..base }.with_builder(EveryCloseBuilder::new(&cfg(), 30, "btst"));
    let run = |p: &Plan| backtest(p, &hist, &cfg(), BacktestOptions { risk_limits: Some(limits.clone()), ..Default::default() }).unwrap();
    let (rule, every) = (run(&rule_plan), run(&every_plan));
    assert!(rule.metrics(None).base.trades >= 20);
    assert!(rule.metrics(None).base.expectancy > every.metrics(None).base.expectancy);
    for res in [&rule, &every] {
        assert!(res.trades.iter().all(|r| r.gd >= -(r.premium_paid + r.costs) - 1e-6)); // capped at the premium
        let mut per_day: BTreeMap<_, f64> = BTreeMap::new();
        for r in &res.trades {
            *per_day.entry(r.day).or_insert(0.0) += r.premium_paid;
        }
        assert!(per_day.values().cloned().fold(f64::MIN, f64::max) <= limits.max_premium_per_day);
    }
}

// ---- test_edge.py -------------------------------------------------------------------------------------------

#[test]
fn test_trades_flagged_cheap_beat_trades_flagged_rich() {
    let o = SyntheticHistoryOptions {
        interval_minutes: 30,
        seed: 8,
        ratio_by_day: Some(Box::new(|i| if (i / 6) % 2 == 0 { 0.5 } else { 1.8 })),
        ..Default::default()
    };
    let history = price_history(synthetic_history(day(2026, 1, 5), 48, &cfg(), &o), &cfg());
    let tag: TagFn = Arc::new(|priced, b, ctx| {
        let closes = ctx.closes;
        if closes.len() < 4 {
            return json!("unknown");
        }
        let bars: Vec<_> = closes[closes.len() - 4..].iter().map(|c| bar("2026-01-01", *c, *c, *c, *c, None)).collect();
        let sigma = BaselineForecaster::new(3).fit(&bars).forecast(1);
        let c = &b.legs[0];
        json!(edge_check(priced, c.kind, c.strike, c.expiry, 0.25, sigma, &cfg(), &EdgeOpts::default(), None).unwrap().verdict)
    });
    let plan = Plan { tag: Some(tag), ..Plan::new("tagged", &BUYING_LIBRARY["long_straddle"]) };
    let res = backtest(&plan, &history, &cfg(), BacktestOptions::default()).unwrap();
    let groups = res.by("tag");
    let get = |k: &str| groups.iter().find(|(g, _)| g == k).map(|(_, m)| m.clone()).unwrap();
    let (cheap, rich) = (get("cheap"), get("rich"));
    assert!(cheap.base.trades >= 10 && rich.base.trades >= 10);
    assert!(cheap.base.expectancy > rich.base.expectancy);
    assert!(cheap.base.expectancy > 0.0);
}
