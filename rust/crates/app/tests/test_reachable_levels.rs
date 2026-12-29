//! A multi-day trade's stop and target on every index (29 Dec 2026): a strategy that takes in premium and earns more the
//! further the index falls aims for half the credit, not for half of what it makes with the index at zero. Every other
//! strategy keeps its levels, and none drops out. The index is fixed for a process, so every index runs in one of its own.

use std::collections::BTreeSet;
use std::process::Command;
use std::sync::Arc;

use chrono::{Datelike, Duration, NaiveDate, NaiveTime};
use dcore::clock::localize_naive;
use dcore::model::{ChainFrame, ChainRow, Kind};
use dcore::{underlyings, Settings};
use opening::algo_live as al;
use opening::option_estimator::{OptionEstimator, TauClock, TradingClock};
use strat::strategies::{build, Leg, StrategyBuild, FULL_LIBRARY};

const INDEX: &str = "TEST_REACHABLE_LEVELS";
const MODELS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../python/optionselling/trained");
const FALLING: [&str; 4] = ["bull_put_ladder", "put_ratio_backspread", "risk_reversal", "synthetic_short"];

fn child(key: &str) {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["one_index", "--exact", "--ignored", "--nocapture"])
        .env(INDEX, key)
        .env("OPTIONSELLING_TRAINED_DIR", MODELS)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{key}: {text}");
}

#[test]
fn nifty_levels() {
    child("nifty");
}

#[test]
fn bank_nifty_levels() {
    child("banknifty");
}

#[test]
fn sensex_levels() {
    child("sensex");
}

#[test]
fn fin_nifty_levels() {
    child("finnifty");
}

#[test]
fn midcap_select_levels() {
    child("midcpnifty");
}

/// The day `back` sessions before the expiry.
fn sessions_before(expiry: NaiveDate, back: usize) -> NaiveDate {
    let mut d = expiry;
    for _ in 0..back {
        d -= Duration::days(1);
        while d.weekday().num_days_from_monday() > 4 {
            d -= Duration::days(1);
        }
    }
    d
}

/// The best P and L of one unit over the index 3 standard moves either way, halfway to the expiry and at it.
fn best_in_reach(b: &StrategyBuild, est: &OptionEstimator, spot: f64, tau: f64, vix: f64) -> f64 {
    let sd = vix / 100.0 * tau.sqrt();
    let price = |s: f64, g: &Leg, left: f64| {
        let call = g.kind == Kind::Upper;
        match left > 0.0 {
            true => est.price(s, g.strike, left, vix, call).max(0.0),
            false => (if call { s - g.strike } else { g.strike - s }).max(0.0),
        }
    };
    let mut best = f64::NEG_INFINITY;
    for z in -30..=30 {
        let s = spot * (sd * z as f64 / 10.0).exp();
        for left in [tau, tau / 2.0, 0.0] {
            best = best.max(b.legs.iter().map(|g| (g.side * g.units) as f64 * (price(s, g, left) - g.entry)).sum());
        }
    }
    best
}

#[test]
#[ignore = "run by the tests above, one process an index"]
fn one_index() {
    let Ok(key) = std::env::var(INDEX) else { return };
    let u = underlyings::set_active(&key).unwrap();
    let level = match u.key { "nifty" => 25_900.0, "sensex" => 83_000.0, "banknifty" => 62_000.0, "finnifty" => 28_400.0, _ => 14_300.0 };
    let expiry = NaiveDate::from_ymd_opt(2026, 12, 29).unwrap();
    let days: Vec<NaiveDate> = (0..330).rev().map(|k| sessions_before(NaiveDate::from_ymd_opt(2026, 12, 4).unwrap(), k)).collect();
    let (est, clock, cfg) = (OptionEstimator::load().unwrap(), TradingClock::with_days(&days), Settings::default());
    let (mut mended, mut built) = (BTreeSet::new(), 0);
    for vix in [10.0, 14.0, 20.0, 30.0] {
        for back in [0, 1, 3, 7, 15] {
            for off in [0.0, 0.3, 0.5] {
                let spot = level + off * u.strike_step;
                let now = sessions_before(expiry, back).and_time(NaiveTime::from_hms_opt(11, 0, 0).unwrap());
                let tau = clock.tau(now, expiry);
                let mut frame = ChainFrame::new(localize_naive(now, &cfg), spot);
                frame.vix = vix;
                for k in -60..=60 {
                    let strike = u.round_strike(spot) + k as f64 * u.strike_step;
                    for call in [true, false] {
                        let p = est.price(spot, strike, tau, vix, call);
                        if p >= 0.5 {
                            let mut r = ChainRow::new(expiry, strike, if call { Kind::Upper } else { Kind::Lower });
                            (r.ltp, r.bid, r.ask, r.volume) = (p, p * 0.995, p * 1.005, 1000.0);
                            frame.rows.push(r);
                        }
                    }
                }
                let priced = quant::pricing::price_chain_arc(Arc::new(frame.clone()), &cfg, Some(frame.ts), "black-76").unwrap();
                for (name, tpl) in FULL_LIBRARY.iter() {
                    let Ok(b) = build(tpl, &priced, Some(expiry), 1, Some(u.lot), "mid", &cfg) else { continue };
                    let (now_, before) = (al::rr_exit(&b, 2.0).unwrap(), al::trained_levels(&b, 2.0).unwrap());
                    let at = format!("{key} {name}, VIX {vix}, {back} sessions left: {before:?} {now_:?}");
                    built += 1;
                    if !(FALLING.contains(&name.as_str()) && b.net_premium() > 0.0) {
                        assert_eq!(now_, before, "{at}");
                        continue;
                    }
                    let (Some((risk, target)), Some((old, _))) = (now_, before) else {
                        assert!(before.is_none(), "it dropped out: {at}");
                        continue;
                    };
                    let floor = al::min_risk_points() * u.lot as f64;
                    assert_eq!(target, 2.0 * risk, "{at}");
                    assert!((risk - (0.25 * b.net_premium()).max(floor)).abs() < 1e-6, "{at}");
                    assert!(old > 20.0 * risk, "{at}");
                    // on the last two days even half of a small credit's smallest target can take a rare move
                    if back >= 3 {
                        let best = best_in_reach(&b, &est, spot, tau, vix) * u.lot as f64;
                        assert!(target <= best, "{at}, best {best}");
                    }
                    mended.insert(name.as_str());
                }
            }
        }
    }
    assert!(built > 3_000, "{built}");
    assert!(mended.contains("bull_put_ladder") && mended.contains("synthetic_short"), "{key}: {mended:?}");
}

/// One lot of a ladder on made-up prices: over 4 lakh of risk and 8 lakh of target before.
#[test]
fn a_put_ladder_aims_for_its_credit() {
    let e = NaiveDate::from_ymd_opt(2026, 12, 29).unwrap();
    let leg = |x: f64, side: i64, px: f64| Leg::new(Kind::Lower, x, e, side, 1, px, 0.14);
    let tpl = &FULL_LIBRARY["bull_put_ladder"];
    let b = StrategyBuild {
        key: tpl.key.clone(),
        title: tpl.title.clone(),
        legs: vec![leg(14_200.0, -1, 200.0), leg(14_100.0, 1, 40.0), leg(14_000.0, 1, 20.0)],
        multiple: 120,
        exit: tpl.exit.clone(),
        defined_risk: true,
        spot_at_build: 14_170.0,
        futures_at_build: 14_170.0,
        built_at: None,
    };
    assert_eq!(b.net_premium(), 140.0 * 120.0);
    let (old, _) = al::trained_levels(&b, 2.0).unwrap().unwrap();
    assert!(old > 400_000.0, "{old}");
    assert_eq!(al::rr_exit(&b, 2.0).unwrap(), Some((35.0 * 120.0, 70.0 * 120.0)));
}
