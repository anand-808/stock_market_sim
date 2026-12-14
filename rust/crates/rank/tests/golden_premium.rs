//! Golden comparison of the premium model with Python (python/golden/gen_rank.py, section "premium").
mod common;

use chrono::NaiveDate;
use common::*;
use dcore::pyrand::NpRng;
use once_cell::sync::Lazy;
use quant::pricing::{price_chain, PricedChain};
use rank::premium_model::{
    iv_change_rows, row_weights, synthetic_iv_history, usable_for_desk, walk_forward_validation, IVChangeData, IvModel, Matrix,
    PremiumModel, RowOptions, StagedTrees, SyntheticIvOptions, TreeParams, WalkOptions,
};
use serde_json::{json, Value};
use sim::harness::{bars_from_history, price_history};
use strat::strategies::{build, BUYING_LIBRARY, LIBRARY};

fn g() -> &'static Value {
    &golden()["premium"]
}

fn nums(v: &[f64]) -> Value {
    Value::Array(v.iter().map(|&x| if x.is_finite() { json!(x) } else { Value::Null }).collect())
}

fn opt_nums(v: &[Option<f64>]) -> Value {
    Value::Array(v.iter().map(|x| match x { Some(x) if x.is_finite() => json!(x), _ => Value::Null }).collect())
}

fn rows_json(m: &Matrix, n: usize) -> Value {
    Value::Array((0..n.min(m.rows())).map(|i| nums(m.row(i))).collect())
}

fn nansum(v: &[f64]) -> f64 {
    v.iter().filter(|x| !x.is_nan()).sum()
}

fn params(f: impl FnOnce(&mut TreeParams)) -> TreeParams {
    let mut p = TreeParams::default();
    f(&mut p);
    p
}

#[test]
fn trees_learn_steps_and_missing_values() {
    let mut rng = NpRng::new(0);
    let z = rng.standard_normal_vec(12000);
    let mut x: Vec<Vec<f64>> = z.chunks(3).map(|c| c.to_vec()).collect();
    let u = rng.random_vec(4000);
    for (row, u) in x.iter_mut().zip(&u) {
        if *u < 0.2 {
            row[1] = f64::NAN;
        }
    }
    let noise = rng.standard_normal_vec(4000);
    let y: Vec<f64> = x
        .iter()
        .zip(&noise)
        .map(|(r, e)| (if r[0] > 0.3 { 1.0 } else { 0.0 }) + (if r[1].is_nan() { 0.5 } else { 0.0 }) + 0.1 * e)
        .collect();
    let xm = Matrix::from_rows(&x, 3);
    let trees = StagedTrees::new(params(|p| {
        p.n_trees = 200;
        p.learning_rate = 0.1;
        p.min_leaf = 20;
        p.seed = 1;
    }))
    .fit(&xm, &y, None)
    .unwrap();
    let xt = Matrix::from_rows(&[vec![1.0, 0.0, 0.0], vec![-1.0, 0.0, 0.0], vec![1.0, f64::NAN, 0.0], vec![-1.0, f64::NAN, 0.0]], 3);
    let again = StagedTrees::from_dict(&trees.to_dict()).unwrap();
    let got = json!({"test": nums(&trees.predict(&xt)), "train": nums(&trees.predict(&xm.take(&(0..60).collect::<Vec<_>>()))),
                     "profit": nums(&trees.profit), "trees": trees.trees.len(), "base": trees.base,
                     "valid_curve": nums(&trees.valid_curve), "roundtrip": nums(&again.predict(&xt))});
    let d = check("trees_steps", &got, &g()["trees_steps"]);
    println!("trees_steps max rel {d:e}");
    let p = trees.predict(&xt);
    for (a, b) in p.iter().zip([1.0, 0.0, 1.5, 0.5]) {
        assert!((a - b).abs() < 0.1);
    }
    assert!(trees.profit[0] > trees.profit[2] && trees.profit[1] > trees.profit[2]);
}

#[test]
fn trees_stay_flat_without_signal() {
    let mut rng = NpRng::new(1);
    let z = rng.standard_normal_vec(12000);
    let x: Vec<Vec<f64>> = z.chunks(4).map(|c| c.to_vec()).collect();
    let y = rng.standard_normal_vec(3000);
    let xm = Matrix::from_rows(&x, 4);
    let flat = StagedTrees::new(params(|p| p.seed = 2)).fit(&xm, &y, None).unwrap();
    let all = flat.predict(&xm);
    let mean = all.iter().sum::<f64>() / all.len() as f64;
    let std = (all.iter().map(|v| (v - mean) * (v - mean)).sum::<f64>() / all.len() as f64).sqrt();
    let first: Vec<usize> = (0..60).collect();
    let got = json!({"trees": flat.trees.len(), "train": nums(&flat.predict(&xm.take(&first))), "std": std, "base": flat.base,
                     "profit": nums(&flat.profit)});
    // np.std sums in a different order: the std is compared loosely
    let mut want = g()["trees_flat"].clone();
    assert!((want["std"].as_f64().unwrap() - std).abs() < 1e-12);
    want["std"] = json!(std);
    check("trees_flat", &got, &want);
    assert!(flat.trees.len() < 60);
    let few: Vec<usize> = (0..50).collect();
    let err = StagedTrees::default().fit(&xm.take(&few), &y[..50], None).unwrap_err();
    assert_eq!(json!(err), g()["trees_too_few"]);
    let w: Vec<f64> = x.iter().map(|r| r[0].abs() + 0.5).collect();
    let y2: Vec<f64> = y.iter().zip(&x).map(|(a, r)| a + r[1]).collect();
    let weighted = StagedTrees::new(params(|p| {
        p.n_trees = 40;
        p.seed = 4;
        p.subsample = 1.0;
        p.refit_all = false;
    }))
    .fit(&xm, &y2, Some(&w))
    .unwrap();
    let first40: Vec<usize> = (0..40).collect();
    check("trees_weighted", &nums(&weighted.predict(&xm.take(&first40))), &g()["trees_weighted"]);
}

struct Learnable {
    history: Vec<(dcore::clock::Dt, PricedChain)>,
    rows: IVChangeData,
}

static LEARNABLE: Lazy<Learnable> = Lazy::new(|| {
    let hist = synthetic_iv_history(NaiveDate::from_ymd_opt(2024, 1, 1).unwrap(), 320, &SyntheticIvOptions::default(), &cfg());
    let history = price_history(hist, &cfg());
    let rows = iv_change_rows(&history, &RowOptions::default(), &cfg()).unwrap();
    Learnable { history, rows }
});

fn rows_summary(r: &IVChangeData) -> Value {
    let cols = r.x.cols;
    let sums: Vec<f64> = (0..cols).map(|j| nansum(&r.x.col(j))).collect();
    let mut regimes = std::collections::BTreeMap::new();
    for name in &r.regime {
        *regimes.entry(name.clone()).or_insert(0usize) += 1;
    }
    let mut days: Vec<String> = r.days[..3].to_vec();
    days.extend_from_slice(&r.days[r.days.len() - 3..]);
    let p = &r.premium;
    json!({"n": r.len(), "ahead": r.ahead, "rate": r.rate, "X": rows_json(&r.x, 40), "X_sums": nums(&sums),
           "y": nums(&r.y[..40]), "y_sum": r.y.iter().sum::<f64>(), "day_index_sum": r.day_index.iter().sum::<usize>(),
           "day_index": r.day_index[..40], "days": days, "n_days": r.days.len(), "regimes": regimes,
           "dte_sum": r.days_to_expiry.iter().sum::<f64>(),
           "premium": {"strike": nansum(&p.strike), "kind": nansum(&p.kind), "iv": nansum(&p.iv),
                       "value_next": nansum(&p.value_next), "fwd_next": nansum(&p.fwd_next), "tau_next": nansum(&p.tau_next)}})
}

#[test]
fn synthetic_history_and_rows() {
    let hist = synthetic_iv_history(NaiveDate::from_ymd_opt(2024, 1, 1).unwrap(), 320, &SyntheticIvOptions::default(), &cfg());
    let frames: Vec<Value> = hist
        .iter()
        .step_by(7)
        .map(|(t, f)| {
            json!([dcore::clock::dt_iso(t), f.spot, f.vix, f.futures, f.rows.len(), f.rows.iter().map(|r| r.ltp).sum::<f64>(),
                   nansum(&f.rows.iter().map(|r| r.iv).collect::<Vec<_>>())])
        })
        .collect();
    let want = &g()["history"];
    assert_eq!(hist.len() as u64, want["n"].as_u64().unwrap());
    check("history.frames", &Value::Array(frames), &want["frames"]);
    let f100 = frame_from(&want["frame100"]);
    let ours = &hist[100].1;
    assert_eq!(f100.rows.len(), ours.rows.len());
    assert_eq!(f100.spot, ours.spot);
    for (a, b) in f100.rows.iter().zip(&ours.rows) {
        assert_eq!((a.strike, a.ltp.to_bits(), a.bid.to_bits(), a.ask.to_bits()), (b.strike, b.ltp.to_bits(), b.bid.to_bits(), b.ask.to_bits()));
    }
    let l = &*LEARNABLE;
    let d = check("rows", &rows_summary(&l.rows), &g()["rows"]);
    println!("rows max rel {d:e}");
    let two = iv_change_rows(&l.history, &RowOptions { ahead: 2, ..Default::default() }, &cfg()).unwrap();
    check("rows2", &rows_summary(&two), &g()["rows2"]);
    let vega = row_weights(&l.rows, "vega").unwrap();
    let vega2 = row_weights(&l.rows, "vega2").unwrap();
    check("weights", &json!({"vega": nums(&vega[..40]), "vega2_sum": nansum(&vega2)}), &g()["weights"]);
    // test_rows
    assert!(l.rows.y.iter().all(|v| v.is_finite() && v.abs() <= 0.5));
    assert!(l.rows.days_to_expiry.iter().all(|&d| d >= 1.0));
    assert!(l.rows.day_index.windows(2).all(|w| w[1] >= w[0]));
}

#[test]
fn model_fit_save_load_and_live_predictions() {
    let l = &*LEARNABLE;
    let model = PremiumModel::new(1, Some(StagedTrees::new(params(|p| {
        p.n_trees = 80;
        p.seed = 3;
    }))))
    .fit(&l.rows)
    .unwrap();
    let dir = std::env::temp_dir().join(format!("rank_pm_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("model.json");
    model.save(&path).unwrap();
    let again = PremiumModel::load(&path).unwrap();
    let first: Vec<usize> = (0..200).collect();
    let x200 = l.rows.x.take(&first);
    let (_, priced) = l.history.last().unwrap();
    let prev = &l.history[l.history.len() - 2].1;
    let bars = bars_from_history(&l.history);
    let long_call = build(&BUYING_LIBRARY["long_call"], priced, None, 1, None, "mid", &cfg()).unwrap();
    let pairs = |v: Vec<(String, f64)>| Value::Array(v.into_iter().map(|(k, x)| json!([k, x])).collect());
    let got = json!({
        "meta": Value::Object(model.meta.clone()),
        "importance": pairs(model.importance(None)),
        "importance3": pairs(model.importance(Some(3))),
        "predict": nums(&model.predict(&x200)),
        "again": nums(&again.predict(&x200)),
        "chain": model.predict_chain(priced, &bars, Some("calm"), Some(prev), None, 2, &cfg()).iter().map(|r| r.to_json()).collect::<Vec<_>>(),
        "chain_noregime": model.predict_chain(priced, &bars, None, None, None, 1, &cfg()).iter().map(|r| r.to_json()).collect::<Vec<_>>(),
        "legs": opt_nums(&model.predict_legs_with(&long_call.legs, priced, &bars, Some("calm"), None, &cfg(), None)),
    });
    let d = check("model", &got, &g()["model"]);
    println!("model max rel {d:e}");
    let mut bad = again.to_dict();
    bad["features"].as_array_mut().unwrap().pop();
    assert!(PremiumModel::from_dict(&bad).is_err());
    let v2 = PremiumModel::new(1, Some(StagedTrees::new(params(|p| {
        p.n_trees = 30;
        p.seed = 3;
    }))))
    .with_weighting("vega2")
    .unwrap()
    .fit(&l.rows)
    .unwrap();
    let first100: Vec<usize> = (0..100).collect();
    check("model_vega2", &nums(&v2.predict(&l.rows.x.take(&first100))), &g()["model_vega2"]);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn walk_forward_done_when() {
    let l = &*LEARNABLE;
    let o = WalkOptions { min_train_sessions: 100, ..Default::default() };
    let rep = walk_forward_validation(&l.rows, None, &o).unwrap();
    let d = check("walk", &rep, &g()["walk"]);
    println!("walk max rel {d:e}");
    assert!(rep["beats_baseline"].as_bool().unwrap());
    let ahead = l.rows.ahead;
    let small = move || -> Box<dyn IvModel> {
        Box::new(PremiumModel::new(ahead, Some(StagedTrees::new(params(|p| p.n_trees = 30)))))
    };
    let o2 = WalkOptions { min_train_sessions: 100, block_sessions: 20, refit_every: 20, ..Default::default() };
    check("walk_small", &walk_forward_validation(&l.rows, Some(&small), &o2).unwrap(), &g()["walk_small"]);
    let hist = synthetic_iv_history(NaiveDate::from_ymd_opt(2024, 1, 1).unwrap(), 320,
                                    &SyntheticIvOptions { learnable: false, ..Default::default() }, &cfg());
    let nothing = iv_change_rows(&price_history(hist, &cfg()), &RowOptions::default(), &cfg()).unwrap();
    let rep = walk_forward_validation(&nothing, None, &o).unwrap();
    check("walk_nothing", &rep, &g()["walk_nothing"]);
    assert!(!rep["beats_baseline"].as_bool().unwrap());
    let cases = [g()["walk"].clone(), g()["walk_nothing"].clone(), json!({}), json!({"beats_baseline": true}),
                 json!({"beats_baseline": true, "premium": {"improvement_pct": 1.0}})];
    let got: Vec<bool> = cases.iter().map(usable_for_desk).collect();
    check("usable_for_desk", &json!(got), &g()["usable_for_desk"]);
}

#[test]
fn trained_model_on_many_chains() {
    let raw = dcore::trained::load_model_json("premium").unwrap();
    let model = PremiumModel::from_dict(&raw).unwrap();
    let fa = frame("A");
    let pa = price_chain(&fa, &cfg(), Some(dt(inputs()["now"].as_str().unwrap())), "black-76").unwrap();
    let syn = stored_bars("syn300");
    let mut worst: f64 = 0.0;
    for case in inputs()["suggest_cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let when = dt(case["now"].as_str().unwrap());
        let bars = if case["bars"] == "real" { real_bars(&when.date_naive().to_string()) } else { syn.clone() };
        let p = price_chain(&frame(name), &cfg(), Some(when), "black-76").unwrap();
        let ic = build(&LIBRARY["iron_condor"], &p, None, 1, None, "mid", &cfg()).unwrap();
        let js = |v: Vec<rank::premium_model::ChainPrediction>| v.iter().map(|r| r.to_json()).collect::<Vec<_>>();
        let got = json!({
            "chain": js(model.predict_chain(&p, &bars, Some("calm"), None, None, 2, &cfg())),
            "chain_prev": js(model.predict_chain(&p, &bars, Some("stressed"), Some(&pa), None, 2, &cfg())),
            "legs": opt_nums(&model.predict_legs_with(&ic.legs, &p, &bars, None, None, &cfg(), None)),
        });
        worst = worst.max(check(name, &got, &g()["trained"][name]));
    }
    println!("trained premium max rel {worst:e}");
    assert_eq!(json!(usable_for_desk(raw.get("validation").unwrap_or(&Value::Null))), g()["trained"]["usable"]);
    assert_eq!(json!(rank::premium_model::trained_premium_model(&real_bars("2026-12-01")).is_none()), g()["trained"]["desk_model_is_none"]);
}
