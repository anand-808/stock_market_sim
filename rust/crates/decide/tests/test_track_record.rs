//! Port of tests/test_track_record.py. The desk's own saving (`DeskState`), the official-bar and partial-tick
//! tests belong to the webui and store crates.
mod common;

use common::*;
use decide::evaluator::bar_of;
use decide::track_record as tr;
use quant::util::Bar;
use serde_json::{json, Value};
use strat::carry::{GapCond, GapModel, GapRecord};

fn reset() -> parking_lot::MutexGuard<'static, ()> {
    let g = CALIBRATION.lock();
    dcore::calibration::reset();
    g
}

fn store() -> store::telemetry::TelemetryStore {
    let st = store::telemetry::TelemetryStore::open(Some(":memory:"), &cfg()).unwrap();
    store::trained_seed::seed_daily_bars(&st).unwrap();
    store::trained_seed::seed_events_and_cues(&st).unwrap();
    st
}

fn bars_of(st: &store::telemetry::TelemetryStore) -> Vec<Bar> {
    st.daily_bars(None, None).unwrap().iter().map(bar_of).collect()
}

fn hand_bars(days_closes_opens: &[(&str, f64, f64)]) -> Vec<Bar> {
    days_closes_opens
        .iter()
        .map(|&(d, c, o)| Bar { day: d.into(), open: o, high: o.max(c), low: o.min(c), close: c, vix_close: Some(15.0), source: "kite".into() })
        .collect()
}

#[test]
fn gap_model_sees_only_nights_up_to_its_history() {
    let _g = reset();
    if dcore::trained::load_model_json("gap").is_none() {
        return;
    }
    let st = store();
    let bars: Vec<Bar> = bars_of(&st).into_iter().filter(|b| b.day.as_str() <= "2024-06-28").collect();
    let model = strat::carry::trained_gap_model(&bars, 15, None, &[], None).unwrap();
    let last = model.records.iter().filter_map(|r| r.day.clone()).max().unwrap();
    assert!(last.as_str() <= "2024-06-28");
}

#[test]
fn scoring_hits_and_misses() {
    let _g = reset();
    let bars = hand_bars(&[("2026-01-01", 100.0, 100.0), ("2026-01-02", 101.0, 100.6), ("2026-01-05", 99.0, 101.0), ("2026-01-06", 99.5, 99.0)]);
    let gap = json!({"next_open": "2026-01-02", "nights": 100, "q": {"q05": -0.5, "q25": -0.2, "q50": 0.0, "q75": 0.2, "q95": 0.5},
                     "beyond_half": 0.2, "beyond_one": 0.05});
    let rows = vec![
        json!({"day": "2026-01-01", "source": "replay",
               "payload": {"vix": 15.0, "gap": gap, "regime": {"regime": "calm"},
                           "volatility": {"sigma": 0.15, "sessions": 2, "realized_20": 0.12}}}),
        json!({"day": "2026-01-02", "source": "live", "payload": {"gap": gap}}), // next open 101.0 = its close: no gap
        json!({"day": "2026-01-06", "source": "live", "payload": {"gap": gap}}), // next open not in yet
    ];
    let scored = tr::score_rows(&rows, &bars);
    let (first, second, pending) = (&scored[0], &scored[1], &scored[2]);
    assert!((f(&first["gap"]["actual"]) - 0.5982).abs() <= 1e-3 && first["gap"]["in90"] == false);
    assert!(second["gap"]["in90"] == true && second["gap"]["in50"] == true);
    assert!(pending["gap"]["actual"].is_null());
    let v = &first["volatility"];
    assert!(!v["realized"].is_null() && (f(&v["move_pct"]) + 1.005).abs() <= 1e-2);
    assert_eq!(v["inside"], json!(f(&v["move_pct"]).abs() <= f(&v["band_pct"])));
    let summary = tr::summarize(&scored);
    assert!(summary["gap"]["n"] == 2 && summary["gap"]["in90"] == 0.5);
    assert_eq!(summary["gap"]["verdict"], "too few results yet");
    let card = tr::scorecard(&rows, &bars, Some("2026-01-01"));
    let groups: Vec<&str> = card["groups"].as_array().unwrap().iter().map(|g| g["key"].as_str().unwrap()).collect();
    assert_eq!(groups, ["live", "replay"]);
    let recent = card["recent"].as_array().unwrap();
    assert!(recent[0]["day"] == "2026-01-06" && recent[recent.len() - 1]["source"] == "replay");
}

#[test]
fn replay_writes_once_and_redoes_after_retraining() {
    let _g = reset();
    if dcore::trained::load_model_json("gap").is_none() {
        return;
    }
    let st = store();
    let c = cfg();
    assert_eq!(tr::replay(&st, &c, 3, 0.0, None, None).unwrap(), 3);
    assert_eq!(tr::replay(&st, &c, 3, 0.0, None, None).unwrap(), 0); // already there
    let rows = tr::load(&st.conn()).unwrap();
    assert!(rows.len() == 3 && rows.iter().all(|r| r["source"] == "replay"));
    let p = &rows[2]["payload"];
    assert!(["gap", "volatility", "regime"].iter().all(|k| p.get(*k).is_some()));
    assert!(f(&p["gap"]["q"]["q05"]) < f(&p["gap"]["q"]["q95"]));
    let card = tr::scorecard(&rows, &bars_of(&st), tr::training_cutoff().as_deref());
    let groups = card["groups"].as_array().unwrap();
    assert!(!groups.is_empty() && groups[0]["summary"]["gap"]["n"].as_u64().unwrap_or(0) >= 2);
    assert_eq!(tr::replay_as(&st, &c, 2, 0.0, None, None, "retrained").unwrap(), 2); // old replay dropped, redone
    assert_eq!(tr::load(&st.conn()).unwrap().len(), 2);
}

#[test]
fn replay_stops_and_reports_progress() {
    let _g = reset();
    let st = store();
    let seen = std::cell::RefCell::new(vec![]);
    let progress = |d: usize, t: usize| seen.borrow_mut().push((d, t));
    let calls = std::cell::Cell::new(0);
    let stop = || {
        calls.set(calls.get() + 1);
        calls.get() > 2
    };
    let n = tr::replay(&st, &cfg(), 5, 0.0, Some(&stop), Some(&progress)).unwrap();
    assert_eq!(n, 2);
    assert_eq!(*seen.borrow(), vec![(1, 5), (2, 5)]);
}

#[test]
fn walk_forward_scale_uses_only_earlier_nights() {
    let _g = reset();
    // Ten nights: the gap lands at 1.5x the range's edge on every night (a range that is too narrow).
    let mut scored: Vec<Value> = (1..=10)
        .map(|d| json!({"day": format!("2026-01-{d:02}"), "source": "replay",
                        "gap": {"actual": 0.9, "r90": 1.5, "r50": 3.0, "in90": false, "in50": false}}))
        .collect();
    let cal = tr::walk_forward_with(&mut scored, 5, tr::FALL_MIN);
    assert!(scored[4]["gap"].get("scale").is_none()); // only 4 nights before it: no scale yet
    assert!((f(&scored[5]["gap"]["scale"]) - 1.5).abs() < 1e-12 && scored[5]["gap"]["in90_cal"] == true);
    assert!((f(&cal["gap"]["scale"]) - 1.5).abs() < 1e-12 && cal["gap"]["nights"] == 10);
}

#[test]
fn gap_ranges_widen_with_the_calibration() {
    let _g = reset();
    let mut gm = GapModel::new(1, None, true, true);
    gm.records = [-0.01, -0.005, 0.0, 0.005, 0.01]
        .iter()
        .map(|g| GapRecord::from_json(&json!({"day": "2026-01-01", "gap": g, "intraday": 0.0, "regime": "calm", "strength": "mid",
                                               "event": false, "long_break": false, "cue": "flat", "vix": 15.0})))
        .collect();
    let max = |v: &[f64]| v.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    let min = |v: &[f64]| v.iter().cloned().fold(f64::INFINITY, f64::min);
    let cond = GapCond::default();
    let (raw, _) = gm.scaled_sample(Some(15.0), true, &cond, false);
    let mut d = serde_json::Map::new();
    d.insert("nights".into(), json!(100));
    dcore::calibration::set_scale("gap", Some(1.5), d);
    let (wide, basis) = gm.scaled_sample(Some(15.0), true, &cond, false);
    assert!((max(&wide) - max(&raw) * 1.5).abs() < 1e-12 && basis.contains("×1.50"));
    assert!((max(&gm.scaled_sample(Some(15.0), false, &cond, false).0) - max(&raw)).abs() < 1e-12);
    assert!((min(&gm.conditional(&cond, true).0) + 0.015).abs() < 1e-12);
    assert!((min(&gm.all_gaps(false)) + 0.01).abs() < 1e-12);
    dcore::calibration::reset();
}
