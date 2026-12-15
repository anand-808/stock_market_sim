//! Golden comparison of the strategy ranker with Python (python/golden/gen_rank.py, section "ranker"), and the
//! ported tests of tests/test_ranker.py.
mod common;

use chrono::{Duration, NaiveDate};
use common::*;
use dcore::costs::CostModel;
use dcore::pyrand::NpRng;
use quant::pricing::price_chain;
use rank::premium_model::TreeParams;
use rank::ranker::*;
use rank::suggest::{suggest, RankerChoice, SuggestOptions};
use serde_json::{json, Map, Value};
use strat::strategies::{build, FULL_LIBRARY};

fn g() -> &'static Value {
    &golden()["ranker"]
}

fn d(s: &str) -> NaiveDate {
    day(s)
}

fn weekdays(start: NaiveDate, n: usize) -> Vec<NaiveDate> {
    let mut out = vec![];
    let mut x = start;
    while out.len() < n {
        if chrono::Datelike::weekday(&x).num_days_from_monday() < 5 {
            out.push(x);
        }
        x += Duration::days(1);
    }
    out
}

fn table_json(t: &[Option<DayFeatures>]) -> Value {
    Value::Array(t.iter().map(|f| f.as_ref().map(|f| f.to_json()).unwrap_or(Value::Null)).collect())
}

fn picks_json(p: &Picks) -> Value {
    json!({"day": p.day, "pick": p.pick, "model": p.model, "model_gate": p.model_gate, "short_straddle": p.short_straddle,
           "rules": p.rules, "rules_core": p.rules_core, "average": p.average})
}

fn rows_json(rows: &[FeatureRow]) -> Value {
    Value::Array(rows.iter().map(|r| r.to_json()).collect())
}

fn outcome(o: &Outcome) -> Value {
    json!({"pnl": o.pnl, "capital": o.capital, "exit_session": o.exit_session, "reason": o.reason, "ret": o.ret()})
}

#[test]
fn expiries_and_smile() {
    let days = weekdays(d("2024-07-01"), 40);
    let holiday: Vec<NaiveDate> = days.iter().copied().filter(|x| *x != d("2024-07-11")).collect();
    let later = weekdays(d("2025-09-01"), 20);
    let got = json!({"days": (0..40).map(|t| expiry_index(&days, t)).collect::<Vec<_>>(),
                     "holiday": (0..39).map(|t| expiry_index(&holiday, t)).collect::<Vec<_>>(),
                     "later": (0..20).map(|t| expiry_index(&later, t)).collect::<Vec<_>>()});
    check("expiry_index", &got, &g()["expiry_index"]);
    assert_eq!(days[expiry_index(&days, 0).unwrap()], d("2024-07-04"));
    assert_eq!(holiday[expiry_index(&holiday, 4).unwrap()], d("2024-07-10"));
    assert_eq!(later[expiry_index(&later, 0).unwrap()], d("2025-09-02"));
    assert_eq!(expiry_index(&days, days.len() - 1), None);
    let mut smile = vec![];
    for k in [22000.0, 23500.0, 24000.0, 24600.0, 27000.0] {
        for v in [9.0, 14.0, 31.0] {
            smile.push(smile_iv(k, 24000.0, v));
        }
    }
    check("smile_iv", &json!(smile), &g()["smile_iv"]);
}

#[test]
fn day_and_live_features() {
    let bars = stored_bars("b330");
    let events = events_from(&inputs()["ranker_events"]);
    let table = day_feature_table(&bars, &[]);
    check("table", &table_json(&table), &g()["table"]);
    check("table_events", &table_json(&day_feature_table(&bars, &events)[295..]), &g()["table_events"]);
    // features use only the close and before
    let t = table.iter().position(|f| f.is_some()).unwrap();
    assert!(t >= 260);
    let mut changed = bars.clone();
    for b in &mut changed[t + 1..] {
        b.close *= 1.2;
        b.vix_close = b.vix_close.map(|v| v * 2.0);
    }
    let again = day_feature_table(&changed, &[]);
    for (a, b) in again[t].as_ref().unwrap().values.iter().zip(table[t].as_ref().unwrap().values) {
        assert!(a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan()));
    }
    let t = bars.len() - 10;
    let f = table[t].as_ref().unwrap();
    let e = f.expiry.unwrap();
    let day_t = d(&bars[t].day);
    let exp_t = d(&bars[e].day);
    let at_close = dcore::clock::combine(day_t, cfg().market_close, &cfg());
    let b = &bars[t];
    let today = TodayBar { open: Some(b.open), high: Some(b.high), low: Some(b.low) };
    let vix = b.vix_close.unwrap();
    let js = |x: Option<DayFeatures>| x.map(|f| f.to_json()).unwrap_or(Value::Null);
    let partial = TodayBar { open: Some(24050.0), high: None, low: Some(23900.0) };
    let got = json!({
        "today": js(live_features(&bars[..t], b.close, vix, &at_close, exp_t, (e - t) as i64, &[], Some(&today))),
        "short": js(live_features(&bars[..100], 24000.0, 14.0, &at_close, exp_t, 2, &[], None)),
        "rough": js(live_features(&bars[..t], b.close, vix, &at_close, exp_t, 2, &events, None)),
        "partial": js(live_features(&bars, 24100.0, 15.5, &(at_close + Duration::days(60)), exp_t + Duration::days(60), 3, &[],
                                    Some(&partial))),
    });
    check("live", &got, &g()["live"]);
    let live = live_features(&bars[..t], b.close, vix, &at_close, exp_t, (e - t) as i64, &[], Some(&today)).unwrap();
    for k in DAY_FEATURES {
        if k != "weekday" {
            let (a, b) = (live.get(k), f.get(k));
            assert!((a - b).abs() <= 1e-12 + 1e-9 * b.abs(), "{k}");
        }
    }
}

#[test]
fn manage_and_real_values() {
    let cfg = cfg();
    let (day0, exp0) = (d("2026-11-30"), d("2026-12-03"));
    let sp = synthetic_priced(24000.0, 14.0, day0, exp0, &cfg, 0).unwrap();
    let straddle = build(&FULL_LIBRARY["short_straddle"], &sp, Some(exp0), 1, None, "mid", &cfg).unwrap();
    let long = build(&FULL_LIBRARY["long_straddle"], &sp, Some(exp0), 1, None, "mid", &cfg).unwrap();
    let costs = CostModel::from_settings(&cfg);
    let calm: Vec<(NaiveDate, f64, f64)> = (1..=3).map(|i| (day0 + Duration::days(i), 24000.0, 14.0)).collect();
    let mut crash = vec![(day0 + Duration::days(1), 22800.0, 24.0)];
    crash.extend_from_slice(&calm[1..]);
    let mut closes = ChainCloses::new();
    for item in inputs()["closes"].as_array().unwrap() {
        let k = item[0].as_array().unwrap();
        closes.insert((k[0].as_str().unwrap().into(), k[1].as_str().unwrap().into(), dcore::model::strike_key(f(&k[2])),
                       k[3].as_str().unwrap().into()), f(&item[1]));
    }
    let value = real_value(&closes);
    let k0 = straddle.legs[0].strike;
    let nxt = day0 + Duration::days(1);
    let path = vec![(nxt, 24000.0, 14.0), (nxt + Duration::days(1), 24000.0, 14.0), (exp0, k0, 14.0)];
    let m = |b, fam, p: &[(NaiveDate, f64, f64)], v: Option<ValueAt>| manage(b, fam, p, day0, exp0, sp.rate, &cfg, &costs, v).unwrap();
    let got = json!({
        "calm": outcome(&m(&straddle, "selling", &calm, None)),
        "crash": outcome(&m(&straddle, "selling", &crash, None)),
        "long_crash": outcome(&m(&long, "buying", &crash, None)),
        "smile": outcome(&m(&straddle, "selling", &path, None)),
        "mixed": outcome(&m(&straddle, "selling", &path, Some(&value))),
        "value": [value(&straddle, nxt, 24000.0, 14.0, 0.0), value(&straddle, nxt + Duration::days(1), 24000.0, 14.0, 0.0),
                  value(&straddle, exp0, k0 + 100.0, 14.0, 0.0)],
        "capital": [capital_of(&straddle, 24000.0, 3.0 / 365.0, sp.rate, &cfg), capital_of(&long, 24000.0, 3.0 / 365.0, sp.rate, &cfg)],
    });
    check("manage", &got, &g()["manage"]);
    let e = sp.futures[&exp0];
    let sp_json = json!({"futures": e, "rate": sp.rate, "spot": sp.frame.spot, "rows": sp.frame.rows.len(),
                         "ltp_sum": sp.frame.rows.iter().map(|r| r.ltp).sum::<f64>(), "straddle": straddle.to_dict()});
    check("synthetic_priced", &sp_json, &g()["synthetic_priced"]);
    let calm_out = m(&straddle, "selling", &calm, None);
    assert!(["target", "expiry"].contains(&calm_out.reason) && calm_out.pnl > 0.0);
    let c = m(&straddle, "selling", &crash, None);
    assert!(c.reason == "stop" && c.exit_session == 1 && c.pnl < 0.0);
    let l = m(&long, "buying", &crash, None);
    assert!(l.reason == "next close" && l.exit_session == 1 && l.pnl > 0.0);
}

#[test]
fn replay_rows_and_rule_situation() {
    let bars = stored_bars("b330");
    let table = day_feature_table(&bars, &[]);
    let tr = g()["replay_t"].as_u64().unwrap() as usize;
    assert_eq!(table.iter().enumerate().position(|(i, x)| x.is_some() && i + 10 < bars.len()), Some(tr));
    let mut keys: Vec<String> = CORE.iter().map(|s| s.to_string()).collect();
    keys.push("long_straddle".into());
    let rows = replay_day(&bars, tr, table[tr].as_ref().unwrap(), &cfg(), Some(&keys), None, None).unwrap();
    check("replay", &rows_json(&rows), &g()["replay"]);
    assert!(rows.iter().filter(|r| r.key == "long_straddle").all(|r| r.exit == "next close"));
    let all = replay_day(&bars, tr + 3, table[tr + 3].as_ref().unwrap(), &cfg(), None, None, None).unwrap();
    check("replay_all", &rows_json(&all), &g()["replay_all"]);
    let f = table[tr].as_ref().unwrap();
    let s1 = rule_situation(f, bars[tr].close, bars[tr].vix_close.unwrap(), None);
    let s2 = rule_situation(table[tr + 3].as_ref().unwrap(), 24000.0, 25.0, Some(0.12));
    check("rule_situation", &json!([s1.to_json(), s2.to_json()]), &g()["rule_situation"]);
}

fn toy_rows(days: usize) -> Vec<FeatureRow> {
    let mut rng = NpRng::new(1);
    let mut rows = vec![];
    let base = d("2020-01-01");
    for i in 0..days {
        let day = dcore::clock::date_iso(base + Duration::days(i as i64 * 7));
        let wild = i % 3 == 0;
        for (j, key) in CORE.iter().enumerate() {
            let mut r = FeatureRow::new(key);
            r.values = [0.0; N_FEATURES];
            r.values[features().iter().position(|f| *f == "vix_rank").unwrap()] = if wild { 1.0 } else { 0.1 };
            r.values[features().iter().position(|f| *f == "legs").unwrap()] = (j + 2) as f64;
            r.rule_fit = j as f64;
            r.day = day.clone();
            r.ret = if wild { -0.2 + rng.normal(0.0, 0.01) } else if *key == "short_straddle" { 0.05 } else { 0.01 };
            rows.push(r);
        }
        let mut last = rows.last().unwrap().clone();
        last.key = "long_call".into();
        last.ret = 0.0;
        last.rule_fit = 9.0;
        rows.push(last);
    }
    rows
}

/// A stand-in model: fixed expectations per key (tests/test_ranker.py `Fixed`).
struct Fixed {
    expected: Map<String, Value>,
    min_edge: f64,
    keys: Vec<String>,
    calm: bool,
}

impl Fixed {
    fn new(expected: &Value, min_edge: f64) -> Fixed {
        Fixed { expected: expected.as_object().cloned().unwrap_or_default(), min_edge, keys: CORE.iter().map(|s| s.to_string()).collect(), calm: false }
    }
    fn calm(min_edge: f64) -> Fixed {
        Fixed { calm: true, ..Fixed::new(&json!({}), min_edge) }
    }
}

impl RankModel for Fixed {
    fn keys(&self) -> &[String] {
        &self.keys
    }
    fn min_edge(&self) -> f64 {
        self.min_edge
    }
    fn predict(&self, rows: &[FeatureRow]) -> Vec<f64> {
        rows.iter()
            .map(|r| {
                if self.calm {
                    if r.key == "short_straddle" && r.get("vix_rank") < 0.5 { 0.02 } else { -0.1 }
                } else {
                    self.expected.get(&r.key).and_then(Value::as_f64).unwrap_or(-1.0)
                }
            })
            .collect()
    }
}

#[test]
fn the_model_learns_which_trade_pays_and_when_to_stand_aside() {
    let rows = toy_rows(240);
    let rets: Vec<f64> = rows[..60].iter().map(|r| r.ret).collect();
    check("toy_rets", &json!(rets), &g()["toy_rets"]);
    let params = TreeParams { min_leaf: 20, early_stop: 0, ..tree_params() };
    let m = Ranker::default().fit_with(&rows, params).unwrap();
    let picks = day_picks(&rows, &|_| &m as &dyn RankModel);
    let got = json!({"predict": m.predict(&rows[..40]), "trees": m.trees.as_ref().unwrap().trees.len(),
                     "picks": picks_json(&picks), "compare": compare(&picks)});
    check("toy_model", &got, &g()["toy_model"]);
    for (p, r) in picks.pick.iter().zip(&picks.short_straddle) {
        if *r > 0.0 {
            assert_eq!(p, "short_straddle");
        } else if *r < 0.0 {
            assert_eq!(p, "");
        }
    }
    assert_eq!(picks.rules[0], 0.0);
    let back = Ranker::from_dict(&serde_json::from_str(&m.to_dict().to_string()).unwrap()).unwrap();
    assert_eq!(back.predict(&rows[..12]), m.predict(&rows[..12]));
}

#[test]
fn comparison_counts_years_and_the_desk_uses_only_a_model_that_beat_the_rules() {
    let calm = Fixed::calm(0.0);
    let picks = day_picks(&toy_rows(120), &|_| &calm as &dyn RankModel);
    let rep = compare(&picks);
    check("calm", &json!({"picks": picks_json(&picks), "compare": rep}), &g()["calm"]);
    let fixed = Fixed::new(&json!({"iron_condor": 0.02}), 0.0);
    let worse = compare(&day_picks(&toy_rows(120), &|_| &fixed as &dyn RankModel));
    check("worse", &worse, &g()["worse"]);
    let real_bad = json!({"overall": {"model_gate": {"mean_per_sd": 0.0}, "rules": {"mean_per_sd": 0.1}}});
    let got = json!([usable_for_desk(&json!({"synthetic": rep})), usable_for_desk(&json!({"synthetic": worse})),
                     usable_for_desk(&json!({"synthetic": rep, "real": real_bad})), usable_for_desk(&json!({}))]);
    check("usable", &got, &g()["usable"]);
    assert_eq!(got, json!([true, false, false, false]));
    let (wp, wc) = walk_forward(&toy_rows(400), 2024, &mut |_| {}).unwrap();
    check("walk_forward", &json!([picks_json(&wp), wc]), &g()["walk_forward"]);
    check("stats", &json!([stats(&[]), stats(&[0.1, -0.2, 0.0, 0.05]), stats(&[0.0, 0.0])]), &g()["stats"]);
}

#[test]
fn best_for_now_follows_the_model_breaks_ties_in_its_order_and_stands_aside_with_it() {
    let fa = frame("A");
    let now = dt(inputs()["now"].as_str().unwrap());
    let pa = price_chain(&fa, &cfg(), Some(now), "black-76").unwrap();
    let long = stored_bars("long330");
    let fix = &inputs()["fixed_rankers"];
    let (lead, tie, aside) = (Fixed::new(&fix["lead"], 0.0), Fixed::new(&fix["tie"], 0.0), Fixed::new(&fix["aside"], 0.0));
    let ic = Fixed::new(&json!({"iron_condor": 0.03}), 0.0);
    let calm = Fixed::calm(0.01);
    // Python's _model_info reads the process-wide cache that loading the trained ranker fills; gen_rank.py had
    // loaded it before these cases, so load it here too (the test must not depend on which test ran first)
    assert!(rank::ranker::trained_ranker().is_some());
    let run = |bars: &[quant::util::Bar], evaluate: usize, ranker: RankerChoice| {
        suggest(&pa, bars, &cfg(), &SuggestOptions { now: Some(now), evaluate, ranker, ..Default::default() }).unwrap()
    };
    let got = json!({
        "lead": run(&long, 6, RankerChoice::Given(&lead)),
        "tie": run(&long, 6, RankerChoice::Given(&tie)),
        "aside": run(&long, 3, RankerChoice::Given(&aside)),
        "rules": run(&long, 3, RankerChoice::Off),
        "short": run(&long[..200], 3, RankerChoice::Given(&ic)),
        "calm": run(&long, 4, RankerChoice::Given(&calm)),
    });
    // With 200 bars quant's GJR-GARCH fit lands 1e-8 (relative) from scipy's; that moves the situation's
    // forecast and flips one near-tie among the also-rans: compare the short-history case loosely.
    let mut got = got;
    let mut want = g()["suggest"].clone();
    let (gs, ws) = (got["short"].take(), want["short"].take());
    let mut diffs = vec![];
    dcore::pyjson::json_diff(&gs["top"], &ws["top"], 1e-6, 1e-9, "short.top", &mut diffs, 20);
    dcore::pyjson::json_diff(&gs["situation"], &ws["situation"], 1e-6, 1e-9, "short.situation", &mut diffs, 20);
    dcore::pyjson::json_diff(&gs["no_trade"], &ws["no_trade"], 1e-6, 1e-9, "short.no_trade", &mut diffs, 20);
    assert!(diffs.is_empty(), "{diffs:?}");
    let dmax = check("suggest", &got, &want);
    println!("suggest with stand-ins max rel {dmax:e}");
    assert_eq!(got["lead"]["ranked_by"], "model");
    let keys: Vec<&str> = got["lead"]["top"].as_array().unwrap().iter().filter(|x| x["blocked"] == false).map(|x| x["key"].as_str().unwrap()).collect();
    let want = ["iron_condor", "bull_put_spread", "bear_call_spread"];
    assert_eq!(keys[..keys.len().min(3)], want[..keys.len().min(3)]);
    assert_eq!(got["aside"]["no_trade"]["best"], true);
    assert_eq!(got["rules"]["ranked_by"], "rules");
    assert_eq!(gs["ranked_by"], "rules");
}

#[test]
fn trained_ranker_on_the_shipped_history() {
    let bars: Vec<quant::util::Bar> = dcore::trained::history_bars();
    let events = dcore::trained::history_events();
    let table = day_feature_table(&bars, &events);
    assert_eq!(table.iter().filter(|x| x.is_some()).count() as u64, g()["history_feature_count"].as_u64().unwrap());
    let m = trained_ranker().expect("the shipped ranker is used by the desk");
    let keys: Vec<String> = CORE.iter().map(|s| s.to_string()).collect();
    let mut worst: f64 = 0.0;
    for (i, t) in g()["history_t"].as_array().unwrap().iter().enumerate() {
        let t = t.as_u64().unwrap() as usize;
        let f = table[t].as_ref().unwrap();
        let rows = replay_day(&bars, t, f, &cfg(), Some(&keys), None, None).unwrap();
        let got = json!({"features": f.to_json(), "rows": rows_json(&rows), "predict": if rows.is_empty() { Value::Null } else { json!(m.predict(&rows)) }});
        worst = worst.max(check(&format!("history[{i}]"), &got, &g()["history"][i]));
    }
    println!("history max rel {worst:e}");
    check("model_info", &model_info(), &g()["model_info"]);
    let raw = dcore::trained::load_model_json("ranker").unwrap();
    assert_eq!(raw["kind"], "strategy_ranker");
    assert_eq!(raw["used_by_desk"].as_bool().unwrap(), usable_for_desk(&raw["validation"]));
    assert_eq!(m.keys, keys);
}
