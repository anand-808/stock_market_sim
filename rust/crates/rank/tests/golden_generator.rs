//! The trade generator and paper trader against Python (python/golden/gen_rank.py, section "generator"), and the
//! ported tests of tests/test_generator.py.
mod common;

use chrono::{Duration, NaiveDate};
use common::*;
use dcore::clock::Dt;
use decide::evaluator::{EvaluatorSettings, HardRules};
use quant::pricing::{price_chain, PricedChain};
use rank::generator::*;
use serde_json::{json, Value};
use sim::harness::{backtest, price_history, synthetic_history, BacktestOptions, SyntheticHistoryOptions};
use sim::simulator::{Simulator, SimulatorOptions};
use strat::buyer::{RiskBook, RiskLimits};

fn g() -> &'static Value {
    &golden()["generator"]
}

fn open_door() -> EvaluatorSettings {
    EvaluatorSettings { paths: 300, min_ev: -1e9, max_prob_sl: 1.0, require_profit_ge_loss: false, ..Default::default() }
}

fn gday() -> NaiveDate {
    day("2026-11-30")
}

fn gat(d: NaiveDate, hh: u32, mm: u32) -> Dt {
    dcore::clock::combine(d, chrono::NaiveTime::from_hms_opt(hh, mm, 0).unwrap(), &cfg())
}

fn market(name: &str, now: Dt) -> PricedChain {
    price_chain(&frame(name), &cfg(), Some(now), "black-76").unwrap()
}

fn rules(f: impl FnOnce(&mut GeneratorRules)) -> GeneratorRules {
    let mut r = GeneratorRules::default();
    f(&mut r);
    r
}

fn generator(r: GeneratorRules, o: GeneratorOptions) -> TradeGenerator {
    TradeGenerator::new(Some(r), &cfg(), o).unwrap()
}

fn open_opts() -> GeneratorOptions {
    GeneratorOptions { settings: Some(open_door()), ..Default::default() }
}

fn variants_json(v: &[Variant]) -> Value {
    Value::Array(v.iter().map(|(k, s, h, _)| json!([k, s, h])).collect())
}

#[test]
fn rules_check_their_inputs_and_candidates_cover_the_libraries() {
    let errs = &g()["rule_errors"];
    let cases: Vec<(&str, GeneratorRules)> = vec![
        ("sizing", rules(|r| r.sizing = "by feel".into())),
        ("sides", rules(|r| r.sides = vec!["both".into()])),
        ("keys", rules(|r| r.keys = Some(vec!["not_a_strategy".into()]))),
        ("risk", rules(|r| r.risk_fraction = 0.5)),
        ("units", rules(|r| r.max_units = 0)),
        ("regime", rules(|r| r.regime_source = "x".into())),
        ("styles", rules(|r| r.strike_styles = vec!["wide".into()])),
    ];
    for (name, r) in cases {
        let got = r.validated().err();
        check(name, &json!(got), &errs[name]);
    }
    for (name, r) in [("stage", PaperRules { stage: "live".into(), ..Default::default() }),
                      ("max_open", PaperRules { max_open: 0, ..Default::default() }),
                      ("loss", PaperRules { daily_loss_limit: 0.0, ..Default::default() })] {
        check(name, &json!(r.validated().err()), &errs[&format!("paper_{name}")]);
    }
    let v = &g()["variants"];
    check("default", &variants_json(&TradeGenerator::basic(&cfg()).variants().unwrap()), &v["default"]);
    let named = generator(rules(|r| r.keys = Some(vec!["bull_call_spread".into(), "iron_condor".into()])), Default::default());
    check("named", &variants_json(&named.variants().unwrap()), &v["named"]);
    let only = generator(rules(|r| {
        r.sides = vec!["selling".into()];
        r.strike_styles = vec!["atm".into()];
    }), Default::default());
    check("only", &variants_json(&only.variants().unwrap()), &v["only"]);
}

#[test]
fn generations_score_size_rank_and_explain() {
    let now = dt(inputs()["gen_now"].as_str().unwrap());
    let priced = market("gen", now);
    let bars = stored_bars("gen");
    let gens = &g()["generate"];
    let run = |r: GeneratorRules, o: GeneratorOptions, bars: &[quant::util::Bar]| {
        generator(r, o).generate(&priced, bars, Some(now), &[], &[], None, &[], None).unwrap()
    };
    let open = run(rules(|r| r.paths = 300), open_opts(), &bars);
    let d = check("open_door", &open.summary(200), &gens["open_door"]);
    println!("open door max rel {d:e}");
    assert!(!open.proposals.is_empty());
    let scores: Vec<f64> = open.proposals.iter().map(|p| p.score).collect();
    assert!(scores.windows(2).all(|w| w[0] >= w[1]));
    let ff = run(rules(|r| {
        r.sides = vec!["selling".into()];
        r.sizing = "fixed_fraction".into();
        r.capital_fraction = 0.02;
        r.paths = 300;
    }), open_opts(), &bars);
    check("fixed_fraction", &ff.summary(200), &gens["fixed_fraction"]);
    let tight = run(rules(|r| r.paths = 300),
                    GeneratorOptions { hard: Some(HardRules { max_loss_per_trade: 50.0, ..Default::default() }), ..open_opts() }, &bars);
    let mut s = tight.summary(5);
    s.as_object_mut().unwrap().insert("reasons".into(), json!(tight.no_trade_reasons()));
    check("tight", &s, &gens["tight"]);
    assert!(tight.proposals.is_empty() && tight.best().is_none());
    let warm = run(rules(|r| r.paths = 300), open_opts(), &bars[..5]);
    let mut s = warm.summary(8);
    s.as_object_mut().unwrap().insert("reasons".into(), json!(warm.no_trade_reasons()));
    check("warmup", &s, &gens["warmup"]);
    let picky = run(rules(|r| {
        r.paths = 300;
        r.min_score = 5.0;
    }), open_opts(), &bars);
    let mut s = picky.summary(3);
    s.as_object_mut().unwrap().insert("reasons".into(), json!(picky.no_trade_reasons()));
    check("picky", &s, &gens["picky"]);
    assert!(picky.best().is_none() && picky.no_trade_reasons()[0].contains("not above"));
    let dflt = TradeGenerator::basic(&cfg()).generate(&priced, &bars, Some(now), &[], &[], None, &[], None).unwrap();
    check("default_rules", &dflt.summary(200), &gens["default_rules"]);
    let model = run(rules(|r| {
        r.paths = 200;
        r.regime_source = "model".into();
        r.sides = vec!["buying".into()];
    }), open_opts(), &bars);
    check("model_regime", &model.summary(200), &gens["model_regime"]);
}

fn new_sim() -> Simulator {
    Simulator::new(&cfg(), SimulatorOptions { risk: Some(RiskBook::new(None, &cfg(), None)), ..Default::default() }).unwrap()
}

fn trader(stage: &str, max_open: i64, daily_loss_limit: f64) -> (Simulator, PaperTrader) {
    let gen = generator(rules(|r| {
        r.paths = 300;
        r.min_score = -10.0;
    }), open_opts());
    let pr = PaperRules { stage: stage.into(), max_open, daily_loss_limit, ..Default::default() };
    (new_sim(), PaperTrader::new(gen, Some(pr)).unwrap())
}

fn state(sim: &Simulator, t: &PaperTrader) -> Value {
    json!({
        "decisions": t.decisions, "placed": t.placed, "halted": t.halted,
        "journal": sim.journal(None).iter().map(|a| json!({"action": a["action"], "trade_id": a["trade_id"], "detail": a["detail"]})).collect::<Vec<_>>(),
        "open": sim.open_positions().iter().map(|p| p.trade_id.clone()).collect::<Vec<_>>(),
        "closed": sim.closed_positions().iter().map(|p| json!([p.trade_id, p.exit_reason, p.final_gd])).collect::<Vec<_>>(),
    })
}

fn opt(v: Option<Value>) -> Value {
    v.unwrap_or(Value::Null)
}

#[test]
fn stage_a_proposes_and_places_only_what_you_approve() {
    let pt = &g()["paper"];
    let bars = stored_bars("gen");
    let t10 = gat(gday(), 10, 0);
    let pr = market("gen10", t10);
    let (mut sim, mut r) = trader("proposals", 2, 10_000.0);
    let mut steps = vec![opt(r.on_capture(&mut sim, &pr, t10, &bars, &[], &[], None).unwrap())];
    let best = r.propose(&sim, &pr, &bars, t10, &[], &[]).unwrap().best().unwrap().clone();
    check("a_best", &json!([best.key, best.style, best.holding]), &pt["a_best"]);
    steps.push(r.approve(&mut sim, &pr, t10, &bars, &best.key, &best.style, &best.holding, &[], &[], None).unwrap());
    steps.push(r.approve(&mut sim, &pr, t10, &bars, "iron_condor", "no such style", "intraday", &[], &[], None).unwrap());
    steps.push(r.status(&sim, gat(gday(), 10, 1)));
    let got = json!({"steps": steps, "state": state(&sim, &r)});
    let d = check("stage_a", &got, &pt["stage_a"]);
    println!("stage a max rel {d:e}");
    assert_eq!(steps[1]["payoff"], "placed");
    assert_eq!(steps[2]["payoff"], "not_placed");
}

#[test]
fn stage_b_places_at_the_entry_time_once_and_respects_max_open() {
    let pt = &g()["paper"];
    let bars = stored_bars("gen");
    let pr = market("gen930", gat(gday(), 9, 30));
    let (mut sim, mut r) = trader("paper", 1, 10_000.0);
    let mut steps = vec![];
    for (d, hh, mm) in [(gday(), 9, 30), (gday(), 10, 0), (gday(), 10, 15)] {
        steps.push(opt(r.on_capture(&mut sim, &pr, gat(d, hh, mm), &bars, &[], &[], None).unwrap()));
    }
    let nxt = gday() + Duration::days(1);
    steps.push(if sim.open_positions().is_empty() {
        Value::Null
    } else {
        opt(r.on_capture(&mut sim, &pr, gat(nxt, 10, 0), &bars, &[], &[], None).unwrap())
    });
    r.set_stage(&mut sim, "proposals", gat(nxt, 11, 0)).unwrap();
    let got = json!({"steps": steps, "state": state(&sim, &r), "stage": r.rules.stage});
    check("stage_b", &got, &pt["stage_b"]);
    assert_eq!(steps[1]["payoff"], "placed");
    assert_eq!(steps[2], Value::Null);
}

#[test]
fn daily_loss_limit_exits_open_trades_and_stops_new_ones_for_the_day() {
    let pt = &g()["paper"];
    let bars = stored_bars("gen");
    let t10 = gat(gday(), 10, 0);
    let pr = market("gen10", t10);
    let (mut sim, mut r) = trader("proposals", 2, 1.0);
    let best = r.propose(&sim, &pr, &bars, t10, &[], &[]).unwrap().best().unwrap().clone();
    let mut steps = vec![r.approve(&mut sim, &pr, t10, &bars, &best.key, &best.style, &best.holding, &[], &[], None).unwrap()];
    sim.mark(Some(&pr), Some(gat(gday(), 10, 3)), &[]).unwrap();
    steps.push(json!(r.day_gd(&sim, &gat(gday(), 10, 3))));
    steps.push(json!(r.check_loss(&mut sim, &pr, gat(gday(), 10, 3)).unwrap()));
    steps.push(json!(r.blocked(&sim, &gat(gday(), 11, 0))));
    steps.push(r.approve(&mut sim, &pr, gat(gday(), 11, 0), &bars, &best.key, &best.style, &best.holding, &[], &[], None).unwrap());
    steps.push(json!(r.blocked(&sim, &gat(gday() + Duration::days(1), 10, 0))));
    check("loss_limit", &json!({"steps": steps, "state": state(&sim, &r)}), &pt["loss_limit"]);
    assert!(sim.open_positions().is_empty());
    assert!(sim.closed_positions().iter().all(|p| p.exit_reason.as_deref() == Some("daily_loss_limit")));
}

#[test]
fn kill_switch_exits_everything_until_resumed() {
    let pt = &g()["paper"];
    let bars = stored_bars("gen");
    let t10 = gat(gday(), 10, 0);
    let pr = market("gen10", t10);
    let (mut sim, mut r) = trader("paper", 3, 10_000.0);
    let nxt = gday() + Duration::days(1);
    let mut steps = vec![opt(r.on_capture(&mut sim, &pr, t10, &bars, &[], &[], None).unwrap())];
    steps.push(json!(r.shutdown(&mut sim, "feed looks wrong", &pr, gat(gday(), 10, 6)).unwrap()));
    steps.push(opt(r.on_capture(&mut sim, &pr, gat(nxt, 10, 0), &bars, &[], &[], None).unwrap()));
    r.resume(&mut sim, gat(nxt, 10, 30)).unwrap();
    steps.push(json!(r.blocked(&sim, &gat(nxt, 10, 30))));
    check("kill_switch", &json!({"steps": steps, "state": state(&sim, &r)}), &pt["kill_switch"]);
    let payoffs: Vec<&str> = r.decisions.iter().map(|d| d["payoff"].as_str().unwrap()).collect();
    assert_eq!(payoffs, ["placed", "shutdown", "skip", "resume"]);
}

fn rows(v: &[(String, String, String, f64)]) -> Vec<TradeRow> {
    v.iter().map(|(id, d, k, gd)| TradeRow { trade_id: id.clone(), day: d.clone(), key: k.clone(), gd: *gd, reason: None }).collect()
}

#[test]
fn consistency_passes_like_for_like_and_flags_a_different_paper() {
    let replay: Vec<(String, String, String, f64)> = (0..24)
        .map(|i| (format!("R{i}"), format!("2026-01-{:02}", i + 1), "iron_condor".to_string(), if i % 3 != 0 { 500.0 } else { -400.0 }))
        .collect();
    let rep = rows(&replay);
    let worse = rows(&replay.iter().map(|(a, b, c, gd)| (a.clone(), b.clone(), c.clone(), gd - 2500.0)).collect::<Vec<_>>());
    let other = rows(&replay[..12].iter().map(|(a, b, _, gd)| (a.clone(), b.clone(), "short_straddle".to_string(), *gd)).collect::<Vec<_>>());
    let o = ConsistencyRules::default();
    let got = json!({
        "same": consistency(&rep, &rep, 70, &o),
        "short": consistency(&rep, &rep, 30, &o),
        "bad": consistency(&worse, &rep, 70, &o),
        "fewer": consistency(&rep[..8], &rep, 70, &o),
        "empty": consistency(&[], &[], 70, &o),
        "other_keys": consistency(&other, &rep, 65, &o),
    });
    check("consistency", &got, &g()["consistency"]);
    assert_eq!(got["same"]["verdict"], "consistent");
    assert_eq!(got["bad"]["verdict"], "not consistent");
}

#[test]
fn generator_plan_replays_with_the_paper_rules() {
    let h = &inputs()["gen_history"];
    let o = SyntheticHistoryOptions { interval_minutes: 30, seed: 7, strikes_each_side: 10, ..Default::default() };
    let hist = price_history(synthetic_history(day(h["start"].as_str().unwrap()), 4, &cfg(), &o), &cfg());
    let prior = stored_bars("gen_prior");
    let gen = generator(rules(|r| {
        r.paths = 200;
        r.min_score = -10.0;
    }), open_opts());
    let pr = PaperRules { stage: "paper".into(), max_open: 1, daily_loss_limit: 1e9, ..Default::default() };
    let (plan, builder) = generator_plan(gen, Some(pr), &prior, true, "trade generator");
    let res = backtest(&plan, &hist, &cfg(), BacktestOptions {
        costs: None,
        risk_limits: Some(RiskLimits::default()),
        events: &[],
        holidays: Default::default(),
        regimes: None,
        context: None,
        exit_manager: None,
        overnight: None,
        news: None,
        on_capture: None,
    })
    .unwrap();
    let b = builder.lock();
    let t = b.trader.as_ref().unwrap();
    let trades: Vec<Value> = res
        .trades
        .iter()
        .map(|x| json!({"trade_id": x.trade_id, "day": dcore::clock::date_iso(x.day), "gd": x.gd, "reason": x.reason, "plan": x.plan,
                        "family": x.family, "holding": x.holding, "opened_at": dcore::clock::dt_iso(&x.opened_at),
                        "exited_at": x.exited_at.as_ref().map(dcore::clock::dt_iso), "costs": x.costs}))
        .collect();
    let got = json!({
        "trades": trades,
        "refused": res.refused.iter().map(|r| json!({"ts": dcore::clock::dt_iso(&r.ts), "reasons": r.reasons})).collect::<Vec<_>>(),
        "skipped": res.skipped.iter().map(|r| json!({"ts": dcore::clock::dt_iso(&r.ts), "reason": r.reason})).collect::<Vec<_>>(),
        "replay_rows": trades_of_replay(&res, &b).iter().map(TradeRow::to_json).collect::<Vec<_>>(),
        "decisions": t.decisions,
        "stage": t.rules.stage,
    });
    let d = check("plan", &got, &g()["plan"]);
    println!("generator plan max rel {d:e}");
    assert!(!res.trades.is_empty());
    assert!(t.decisions.iter().any(|d| d["payoff"] == "proposed" || d["payoff"] == "placed"));
}
