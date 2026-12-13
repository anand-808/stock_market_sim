//! Ports of the remaining Python tests that touch this crate: test_trained.py (chain_history, staged tree
//! weights, the trained premium model), the harness/sqlite parts of test_generator.py and the harness backtest of
//! test_evaluator.py (`test_verdicts_line_up_with_how_trades_ended`). training.chain_history is also compared
//! with the frames Python built from the same F&O file (golden "chain_history").
mod common;

use std::collections::BTreeSet;
use std::sync::Arc;

use chrono::{Duration, NaiveDate, NaiveTime};
use common::*;
use dcore::clock::{combine, dt_iso, Dt};
use dcore::model::{ChainFrame, Kind};
use dcore::pyrand::NpRng;
use decide::evaluator::{evaluate_entry, review_verdicts, EvalInputs, EvaluatorSettings};
use feeds::feeds::{CollectorFeed, SyntheticFeed, SyntheticOptions};
use quant::pricing::price_chain;
use quant::regime::{regimes_for_entry, regimes_without_look_ahead};
use quant::util::Bar;
use quant::volatility::synthetic_daily_bars;
use rank::generator::*;
use rank::premium_model::{trained_premium_model, usable_for_desk, Matrix, PremiumModel, StagedTrees, TreeParams};
use rank::training::chain_history_text;
use serde_json::{json, Value};
use sim::harness::{
    backtest, bars_from_history, price_history, store_history, synthetic_history, synthetic_regime_path, BacktestOptions, Plan,
    SyntheticHistoryOptions, TagFn,
};
use sim::simulator::{Simulator, SimulatorOptions};
use store::telemetry::TelemetryStore;
use strat::buyer::RiskBook;
use strat::strategies::{BUYING_LIBRARY, LIBRARY};

fn num(x: f64) -> Value {
    if x.is_finite() {
        json!(x)
    } else {
        Value::Null
    }
}

/// gen_rank.py's compact_frame.
fn compact(f: &ChainFrame) -> Value {
    let expiries: Vec<NaiveDate> = f.rows.iter().map(|r| r.expiry).collect::<BTreeSet<_>>().into_iter().collect();
    let rows: Vec<Value> = f
        .rows
        .iter()
        .map(|r| {
            json!([expiries.iter().position(|e| *e == r.expiry).unwrap(), r.strike, r.kind.value(), num(r.ltp), num(r.bid),
                   num(r.ask), num(r.bid_qty), num(r.ask_qty), num(r.volume), num(r.oi), num(r.iv)])
        })
        .collect();
    json!({"ts": dt_iso(&f.ts), "spot": num(f.spot), "futures": num(f.futures), "vix": num(f.vix), "source": f.source,
           "expiries": expiries.iter().map(|e| e.to_string()).collect::<Vec<_>>(), "rows": rows})
}

fn all_history() -> Vec<Bar> {
    real_bars("9999-12-31")
}

#[test]
fn chain_history_matches_python() {
    let text = inputs()["fo_csv"].as_str().unwrap();
    let from = inputs()["fo_bars_from"].as_u64().unwrap() as usize;
    let all = all_history();
    let bars = &all[from..];
    let hist = |b: &[Bar], expiries: usize, min_contracts: f64| -> Value {
        let h = chain_history_text(text, b, expiries, min_contracts, &cfg()).unwrap();
        Value::Array(h.iter().map(|(ts, f)| json!([dt_iso(ts), compact(f)])).collect())
    };
    check("chain_history.default", &hist(bars, 4, 1.0), &golden()["chain_history"]["default"]);
    check("chain_history.narrow", &hist(&bars[1..4], 1, 6.0), &golden()["chain_history"]["narrow"]);
    // test_chain_history_from_bhavcopy
    let h = chain_history_text(text, &bars[2..], 4, 1.0, &cfg()).unwrap();
    let days: Vec<String> = h.iter().map(|(ts, _)| ts.date_naive().to_string()).collect();
    assert_eq!(days, bars[2..].iter().map(|b| b.day.clone()).collect::<Vec<_>>());
    let (_, frame) = h.last().unwrap();
    let last = bars.last().unwrap();
    assert_eq!(frame.spot, last.close);
    assert_eq!(frame.futures, last.close + 30.0);
    assert_eq!(Some(frame.vix), last.vix_close);
    assert_eq!(frame.source, "nse_bhavcopy");
    assert_eq!(frame.rows.len(), 3 * 6 * 2); // untraded strikes left out (3 expiries here)
    let kinds: BTreeSet<&str> = frame.rows.iter().map(|r| r.kind.value()).collect();
    assert_eq!(kinds, [Kind::Upper.value(), Kind::Lower.value()].into_iter().collect());
}

#[test]
fn staged_trees_weights() {
    let mut rng = NpRng::new(1);
    let z = rng.standard_normal_vec(1600);
    let x: Vec<Vec<f64>> = z.chunks(2).map(|c| c.to_vec()).collect();
    let noise = rng.standard_normal_vec(800);
    let y: Vec<f64> = x.iter().zip(&noise).map(|(r, e)| if r[0] > 0.0 { 1.0 } else { 0.0 } + 0.1 * e).collect();
    let xm = Matrix::from_rows(&x, 2);
    let p = TreeParams { n_trees: 40, early_stop: 0, seed: 2, clip: 0.0, ..Default::default() };
    let plain = StagedTrees::new(p.clone()).fit(&xm, &y, None).unwrap();
    let ones = StagedTrees::new(p.clone()).fit(&xm, &y, Some(&vec![1.0; 800])).unwrap();
    for (a, b) in plain.predict(&xm).iter().zip(ones.predict(&xm)) {
        assert!((a - b).abs() <= 1e-8 + 1e-5 * b.abs());
    }
    // rows on the right count 9 times more: the base moves to their side
    let w: Vec<f64> = x.iter().map(|r| if r[0] > 0.0 { 9.0 } else { 1.0 }).collect();
    let weighted =
        StagedTrees::new(TreeParams { n_trees: 1, learning_rate: 1e-9, ..p }).fit(&xm, &y, Some(&w)).unwrap();
    assert!(weighted.base > plain.base + 0.3);
}

#[test]
fn premium_model_weighting_round_trip() {
    let m = PremiumModel::new(1, Some(StagedTrees::default())).with_weighting("vega2").unwrap();
    let mut d = m.to_dict();
    d["trees"] = StagedTrees::default().to_dict();
    assert_eq!(PremiumModel::from_dict(&d).unwrap().weighting, "vega2");
}

#[test]
fn premium_model_trained_only_for_real_and_validated() {
    let all = all_history();
    let real = &all[all.len() - 60..];
    let synthetic: Vec<Bar> = real.iter().map(|b| Bar { source: "synthetic".into(), ..b.clone() }).collect();
    assert!(trained_premium_model(&synthetic).is_none());
    let got = trained_premium_model(real);
    match dcore::trained::load_model_json("premium") {
        Some(raw) if usable_for_desk(&raw["validation"]) => {
            assert_eq!(got.unwrap().to_dict()["features"], raw["features"]);
        }
        _ => assert!(got.is_none()),
    }
    // test_premium_model_needs_better_premiums_too
    assert!(usable_for_desk(&json!({"beats_baseline": true, "premium": {"improvement_pct": 3.0}})));
    assert!(!usable_for_desk(&json!({"beats_baseline": true, "premium": {"improvement_pct": -26.0}})));
    assert!(!usable_for_desk(&json!({"beats_baseline": false, "premium": {"improvement_pct": 3.0}})));
}

// ---- test_generator.py: sqlite journal, harness hook, unattended paper ------------------------------------------

fn open_door() -> EvaluatorSettings {
    EvaluatorSettings { paths: 300, min_ev: -1e9, max_prob_sl: 1.0, require_profit_ge_loss: false, ..Default::default() }
}

fn temp_db(name: &str) -> String {
    let dir = std::env::temp_dir().join(format!("rank_ports_{}_{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("t.db").to_string_lossy().into_owned()
}

fn at(d: NaiveDate, hh: u32, mm: u32) -> Dt {
    combine(d, NaiveTime::from_hms_opt(hh, mm, 0).unwrap(), &cfg())
}

#[test]
fn every_decision_reaches_the_sqlite() {
    let store = Arc::new(TelemetryStore::open(Some(&temp_db("journal")), &cfg()).unwrap());
    let mut sim = Simulator::new(
        &cfg(),
        SimulatorOptions { store: Some(store.clone()), risk: Some(RiskBook::new(None, &cfg(), None)), ..Default::default() },
    )
    .unwrap();
    let gen = TradeGenerator::new(Some(GeneratorRules { paths: 300, min_score: -10.0, ..Default::default() }), &cfg(),
                                  GeneratorOptions { settings: Some(open_door()), ..Default::default() })
    .unwrap();
    let mut r = PaperTrader::new(gen, Some(PaperRules { stage: "paper".into(), max_open: 3, ..Default::default() })).unwrap();
    let d = day("2026-11-30");
    let now = at(d, 10, 0);
    let priced = price_chain(&frame("gen10"), &cfg(), Some(now), "black-76").unwrap();
    let bars = stored_bars("gen");
    let made = r.on_capture(&mut sim, &priced, now, &bars, &[], &[], None).unwrap().unwrap();
    r.shutdown(&mut sim, "end of test", &priced, at(d, 10, 9)).unwrap();
    let actions: Vec<Value> =
        store.sim_actions(None).unwrap().into_iter().filter(|a| a["action"] == JOURNAL_ACTION).collect();
    let payoffs: Vec<&Value> = actions.iter().map(|a| &a["detail"]["payoff"]).collect();
    assert_eq!(payoffs, [&json!("placed"), &json!("shutdown")]);
    assert_eq!(actions[0]["trade_id"], made["trade_id"]);
    assert!(dcore::pyjson::truthy(&actions[0]["detail"]["top"]));
    let mut open = vec![];
    // the trade was closed by the kill switch: Python's paper_trades lists it with reason kill_switch
    let trades = paper_trades(&store, None, None, Some(&mut open)).unwrap();
    assert_eq!(trades.iter().map(|t| json!(t.trade_id)).collect::<Vec<_>>(), vec![made["trade_id"].clone()]);
    assert_eq!(trades[0].reason.as_deref(), Some("kill_switch"));
}

#[test]
fn replay_harness_calls_the_capture_hook_after_every_mark() {
    let o = SyntheticHistoryOptions { interval_minutes: 60, seed: 3, strikes_each_side: 8, ..Default::default() };
    let hist = price_history(synthetic_history(day("2026-01-05"), 2, &cfg(), &o), &cfg());
    let mut seen: Vec<Dt> = vec![];
    let mut hook = |_: &mut Simulator, _: &quant::pricing::PricedChain, ts: Dt| seen.push(ts);
    backtest(&Plan::new("hook", &LIBRARY["iron_condor"]), &hist, &cfg(), BacktestOptions { on_capture: Some(&mut hook), ..Default::default() })
        .unwrap();
    assert_eq!(seen, hist.iter().map(|(ts, _)| *ts).collect::<Vec<_>>());
}

#[test]
fn unattended_paper_on_stored_snapshots_matches_the_replay() {
    let cfg = dcore::config::Settings { capture_interval_minutes: 15, ..cfg() };
    let start = day("2026-01-05");
    let store = Arc::new(TelemetryStore::open(Some(&temp_db("paper")), &cfg).unwrap());
    let feed = SyntheticFeed::new(SyntheticOptions { seed: 7, move_spot: true, expiry_base: Some(start), cfg: cfg.clone(), ..Default::default() });
    let raw = synthetic_daily_bars(start - Duration::days(440), 300, 7, 24000.0, feed.vix / 100.0 / 1.1, None, 1.1, 0.2);
    let scale = feed.spot / raw.last().unwrap().close;
    for b in &raw {
        let d = day(&b.day);
        if d < start {
            store.save_daily_bar(d, b.open * scale, b.high * scale, b.low * scale, b.close * scale, feed.vix, "synthetic").unwrap();
        }
    }
    let gen = || TradeGenerator::new(Some(GeneratorRules { paths: 200, ..Default::default() }), &cfg, GeneratorOptions::default()).unwrap();
    let mut collector = PaperCollector::new(CollectorFeed(feed), store.clone(), &cfg, Some(gen()), None, None, None).unwrap();
    let end = start + Duration::days(7);
    let mut now = combine(start, NaiveTime::from_hms_opt(9, 0, 0).unwrap(), &cfg);
    while now.date_naive() <= end {
        collector.step(Some(now)).unwrap();
        now += Duration::minutes(5);
    }
    assert!(!collector.trader.placed.is_empty());
    let midnight = |d: NaiveDate| combine(d, NaiveTime::from_hms_opt(0, 0, 0).unwrap(), &cfg);
    let hist = price_history(store_history(&store, &midnight(start), &midnight(end + Duration::days(1)), None).unwrap(), &cfg);
    let prior: Vec<Bar> = store
        .daily_bars(None, Some(start - Duration::days(1)))
        .unwrap()
        .iter()
        .map(|b| Bar {
            day: b.day.clone(),
            open: b.open.unwrap_or(f64::NAN),
            high: b.high.unwrap_or(f64::NAN),
            low: b.low.unwrap_or(f64::NAN),
            close: b.close.unwrap_or(f64::NAN),
            vix_close: b.vix_close,
            source: b.source.clone().unwrap_or_default(),
        })
        .collect();
    let report = paper_report(
        &store,
        &hist,
        gen(),
        &cfg,
        PaperReportOptions {
            rules: Some(PaperRules { stage: "paper".into(), ..Default::default() }),
            prior_bars: &prior,
            start: Some(start),
            end: Some(end),
            min_sessions: Some(5),
            ..Default::default()
        },
    )
    .unwrap();
    println!("paper placed {} report paper {} replay {} verdict {}", collector.trader.placed.len(), report["paper"], report["replay"], report["verdict"]);
    assert!(report["paper"]["trades"].as_u64().unwrap() > 0, "{report}");
    assert_eq!(report["consistent"], json!(true), "{}", report["checks"]);
}

// ---- test_evaluator.py: verdicts against how backtest trades ended ----------------------------------------------

fn verdicts_line_up(template: &strat::strategies::StrategyTemplate, selling: bool) {
    let o = SyntheticHistoryOptions {
        interval_minutes: 60,
        seed: 3,
        strikes_each_side: 10,
        regime_path: Some(synthetic_regime_path(200, 3, 0.93, "calm")),
        ..Default::default()
    };
    let raw = synthetic_history(day("2025-01-06"), 200, &cfg(), &o);
    let hist = price_history(raw, &cfg());
    let bars = bars_from_history(&hist);
    let regime_at = Arc::new(regimes_for_entry(&regimes_without_look_ahead(&bars, 60, 40, 0).unwrap(), &bars));
    let settings = EvaluatorSettings { paths: 500, return_window: 10, require_profit_ge_loss: false, ..Default::default() };
    let tag: TagFn = Arc::new(move |priced, b, ctx| {
        let Some(regime) = regime_at.get(&ctx.day.to_string()) else { return Value::Null };
        if ctx.bars.len() < 12 {
            return Value::Null;
        }
        let o = EvalInputs { now: Some(ctx.ts), holding: Some("intraday"), settings: Some(&settings), regime: Some(regime), ..Default::default() };
        let v = evaluate_entry(b, priced, ctx.bars, &cfg(), &o).unwrap();
        json!(if v.take { "take" } else { "skip" })
    });
    let plan = Plan { tag: Some(tag), ..Plan::new("tagged", template) };
    let res = backtest(&plan, &hist, &cfg(), BacktestOptions::default()).unwrap();
    let pairs: Vec<(bool, f64)> =
        res.trades.iter().filter(|r| r.tag.is_string()).map(|r| (r.tag == json!("take"), r.gd)).collect();
    let rv = review_verdicts(&pairs);
    println!("verdicts {}: {rv}", template.key);
    let f = |a: &str, b: &str| rv[a][b].as_f64().unwrap();
    assert!(f("take", "trades") >= 10.0 && f("skip", "trades") >= 10.0, "{rv}");
    assert!(f("take", "expectancy") > f("skip", "expectancy"), "{rv}");
    if selling {
        assert!(rv["agreement"].as_f64().unwrap() > 0.5 && f("take", "win_rate") > f("skip", "win_rate"), "{rv}");
    }
}

#[test]
fn verdicts_line_up_with_how_trades_ended_short_strangle() {
    verdicts_line_up(&LIBRARY["short_strangle"], true);
}

#[test]
fn verdicts_line_up_with_how_trades_ended_long_straddle() {
    verdicts_line_up(&BUYING_LIBRARY["long_straddle"], false);
}

// ---- test_suggest.py: profiles, fits and the best three ---------------------------------------------------------

use decide::picker::Situation;
use rank::suggest::{fit, holding_view, profile, suggest, Fit, Profile, SuggestOptions, LATE_MINUTES};
use strat::strategies::{build, payoff_at_expiry, FULL_LIBRARY};

fn sit(f: impl FnOnce(&mut Situation)) -> Situation {
    let mut s = Situation {
        day: "2026-11-30".into(),
        spot: 24000.0,
        regime: "calm".into(),
        regime_probability: 0.9,
        regime_source: "given",
        trend: 0,
        trend_z: 0.2,
        strong_trend: false,
        iv: 0.14,
        forecast: 0.11,
        iv_gap: 0.03,
        iv_verdict: "rich".into(),
        call_wall: 24300.0,
        put_wall: 23700.0,
        inside_range: true,
        event: None,
        sharp_fall: false,
        iv_spiked: false,
        notes: vec![],
        headline: None,
    };
    f(&mut s);
    s
}

fn conftest_priced() -> quant::pricing::PricedChain {
    price_chain(&frame("A"), &cfg(), Some(dt(inputs()["now"].as_str().unwrap())), "black-76").unwrap()
}

fn profiles() -> Vec<(String, String, Profile)> {
    let priced = conftest_priced();
    FULL_LIBRARY
        .iter()
        .map(|(k, t)| {
            let b = build(t, &priced, priced.nearest_expiry(), 1, None, "mid", &cfg()).unwrap();
            let (mv, days) = holding_view(&t.family, 2, 0.12);
            (k.clone(), t.family.clone(), profile(&b, &priced, mv, days).unwrap())
        })
        .collect()
}

fn fits(p: &[(String, String, Profile)], s: &Situation, sessions_left: i64, minutes_left: f64) -> std::collections::HashMap<String, Fit> {
    p.iter().map(|(k, fam, pr)| (k.clone(), fit(pr, s, fam, sessions_left, minutes_left))).collect()
}

#[test]
fn suggest_profiles_and_fits_point_the_right_way() {
    let ps = profiles();
    let p = |k: &str| ps.iter().find(|x| x.0 == k).unwrap().2.clone();
    assert!(p("long_call").direction() > 0.5 && p("long_put").direction() < -0.5);
    assert!(p("bull_put_spread").direction() > 0.3 && p("bear_call_spread").direction() < -0.3);
    assert!(p("short_straddle").volatility() < -0.5 && p("long_straddle").volatility() > 0.5);
    assert!(p("iron_condor").direction().abs() < 0.3 && p("iron_condor").defined_risk);
    assert!(!p("short_strangle").defined_risk && p("short_strangle").theta > 0.0 && 0.0 > p("long_strangle").theta);
    let sc = |m: &std::collections::HashMap<String, Fit>, k: &str| m[k].score;
    // trend
    let up = fits(&ps, &sit(|s| { s.regime = "trending".into(); s.trend = 1; s.trend_z = 1.8; }), 2, 300.0);
    let down = fits(&ps, &sit(|s| { s.regime = "trending".into(); s.trend = -1; s.trend_z = -1.8; }), 2, 300.0);
    assert!(sc(&up, "bull_put_spread") > sc(&up, "bear_call_spread"));
    assert!(sc(&up, "bull_put_spread") > sc(&up, "iron_condor"));
    assert!(sc(&down, "bear_call_spread") > sc(&down, "bull_put_spread"));
    assert!(sc(&down, "bear_put_spread") > sc(&down, "bull_call_spread"));
    assert!(up["bull_put_spread"].reasons.iter().any(|(_, t)| t.contains("trend up")));
    // rich and cheap IV
    let rich = fits(&ps, &sit(|_| {}), 2, 300.0);
    let cheap = fits(&ps, &sit(|s| { s.iv = 0.10; s.forecast = 0.13; s.iv_gap = -0.03; s.iv_verdict = "cheap".into(); }), 2, 300.0);
    assert!(sc(&rich, "iron_condor") > sc(&rich, "long_iron_condor"));
    assert!(sc(&rich, "short_straddle") > sc(&rich, "long_straddle"));
    assert!(sc(&cheap, "long_straddle") > sc(&rich, "long_straddle"));
    assert!(sc(&cheap, "short_straddle") < sc(&rich, "short_straddle"));
    // events and stress
    let calm = &rich;
    let event = fits(&ps, &sit(|s| s.event = Some("RBI policy".into())), 2, 300.0);
    let stressed = fits(&ps, &sit(|s| s.regime = "stressed".into()), 2, 300.0);
    assert!(sc(&event, "short_strangle") < sc(calm, "short_strangle") - 0.25);
    assert!((sc(&event, "iron_condor") - sc(calm, "iron_condor")).abs() < 0.05);
    assert!(sc(&stressed, "short_strangle") < sc(calm, "short_strangle"));
    assert!(event["short_strangle"].reasons.iter().any(|(_, t)| t.contains("RBI policy")));
    // the clock and the expiry
    let s = sit(|s| { s.regime = "trending".into(); s.trend = 1; s.trend_z = 1.8; });
    let morning = fits(&ps, &s, 2, 300.0);
    let late = fits(&ps, &s, 2, LATE_MINUTES - 15.0);
    assert!(sc(&late, "long_call") < sc(&morning, "long_call") - 0.25);
    assert_eq!(sc(&late, "bull_put_spread"), sc(&morning, "bull_put_spread"));
    let (near, later) = (fits(&ps, &sit(|_| {}), 1, 300.0), fits(&ps, &sit(|_| {}), 2, 300.0));
    assert!(sc(&near, "short_straddle") < sc(&later, "short_straddle"));
    assert!(sc(&near, "long_straddle") < sc(&later, "long_straddle"));
    assert_eq!(sc(&near, "iron_condor"), sc(&later, "iron_condor"));
}

#[test]
fn suggest_gives_three_ranked_and_a_major_headline_says_stand_aside() {
    let priced = conftest_priced();
    let bars = synthetic_daily_bars(day("2025-01-01"), 160, 5, 24000.0, 0.15, None, 1.1, 0.2);
    let r = suggest(&priced, &bars, &cfg(), &SuggestOptions::default()).unwrap();
    assert_eq!(r["considered"].as_u64().unwrap() as usize, FULL_LIBRARY.len());
    assert!(r["evaluated"].as_u64().unwrap() >= 3);
    let top = r["top"].as_array().unwrap();
    assert_eq!(top.len(), 3);
    assert!(top.iter().all(|x| FULL_LIBRARY.contains_key(x["key"].as_str().unwrap())));
    assert!(top.iter().all(|x| dcore::pyjson::truthy(&x["reasons"]) && !x["numbers"]["prob_profit"].is_null()));
    let unblocked: Vec<f64> = top.iter().filter(|x| !dcore::pyjson::truthy(&x["blocked"])).map(|x| x["score"].as_f64().unwrap()).collect();
    let mut sorted = unblocked.clone();
    sorted.sort_by(|a, b| b.partial_cmp(a).unwrap());
    assert_eq!(unblocked, sorted);
    assert!(r["no_trade"]["best"].is_boolean() && dcore::pyjson::truthy(&r["next"]));
    let spot = priced.frame.spot;
    let grid: Vec<f64> = (0..31).map(|i| spot * (0.85 + 0.01 * i as f64)).collect();
    let ends: BTreeSet<Vec<i64>> = top
        .iter()
        .map(|x| {
            let b = build(&FULL_LIBRARY[x["key"].as_str().unwrap()], &priced, priced.nearest_expiry(), 1, None, "mid", &cfg()).unwrap();
            payoff_at_expiry(&b, &grid).iter().map(|v| dcore::num::py_round0(*v) as i64).collect()
        })
        .collect();
    assert_eq!(ends.len(), 3);
    assert!(r["shown_once"].as_u64().unwrap() >= 1);
    // a major headline
    let now = dt(inputs()["now"].as_str().unwrap());
    let item = store::news::NewsItem {
        ts: now,
        headline: "Exchange halts trading after a system failure".into(),
        source: "test".into(),
        topic: "other".into(),
        importance: 3,
        sentiment: -0.9,
        tags: vec![],
    };
    let news = [item];
    let r = suggest(&priced, &bars, &cfg(), &SuggestOptions { now: Some(now), news: &news, evaluate: 2, ..Default::default() }).unwrap();
    assert_eq!(r["no_trade"]["best"], json!(true));
    assert!(r["no_trade"]["reasons"][0].as_str().unwrap().contains("headline"));
    assert_eq!(r["top"].as_array().unwrap().len(), 3);
}

// ---- test_desk.py: the evaluation panel reads the fall table ------------------------------------------------------

#[test]
fn desk_evaluation_reads_the_fall_table() {
    use rank::desk::{desk_view, DeskOptions, EvaluationContext};
    let fa = frame("A");
    let now = dt(inputs()["now"].as_str().unwrap());
    let raw = synthetic_daily_bars(day("2025-01-06"), 300, 3, 24000.0, 0.12, None, 1.1, 0.2);
    let k = fa.spot / 0.978 / raw.last().unwrap().close; // the frame sits 2.2 percent below the last close
    let bars: Vec<Bar> =
        raw.iter().map(|b| Bar { open: b.open * k, high: b.high * k, low: b.low * k, close: b.close * k, ..b.clone() }).collect();
    let eval = EvaluationContext { key: Some("short_strangle"), bars: &bars, paths: Some(400), ..Default::default() };
    let view = desk_view(&fa, &cfg(), &DeskOptions { now: Some(now), evaluation_context: Some(&eval), ..Default::default() }).unwrap();
    let checks = view["evaluation"]["checks"].as_array().unwrap();
    let fall = checks.iter().find(|c| c["name"] == "Fall response").unwrap();
    assert!(fall["detail"].as_str().unwrap().contains("after a fall of 2.2%"), "{fall}");
    assert_eq!(view["evaluation"]["numbers"]["fall_response"]["band"], "2-3%");
}
