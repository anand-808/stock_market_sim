//! Port of tests/test_strategies.py.
mod common;

use common::*;
use dcore::model::{finite, Kind};
use std::collections::BTreeSet;
use strat::strategies::*;

const M: i64 = 75;

fn h() -> chrono::NaiveDate {
    day("2026-12-02")
}

fn make(legs: Vec<Leg>, key: &str, defined: bool) -> StrategyBuild {
    StrategyBuild {
        key: key.into(),
        title: key.into(),
        legs,
        multiple: M,
        exit: LIBRARY["short_straddle"].exit,
        defined_risk: defined,
        spot_at_build: 24000.0,
        futures_at_build: 24010.0,
        built_at: None,
    }
}

fn comp(kind: Kind, strike: f64, side: i64, entry: f64) -> Leg {
    Leg::new(kind, strike, h(), side, 1, entry, 0.13)
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-6 * b.abs().max(1.0)
}

fn all_close(a: &[f64], b: &[f64]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| close(*x, *y))
}

fn straddle() -> StrategyBuild {
    make(vec![comp(Kind::Upper, 24100.0, INVERSE, 120.0), comp(Kind::Lower, 24100.0, INVERSE, 110.0)], "custom", false)
}

#[test]
fn short_straddle_exact_numbers() {
    let b = straddle();
    assert!(close(b.net_premium(), 230.0 * M as f64));
    assert!(all_close(&breakevens(&b).unwrap(), &[23870.0, 24330.0]));
    let (max_profit, max_loss) = extremes(&b).unwrap();
    assert!(close(max_profit, 230.0 * M as f64));
    assert_eq!(max_loss, f64::NEG_INFINITY);
    assert!(close(payoff_at_expiry(&b, &[24100.0])[0], 230.0 * M as f64));
    assert!(close(payoff_at_expiry(&b, &[24500.0])[0], (230.0 - 400.0) * M as f64));
}

#[test]
fn iron_condor_exact_numbers() {
    let b = make(
        vec![
            comp(Kind::Upper, 24300.0, INVERSE, 40.0),
            comp(Kind::Upper, 24500.0, DIRECT, 10.0),
            comp(Kind::Lower, 23700.0, INVERSE, 45.0),
            comp(Kind::Lower, 23500.0, DIRECT, 12.0),
        ],
        "custom",
        true,
    );
    let premium = (40.0 - 10.0 + 45.0 - 12.0) * M as f64;
    assert!(close(b.net_premium(), premium));
    let (max_profit, max_loss) = extremes(&b).unwrap();
    assert!(close(max_profit, premium));
    assert!(close(max_loss, premium - 200.0 * M as f64));
    assert!(all_close(&breakevens(&b).unwrap(), &[23700.0 - 63.0, 24300.0 + 63.0]));
}

#[test]
fn upside_and_bear_call_spreads() {
    let up = make(vec![comp(Kind::Lower, 23900.0, INVERSE, 55.0), comp(Kind::Lower, 23700.0, DIRECT, 15.0)], "custom", true);
    assert!(all_close(&breakevens(&up).unwrap(), &[23860.0]));
    let (p, l) = extremes(&up).unwrap();
    assert!(close(p, 40.0 * 75.0) && close(l, (40.0 - 200.0) * 75.0));
    let down = make(vec![comp(Kind::Upper, 24150.0, INVERSE, 42.0), comp(Kind::Upper, 24350.0, DIRECT, 7.0)], "custom", true);
    assert!(all_close(&breakevens(&down).unwrap(), &[24185.0]));
    let (p, l) = extremes(&down).unwrap();
    assert!(close(p, 35.0 * 75.0) && close(l, (35.0 - 200.0) * 75.0));
}

#[test]
fn single_leg_losses() {
    let lower = make(vec![comp(Kind::Lower, 23750.0, INVERSE, 20.0)], "custom", false);
    let (p, l) = extremes(&lower).unwrap();
    assert!(close(p, 20.0 * 75.0) && close(l, (20.0 - 23750.0) * 75.0));
    assert!(all_close(&breakevens(&lower).unwrap(), &[23730.0]));
    let upper = make(vec![comp(Kind::Upper, 24250.0, INVERSE, 20.0)], "custom", false);
    assert_eq!(extremes(&upper).unwrap().1, f64::NEG_INFINITY);
    assert!(all_close(&breakevens(&upper).unwrap(), &[24270.0]));
}

#[test]
fn held_straddle_has_unbounded_profit() {
    let b = make(vec![comp(Kind::Upper, 24000.0, DIRECT, 100.0), comp(Kind::Lower, 24000.0, DIRECT, 95.0)], "custom", false);
    let (max_profit, max_loss) = extremes(&b).unwrap();
    assert_eq!(max_profit, f64::INFINITY);
    assert!(close(max_loss, -195.0 * 75.0));
}

#[test]
fn payoff_today_converges_to_expiry() {
    let b = straddle();
    let grid: Vec<f64> = (0..).map(|i| 23525.0 + 50.0 * i as f64).take_while(|x| *x < 24700.0).collect();
    let today = payoff_today(&b, &grid, 1e-9, 0.065, &PayoffOpts { futures_ratio: Some(1.0), ..Default::default() });
    let expiry = payoff_at_expiry(&b, &grid);
    assert!(today.iter().zip(&expiry).all(|(a, e)| (a - e).abs() <= 1e-3 + 1e-6 * e.abs()));
}

#[test]
fn every_template_builds_and_describes() {
    let (p, c) = (priced(), cfg());
    let mut keys: Vec<&String> = LIBRARY.keys().collect();
    keys.sort();
    for key in keys {
        let t = &LIBRARY[key];
        let b = build_default(t, &p, &c).unwrap();
        assert_eq!(b.legs.len(), t.specs.len());
        assert_eq!(b.legs.iter().map(|l| l.side).collect::<Vec<_>>(), t.specs.iter().map(|s| s.side).collect::<Vec<_>>());
        assert!(b.legs.iter().all(|l| l.entry > 0.0 && finite(l.entry_iv)));
        let desc = describe(&b, &p, &c).unwrap();
        assert!(f(&desc["net_premium"]) > 0.0, "{key}");
        assert!(!desc["breakevens"].as_array().unwrap().is_empty());
        let (max_profit, max_loss) = extremes(&b).unwrap();
        assert_eq!(finite(max_loss), t.defined_risk || b.legs.iter().all(|l| l.kind == Kind::Lower), "{key}");
        assert!(close(max_profit, b.net_premium()));
        assert!(f(&desc["gd_now"]).abs() < 0.5 * M as f64, "{key}");
        assert!(f(&desc["margin"]["total"]) > 0.0);
    }
}

#[test]
fn strike_rules_on_synthetic() {
    let (p, c) = (priced(), cfg());
    let expiry = p.nearest_expiry().unwrap();
    let step = p.frame.strike_step(expiry, c.strike_step);
    let b = build_default(&LIBRARY["iron_condor"], &p, &c).unwrap();
    let (inner_upper, wing_upper, inner_lower, wing_lower) = (&b.legs[0], &b.legs[1], &b.legs[2], &b.legs[3]);
    assert!(close(wing_upper.strike - inner_upper.strike, 4.0 * step));
    assert!(close(inner_lower.strike - wing_lower.strike, 4.0 * step));
    let jac = p.row(expiry, inner_upper.strike, Kind::Upper).unwrap().sens.unwrap().delta;
    let best = p
        .rows_of(expiry, Some(Kind::Upper))
        .iter()
        .filter_map(|r| r.sens.map(|s| (s.delta - 0.20).abs()))
        .fold(f64::INFINITY, f64::min);
    assert!(close((jac - 0.20).abs(), best));

    let fwd = p.futures[&expiry];
    let spec = |kind, rule| vec![LegSpec::new(kind, INVERSE, rule, 1).unwrap()];
    let t = |specs| StrategyTemplate {
        key: "t".into(),
        title: "t".into(),
        specs,
        exit: LIBRARY["short_straddle"].exit,
        defined_risk: false,
        family: "selling".into(),
        expiry_rule: None,
    };
    let by_points = t(spec(Kind::Upper, StrikeRule::by_distance_points(210.0)));
    let strike = build_default(&by_points, &p, &c).unwrap().legs[0].strike;
    assert!((strike - (fwd + 210.0)).abs() <= step / 2.0);
    let at_wall = t(spec(Kind::Upper, StrikeRule::at_chain_level("call_wall", 0.0).unwrap()));
    let wall_strike = build_default(&at_wall, &p, &c).unwrap().legs[0].strike;
    let rows = p.frame.rows_for(expiry, Some(Kind::Upper));
    let mut top = rows[0];
    for r in &rows {
        if r.oi > top.oi {
            top = r;
        }
    }
    assert_eq!(wall_strike, top.strike);
}

#[test]
fn iron_butterfly_is_centered() {
    let (p, c) = (priced(), cfg());
    let b = build_default(&LIBRARY["iron_butterfly"], &p, &c).unwrap();
    let expiry = p.nearest_expiry().unwrap();
    assert_eq!(b.legs[0].strike, b.legs[1].strike);
    assert_eq!(b.legs[0].strike, p.central_strike(expiry));
}

#[test]
fn template_round_trip() {
    for t in LIBRARY.values().cloned().chain([make_single_leg(Kind::Upper, 0.1)]) {
        assert_eq!(template_from_dict(&template_to_dict(&t)).unwrap(), t);
    }
}

#[test]
fn bad_rules_rejected() {
    assert!(StrikeRule::new("sideways", 0.0, None, None).is_err());
    assert!(StrikeRule::new("steps_from", 2.0, None, None).is_err());
    assert!(StrikeRule::at_chain_level("somewhere", 0.0).is_err());
    assert!(LegSpec::new(Kind::Upper, 0, StrikeRule::central(), 1).is_err());
}

#[test]
fn margin_defined_risk_below_open_risk() {
    let (p, c) = (priced(), cfg());
    let expiry = p.nearest_expiry().unwrap();
    let (tau, spot) = (p.taus[&expiry], p.frame.spot);
    let open_risk = margin_estimate(&build_default(&LIBRARY["short_strangle"], &p, &c).unwrap(), spot, tau, p.rate, &c, None);
    let constrained = build_default(&LIBRARY["iron_condor"], &p, &c).unwrap();
    let defined = margin_estimate(&constrained, spot, tau, p.rate, &c, None);
    assert!(defined.total < open_risk.total);
    assert_eq!(defined.exposure, 0.0);
    assert!(defined.scan_loss <= extremes(&constrained).unwrap().1.abs() + 1e-6);
}

#[test]
fn exit_levels_of_builds() {
    use chrono::Timelike;
    let (p, c) = (priced(), cfg());
    let b = build_default(&LIBRARY["short_straddle"], &p, &c).unwrap();
    let levels = exit_levels(&b, &c).unwrap();
    assert!(close(levels.sl_gd, -0.5 * b.net_premium()));
    assert!(close(levels.target_gd, 0.5 * b.net_premium()));
    assert_eq!((levels.time_exit.hour(), levels.time_exit.minute()), (15, 0));
    let capped = build_default(&LIBRARY["iron_butterfly"], &p, &c).unwrap();
    assert!(exit_levels(&capped, &c).unwrap().sl_gd >= extremes(&capped).unwrap().1);
}

// ---- step 19: buying strategy library -----------------------------------------------------

#[test]
fn every_buying_template_builds() {
    let (p, c) = (priced(), cfg());
    for (key, t) in BUYING_LIBRARY.iter() {
        let b = build_default(t, &p, &c).unwrap();
        assert!(t.family == "buying" && side_of(&b) == "buying", "{key}");
        let paid = -b.net_premium();
        assert!(paid > 0.0);
        let (_, max_loss) = extremes(&b).unwrap();
        assert!(close(max_loss, -paid));
        let desc = describe(&b, &p, &c).unwrap();
        assert_eq!(desc["side"], "buying");
        assert!(close(f(&desc["cost_estimate"]["premium_paid"]), paid));
        assert!(f(&desc["max_loss_with_costs"]) < max_loss);
        assert!(!desc["breakevens"].as_array().unwrap().is_empty());
        assert!(b.legs.iter().all(|l| l.side == DIRECT));
        assert_eq!(f(&desc["margin"]["total"]), 0.0);
    }
}

#[test]
fn same_code_prices_futures_and_short_straddle_with_signs_reversed() {
    let inv = straddle();
    let fwd = make(vec![comp(Kind::Upper, 24100.0, DIRECT, 120.0), comp(Kind::Lower, 24100.0, DIRECT, 110.0)], "fwd", false);
    let grid: Vec<f64> = (0..25).map(|i| 23500.0 + 50.0 * i as f64).collect();
    let neg = |v: Vec<f64>| v.into_iter().map(|x| -x).collect::<Vec<_>>();
    assert!(all_close(&payoff_at_expiry(&fwd, &grid), &neg(payoff_at_expiry(&inv, &grid))));
    let o = PayoffOpts::default();
    assert!(all_close(&payoff_today(&fwd, &grid, 0.01, 0.065, &o), &neg(payoff_today(&inv, &grid, 0.01, 0.065, &o))));
    assert_eq!(breakevens(&fwd).unwrap(), breakevens(&inv).unwrap());
    let (inv_profit, inv_loss) = extremes(&inv).unwrap();
    let (fwd_profit, fwd_loss) = extremes(&fwd).unwrap();
    assert!(close(fwd_loss, -inv_profit) && fwd_profit == -inv_loss && fwd_profit == f64::INFINITY);
    assert!(close(fwd.net_premium(), -inv.net_premium()));
}

#[test]
fn strike_styles() {
    let (p, c) = (priced(), cfg());
    let expiry = p.nearest_expiry().unwrap();
    for (style, aim) in STRIKE_STYLES {
        let b = build_default(&with_strike_style(&BUYING_LIBRARY["long_call"], style).unwrap(), &p, &c).unwrap();
        let jac = p.row(expiry, b.legs[0].strike, Kind::Upper).unwrap().sens.unwrap().delta;
        let best = p
            .rows_of(expiry, Some(Kind::Upper))
            .iter()
            .filter_map(|r| r.sens.map(|s| (s.delta - aim).abs()))
            .fold(f64::INFINITY, f64::min);
        assert!(close((jac - aim).abs(), best));
    }
    assert!(with_strike_style(&BUYING_LIBRARY["long_call"], "anywhere").is_err());
}

#[test]
fn expiry_rule() {
    let p = priced();
    let expiries: Vec<_> = p.expiries().into_iter().filter(|h| p.taus[h] > 0.0).collect();
    assert_eq!(pick_expiry(&p, BUYING_LIBRARY["long_call"].expiry_rule.as_ref()), Some(expiries[0]));
    let carry = with_holding(&BUYING_LIBRARY["long_call"], "btst", None).unwrap();
    let first_days = p.taus[&expiries[0]] * 365.0;
    let expected = if first_days >= 3.0 { expiries[0] } else { expiries[1] };
    assert_eq!(pick_expiry(&p, carry.expiry_rule.as_ref()), Some(expected));
}

#[test]
fn payoff_after_days() {
    let (p, c) = (priced(), cfg());
    let b = build_default(&BUYING_LIBRARY["long_straddle"], &p, &c).unwrap();
    let tau = p.taus[&b.expiry().unwrap()];
    let a = p.frame.spot;
    let today = payoff_today(&b, &[a], tau, p.rate, &PayoffOpts::default());
    assert!(all_close(&payoff_after(&b, &[a], 0.0, tau, p.rate, None, None, 365.0), &today));
    assert!(payoff_after(&b, &[a], 1.0, tau, p.rate, None, None, 365.0)[0] < today[0]);
}

#[test]
fn cost_estimate_and_full_library_round_trip() {
    let (p, c) = (priced(), cfg());
    let b = build_default(&BUYING_LIBRARY["long_call"], &p, &c).unwrap();
    let est = cost_estimate(&b, None);
    assert!(close(est.total, est.premium_paid + est.round_trip_costs) && est.round_trip_costs > 0.0);
    for t in FULL_LIBRARY.values() {
        assert_eq!(&template_from_dict(&template_to_dict(t)).unwrap(), t);
    }
    let set = |it: Vec<&String>| it.into_iter().cloned().collect::<BTreeSet<String>>();
    let mut union = set(LIBRARY.keys().collect());
    union.extend(set(BUYING_LIBRARY.keys().collect()));
    let core = union.clone();
    union.extend(set(MORE_LIBRARY.keys().collect()));
    union.extend(set(EXTRA_LIBRARY.keys().collect()));
    assert_eq!(set(FULL_LIBRARY.keys().collect()), union);
    assert_eq!(FULL_LIBRARY.len(), 61);
    assert_eq!(CORE_KEYS.iter().cloned().collect::<BTreeSet<_>>(), core);
    let info: BTreeSet<String> = STRATEGY_INFO.iter().map(|(k, _, _)| k.to_string()).collect();
    assert_eq!(info, set(FULL_LIBRARY.keys().collect()));
    assert!(STRATEGY_INFO.iter().all(|(_, o, _)| OUTLOOKS.contains(o)));
}

// ---- strategies from the Options Industry Council's list --------------------------------------------

/// (key, capped profit, capped loss, expected credit (+1) or debit (-1) or either (0)).
const SHAPES: [(&str, bool, bool, i32); 50] = [
    ("short_call", true, false, 1), ("short_call_butterfly", true, true, 1), ("short_put_butterfly", true, true, 1),
    ("short_ratio_call_spread", true, false, 0), ("short_ratio_put_spread", true, false, 0),
    ("synthetic_short", false, false, 0), ("bull_call_spread", true, true, -1), ("bear_put_spread", true, true, -1),
    ("double_bull_spread", true, true, 0), ("double_bear_spread", true, true, 0),
    ("call_ratio_backspread", false, true, 0), ("put_ratio_backspread", false, true, 0),
    ("synthetic_long", false, false, 0), ("long_call_butterfly", true, true, -1), ("long_put_butterfly", true, true, -1),
    ("long_call_condor", true, true, -1), ("long_put_condor", true, true, -1), ("long_iron_butterfly", true, true, -1),
    ("long_iron_condor", true, true, -1),
    ("bull_call_ladder", true, false, -1), ("bear_call_ladder", false, true, 1), ("bear_put_ladder", true, false, -1),
    ("bull_put_ladder", false, true, 1), ("long_box", true, true, -1), ("short_box", true, true, 1),
    ("short_call_condor", true, true, 1), ("short_put_condor", true, true, 1), ("long_guts", false, true, -1),
    ("short_guts", true, false, 1), ("range_forward", false, false, 0), ("risk_reversal", false, false, 0),
    ("strap", false, true, -1), ("strip", false, true, -1), ("bull_condor", true, true, -1),
    ("bear_condor", true, true, -1), ("bull_butterfly", true, true, -1), ("bear_butterfly", true, true, -1),
    ("double_plateau", true, true, -1), ("batman", true, false, 1), ("jade_lizard", true, false, 1),
    ("reverse_jade_lizard", true, false, 1), ("big_lizard", true, false, 1),
    ("call_broken_wing_butterfly", true, true, 0), ("put_broken_wing_butterfly", true, true, 0),
    ("call_christmas_tree", true, true, -1), ("put_christmas_tree", true, true, -1),
    ("bull_seagull", true, false, 0), ("bear_seagull", true, false, 0), ("call_zebra", false, true, -1),
    ("put_zebra", false, true, -1),
];

#[test]
fn more_strategies_build_with_their_textbook_shape() {
    let (p, c) = (priced(), cfg());
    for (key, capped_profit, capped_loss, sign) in SHAPES {
        let t = &FULL_LIBRARY[key];
        let b = build_default(t, &p, &c).unwrap();
        let strikes: BTreeSet<i64> = b.legs.iter().map(|l| l.strike as i64).collect();
        let (lo, hi) = (*strikes.first().unwrap() as f64, *strikes.last().unwrap() as f64);
        let far = payoff_at_expiry(&b, &[lo * 0.7, lo * 0.8, hi * 1.2, hi * 1.3]);
        let (left_flat, right_flat) = ((far[0] - far[1]).abs() < 1e-6, (far[2] - far[3]).abs() < 1e-6);
        if capped_profit && capped_loss {
            assert!(left_flat && right_flat, "{key}");
        }
        let (max_profit, max_loss) = extremes(&b).unwrap();
        assert!((max_profit < 1e7) == capped_profit || !capped_profit, "{key}");
        if capped_loss {
            assert!(max_loss > -1e6 && t.defined_risk, "{key}");
        } else {
            assert!(!t.defined_risk, "{key}");
        }
        if sign != 0 {
            assert_eq!(b.net_premium() > 0.0, sign > 0, "{key}");
            if EXTRA_LIBRARY.contains_key(key) {
                assert_eq!(t.family, if sign > 0 { "selling" } else { "buying" }, "{key}");
            }
        }
        assert!(b.legs.len() == t.specs.len() && b.legs.iter().all(|l| l.units >= 1));
    }
}

#[test]
fn butterflies_and_condors_peak_in_the_middle_and_wings_mirror() {
    let (p, c) = (priced(), cfg());
    let long_fly = build_default(&MORE_LIBRARY["long_call_butterfly"], &p, &c).unwrap();
    let short_fly = build_default(&MORE_LIBRARY["short_call_butterfly"], &p, &c).unwrap();
    let strikes: BTreeSet<i64> = long_fly.legs.iter().map(|l| l.strike as i64).collect();
    let mid = *strikes.iter().nth(1).unwrap() as f64;
    let grid = [mid - 400.0, mid, mid + 400.0];
    let (lp, sp) = (payoff_at_expiry(&long_fly, &grid), payoff_at_expiry(&short_fly, &grid));
    assert!(lp[1] > lp[0] && lp[1] > lp[2]);
    assert!(sp[1] < sp[0] && sp[1] < sp[2]);
    let r6 = |x: f64| (x * 1e6).round() / 1e6;
    assert_eq!(lp.iter().map(|x| r6(*x)).collect::<Vec<_>>(), sp.iter().map(|x| r6(-*x)).collect::<Vec<_>>());
    let ratio = build_default(&MORE_LIBRARY["call_ratio_backspread"], &p, &c).unwrap();
    let mut units: Vec<i64> = ratio.legs.iter().map(|l| l.units).collect();
    units.sort();
    assert_eq!(units, vec![1, 2]);
}

#[test]
fn every_listed_strategy_has_a_shape_test_and_box_is_worth_the_gap() {
    let (p, c) = (priced(), cfg());
    let shaped: BTreeSet<&str> = SHAPES.iter().map(|s| s.0).collect();
    let listed: BTreeSet<&str> = MORE_LIBRARY.keys().chain(EXTRA_LIBRARY.keys()).map(|k| k.as_str()).collect();
    assert_eq!(shaped, listed);
    let bx = build_default(&EXTRA_LIBRARY["long_box"], &p, &c).unwrap();
    let k: Vec<f64> = bx.legs.iter().map(|l| l.strike as i64).collect::<BTreeSet<_>>().into_iter().map(|x| x as f64).collect();
    let pay = payoff_at_expiry(&bx, &[k[0] - 500.0, (k[0] + k[1]) / 2.0, k[1] + 500.0]);
    let (mx, mn) = pay.iter().fold((f64::MIN, f64::MAX), |(a, b), x| (a.max(*x), b.min(*x)));
    assert!(mx - mn < 1e-6);
    let tree = build_default(&EXTRA_LIBRARY["call_christmas_tree"], &p, &c).unwrap();
    let mut units: Vec<i64> = tree.legs.iter().map(|l| l.units).collect();
    units.sort();
    assert_eq!(units, vec![1, 2, 3]);
}
