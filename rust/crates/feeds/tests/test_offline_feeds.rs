//! The offline feeds: tests/test_telemetry.py::test_manual_and_file_feeds, the SyntheticFeed parts of
//! tests/test_pricing.py (conftest's `frame` and `priced`) and of tests/test_practice_and_history.py (the practice
//! market's inputs as the desk changes them).
mod common;

use chrono::Duration;
use common::*;
use dcore::model::{finite, ChainRow, Kind};
use feeds::feeds::*;
use once_cell::sync::Lazy;
use quant::pricing::*;
use serde_json::json;

/// conftest: the first operating day from 2026-11-30, 10:30.
fn now() -> dcore::clock::Dt {
    let mut day = d(2026, 11, 30);
    while !dcore::clock::is_operating_day(day, &dcore::Holidays::default()) {
        day += Duration::days(1);
    }
    at(day, 10, 30, 0)
}

static FRAME: Lazy<dcore::model::ChainFrame> = Lazy::new(|| SyntheticFeed::with_seed(11, false).fetch_frame(&now()).unwrap());
static PRICED: Lazy<PricedChain> = Lazy::new(|| price_chain(&FRAME, &cfg(), Some(now()), "black-76").unwrap());

#[test]
fn manual_and_file_feeds() {
    let n = now();
    let h = n.date_naive() + Duration::days(2);
    let mut row = ChainRow::new(h, 24000.0, Kind::Upper);
    row.ltp = 100.0;
    let mut manual = ManualFeed::new(24000.0, vec![row], 12.0, f64::NAN);
    manual.set_prices(Some(24010.0), None, None, None);
    let frame = manual.fetch_frame(&n).unwrap();
    assert_eq!(frame.spot, 24010.0);
    assert_eq!(frame.rows[0].ltp, 100.0);
    assert_eq!(manual.fetch_tick(&n).map(|t| t.0), Some(24010.0));

    let tmp = TempDir::new("file-feed");
    let path = tmp.path().join("payload.json");
    let payload = json!({"spot": 24020.5, "vix": 13.0, "rows": [{"expiry": dcore::clock::date_iso(h), "strike": 24000, "kind": "L", "ltp": 90}]});
    std::fs::write(&path, payload.to_string()).unwrap();
    let mut file = FileFeed::new(&path);
    let from_file = file.fetch_frame(&n).unwrap();
    assert_eq!(from_file.spot, 24020.5);
    assert_eq!(from_file.rows[0].kind, Kind::Lower);
    assert_eq!(from_file.source, "file");
    assert!(FileFeed::new(tmp.path().join("missing.json")).fetch_frame(&n).is_err());
}

#[test]
fn synthetic_frame_shape_and_repeatability() {
    let n = now();
    let frame = &*FRAME;
    assert_eq!(frame.rows.len(), 2 * 2 * 41); // two expiries, both kinds, 20 strikes each side
    assert_eq!(frame.source, "synthetic");
    assert_eq!(frame.spot, 24000.0); // move_spot off
    let again = SyntheticFeed::with_seed(11, false).fetch_frame(&n).unwrap();
    assert_eq!(again.to_record(), frame.to_record());
    let other = SyntheticFeed::with_seed(12, false).fetch_frame(&n).unwrap();
    assert_ne!(other.to_record(), frame.to_record()); // the seed moves the open interest
    for r in &frame.rows {
        assert!(r.bid <= r.ltp && r.ltp <= r.ask && r.iv > 0.0 && r.oi > 0.0, "{r:?}");
    }
    let expiries = frame.expiries();
    assert!(expiries.iter().all(|e| *e >= n.date_naive()));
}

#[test]
fn practice_inputs_move_only_what_changed() {
    // the desk's "adjust" sets the feed's spot and VIX in place; the next frame keeps the walk and the time
    let mut feed = SyntheticFeed::with_seed(7, true);
    let t0 = now();
    feed.fetch_frame(&t0).unwrap();
    let walked = feed.fetch_frame(&(t0 + Duration::minutes(5))).unwrap().spot;
    feed.vix = 25.0;
    let f = feed.fetch_frame(&(t0 + Duration::minutes(5))).unwrap(); // same moment: no step
    assert_eq!(f.spot, walked);
    assert_eq!(f.vix, 25.0);
    feed.spot = walked + 50.0;
    let f = feed.fetch_frame(&(t0 + Duration::minutes(5))).unwrap();
    assert_eq!(f.spot, walked + 50.0);
    let calm = SyntheticFeed::with_seed(7, false).fetch_frame(&t0).unwrap();
    let central = |fr: &dcore::model::ChainFrame| fr.rows_for(fr.expiries()[0], Some(Kind::Upper)).iter().map(|r| r.iv).fold(0.0, f64::max);
    assert!(central(&f) > central(&calm)); // a higher VIX lifts the smile
    let cues = feed.fetch_global_cues(&t0).unwrap();
    assert_eq!(cues.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), vec!["gift_nifty", "us_close"]);
}

#[test]
fn parity_futures_on_synthetic() {
    let c = cfg();
    let expiry = PRICED.nearest_expiry().unwrap();
    let expected = FRAME.spot * (c.carry_rate * PRICED.taus[&expiry]).exp();
    let got = parity_futures(&FRAME.rows_for(expiry, None), FRAME.spot, PRICED.taus[&expiry], c.carry_rate, 3);
    assert!((got - expected).abs() <= 0.2, "{got} vs {expected}");
}

#[test]
fn chain_model_values_match_market_after_solving_iv() {
    let c = cfg();
    let mut checked = 0;
    for expiry in PRICED.expiries() {
        for p in PRICED.rows_of(expiry, None) {
            if !finite(p.iv) {
                continue;
            }
            let model = black_76_value(p.futures, p.strike(), p.tau, p.iv, c.carry_rate, p.kind());
            assert!((model - p.market_value).abs() <= 1e-6);
            checked += 1;
        }
    }
    assert!(checked > 100);
}

#[test]
fn chain_curve_gap_small_near_center() {
    let expiry = PRICED.nearest_expiry().unwrap();
    assert!(PRICED.curves[&expiry].rmse < 0.001);
    let step = FRAME.strike_step(expiry, 50.0);
    let center = PRICED.central_strike(expiry);
    let near: Vec<_> = PRICED.rows_of(expiry, None).into_iter().filter(|p| (p.strike() - center).abs() <= 6.0 * step).collect();
    assert!(!near.is_empty() && near.iter().all(|p| p.gap.abs() < 0.1));
}

#[test]
fn solved_iv_matches_broker_iv_near_center() {
    let expiry = PRICED.nearest_expiry().unwrap();
    let center = PRICED.central_strike(expiry);
    for p in PRICED.rows_of(expiry, None) {
        if (p.strike() - center).abs() <= 300.0 {
            assert!((p.iv - p.row.iv).abs() <= 0.002);
        }
    }
}

#[test]
fn implied_move_from_the_straddle() {
    let expiry = PRICED.nearest_expiry().unwrap();
    let full = implied_move(&PRICED, expiry, None);
    let strike = PRICED.central_strike(expiry);
    let market = PRICED.row(expiry, strike, Kind::Upper).unwrap().market_value + PRICED.row(expiry, strike, Kind::Lower).unwrap().market_value;
    assert!(approx(full.points, market));
    assert!(approx(full.pct, market / FRAME.spot * 100.0));
    let day = implied_move(&PRICED, expiry, Some(1.0));
    assert!(0.0 < day.points && day.points < full.points);
}
