//! Port of the gap-model parts of tests/test_overnight.py. The overnight planner, the simulator and the harness
//! runs belong to later crates (overnight, simulator, harness) and are not ported here.
mod common;

use common::*;
use strat::carry::{cue_lean, GapCond, GapModel, GapRecord};

/// The module's `gap_model(0.2, calm) + gap_model(2.0, stressed, seed=2)` records, the first ten made strong
/// (drawn with Python's random.gauss and stored by gen_strat.py).
fn overnight_model() -> GapModel {
    let records = inputs()["overnight_records"].as_array().unwrap().iter().map(GapRecord::from_json).collect();
    GapModel { records, ..Default::default() }
}

#[test]
fn gap_model_keeps_regime_longest_and_rescales_to_todays_vix() {
    let m = overnight_model();
    assert_eq!(m.n(), 160);
    assert!(m.records[..10].iter().all(|r| r.strength == "strong"));
    let cond = GapCond { regime: "calm".into(), strength: "weak".into(), ..Default::default() };
    let (recs, basis) = m.conditional_records(&cond, true);
    assert!(basis.starts_with("regime") && recs.iter().all(|r| r.regime == "calm"));
    let (_, old_basis) = m.conditional_records(&cond, false);
    assert!(!old_basis.starts_with("regime")); // the carry decision keeps its own sequence
    let calm = GapCond { regime: "calm".into(), ..Default::default() };
    let (base, _) = m.scaled_sample(None, true, &calm, true);
    let (doubled, label) = m.scaled_sample(Some(26.0), true, &calm, true);
    assert_eq!(base.len(), doubled.len());
    assert!(base.iter().zip(&doubled).all(|(b, d)| (d - b * 2.0).abs() <= 1e-8 + 1e-5 * (b * 2.0).abs()));
    assert!(label.contains("VIX"));
}

#[test]
fn cue_lean_values() {
    assert_eq!(cue_lean(Some(24100.0), 24000.0, None, 0.001), Some("up"));
    assert_eq!(cue_lean(Some(23900.0), 24000.0, None, 0.001), Some("down"));
    assert_eq!(cue_lean(Some(24010.0), 24000.0, None, 0.001), Some("flat"));
    assert_eq!(cue_lean(None, 24000.0, Some(-0.02), 0.001), Some("down"));
    assert_eq!(cue_lean(None, 24000.0, None, 0.001), None);
}
