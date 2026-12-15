//! Port of tests/test_opening.py. Not ported: test_cli_predict_and_score (the `opening` command lives in the cli
//! crate). The store pipeline reads SyntheticFeed frames made in Python and stored in the golden inputs.
mod common;

use common::*;
use dcore::model::Kind;
use opening::opening::*;
use std::collections::HashMap;
use store::telemetry::TelemetryStore;

/// The guide's results on the Muhurat open of 8 Nov 2026 (section 6).
const GUIDE_POINTS: [(&str, f64); 7] = [("24900CE", 221.0), ("25000CE", 164.1), ("25100CE", 118.5), ("25150CE", 99.7),
                                        ("24900PE", 99.8), ("25000PE", 141.7), ("25100PE", 196.5)];

/// The guide's own method.
fn guide() -> OpeningParams {
    OpeningParams { iv_from: "contract".into(), parity_strikes: 0, ..OpeningParams::default() }
}

fn by_tag(preds: Vec<OpeningPrediction>) -> HashMap<String, OpeningPrediction> {
    preds.into_iter().map(|p| (p.contract.clone(), p)).collect()
}

fn mae_model(preds: &[OpeningPrediction]) -> f64 {
    f(&summarize(preds)["mae"]["model"])
}

#[test]
fn reproduces_the_guides_muhurat_results() {
    let preds = predict_open(&muhurat_case(), &guide(), 4000).unwrap();
    let by = by_tag(preds.clone());
    for (tag, want) in GUIDE_POINTS {
        assert!((by[tag].point - want).abs() <= 0.06, "{tag}: {}", by[tag].point);
    }
    let s = summarize(&preds);
    assert_eq!((s["scored"].as_i64(), s["in_band"].as_i64(), s["prev_close_closer"].as_i64()), (Some(7), Some(7), Some(3)));
    assert!((f(&s["mae"]["model"]) - 7.1).abs() <= 0.05);
    assert!((f(&s["mae"]["prev_close"]) - 12.4).abs() <= 0.05);
    assert!((f(&s["mae"]["calendar"]) - 51.6).abs() <= 0.05);
}

#[test]
fn only_the_weekend_gap_moves_the_answer_much() {
    let spec = muhurat_case();
    let base = mae_model(&predict_open(&spec, &OpeningParams::default(), 4000).unwrap());
    let no_gap = mae_model(&predict_open(&spec, &OpeningParams { gap_weekend: 0.0, ..OpeningParams::default() }, 4000).unwrap());
    let smile = mae_model(&predict_open(&spec, &OpeningParams { smile_beta: 0.0, ..OpeningParams::default() }, 4000).unwrap());
    assert!(no_gap > base + 3.0); // guide: 0 -> MAE about 12
    assert!((smile - base).abs() < 0.5); // guide: every other setting moves it by under 0.5
}

#[test]
fn variance_clock_weekend_gap_and_segments() {
    let segs = make_segments_default(&[ymd(2026, 12, 4), ymd(2026, 12, 7)]);
    assert_eq!(segs[1]["gap_before"], "weekend");
    assert_eq!(segs[0]["gap_before"], "overnight");
    let parsed = parse_segments(&segs).unwrap();
    let p = OpeningParams::default();
    let at_open = remaining_var_minutes(naive("2026-12-04T09:15:00"), &parsed, &p, true);
    let before = remaining_var_minutes(naive("2026-12-03T15:30:00"), &parsed, &p, false);
    assert!((at_open - (375.0 + 0.30 * 375.0 + 375.0)).abs() < 1e-9); // this session, weekend gap, Monday
    assert!((before - (at_open + 0.25 * 375.0)).abs() < 1e-9); // plus the overnight gap still to come
    assert_eq!(parse_tag("25000 ce").unwrap(), (25000.0, Kind::Upper));
    assert_eq!(contract_tag(24900.0, Kind::Lower), "24900PE");
}

#[test]
fn spec_json_round_trip() {
    let spec = muhurat_case();
    let text = serde_json::to_string(&spec.to_dict()).unwrap();
    let again = OpeningSpec::from_dict(&serde_json::from_str(&text).unwrap()).unwrap();
    let p = OpeningParams::default();
    let a: Vec<f64> = predict_open(&again, &p, 4000).unwrap().iter().map(|x| x.point).collect();
    let b: Vec<f64> = predict_open(&spec, &p, 4000).unwrap().iter().map(|x| x.point).collect();
    assert_eq!(a, b);
}

/// test_opening._store: the Friday close and Monday's first minutes (SyntheticFeed seed 3, made in Python).
fn store(dir: &TempDir) -> TelemetryStore {
    let store = TelemetryStore::open(Some(&dir.db("desk.db")), &cfg()).unwrap();
    store.save_frame(&frame("store_fri"), "intraday").unwrap();
    store.save_frame(&frame("store_mon"), "intraday").unwrap();
    store
}

#[test]
fn predict_from_the_store_log_and_score() {
    let dir = TempDir::new("store");
    let store = store(&dir);
    let spec = spec_from_store(&store, ymd(2026, 12, 7), 24060.0, None, None, None, Some(3), &cfg()).unwrap();
    assert_eq!(spec.ref_time, naive("2026-12-04T15:29:00"));
    assert_eq!(spec.expiry, Some(ymd(2026, 12, 7)));
    assert_eq!(spec.segments[0]["gap_before"], "weekend");
    assert_eq!((spec.ce.len(), spec.pe.len(), spec.vix_ref), (7, 7, Some(13.0)));
    let preds = predict_open(&spec, &OpeningParams::default(), 4000).unwrap();
    assert!(preds.iter().all(|p| p.p10 <= p.point && p.point <= p.p90));

    let run_id = log_run(&store.conn(), &spec, &preds, &OpeningParams::default(), naive("2026-12-07T09:10:00"), None).unwrap();
    assert_eq!(runs(&store.conn()).unwrap()[0]["made_at"], "2026-12-07T09:10:00");
    let (prints, source) = first_prints_from_store(&store, ymd(2026, 12, 7), 3.0, &cfg(), None).unwrap();
    assert_eq!(source, "snapshot 09:16:00");
    assert!(!prints.is_empty());
    let scored = score_run(&store.conn(), run_id, &prints, &source).unwrap();
    assert_eq!(summarize(&scored)["scored"].as_u64(), Some(preds.len() as u64));
    let (again, params, meta) = load_run(&store.conn(), run_id).unwrap();
    assert!(!again.truth.is_empty() && params == OpeningParams::default() && meta["made_at"] == "2026-12-07T09:10:00");
    let (best, _) = calibrate(&[again], &OpeningParams::default()).unwrap();
    let _: OpeningParams = best;
}

/// A deep in-the-money call whose close sits under intrinsic gets its IV from the out-of-the-money put at the
/// same strike, as put-call parity requires.
#[test]
fn stale_in_the_money_close_does_not_break_the_iv() {
    let mut spec = muhurat_case();
    let low = spec.ce.sorted_keys()[0];
    let fwd = spec.parity_forward(PARITY_STRIKES).unwrap();
    spec.ce.insert(low, (fwd - low - 30.0).max(1.0)); // 30 points under intrinsic: a stale close
    let preds = predict_open(&spec, &OpeningParams::default(), 4000).unwrap();
    for p in &preds {
        assert!(p.iv >= 0.03);
    }
    let by = by_tag(preds.clone());
    let tag = format!("{}CE", low as i64);
    let put = &by[&format!("{}PE", low as i64)];
    assert!((by[&tag].iv - put.iv).abs() <= 1e-9 * put.iv.abs());
    let want = spec.parity_forward(PARITY_STRIKES).unwrap() - low + (spec.fut_preopen - spec.fut_close);
    assert!((by[&tag].point - put.point - want).abs() <= 1.0);
    let g = by_tag(predict_open(&spec, &guide(), 4000).unwrap());
    assert!(g[&tag].iv_ref < 0.01); // what the guide's method made of it
    assert!(mae_model(&preds) < 9.0);
}
