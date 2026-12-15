//! Step 10: backtester — tests/test_harness.py.
mod common;

use chrono::{Datelike, NaiveDate};
use common::*;
use indexmap::IndexMap;
use once_cell::sync::Lazy;
use quant::util::{bar, Bar};
use quant::volatility::{rule_regime_default, synthetic_daily_bars_default};
use serde_json::Value;
use sim::harness::*;
use strat::buyer::{BuyerExitRules, RiskLimits};
use strat::strategies::{with_strike_style, BUYING_LIBRARY, LIBRARY};

/// IV rich: the market realizes 60 percent of its VIX.
static RICH: Lazy<PricedHistory> = Lazy::new(|| {
    let o = SyntheticHistoryOptions { interval_minutes: 30, seed: 3, realized_ratio: 0.6, ..Default::default() };
    price_history(synthetic_history(day(2026, 1, 5), 40, &cfg(), &o), &cfg())
});

fn simple() -> Plan {
    Plan::new("simple: short strangle", &LIBRARY["short_strangle"])
}

fn bad() -> Plan {
    Plan::new("bad: OTM long strangle daily", &with_strike_style(&BUYING_LIBRARY["long_strangle"], "otm").unwrap())
}

fn bt(plan: &Plan) -> HarnessResult {
    backtest(plan, &RICH, &cfg(), BacktestOptions::default()).unwrap()
}

#[test]
fn test_simple_strategy_believable_and_bad_one_shown_as_bad() {
    let s = bt(&simple()).metrics(None);
    let b = bt(&bad()).metrics(None);
    assert!(s.base.trades >= 15 && b.base.trades >= 30);
    assert!(s.base.expectancy > 0.0 && s.base.win_rate > 0.6);
    assert!(b.base.expectancy < 0.0 && b.base.win_rate < 0.3);
    assert!(b.gd_total < 0.0 && 0.0 < s.gd_total);
    assert!(s.costs > 0.0 && b.costs > 0.0);
}

#[test]
fn test_touch_fills_cost_more_than_mid() {
    let touch = bt(&bad()).metrics(None);
    let mid = bt(&Plan { fill: "mid".into(), ..Plan::new("bad at mid", &bad().template) }).metrics(None);
    assert!(touch.base.expectancy < mid.base.expectancy);
}

#[test]
fn test_splits_keep_the_final_period_untouched() {
    let res = bt(&simple());
    let splits = walk_forward_splits(&res.days, 3, 0.2).unwrap();
    assert_eq!(splits.iter().map(|s| s.0.as_str()).collect::<Vec<_>>(), ["fold1", "fold2", "fold3", "final"]);
    assert!(splits[3].2 == *res.days.last().unwrap() && splits[0].1 == res.days[0]);
    let hidden = res.by_split(&splits, false);
    assert_eq!(hidden["final"], "untouched");
    assert!(hidden["fold1"].is_object());
    let shown = res.by_split(&splits, true);
    let total: i64 = shown.as_object().unwrap().values().map(|m| m["trades"].as_i64().unwrap()).sum();
    assert_eq!(total as usize, res.trades.len());
    assert!(walk_forward_splits(&res.days[..2], 3, 0.2).is_err());
}

#[test]
fn test_walk_forward_choice_and_summary() {
    let plans = vec![simple(), bad()];
    let days: Vec<NaiveDate> = RICH.iter().map(|(ts, _)| ts.date_naive()).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
    let splits = walk_forward_splits(&days, 3, 0.2).unwrap();
    let choices = walk_forward_choice(&plans, &RICH, &splits, "expectancy", &cfg(), &BacktestOptions::default).unwrap();
    assert_eq!(choices.iter().map(|c| c["fold"].as_str().unwrap()).collect::<Vec<_>>(), ["fold2", "fold3"]);
    assert!(choices.iter().all(|c| c["chosen"] == simple().name.as_str()));
    let results: IndexMap<String, HarnessResult> = plans.iter().map(|p| (p.name.clone(), bt(p))).collect();
    let rows = summary_table(&results);
    assert!(rows[0]["expectancy"].as_f64().unwrap() > rows[1]["expectancy"].as_f64().unwrap());
}

#[test]
fn test_results_by_regime() {
    let regimes = rule_regime_default(&bars_from_history(&RICH));
    let res = backtest(&simple(), &RICH, &cfg(), BacktestOptions { regimes: Some(&regimes), ..Default::default() }).unwrap();
    let groups = res.by("regime");
    for (k, _) in &groups {
        assert!(matches!(k, Value::Null) || ["calm", "trending", "stressed"].contains(&k.as_str().unwrap()));
    }
    let total: i64 = groups.iter().map(|(_, m)| m.base.trades).sum();
    assert_eq!(total as usize, res.trades.len());
}

#[test]
fn test_carry_trades_hold_overnight_and_pay_decay() {
    let rules = BuyerExitRules {
        gap_plan: "exit_early".into(),
        gap_exit_minutes: 20,
        decay_vs_profit_fraction: 1e9,
        time_stop_sessions: 10,
        ..Default::default()
    };
    let plan = Plan {
        entry_times: vec![hm(15, 10)],
        holding: "btst".into(),
        buyer_rules: Some(rules),
        ..Plan::new("BTST long call", &BUYING_LIBRARY["long_call"])
    };
    let res = bt(&plan);
    let overnight: Vec<&TradeRecord> =
        res.trades.iter().filter(|r| r.exited_at.is_some_and(|e| e.date_naive() > r.opened_at.date_naive())).collect();
    assert!(overnight.len() >= 20);
    assert!(overnight.iter().all(|r| r.decay_paid > 0.0));
    let weekend: Vec<&&TradeRecord> = overnight.iter().filter(|r| r.opened_at.weekday().num_days_from_monday() == 4).collect();
    let weekday: Vec<&&TradeRecord> = overnight.iter().filter(|r| r.opened_at.weekday().num_days_from_monday() < 3).collect();
    assert!(!weekend.is_empty() && !weekday.is_empty());
    assert!(weekend.iter().map(|r| r.decay_paid).fold(f64::INFINITY, f64::min) > 0.0);
    assert!(overnight.iter().any(|r| r.reason.as_deref() == Some("gap_plan")));
}

#[test]
fn test_rule_set_comparison_and_limits() {
    let fixed = bt(&Plan { buyer_rules: Some(fixed_buyer_rules(0.35, 1.0)), ..Plan::new("fixed", &BUYING_LIBRARY["long_call"]) });
    let rules = bt(&Plan::new("rules", &BUYING_LIBRARY["long_call"]));
    assert!(rules.reasons().contains_key("time_stop") && !fixed.reasons().contains_key("time_stop"));
    assert_eq!(fixed.metrics(None).base.trades, 40);
    assert_eq!(rules.metrics(None).base.trades, 40);
    let limits = RiskLimits { daily_loss_limit: 1.0, weekly_loss_limit: 3000.0, cooloff_minutes: 0, ..Default::default() };
    let tight = backtest(
        &Plan::new("limited", &BUYING_LIBRARY["long_call"]),
        &RICH,
        &cfg(),
        BacktestOptions { risk_limits: Some(limits), ..Default::default() },
    )
    .unwrap();
    assert!(!tight.refused.is_empty() && tight.trades.len() < 40);
}

fn bars3() -> Vec<Bar> {
    vec![
        bar("2026-01-05", 24000.0, 24180.0, 23910.0, 24150.0, Some(14.0)),
        bar("2026-01-06", 24140.0, 24160.0, 23880.0, 23900.0, None),
        bar("2026-01-07", 23920.0, 24010.0, 23850.0, 23990.0, Some(12.5)),
    ]
}

#[test]
fn test_bar_history_follows_each_daily_bar() {
    let o = |seed| BarHistoryOptions { interval_minutes: 15, seed, vix: 13.0, ..Default::default() };
    let history = bar_history(&bars3(), &cfg(), &o(5)).unwrap();
    for b in bars3() {
        let levels: Vec<f64> = history.iter().filter(|(ts, _)| dcore::clock::date_iso(ts.date_naive()) == b.day).map(|(_, f)| f.spot).collect();
        assert!(levels.len() > 10);
        assert!(approx(levels[0], b.open) && approx(levels[levels.len() - 1], b.close));
        let hi = levels.iter().copied().fold(f64::MIN, f64::max);
        let lo = levels.iter().copied().fold(f64::MAX, f64::min);
        assert!(approx(hi, b.high) && approx(lo, b.low));
        let ilo = levels.iter().position(|x| *x == lo).unwrap();
        let ihi = levels.iter().position(|x| *x == hi).unwrap();
        assert_eq!(ilo < ihi, b.close >= b.open);
    }
    let mut closes = std::collections::HashMap::new();
    for (ts, f) in &history {
        closes.insert(dcore::clock::date_iso(ts.date_naive()), f.vix);
    }
    assert!(approx(closes["2026-01-05"], 14.0));
    assert!(approx(closes["2026-01-06"], 14.0));
    assert!(approx(closes["2026-01-07"], 12.5));
    let again = bar_history(&bars3(), &cfg(), &o(5)).unwrap();
    let other = bar_history(&bars3(), &cfg(), &o(6)).unwrap();
    let spots = |h: &FrameHistory| h.iter().map(|(_, f)| f.spot).collect::<Vec<_>>();
    assert_eq!(spots(&again), spots(&history));
    assert_ne!(spots(&other), spots(&history));
    let broken = vec![bar("2026-01-05", f64::NAN, 1.0, 1.0, 1.0, None)];
    assert!(bar_history(&broken, &cfg(), &BarHistoryOptions::default()).is_err());
}

#[test]
fn test_exit_rule_comparison_reports_each_case_and_a_verdict() {
    let bars = synthetic_daily_bars_default(day(2026, 1, 5), 12, 4);
    let worlds: Vec<(String, PricedHistory)> = [1, 2]
        .iter()
        .map(|&k| {
            let o = BarHistoryOptions { interval_minutes: 30, seed: k, ..Default::default() };
            (format!("path {k}"), price_history(bar_history(&bars, &cfg(), &o).unwrap(), &cfg()))
        })
        .collect();
    let intraday = vec![("intraday".to_string(), hm(10, 0))];
    let strategies = ["long_call", "long_put"];
    let report = compare_exit_rules(&worlds, &cfg(), None, None, &strategies, &intraday, 3, false, 2.0 / 3.0).unwrap();
    let h = &report["holding_types"]["intraday"];
    assert_eq!(report["worlds"], serde_json::json!(["path 1", "path 2"]));
    assert_eq!(h["cases"].as_array().unwrap().len(), 4);
    assert_eq!(h["scored"], 4);
    assert_eq!(h["summary"]["rules"]["trades"], 48);
    assert_eq!(h["summary"]["baseline"]["trades"], 48);
    assert!(h["summary"]["baseline"]["reasons"].get("time_stop").is_none());
    assert!(h["cases"].as_array().unwrap().iter().all(|r| r["rules_folds"]["final"] == "untouched"));
    assert_eq!(h["beats"].as_bool().unwrap(), h["why_not"].as_array().unwrap().is_empty());
    let shown = compare_exit_rules(&worlds[..1], &cfg(), None, None, &strategies, &intraday, 3, true, 2.0 / 3.0).unwrap();
    assert!(shown["holding_types"]["intraday"]["cases"][0]["rules_folds"]["final"].is_object());
    let same = compare_exit_rules(&worlds[..1], &cfg(), Some(fixed_buyer_rules(0.35, 1.0)), None, &strategies, &intraday, 3, false, 2.0 / 3.0).unwrap();
    let s = &same["holding_types"]["intraday"];
    assert_eq!(s["wins"], 0);
    assert_eq!(s["beats"], false);
    assert!(s["why_not"].as_array().unwrap().iter().any(|w| w == "mean expectancy is not higher"));
}

fn case(rules_exp: f64, ref_exp: f64, rules_dd: f64, ref_dd: f64) -> ExitCase {
    let side = |e: f64, dd: f64| ExitSide { trades: 10, expectancy: e, gd_total: 10.0 * e, win_rate: 0.5, max_drawdown: dd };
    ExitCase {
        world: "w".into(),
        strategy: "s".into(),
        rules: side(rules_exp, rules_dd),
        rules_folds: serde_json::json!({}),
        baseline: side(ref_exp, ref_dd),
        baseline_folds: serde_json::json!({}),
    }
}

#[test]
fn test_exit_verdict_needs_higher_mean_enough_wins_and_no_worse_drawdown() {
    let none: IndexMap<&str, IndexMap<String, i64>> = [("rules", IndexMap::new()), ("baseline", IndexMap::new())].into_iter().collect();
    let w = 2.0 / 3.0;
    let good = exit_verdict(&[case(50.0, 10.0, 100.0, 100.0), case(40.0, 20.0, 100.0, 100.0), case(5.0, 10.0, 100.0, 100.0)], &none, w);
    assert_eq!(good["beats"], true);
    assert_eq!(good["wins"], 2);
    assert_eq!(good["why_not"], serde_json::json!([]));
    let lucky = exit_verdict(&[case(500.0, 10.0, 100.0, 100.0), case(1.0, 20.0, 100.0, 100.0), case(5.0, 10.0, 100.0, 100.0)], &none, w);
    assert_eq!(lucky["beats"], false);
    assert_eq!(lucky["why_not"], serde_json::json!(["wins 1 of 3 cases, below 67%"]));
    let deeper = exit_verdict(&[case(50.0, 10.0, 300.0, 100.0), case(40.0, 20.0, 300.0, 100.0)], &none, w);
    assert_eq!(deeper["beats"], false);
    assert_eq!(deeper["why_not"], serde_json::json!(["mean drawdown is worse"]));
    let empty = exit_verdict(&[], &none, w);
    assert_eq!(empty["beats"], false);
    assert_eq!(empty["why_not"], serde_json::json!(["no trades on one side"]));
}
