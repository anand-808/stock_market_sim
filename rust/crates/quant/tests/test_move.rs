//! tests/test_move.py (step 21: move signals). The Python look-ahead test builds a 40-day harness history;
//! here it runs on the stored 30-day history of the same generator and seed (quant.json). The MoveModel
//! learner (sklearn / lightgbm) is not ported, so only the rule-based parts of the model tests are.
mod common;

use chrono::{Datelike, NaiveDate, NaiveTime};
use common::*;
use dcore::clock::Dt;
use quant::moves::*;
use std::collections::BTreeMap;

fn approx(a: f64, b: f64) -> bool {
    (a - b).abs() <= (1e-6 * b.abs()).max(1e-12)
}

#[test]
fn samples_have_no_look_ahead_and_correct_labels() {
    let hist = move_history();
    let opts = BuildOptions { window_end: "open".into(), ..Default::default() };
    let samples = build_samples::<&str>(&hist, &opts, &cfg(), None, &[], None, None).unwrap();
    assert!(!samples.is_empty());
    assert_eq!(FEATURES.len(), samples[0].features.len());
    let mut by_day: BTreeMap<NaiveDate, Vec<&(Dt, Snapshot)>> = BTreeMap::new();
    for item in &hist {
        by_day.entry(item.0.date_naive()).or_default().push(item);
    }
    let days: Vec<NaiveDate> = by_day.keys().copied().collect();
    let s = &samples[0];
    let i = days.iter().position(|d| *d == s.day).unwrap();
    let decision = by_day[&s.day].iter().find(|(ts, _)| ts.time() >= NaiveTime::from_hms_opt(15, 10, 0).unwrap()).unwrap().1.frame();
    let next_open = by_day[&days[i + 1]][0].1.frame();
    assert_eq!(s.spot, decision.spot);
    assert!(approx(s.move_, (next_open.spot / decision.spot).ln()));
    let prev_close = by_day[&days[i - 1]].last().unwrap().1.frame().spot;
    assert!(approx(s.feature("ret_1d"), (s.spot / prev_close).ln()));
    let strength = s.feature("close_strength");
    assert!((0.0..=1.0).contains(&strength));
    assert_eq!(s.feature("day_of_week"), s.day.weekday().num_days_from_monday() as f64);
    // every sample decides on data of its own day and before
    for s in &samples {
        assert!(s.ts.date_naive() == s.day && s.ts.time() >= NaiveTime::from_hms_opt(15, 10, 0).unwrap());
    }
}

/// The rule-based parts of test_model_outputs: the baseline follows the previous day's direction, signals
/// come from the fixed set, and the expected move from quantiles is positive.
#[test]
fn baseline_and_signal_rules() {
    let fake = fake_samples();
    let mut base = BaselineSignal::default();
    base.fit(&fake[..200]).unwrap();
    let preds = base.predict(&fake[200..220]);
    for (s, p) in fake[200..220].iter().zip(&preds) {
        assert_eq!(p.signal, if s.feature("ret_1d") >= 0.0 { "up" } else { "down" });
        assert!((0.0..=1.0).contains(&p.p_up) && (0.0..=1.0).contains(&p.p_down));
    }
    let mm = MoveModel::default();
    for (a, b) in [(0.7, 0.2), (0.2, 0.7), (0.5, 0.45), (0.3, 0.3)] {
        assert!(SIGNALS.contains(&mm.signal(a, b)));
    }
    assert_eq!(mm.signal(0.7, 0.2), "up");
    assert_eq!(mm.signal(0.2, 0.7), "down");
    assert_eq!(mm.signal(0.5, 0.45), "no_signal");
    for (q10, q50, q90) in [(-0.01, 0.0, 0.01), (-0.004, 0.002, 0.012), (-0.02, -0.01, 0.001)] {
        assert!(MoveModel::expected_abs_move(q10, q50, q90, 24000.0) > 0.0);
    }
}

/// The shape of a walk-forward report (the model-vs-baseline verdicts need the MoveModel learner).
#[test]
fn walk_forward_report_shape() {
    let fake = fake_samples();
    let rep = walk_forward_validate(&fake, 4, 80, 0.003, 2.0, || BaselineSignal::new(0.003)).unwrap();
    for k in rep["by_day_type"].as_object().unwrap().keys() {
        assert!(k == "weekday" || k == "pre-weekend", "{k}");
    }
    assert!(!rep["by_regime"].as_object().unwrap().is_empty());
    assert!(rep["verdict"] == "model" || rep["verdict"] == "rules");
    assert!(walk_forward_validate(&fake[..50], 4, 80, 0.003, 2.0, || BaselineSignal::new(0.003)).is_err());
}

// Not ported (need the MoveModel learner, sklearn/lightgbm, or the 420-day harness worlds and other crates):
// test_model_outputs (learner part), test_model_beats_baseline_where_there_is_signal,
// test_model_that_finds_nothing_leaves_the_rules, test_move_model_feeds_the_edge_check (edge crate).
