//! Golden comparison with Python (python/golden/gen_strat.py -> rust/golden/data/strat.json).
mod common;

use common::*;
use dcore::config::Settings;
use dcore::costs::CostModel;
use dcore::model::Kind;
use dcore::pyjson::fnum;
use quant::fall_response::{FallResponseTable, FallRules};
use quant::pricing::PricedChain;
use quant::util::Bar;
use quant::volatility::rule_regime_default;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::Arc;
use strat::buyer::{direction_of, evaluate_buyer_exits, trade_metrics, BuyerExitRules, RiskBook, RiskLimits};
use strat::carry::*;
use strat::edge::{edge_check, edges_json, forecast_move_points, scan_edges, scan_edges_default, EdgeOpts};
use strat::exits::{ExitManager, ExitManagerRules};
use strat::strategies::*;

fn s(v: &Value) -> &str {
    v.as_str().unwrap()
}

fn err_json(e: String) -> Value {
    json!({ "error": e })
}

fn strat_chain(name: &str) -> Arc<PricedChain> {
    match inputs()["strat_chains"][name].as_str() {
        Some(k) => chain(k),
        None => priced(),
    }
}

fn greeks_json(g: &quant::pricing::Greeks) -> Value {
    json!({"delta": fnum(g.delta), "gamma": fnum(g.gamma), "theta": fnum(g.theta), "vega": fnum(g.vega)})
}

fn levels_json(r: Result<ExitLevels, String>) -> Value {
    match r {
        Ok(l) => json!({"sl_gd": fnum(l.sl_gd), "target_gd": fnum(l.target_gd), "time_exit": dcore::clock::dt_iso(&l.time_exit)}),
        Err(e) => err_json(e),
    }
}

fn floats(v: &[f64]) -> Value {
    Value::Array(v.iter().map(|x| fnum(*x)).collect())
}

// ------------------------------------------------------------------------------------------------
// Strategies
// ------------------------------------------------------------------------------------------------

#[test]
fn golden_templates_and_library() {
    let g = golden();
    let mut m = 0.0f64;
    let rust: Map<String, Value> = FULL_LIBRARY.iter().map(|(k, t)| (k.clone(), template_to_dict(t))).collect();
    m = m.max(check("templates", &Value::Object(rust), &g["templates"]));
    for (k, t) in FULL_LIBRARY.iter() {
        assert_eq!(&template_from_dict(&template_to_dict(t)).unwrap(), t, "{k} round trip");
    }
    let keys = |lib: &indexmap::IndexMap<String, StrategyTemplate>| json!(lib.keys().collect::<Vec<_>>());
    let lk = json!({"LIBRARY": keys(&LIBRARY), "BUYING_LIBRARY": keys(&BUYING_LIBRARY), "MORE_LIBRARY": keys(&MORE_LIBRARY),
                    "EXTRA_LIBRARY": keys(&EXTRA_LIBRARY), "FULL_LIBRARY": keys(&FULL_LIBRARY), "CORE_KEYS": *CORE_KEYS});
    assert_eq!(lk, g["library_keys"]);
    let info: Map<String, Value> = STRATEGY_INFO.iter().map(|(k, o, l)| (k.to_string(), json!([o, l]))).collect();
    assert_eq!(Value::Object(info), g["strategy_info"]);
    let singles: Vec<Value> = [Kind::Upper, Kind::Lower]
        .iter()
        .flat_map(|&k| [0.1, -0.3].map(|d| template_to_dict(&make_single_leg(k, d))))
        .collect();
    m = m.max(check("single_legs", &Value::Array(singles), &g["single_legs"]));
    let mut variants = Map::new();
    for key in ["long_call", "long_straddle", "short_strangle", "iron_condor", "bull_call_spread"] {
        let t = &FULL_LIBRARY[key];
        for style in ["atm", "itm", "otm"] {
            variants.insert(format!("{key}|style|{style}"), template_to_dict(&with_strike_style(t, style).unwrap()));
        }
        for (holding, sessions) in [("intraday", None), ("btst", None), ("swing", None), ("swing", Some(5))] {
            let name = format!("{key}|holding|{holding}|{}", sessions.map(|x: i64| x.to_string()).unwrap_or("None".into()));
            variants.insert(name, template_to_dict(&with_holding(t, holding, sessions).unwrap()));
        }
    }
    m = m.max(check("template_variants", &Value::Object(variants), &g["template_variants"]));
    println!("templates: max relative difference {m:.3e}");
}

#[test]
fn golden_error_messages() {
    let e = &golden()["errors"];
    let p = priced();
    let c = cfg();
    let got = |r: Result<(), String>| r.err().map(Value::from).unwrap_or(Value::Null);
    assert_eq!(got(StrikeRule::new("sideways", 0.0, None, None).map(|_| ())), e["rule_sideways"]);
    assert_eq!(got(StrikeRule::new("steps_from", 2.0, None, None).map(|_| ())), e["rule_steps_from"]);
    assert_eq!(got(StrikeRule::at_chain_level("somewhere", 0.0).map(|_| ())), e["rule_level"]);
    assert_eq!(got(LegSpec::new(Kind::Upper, 0, StrikeRule::central(), 1).map(|_| ())), e["leg_side"]);
    assert_eq!(got(LegSpec::new(Kind::Upper, 1, StrikeRule::central(), 0).map(|_| ())), e["leg_ratio"]);
    assert_eq!(got(with_strike_style(&BUYING_LIBRARY["long_call"], "anywhere").map(|_| ())), e["style"]);
    assert_eq!(got(build(&LIBRARY["short_straddle"], &p, None, 0, None, "mid", &c).map(|_| ())), e["units"]);
    assert_eq!(got(build(&LIBRARY["short_straddle"], &p, None, 1, None, "best", &c).map(|_| ())), e["fill"]);
    assert_eq!(got(ExpiryRule::new("weekly", 0, 2).map(|_| ())), e["expiry_rule"]);
    let bad_sl = BuyerExitRules { premium_sl_pct: 0.0, ..Default::default() };
    assert_eq!(got(bad_sl.validated().map(|_| ())), e["buyer_rules_sl"]);
    let bad_gap = BuyerExitRules { gap_plan: "sometimes".into(), ..Default::default() };
    assert_eq!(got(bad_gap.validated().map(|_| ())), e["buyer_rules_gap"]);
    let bad_event = ExitManagerRules { event_action: "widen".into(), ..Default::default() };
    assert_eq!(got(bad_event.validated().map(|_| ())), e["exit_rules_event"]);
    let bad_wall = ExitManagerRules { wall_break: "sometimes".into(), ..Default::default() };
    assert_eq!(got(bad_wall.validated().map(|_| ())), e["exit_rules_wall"]);
}

fn describe_or(b: &StrategyBuild, p: &PricedChain, c: &Settings) -> Value {
    describe(b, p, c).unwrap_or_else(err_json)
}

/// gen_strat.py `other_margins`: the margin at the build's own expiry under two more settings.
fn other_margins(b: &StrategyBuild, p: &PricedChain, c: &Settings, c2: &Settings) -> Value {
    let expiry = b.expiry().unwrap();
    let (tau, spot) = (p.taus[&expiry], p.frame.spot);
    json!([margin_estimate(b, spot * 1.02, tau * 0.7, p.rate, c, None).to_json(),
           margin_estimate(b, spot * 0.98, tau * 1.5, p.rate, c2, None).to_json()])
}

#[test]
fn golden_builds_describe_margins_and_payoffs() {
    let g = &golden()["builds"];
    let (c, c2) = (cfg(), cfg2());
    let mut m = 0.0f64;
    let mut n = 0;
    for (key, case) in g.as_object().unwrap() {
        let parts: Vec<&str> = key.split('|').collect();
        let (name, tkey, variant) = (parts[0], parts[1], parts[2]);
        let p = strat_chain(name);
        let t = &FULL_LIBRARY[tkey];
        let live: Vec<_> = p.expiries().into_iter().filter(|h| p.taus[h] > 0.0).collect();
        let (res, use_cfg) = match variant {
            "first" => (build(t, &p, None, 1, None, "mid", &c), &c),
            "second_touch_2" => (build(t, &p, Some(live[1]), 2, None, "touch", &c), &c),
            "ltp_cfg2" => (build(t, &p, None, 3, None, "ltp", &c2), &c2),
            other => panic!("unknown variant {other}"),
        };
        let mut out = Map::new();
        match res {
            Err(e) => {
                out.insert("error".into(), json!(e));
            }
            Ok(b) => {
                out.insert("build".into(), b.to_dict());
                out.insert("describe".into(), describe_or(&b, &p, use_cfg));
                if variant == "first" {
                    out.insert("direction".into(), json!(direction_of(&b)));
                    out.insert("side".into(), json!(side_of(&b)));
                    if name == "frame" || name == "high" {
                        let expiry = b.expiry().unwrap();
                        let (tau, spot, fwd) = (p.taus[&expiry], p.frame.spot, p.futures[&expiry]);
                        let grid: Vec<f64> = fl(&case["grid"]);
                        let expected_grid: Vec<f64> =
                            [0.9, 0.95, 0.98, 0.995, 1.0, 1.004, 1.02, 1.05, 1.12].iter().map(|x| fwd * x).collect();
                        out.insert("grid".into(), floats(&expected_grid));
                        out.insert("payoff_expiry".into(), floats(&payoff_at_expiry(&b, &grid)));
                        out.insert("payoff_today".into(), floats(&payoff_today(&b, &grid, tau, p.rate, &PayoffOpts::default())));
                        let shifted = PayoffOpts { iv_shift: 0.02, futures_ratio: Some(1.001), ..Default::default() };
                        out.insert("payoff_shift".into(), floats(&payoff_today(&b, &grid, tau, p.rate, &shifted)));
                        out.insert("payoff_after".into(), floats(&payoff_after(&b, &grid, 1.5, tau, p.rate, None, None, 365.0)));
                        let live_iv = |l: &Leg| p.current_iv(l.expiry, l.strike, l.kind) * 1.05;
                        let opts = PayoffOpts { iv_for: Some(&live_iv), ..Default::default() };
                        out.insert("payoff_live_iv".into(), floats(&payoff_today(&b, &grid, tau, p.rate, &opts)));
                        let margins: Vec<Value> = [(&c, 1.0, 1.0), (&c, 1.03, 0.5), (&c2, 0.97, 1.0), (&c2, 1.0, 3.0)]
                            .iter()
                            .map(|(cc, sm, tm)| margin_estimate(&b, spot * sm, tau * tm, p.rate, cc, None).to_json())
                            .collect();
                        out.insert("margins".into(), Value::Array(margins));
                        out.insert("cost_estimate_cfg2".into(), cost_estimate(&b, Some(&CostModel::from_settings(&c2))).to_json());
                    } else {
                        let expiry = b.expiry().unwrap();
                        let (tau, fwd) = (p.taus[&expiry], p.futures[&expiry]);
                        let grid: Vec<f64> = [0.9, 0.98, 1.0, 1.02, 1.12].iter().map(|x| fwd * x).collect();
                        out.insert("grid".into(), floats(&grid));
                        out.insert("payoff_expiry".into(), floats(&payoff_at_expiry(&b, &grid)));
                        out.insert("payoff_today".into(), floats(&payoff_today(&b, &grid, tau, p.rate, &PayoffOpts::default())));
                        out.insert("margins".into(), other_margins(&b, &p, &c, &c2));
                    }
                } else {
                    out.insert("margins".into(), other_margins(&b, &p, &c, &c2));
                }
            }
        }
        m = m.max(check(&format!("builds[{key}]"), &Value::Object(out), case));
        n += 1;
    }
    println!("builds: {n} cases, max relative difference {m:.3e}");
}

#[test]
fn golden_strike_rules_and_pick_expiry() {
    let c = cfg();
    let mut m = 0.0f64;
    for (key, case) in golden()["strike_rules"].as_object().unwrap() {
        let name = key.split('|').next().unwrap();
        let p = strat_chain(name);
        let t = template_from_dict(&case["template"]).unwrap();
        let mut out = Map::new();
        match build(&t, &p, None, 1, None, "mid", &c) {
            Ok(b) => out.insert("build".into(), b.to_dict()),
            Err(e) => out.insert("error".into(), json!(e)),
        };
        out.insert("template".into(), template_to_dict(&t));
        m = m.max(check(&format!("strike_rules[{key}]"), &Value::Object(out), case));
    }
    for (key, want) in golden()["pick_expiry"].as_object().unwrap() {
        let parts: Vec<&str> = key.split('|').collect();
        let p = strat_chain(parts[0]);
        let got = if parts[1] == "none" {
            pick_expiry(&p, None)
        } else {
            let rule = ExpiryRule::new(parts[1], parts[2].parse().unwrap(), parts[3].parse().unwrap()).unwrap();
            pick_expiry(&p, Some(&rule))
        };
        assert_eq!(got.map(|d| json!(dcore::clock::date_iso(d))).unwrap_or(Value::Null), *want, "pick_expiry {key}");
    }
    println!("strike rules: max relative difference {m:.3e}");
}

#[test]
fn golden_hand_builds() {
    let c = cfg();
    let mut m = 0.0f64;
    for (name, case) in golden()["hand_builds"].as_object().unwrap() {
        let b = StrategyBuild::from_dict(&case["build"], &c).unwrap();
        let grid = fl(&case["grid"]);
        let mut out = Map::new();
        out.insert("build".into(), b.to_dict());
        out.insert("net_premium".into(), fnum(b.net_premium()));
        out.insert("grid".into(), floats(&grid));
        out.insert("payoff_expiry".into(), floats(&payoff_at_expiry(&b, &grid)));
        out.insert("payoff_today".into(), floats(&payoff_today(&b, &grid, 0.01, 0.065, &PayoffOpts::default())));
        let tiny = PayoffOpts { futures_ratio: Some(1.0), ..Default::default() };
        out.insert("payoff_tiny".into(), floats(&payoff_today(&b, &grid, 1e-9, 0.065, &tiny)));
        out.insert("net_greeks".into(), greeks_json(&net_greeks(&b, 24010.0, 0.01, 0.065, None, 365.0)));
        out.insert("cost_estimate".into(), cost_estimate(&b, None).to_json());
        out.insert("direction".into(), json!(direction_of(&b)));
        out.insert("margin".into(), margin_estimate(&b, 24000.0, 0.01, 0.065, &c, None).to_json());
        out.insert("extremes".into(), extremes(&b).map(|(a, z)| json!([fnum(a), fnum(z)])).unwrap_or_else(err_json));
        out.insert("breakevens".into(), breakevens(&b).map(|v| floats(&v)).unwrap_or_else(err_json));
        out.insert("exit_levels".into(), levels_json(exit_levels(&b, &c)));
        m = m.max(check(&format!("hand_builds[{name}]"), &Value::Object(out), case));
    }
    println!("hand builds: max relative difference {m:.3e}");
}

// ------------------------------------------------------------------------------------------------
// Edge
// ------------------------------------------------------------------------------------------------

#[test]
fn golden_edge() {
    let g = golden();
    let c = cfg();
    let mut m = 0.0f64;
    for row in g["forecast_move"].as_array().unwrap() {
        let r = fl(row);
        m = m.max(check("forecast_move", &fnum(forecast_move_points(r[0], r[1], r[2])), &row[3]));
    }
    let events = events_from(&inputs()["edge_events"]);
    let model = |p: &PricedChain, w: f64| forecast_move_points(p.frame.spot, 0.2, w) * 1.1;
    let c2 = CostModel::from_settings(&cfg2());
    for (i, case) in g["edge_checks"].as_array().unwrap().iter().enumerate() {
        let p = strat_chain(s(&case["chain"]));
        let mut o = EdgeOpts::default();
        match s(&case["opts"]) {
            "plain" => {}
            "events" => o.events = &events,
            "history" => {
                o.iv_history = vec![0.10, 0.11, 0.12, 0.2, 0.15, 0.09];
                o.band = 0.2;
                o.crush_pct = 0.3;
            }
            "model" => {
                o.move_model = Some(&model);
                o.min_event_importance = 1;
                o.events = &events;
            }
            "units" => {
                o.units = 3;
                o.costs = Some(c2);
            }
            other => panic!("{other}"),
        }
        let kind = Kind::parse(s(&case["kind"])).unwrap();
        let v = edge_check(&p, kind, f(&case["strike"]), day(s(&case["expiry"])), f(&case["window"]), f(&case["sigma"]), &c, &o, None)
            .map(|e| e.to_json())
            .unwrap_or_else(err_json);
        m = m.max(check(&format!("edge_checks[{i}]"), &v, &case["out"]));
    }
    let iv_history = vec![0.10, 0.11, 0.12, 0.2];
    for name in ["frame", "high", "fri"] {
        let p = strat_chain(name);
        let all = scan_edges_default(&p, 1.0, 0.13, &c, &[], &EdgeOpts::default());
        m = m.max(check(&format!("scan {name} all"), &edges_json(&all), &g["scan_edges"][format!("{name}|all")]));
        let expiry = p.nearest_expiry().unwrap();
        let o = EdgeOpts { iv_history: iv_history.clone(), events: &events, ..Default::default() };
        let hist = scan_edges_default(&p, 1.0, 0.13, &c, &[expiry], &o);
        m = m.max(check(&format!("scan {name} history"), &edges_json(&hist), &g["scan_edges"][format!("{name}|history")]));
        let styles = scan_edges(&p, 0.5, 0.2, &c, &["otm"], &[Kind::Lower], &[], &EdgeOpts::default());
        m = m.max(check(&format!("scan {name} styles"), &edges_json(&styles), &g["scan_edges"][format!("{name}|styles")]));
    }
    println!("edge: max relative difference {m:.3e}");
}

// ------------------------------------------------------------------------------------------------
// Buyer exits, the exit manager and the risk book, replayed from the simulator's calls
// ------------------------------------------------------------------------------------------------

#[test]
fn golden_buyer_exits() {
    let c = cfg();
    let mut n = 0;
    for (i, e) in golden()["buyer_exits"].as_array().unwrap().iter().enumerate() {
        let pos = pos_from(&e["pos"]);
        let mark = mark_from(&e["mark"]);
        let acts = evaluate_buyer_exits(&pos, &mark, dt(s(&e["now"])), &c, &events_from(&e["events"]), &holidays_from(&e["holidays"]));
        check(&format!("buyer_exits[{i}]"), &acts_json(&acts), &e["out"]);
        n += 1;
    }
    assert!(n >= 40);
    println!("buyer exits: {n} calls replayed");
}

fn fall_rules_from(v: &Value) -> FallRules {
    let d = FallRules::default();
    FallRules {
        vix_warn_points: v["vix_warn_points"].as_f64().unwrap_or(d.vix_warn_points),
        warn_multiple: v["warn_multiple"].as_f64().unwrap_or(d.warn_multiple),
        fail_multiple: v["fail_multiple"].as_f64().unwrap_or(d.fail_multiple),
        scale_paths: v["scale_paths"].as_bool().unwrap_or(d.scale_paths),
        tighten_multiple: v["tighten_multiple"].as_f64().unwrap_or(d.tighten_multiple),
        exit_multiple: v["exit_multiple"].as_f64().unwrap_or(d.exit_multiple),
        keep: v["keep"].as_f64().unwrap_or(d.keep),
    }
}

#[test]
fn golden_exit_manager() {
    let c = cfg();
    let table = Arc::new(FallResponseTable::from_dict(&inputs()["fall_table"]).unwrap());
    let mut n = 0;
    for (i, e) in golden()["exit_manager"].as_array().unwrap().iter().enumerate() {
        let rules = ExitManagerRules::from_json(&e["rules"]).unwrap();
        assert_eq!(rules.to_json(), e["rules"]);
        let fall = e["fall_table"].as_str().map(|_| table.clone());
        let mut mgr = ExitManager::new(Some(rules), &c, fall, Some(fall_rules_from(&e["fall_rules"])));
        mgr.regime = e["regime"].as_str().map(|x| x.to_string());
        for (d, v) in e["last_spot"].as_object().unwrap() {
            mgr.note_close(day(d), f(v));
        }
        let pos = pos_from(&e["pos"]);
        let mark = mark_from(&e["mark"]);
        let acts = mgr.evaluate_with_vix(&pos, &mark, f(&e["vix"]), dt(s(&e["now"])), &events_from(&e["events"]),
                                         &holidays_from(&e["holidays"]));
        check(&format!("exit_manager[{i}]"), &acts_json(&acts), &e["out"]);
        let after: Map<String, Value> =
            mgr.last_spots().iter().map(|(d, v)| (dcore::clock::date_iso(*d), fnum(*v))).collect();
        check(&format!("exit_manager[{i}] last_spot"), &Value::Object(after), &e["last_spot_after"]);
        n += 1;
    }
    assert!(n >= 50);
    println!("exit manager: {n} calls replayed");
}

fn probe(book: &RiskBook, b: &StrategyBuild, holding: &str, sl_pct: f64) -> Value {
    json!({"risk_of": fnum(book.risk_of(b, holding, sl_pct)), "per_unit": fnum(book.risk_per_unit(b, holding, sl_pct)),
           "max_units": book.max_units(b, holding, sl_pct), "streak": book.losing_streak(), "size_factor": fnum(book.size_factor())})
}

#[test]
fn golden_risk_books() {
    let c = cfg();
    let mut m = 0.0f64;
    for log in golden()["risk_books"].as_array().unwrap() {
        let name = s(&log["name"]);
        let mut book = RiskBook::new(Some(RiskLimits::from_json(&log["limits"])), &c, None);
        for (i, op) in log["ops"].as_array().unwrap().iter().enumerate() {
            let label = format!("risk_books[{name}][{i}]");
            match s(&op["op"]) {
                "check" => {
                    let b = StrategyBuild::from_dict(&op["build"], &c).unwrap();
                    let now = dt(s(&op["now"]));
                    let open: Vec<FakePos> = op["open"].as_array().unwrap().iter().map(pos_from).collect();
                    let refs: Vec<&FakePos> = open.iter().collect();
                    let v = book.check(&b, s(&op["holding"]), &now, &refs, f(&op["sl_pct"]));
                    m = m.max(check(&label, &v.to_json(), &op["out"]));
                    m = m.max(check(&label, &probe(&book, &b, s(&op["holding"]), f(&op["sl_pct"])), &op["probe"]));
                    m = m.max(check(&label, &book.status(&now, &refs), &op["status"]));
                }
                "probe" => {
                    let b = StrategyBuild::from_dict(&op["build"], &c).unwrap();
                    m = m.max(check(&label, &probe(&book, &b, s(&op["holding"]), f(&op["sl_pct"])), &op["out"]));
                }
                "open" => book.record_open(&pos_from(&op["pos"]), dt(s(&op["now"]))),
                "close" => {
                    let now = dt(s(&op["now"]));
                    book.record_close(&pos_from(&op["pos"]), now);
                    m = m.max(check(&label, &book.status::<FakePos>(&now, &[]), &op["status"]));
                }
                "limits" => book.limits = RiskLimits::from_json(&op["limits"]),
                other => panic!("{other}"),
            }
        }
    }
    for case in golden()["trade_metrics"].as_array().unwrap() {
        let rows: Vec<(f64, f64)> = case["in"].as_array().unwrap().iter().map(|r| (f(&r[0]), f(&r[1]))).collect();
        m = m.max(check("trade_metrics", &trade_metrics(&rows).to_json(), &case["out"]));
    }
    println!("risk books: max relative difference {m:.3e}");
}

// ------------------------------------------------------------------------------------------------
// Carry
// ------------------------------------------------------------------------------------------------

fn carry_bars() -> Vec<Bar> {
    bars_from(&inputs()["carry_bars"])
}

fn carry_bars2() -> Vec<Bar> {
    bars_from(&inputs()["carry_bars2"])
}

fn cues() -> HashMap<String, Cue> {
    inputs()["cues"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(d, v)| (d.clone(), Cue { gift_nifty: v.get("gift_nifty").and_then(|x| x.as_f64()), us_close: v.get("us_close").and_then(|x| x.as_f64()) }))
        .collect()
}

fn gaps_summary(gaps: &[f64], label: &str, full: bool) -> Value {
    let head: Vec<f64> = gaps.iter().take(3).copied().collect();
    let tail: Vec<f64> = gaps[gaps.len().saturating_sub(3)..].to_vec();
    let mut e = json!({"n": gaps.len(), "label": label, "sum": fnum(dcore::num::py_sum(gaps.iter().copied())),
                       "head": floats(&head), "tail": floats(&tail)});
    if full {
        e["gaps"] = floats(gaps);
    }
    e
}

fn cond_from(v: &Value) -> GapCond {
    GapCond {
        regime: s(&v["regime"]).to_string(),
        strength: s(&v["strength"]).to_string(),
        event: v["event"].as_bool().unwrap(),
        long_break: v["long_break"].as_bool().unwrap(),
        cue: v["cue"].as_str().map(|x| x.to_string()),
    }
}

/// gen_strat.py's `model_golden`, with the conditions read back from the golden rows.
fn model_json(m: &GapModel, full: bool, want: &Value, vix_list: &[Option<f64>]) -> Value {
    let recs = |r: &[GapRecord]| Value::Array(r.iter().map(|x| x.to_json()).collect());
    let mut e = json!({"n": m.n(), "min_count": m.min_count, "recent": m.recent, "use_event": m.use_event, "use_cue": m.use_cue,
        "records_head": recs(&m.records[..3.min(m.n())]), "records_tail": recs(&m.records[m.n().saturating_sub(3)..]),
        "records_sum": [fnum(dcore::num::py_sum(m.records.iter().map(|r| r.gap))), fnum(dcore::num::py_sum(m.records.iter().map(|r| r.intraday)))]});
    if full {
        e["records"] = recs(&m.records);
    }
    let mut rows = vec![];
    for row in want["cond"].as_array().unwrap() {
        let c = cond_from(&row["cond"]);
        let (gaps, label) = m.conditional(&c, true);
        let mut r = json!({"cond": row["cond"], "conditional": gaps_summary(&gaps, &label, full && c.cue.is_none())});
        let (first, label2) = m.conditional_records(&c, true);
        r["regime_first"] = gaps_summary(&first.iter().map(|x| x.gap).collect::<Vec<_>>(), &label2, false);
        r["first_events"] = json!(first.iter().filter(|x| x.event).count());
        for vx in vix_list {
            let (sample, lab) = m.scaled_sample(*vx, true, &c, c.long_break);
            let key = match vx {
                None => "scaled_None".to_string(),
                Some(v) => format!("scaled_{v:?}"),
            };
            r[key] = gaps_summary(&sample, &lab, false);
        }
        r["odds"] = json!([m.probabilities(1, 0.0025, &c).to_json(), m.probabilities(-1, 0.001, &c).to_json()]);
        rows.push(r);
    }
    e["cond"] = Value::Array(rows);
    e["intraday"] = gaps_summary(&m.intraday_moves(), "", full);
    e["all_gaps"] = gaps_summary(&m.all_gaps(true), "", full);
    e
}

#[test]
fn golden_carry_basics() {
    let g = golden();
    for row in g["close_strength"].as_array().unwrap() {
        let r = fl(row);
        check("close_strength", &fnum(close_strength(r[0], r[1], r[2])), &row[3]);
    }
    for row in g["strength_bin"].as_array().unwrap() {
        assert_eq!(strength_bin(f(&row[0])), s(&row[1]));
    }
    for row in g["cue_lean"].as_array().unwrap() {
        let got = cue_lean(of(&row[0]), f(&row[1]), of(&row[2]), 0.001);
        assert_eq!(got.map(Value::from).unwrap_or(Value::Null), row[3], "cue_lean {row}");
    }
    let days: Vec<_> = g["gap_exposed_opens"]["days"].as_array().unwrap().iter().map(|d| day(s(d))).collect();
    let got: Vec<String> = gap_exposed_opens(&events_from(&inputs()["gx_events"]), &days).into_iter().map(dcore::clock::date_iso).collect();
    assert_eq!(json!(got), g["gap_exposed_opens"]["out"]);
    let r1: Map<String, Value> = rule_regime_default(&carry_bars()).into_iter().map(|(k, v)| (k, json!(v))).collect();
    let r2: Map<String, Value> = rule_regime_default(&carry_bars2()).into_iter().map(|(k, v)| (k, json!(v))).collect();
    assert_eq!(json!({"bars": r1, "bars2": r2}), g["carry_regimes"]);
    assert_eq!(every_close_rules().to_json(), g["every_close_rules"]);
}

#[test]
fn golden_gap_models() {
    let _lock = CALIBRATION.lock();
    let g = golden();
    let mut m = 0.0f64;
    let bars = carry_bars();
    let bars2 = carry_bars2();
    let regimes2 = rule_regime_default(&bars2);
    let fit_events = events_from(&inputs()["fit_events"]);
    let cues = cues();
    let gm_fit = GapModel::new(15, None, true, true).fit(&bars, None, &[], None);
    m = m.max(check("gap_fit_plain", &model_json(&gm_fit, true, &g["gap_fit_plain"], &[None, Some(18.0)]), &g["gap_fit_plain"]));
    let gm2 = GapModel::new(12, Some(300), true, true).fit(&bars2, Some(&regimes2), &fit_events, Some(&cues));
    m = m.max(check("gap_fit_full", &model_json(&gm2, false, &g["gap_fit_full"], &[None, Some(18.0)]), &g["gap_fit_full"]));
    let gm3 = GapModel::new(10, None, false, false).fit(&bars2, Some(&regimes2), &fit_events, Some(&cues));
    m = m.max(check("gap_fit_noevent", &model_json(&gm3, false, &g["gap_fit_noevent"], &[None, Some(18.0)]), &g["gap_fit_noevent"]));
    let real = dcore::trained::history_bars();
    let trained = trained_gap_model(&real, 15, None, &[], None).expect("trained gap model");
    let vix3 = [None, Some(13.0), Some(21.5)];
    m = m.max(check("gap_trained", &model_json(&trained, false, &g["gap_trained"], &vix3), &g["gap_trained"]));
    let cut: Vec<Bar> = real.iter().filter(|b| b.day.as_str() <= "2019-06-30").cloned().collect();
    assert_eq!(json!({"n": trained_gap_model(&cut, 15, None, &[], None).unwrap().n()}), g["gap_trained_cut"]);
    let mut longer = real.clone();
    longer.push(bar_from(&inputs()["real_extra"]));
    let reg: HashMap<String, String> = [("2026-12-10".to_string(), "volatile".to_string())].into_iter().collect();
    let lm = trained_gap_model(&longer, 15, Some(&reg), &[], None).unwrap();
    m = m.max(check("gap_trained_longer", &model_json(&lm, false, &g["gap_trained_longer"], &[None, Some(18.0)]), &g["gap_trained_longer"]));
    let gf = json!({"synthetic": gap_model_for(&bars2, None, &[], None, 15).n(), "real": gap_model_for(&real, None, &[], None, 15).n(),
                    "trained_none_synthetic": trained_gap_model(&bars2, 15, None, &[], None).is_none()});
    assert_eq!(gf, g["gap_for"]);
    dcore::calibration::set_scale("gap", Some(1.3), Map::new());
    let cal = model_json(&gm_fit, false, &g["gap_calibrated"], &[None, Some(18.0)]);
    dcore::calibration::set_scale("gap", None, Map::new());
    m = m.max(check("gap_calibrated", &cal, &g["gap_calibrated"]));
    println!("gap models: max relative difference {m:.3e}");
}

fn decision_json(d: &CarryDecision) -> Value {
    let mut v = d.summary();
    v["build"] = d.build.as_ref().map(|b| b.to_dict()).unwrap_or(Value::Null);
    v["buyer_rules"] = d.buyer_rules.as_ref().map(|r| r.to_json()).unwrap_or(Value::Null);
    v
}

#[test]
fn golden_carry_decisions() {
    let _lock = CALIBRATION.lock();
    let g = &golden()["carry_decisions"];
    let c = cfg();
    let p = priced();
    let now = now();
    let bars = carry_bars();
    let today = &inputs()["carry_today"];
    let (mid, strong, weak) = (bar_from(&today["mid"]), bar_from(&today["strong"]), bar_from(&today["weak"]));
    let ce = events_from(&inputs()["carry_events"]);
    let (ev1, tonight) = (vec![ce[0].clone()], vec![ce[1].clone()]);
    let q = CarryRules { paths: 200, ..Default::default() };
    let loose = CarryRules { min_ev_points: -1e9, ..q.clone() };
    let mut m = 0.0f64;
    let mut run = |name: &str, p: &PricedChain, bars: &[Bar], today: &Bar, when: dcore::clock::Dt, rules: CarryRules, inp: CarryInputs| {
        let d = carry_decision(p, bars, today, when, &c, &rules, &inp);
        m = m.max(check(&format!("carry_decisions[{name}]"), &decision_json(&d), &g[name]));
    };
    let none = CarryInputs::default();
    run("no_direction", &p, &bars, &mid, now, q.clone(), none);
    run("event_skip", &p, &bars, &strong, now, q.clone(), CarryInputs { events: &ev1, ..none });
    let allow = CarryRules { allow_event: true, ..loose.clone() };
    run("event_allowed", &p, &bars, &strong, now, allow.clone(), CarryInputs { events: &ev1, ..none });
    run("tonight_allowed", &p, &bars, &strong, now, allow, CarryInputs { events: &tonight, ..none });
    run("carry", &p, &bars, &strong, now, CarryRules { default_units: 2, ..loose.clone() }, none);
    run("high_vix", &p, &bars, &strong, now, CarryRules { default_units: 2, vix_high: 10.0, ..loose.clone() }, none);
    let tiny = RiskBook::new(Some(RiskLimits { capital: 50_000.0, risk_per_trade_pct: 0.01, ..Default::default() }), &c, None);
    run("tiny_risk", &p, &bars, &strong, now, loose.clone(), CarryInputs { risk: Some(&tiny), ..none });
    let rb = RiskBook::new(
        Some(RiskLimits { risk_per_trade_pct: 0.05, max_premium_per_trade: 30_000.0, max_premium_per_day: 60_000.0,
                          max_premium_per_week: 300_000.0, ..Default::default() }),
        &c,
        None,
    );
    run("with_risk", &p, &bars, &strong, now, loose.clone(), CarryInputs { risk: Some(&rb), ..none });
    let cap = RiskBook::new(Some(RiskLimits { max_premium_per_trade: 500.0, ..Default::default() }), &c, None);
    run("premium_cap", &p, &bars, &strong, now, loose.clone(), CarryInputs { risk: Some(&cap), ..none });
    run("decay", &p, &bars, &strong, now, CarryRules { max_decay_share: 1e-6, ..q.clone() }, none);
    run("ev", &p, &bars, &strong, now, CarryRules { min_ev_points: 1e9, ..q.clone() }, none);
    run("swing", &p, &bars, &strong, now, CarryRules { max_sessions: 3, max_decay_share: 1e9, ..loose.clone() }, none);
    let fri_p = chain(s(&inputs()["carry_fri"]));
    let fri = at(12, 4, 15, 10);
    let strong24 = bar_from(&json!({"day": "today", "open": 24000.0 * 0.995, "high": 24000.0 * 1.0005, "low": 24000.0 * 0.994, "close": 24000.0}));
    run("friday", &fri_p, &bars, &strong24, fri, loose.clone(), none);
    let fs = CarryRules { max_sessions: 2, max_decay_share: 1e9, styles: vec!["atm".into(), "otm".into()], ..loose.clone() };
    run("friday_swing", &fri_p, &bars, &strong24, fri, fs, none);
    run("weak_trend_up", &p, &bars, &weak, now, loose.clone(), none);
    let mut bearish = bars[..bars.len() - 10].to_vec();
    bearish.extend(bars_from(&inputs()["carry_down_bars"]));
    run("bearish", &p, &bearish, &weak, now, loose.clone(), none);
    let down = MoveSignal { signal: "down".into(), p_up: 0.31, p_down: 0.58 };
    run("signal_down", &p, &bars, &mid, now, loose.clone(), CarryInputs { signal: Some(&down), ..none });
    let flat = MoveSignal { signal: "flat".into(), p_up: 0.4, p_down: 0.4 };
    run("signal_flat", &p, &bars, &strong, now, loose.clone(), CarryInputs { signal: Some(&flat), ..none });
    let regimes = rule_regime_default(&bars);
    run("regimes", &p, &bars, &strong, now, loose.clone(), CarryInputs { regimes: Some(&regimes), ..none });
    let bars2 = carry_bars2();
    let regimes2 = rule_regime_default(&bars2);
    let gm2 = GapModel::new(12, Some(300), true, true).fit(&bars2, Some(&regimes2), &events_from(&inputs()["fit_events"]), Some(&cues()));
    run("given_model", &p, &bars, &strong, now, loose.clone(), CarryInputs { gap_model: Some(&gm2), ..none });
    run("short_history", &p, &bars[bars.len() - 15..], &strong, now, q.clone(), none);
    let hol: dcore::clock::Holidays = [now.date_naive() + chrono::Duration::days(1)].into_iter().collect();
    run("holiday", &p, &bars, &strong, now, loose.clone(), CarryInputs { holidays: Some(&hol), ..none });
    dcore::calibration::set_scale("gap", Some(1.25), Map::new());
    run("calibrated", &p, &bars, &strong, now, loose.clone(), none);
    dcore::calibration::set_scale("gap", None, Map::new());
    // the desk's path: the real history with the trained gap model
    let real = dcore::trained::history_bars();
    let real_p = chain(s(&inputs()["carry_real"]));
    let real_when = at(12, 11, 15, 10);
    let real_today = bar_from(&inputs()["carry_real_today"]);
    let real_regimes = rule_regime_default(&real);
    let desk_events = events_from(&inputs()["desk_events"]);
    let cached = gap_model_cached(&real, None);
    for sessions in [1, 3] {
        let rules = CarryRules { max_sessions: sessions, paths: 400, ..Default::default() };
        let inp = CarryInputs { gap_model: Some(&cached), events: &desk_events, regimes: Some(&real_regimes), ..none };
        run(&format!("desk_{sessions}"), &real_p, &real, &real_today, real_when, rules, inp);
    }
    let wide = CarryRules { max_sessions: 2, paths: 300, max_decay_share: 1e9, min_ev_points: -1e9, ..Default::default() };
    run("desk_wide", &real_p, &real, &real_today, real_when, wide, CarryInputs { gap_model: Some(&cached), regimes: Some(&real_regimes), ..none });
    let trained = CarryRules { min_ev_points: -1e9, max_decay_share: 1e9, paths: 300, ..Default::default() };
    run("desk_trained", &real_p, &real, &real_today, real_when, trained, CarryInputs { events: &desk_events, ..none });
    assert!(Arc::ptr_eq(&cached, &gap_model_cached(&real, None)), "the cached gap model is reused");
    println!("carry decisions: max relative difference {m:.3e}");
}

#[test]
fn golden_carry_ev_and_builders() {
    let _lock = CALIBRATION.lock();
    let g = golden();
    let c = cfg();
    let mut m = 0.0f64;
    let bars = carry_bars();
    let gm = GapModel::new(15, None, true, true).fit(&bars, None, &[], None);
    let (g1, _) = gm.conditional(&GapCond { strength: "strong".into(), ..Default::default() }, true);
    for case in g["carry_ev"].as_array().unwrap() {
        let kind = Kind::parse(s(&case["kind"])).unwrap();
        let ev = carry_ev(kind, f(&case["strike"]), 24000.0, 1.0008, 6.0 / 365.0, 0.14, 0.065, 120.0, 1.7, &g1, &gm.all_gaps(true),
                          &gm.intraday_moves(), 0.75, case["sessions"].as_i64().unwrap(), 0.35, 1.0, 150, case["seed"].as_i64().unwrap());
        m = m.max(check("carry_ev", &ev.to_json(), &case["out"]));
    }
    let outcome = |o: &BuilderOutcome| match o {
        BuilderOutcome::Skip(r) => json!(r),
        BuilderOutcome::Trade { build, holding, buyer_rules } => {
            json!({"build": build.to_dict(), "holding": holding, "buyer_rules": buyer_rules.to_json()})
        }
    };
    let mut bld = CarryRuleBuilder::new(&c, Some(CarryRules { paths: 150, ..Default::default() }), 30, 20);
    let every = EveryCloseBuilder::new(&c, 30, "btst");
    let holidays = dcore::clock::Holidays::new();
    for e in g["builders"].as_array().unwrap() {
        let k = e["k"].as_u64().unwrap() as usize;
        let p = chain(s(&e["frame"]));
        let mut today = bars[k].clone();
        today.day = "today".into();
        let ts = p.frame.ts;
        let hist = &bars[..k];
        let (out, last) = if e["signal"].is_null() {
            let out = bld.call(&p, hist, &today, ts, &[], &holidays, None, None);
            (out, bld.last_carry.clone())
        } else {
            let sig = MoveSignal::from_json(&e["signal"]);
            let mut b2 = bld.clone();
            let out = b2.call(&p, hist, &today, ts, &[], &holidays, None, Some(&sig));
            (out, b2.last_carry.clone())
        };
        m = m.max(check(&format!("builders[{k}]"), &outcome(&out), &e["out"]));
        let summary = if k >= 30 { last.map(|d| d.summary()).unwrap_or(Value::Null) } else { Value::Null };
        m = m.max(check(&format!("builders[{k}] summary"), &summary, &e["summary"]));
        let ec = every.call(&p, hist, &today).unwrap();
        m = m.max(check(&format!("builders[{k}] every close"), &outcome(&ec), &e["every_close"]));
    }
    println!("carry EV and builders: max relative difference {m:.3e}");
}
