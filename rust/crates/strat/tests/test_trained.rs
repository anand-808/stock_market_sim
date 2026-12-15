//! Port of the gap-model and carry parts of tests/test_trained.py. The other tests there (history, forecaster,
//! regime model, fall table, datasets, chain history, premium model, cues, seeding) cover other crates.
mod common;

use chrono::NaiveTime;
use common::*;
use dcore::model::Event;
use quant::util::Bar;
use quant::volatility::synthetic_daily_bars_default;
use strat::carry::{gap_exposed_opens, gap_model_for, trained_gap_model, GapCond, GapModel, GapRecord, GAP_HISTORY_START};

fn ev(d: &str, category: &str, title: &str, importance: i64, at: Option<(u32, u32)>) -> Event {
    Event::new(day(d), category, title, importance, at.map(|(h, m)| NaiveTime::from_hms_opt(h, m, 0).unwrap()), "manual").unwrap()
}

fn record(gap: f64, event: bool) -> GapRecord {
    GapRecord {
        day: None,
        gap,
        intraday: 0.0,
        regime: "calm".into(),
        strength: "mid".into(),
        event,
        long_break: false,
        cue: None,
        vix: f64::NAN,
    }
}

#[test]
fn trained_gap_model_skips_unreal_opens_and_adds_new_nights() {
    let Some(raw) = dcore::trained::load_model_json("gap") else { return };
    assert!(raw["records_first_day"].as_str().unwrap() >= GAP_HISTORY_START);
    let n_raw = raw["records"].as_array().unwrap().len();
    let real = dcore::trained::history_bars();
    let model = trained_gap_model(&real, 15, None, &[], None).expect("trained gap model");
    assert_eq!(model.n(), n_raw);
    let last = real.last().unwrap().clone();
    let extra = Bar { day: "2099-01-05".into(), open: last.close * 1.01, close: last.close * 1.02, ..last };
    let mut longer = real.clone();
    longer.push(extra);
    assert_eq!(trained_gap_model(&longer, 15, None, &[], None).unwrap().n(), n_raw + 1);
    let synthetic = synthetic_daily_bars_default(day("2022-01-03"), 300, 3);
    assert!(trained_gap_model(&synthetic, 15, None, &[], None).is_none());
    assert_eq!(gap_model_for(&synthetic, None, &[], None, 15).n(), synthetic.len() - 1);
}

#[test]
fn gap_model_recent_window() {
    let mut m = GapModel::new(1, Some(3), true, true);
    m.records = [0.1, 0.2, 0.3, 0.4, 0.5].iter().map(|g| record(*g, false)).collect();
    let (mut gaps, _) = m.conditional(&GapCond::default(), true);
    gaps.sort_by(|a, b| a.total_cmp(b));
    assert_eq!(gaps, vec![0.3, 0.4, 0.5]);
    if let Some(raw) = dcore::trained::load_model_json("gap") {
        let recent = trained_gap_model(&dcore::trained::history_bars(), 15, None, &[], None).unwrap().recent;
        assert_eq!(recent.map(|k| k as i64), raw["recent_nights"].as_i64());
    }
}

#[test]
fn gap_exposed_opens_by_event_time() {
    let days: Vec<_> = ["2024-06-03", "2024-06-04", "2024-06-05", "2024-06-07", "2024-06-10"].iter().map(|d| day(d)).collect();
    let events = [
        ev("2024-06-04", "other", "results", 3, Some((8, 0))),  // before open
        ev("2024-06-07", "rbi", "rbi", 3, Some((10, 0))),       // in session
        ev("2024-06-07", "fed", "fomc", 3, Some((23, 30))),     // after close
        ev("2024-06-05", "global", "minor", 2, Some((23, 30))),
    ];
    let got: Vec<_> = gap_exposed_opens(&events, &days).into_iter().collect();
    assert_eq!(got, vec![day("2024-06-04"), day("2024-06-10")]);
}

#[test]
fn carry_counts_tonights_fomc_as_ahead() {
    let c = cfg();
    let tonight = ev("2024-06-12", "fed", "fomc", 3, Some((23, 30)));
    let now = dcore::clock::combine(day("2024-06-12"), NaiveTime::from_hms_opt(15, 10, 0).unwrap(), &c);
    assert!(now < strat::buyer::event_at(&tonight, &c));
    assert!(gap_exposed_opens(&[tonight], &[day("2024-06-12"), day("2024-06-13")]).contains(&day("2024-06-13")));
}

#[test]
fn trained_gap_model_uses_only_chosen_conditions() {
    let Some(raw) = dcore::trained::load_model_json("gap") else { return };
    let m = trained_gap_model(&dcore::trained::history_bars(), 15, None, &[], None).unwrap();
    let used = &raw["conditions_used"];
    let truthy = |k: &str| used.get(k).map(dcore::pyjson::truthy).unwrap_or(false);
    assert!(m.use_event == truthy("event") && m.use_cue == truthy("cue"));
    let mut plain = GapModel::new(1, None, false, true);
    plain.records = vec![record(0.1, true), record(0.2, false)];
    let (mut gaps, _) = plain.conditional(&GapCond { event: true, ..Default::default() }, true);
    gaps.sort_by(|a, b| a.total_cmp(b));
    assert_eq!(gaps, vec![0.1, 0.2]); // event ignored
}
