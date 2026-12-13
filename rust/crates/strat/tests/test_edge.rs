//! Port of tests/test_edge.py (the backtest test needs the harness, a later crate).
mod common;

use common::*;
use dcore::model::{Event, Kind};
use std::collections::BTreeSet;
use strat::edge::{edge_check, forecast_move_points, scan_edges_default, EdgeOpts};

#[test]
fn forecast_move_points_values() {
    let want = 24000.0 * 0.15 * (1.0f64 / 365.0).sqrt() * (2.0 / std::f64::consts::PI).sqrt();
    assert!(approx(forecast_move_points(24000.0, 0.15, 1.0), want));
    assert_eq!(forecast_move_points(24000.0, 0.15, 0.0), 0.0);
}

#[test]
fn edge_check_fields_and_verdicts() {
    let (p, c) = (priced(), cfg());
    let expiry = p.nearest_expiry().unwrap();
    let strike = p.central_strike(expiry);
    let o = EdgeOpts::default();
    let upper = edge_check(&p, Kind::Upper, strike, expiry, 1.0, 0.13, &c, &o, None).unwrap();
    let row = p.row(expiry, strike, Kind::Upper).unwrap();
    assert!(approx(upper.premium, row.row.ask));
    assert!(upper.balance_move > 0.0 && 0.0 < upper.prob_exceed && upper.prob_exceed < 1.0);
    let lower = edge_check(&p, Kind::Lower, strike, expiry, 1.0, 0.13, &c, &o, None).unwrap();
    assert!(lower.balance_move < 0.0);
    let rich = edge_check(&p, Kind::Upper, strike, expiry, 1.0, 0.05, &c, &o, None).unwrap();
    let cheap = edge_check(&p, Kind::Upper, strike, expiry, 1.0, 0.40, &c, &o, None).unwrap();
    assert!(rich.verdict == "rich" && rich.suggestion.is_some() && rich.ev_per_option < 0.0);
    assert!(cheap.verdict == "cheap" && cheap.suggestion.is_none() && cheap.ev_per_option > rich.ev_per_option);
    assert!(approx(cheap.ev, cheap.ev_per_option * c.unit_multiple as f64));
    assert!(approx(cheap.iv_gap, cheap.iv - 0.40));
}

#[test]
fn iv_crush_flag() {
    let (p, c) = (priced(), cfg());
    let expiry = p.nearest_expiry().unwrap();
    let strike = p.central_strike(expiry);
    let ev = Event::new(p.now.date_naive(), "rbi", "Policy", 3, chrono::NaiveTime::from_hms_opt(14, 0, 0), "manual").unwrap();
    let events = [ev];
    let o = EdgeOpts { events: &events, ..Default::default() };
    let v = edge_check(&p, Kind::Upper, strike, expiry, 1.0, 0.40, &c, &o, None).unwrap();
    assert!(v.iv_crush_event.as_deref() == Some("Policy") && v.verdict == "fair" && v.suggestion.is_some());
    let plain = edge_check(&p, Kind::Upper, strike, expiry, 1.0, 0.40, &c, &EdgeOpts::default(), None).unwrap();
    assert!(v.ev_per_option < plain.ev_per_option);
}

#[test]
fn scan_edges_and_percentile() {
    let (p, c) = (priced(), cfg());
    let expiry = p.nearest_expiry().unwrap();
    let o = EdgeOpts { iv_history: vec![0.10, 0.11, 0.12, 0.2], ..Default::default() };
    let edges = scan_edges_default(&p, 1.0, 0.13, &c, &[expiry], &o);
    assert_eq!(edges.len(), 6);
    let styles: BTreeSet<&str> = edges.iter().map(|e| e.style.as_deref().unwrap()).collect();
    assert_eq!(styles, ["atm", "itm", "otm"].into_iter().collect());
    assert!(edges.iter().all(|e| (0.0..=100.0).contains(&e.iv_percentile)));
}
