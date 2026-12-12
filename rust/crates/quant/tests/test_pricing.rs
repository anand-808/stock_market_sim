//! tests/test_pricing.py
mod common;

use common::*;
use dcore::model::{finite, Kind};
use quant::pricing::*;

const RATE: f64 = 0.065;
const FWD: f64 = 24000.0;
const KINDS: [Kind; 2] = [Kind::Upper, Kind::Lower];

fn approx(a: f64, b: f64, rel: f64, abs: f64) -> bool {
    (a - b).abs() <= abs.max(rel * b.abs())
}

/// pytest.approx default: rel 1e-6, abs 1e-12.
fn close(a: f64, b: f64) -> bool {
    approx(a, b, 1e-6, 1e-12)
}

#[test]
fn black_76_iv_round_trip() {
    let mut solved_count = 0;
    for kind in KINDS {
        for ratio in [0.9, 0.97, 1.0, 1.03, 1.1] {
            for tau in [2.0 / 365.0, 30.0 / 365.0, 0.5] {
                for iv in [0.08, 0.15, 0.4, 1.5] {
                    let strike = FWD * ratio;
                    let price = black_76_value(FWD, strike, tau, iv, RATE, kind);
                    let floor = (-RATE * tau).exp() * (if kind == Kind::Upper { FWD - strike } else { strike - FWD }).max(0.0);
                    if price - floor < 1e-6 {
                        continue; // no time value left to solve from
                    }
                    let solved = solve_iv(price, FWD, strike, tau, RATE, kind);
                    assert!(finite(solved));
                    assert!(approx(black_76_value(FWD, strike, tau, solved, RATE, kind), price, 0.0, 1e-7));
                    if black_76_greeks(FWD, strike, tau, iv, RATE, kind, 365.0).vega > 1e-4 {
                        assert!(approx(solved, iv, 1e-5, 0.0), "{kind:?} {ratio} {tau} {iv}: {solved}");
                    }
                    solved_count += 1;
                }
            }
        }
    }
    assert!(solved_count > 80);
}

#[test]
fn black_scholes_iv_round_trip() {
    for kind in KINDS {
        for strike in [22000.0, 23800.0, 24000.0, 24250.0, 26000.0] {
            let (spot, tau, iv, yld) = (23900.0, 20.0 / 365.0, 0.14, 0.012);
            let price = black_scholes_value(spot, strike, tau, iv, RATE, yld, kind);
            let fwd = spot * ((RATE - yld) * tau).exp();
            let solved = solve_iv(price, fwd, strike, tau, RATE, kind);
            assert!(approx(solved, iv, 1e-6, 0.0));
        }
    }
}

#[test]
fn unsolvable_prices_return_nan() {
    let tau = 10.0 / 365.0;
    let floor = (-RATE * tau).exp() * (FWD - 23500.0);
    assert!(solve_iv(floor - 1.0, FWD, 23500.0, tau, RATE, Kind::Upper).is_nan());
    assert!(solve_iv(FWD * 1.01, FWD, 23500.0, tau, RATE, Kind::Upper).is_nan());
    assert!(solve_iv(-1.0, FWD, 24000.0, tau, RATE, Kind::Lower).is_nan());
    assert!(solve_iv(100.0, FWD, 24000.0, 0.0, RATE, Kind::Lower).is_nan());
}

fn assert_greeks_match(analytic: Greeks, numeric: Greeks) {
    assert!(approx(analytic.delta, numeric.delta, 0.0, 1e-6));
    assert!(approx(analytic.gamma, numeric.gamma, 1e-3, 1e-9));
    assert!(approx(analytic.theta, numeric.theta, 1e-4, 1e-6));
    assert!(approx(analytic.vega, numeric.vega, 1e-5, 1e-8));
}

#[test]
fn black_76_greeks_match_finite_difference() {
    for kind in KINDS {
        for strike in [23000.0, 24000.0, 25200.0] {
            for tau in [3.0 / 365.0, 45.0 / 365.0] {
                let iv = 0.16;
                let analytic = black_76_greeks(FWD, strike, tau, iv, RATE, kind, 365.0);
                let numeric = finite_difference_greeks(|f, t, v| black_76_value(f, strike, t, v, RATE, kind), FWD, tau, iv, 365.0, 1e-4);
                assert_greeks_match(analytic, numeric);
            }
        }
    }
}

#[test]
fn black_scholes_greeks_match_finite_difference() {
    for kind in KINDS {
        for strike in [23000.0, 24000.0, 25200.0] {
            let (spot, tau, iv, yld) = (23950.0, 12.0 / 365.0, 0.18, 0.01);
            let analytic = black_scholes_greeks(spot, strike, tau, iv, RATE, yld, kind, 365.0);
            let numeric = finite_difference_greeks(|s, t, v| black_scholes_value(s, strike, t, v, RATE, yld, kind), spot, tau, iv, 365.0, 1e-4);
            assert_greeks_match(analytic, numeric);
        }
    }
}

#[test]
fn black_scholes_equals_black_76_on_carried_futures() {
    for kind in KINDS {
        let (spot, strike, tau, iv, yld) = (23800.0, 24100.0, 25.0 / 365.0, 0.13, 0.015);
        let fwd = spot * ((RATE - yld) * tau).exp();
        assert!(approx(black_scholes_value(spot, strike, tau, iv, RATE, yld, kind), black_76_value(fwd, strike, tau, iv, RATE, kind), 0.0, 1e-9));
        let cf = black_scholes_greeks(spot, strike, tau, iv, RATE, yld, kind, 365.0);
        let sg = black_76_greeks(fwd, strike, tau, iv, RATE, kind, 365.0);
        assert!(approx(cf.delta, sg.delta * fwd / spot, 1e-9, 0.0));
        assert!(approx(cf.vega, sg.vega, 1e-9, 0.0));
    }
}

#[test]
fn upper_lower_parity() {
    let (strike, tau, iv) = (24300.0, 9.0 / 365.0, 0.2);
    let diff = black_76_value(FWD, strike, tau, iv, RATE, Kind::Upper) - black_76_value(FWD, strike, tau, iv, RATE, Kind::Lower);
    assert!(approx(diff, (-RATE * tau).exp() * (FWD - strike), 0.0, 1e-9));
}

#[test]
fn expiry_value_is_intrinsic() {
    assert!(close(black_76_value(FWD, 23900.0, 0.0, 0.2, RATE, Kind::Upper), 100.0));
    assert_eq!(black_76_value(FWD, 23900.0, 0.0, 0.2, RATE, Kind::Lower), 0.0);
    let sens = black_76_greeks(FWD, 23900.0, 0.0, 0.2, RATE, Kind::Upper, 365.0);
    assert!(sens.delta == 1.0 && sens.gamma == 0.0);
}

#[test]
fn iv_smile_recovers_quadratic() {
    let (fwd, coeffs) = (24000.0, [2.5, -0.5, 0.13]);
    let strikes: Vec<f64> = (-5..6).map(|x| fwd * (1.0 + x as f64 / 100.0)).collect();
    let ivs: Vec<f64> = strikes.iter().map(|n| coeffs[0] * (n / fwd).ln().powi(2) + coeffs[1] * (n / fwd).ln() + coeffs[2]).collect();
    let curve = IVSmile::fit(None, &strikes, &ivs, fwd, 0.05, 2, None, 1e-4, 5.0).unwrap();
    assert!(curve.rmse < 1e-10);
    for (c, w) in curve.coeffs.iter().zip(coeffs) {
        assert!(approx(*c, w, 1e-8, 0.0));
    }
    assert!(close(curve.iv_at(fwd), 0.13));
    assert!(curve.asymmetry_pct(0.02) > 0.0); // negative slope term: lower side richer
}

#[test]
fn parity_futures_on_synthetic() {
    let cfg = cfg();
    let expiry = PRICED.nearest_expiry().unwrap();
    let expected = FRAME.spot * (cfg.carry_rate * PRICED.taus[&expiry]).exp();
    let got = parity_futures(&FRAME.rows_for(expiry, None), FRAME.spot, PRICED.taus[&expiry], cfg.carry_rate, 3);
    assert!(approx(got, expected, 0.0, 0.2));
}

/// Step 2 done-when: model values match chain values after solving IV.
#[test]
fn chain_model_values_match_market_after_solving_iv() {
    let cfg = cfg();
    let mut checked = 0;
    for expiry in PRICED.expiries() {
        for p in PRICED.rows_of(expiry, None) {
            if !finite(p.iv) {
                continue;
            }
            let model = black_76_value(p.futures, p.strike(), p.tau, p.iv, cfg.carry_rate, p.kind());
            assert!(approx(model, p.market_value, 0.0, 1e-6));
            checked += 1;
        }
    }
    assert!(checked > 100);
}

#[test]
fn chain_curve_gap_small_near_center() {
    let expiry = PRICED.nearest_expiry().unwrap();
    let curve = &PRICED.curves[&expiry];
    assert!(curve.rmse < 0.001);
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
            assert!(approx(p.iv, p.row.iv, 0.0, 0.002));
        }
    }
}

#[test]
fn scenario_grid_shape_and_spot_point() {
    let grid = scenario_grid_default(Kind::Upper, 24000.0, FWD, 20.0 / 365.0, 0.14, RATE);
    assert_eq!(grid.moves_pct, vec![-3.0, -2.0, -1.0, 0.0, 1.0, 2.0, 3.0]);
    assert_eq!(grid.rows.len(), 5 * 3);
    let base = grid.rows.iter().find(|r| r.days == 0.0 && r.iv_shift == 0.0).unwrap();
    assert!(close(base.values[3], black_76_value(FWD, 24000.0, 20.0 / 365.0, 0.14, RATE, Kind::Upper)));
    let later = grid.rows.iter().find(|r| r.days == 5.0 && r.iv_shift == 0.0).unwrap();
    assert!(later.values[3] < base.values[3]); // theta over the hold
    let mut sorted = base.values.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    assert_eq!(base.values, sorted); // upper profits as the spot rises
}

#[test]
fn holding_decay_cost_is_theta_over_the_window() {
    let cost = holding_decay_cost(Kind::Lower, 24000.0, FWD, 10.0 / 365.0, 0.15, RATE, 3.0, 365.0);
    let expected = black_76_value(FWD, 24000.0, 10.0 / 365.0, 0.15, RATE, Kind::Lower) - black_76_value(FWD, 24000.0, 7.0 / 365.0, 0.15, RATE, Kind::Lower);
    assert!(close(cost, expected) && cost > 0.0);
}

#[test]
fn implied_move_from_the_straddle() {
    let expiry = PRICED.nearest_expiry().unwrap();
    let full = implied_move(&PRICED, expiry, None);
    let strike = PRICED.central_strike(expiry);
    let market = PRICED.row(expiry, strike, Kind::Upper).unwrap().market_value + PRICED.row(expiry, strike, Kind::Lower).unwrap().market_value;
    assert!(close(full.points, market));
    assert!(close(full.pct, market / PRICED.frame.spot * 100.0));
    let day = implied_move(&PRICED, expiry, Some(1.0));
    assert!(0.0 < day.points && day.points < full.points);
}

#[test]
fn percentile_rank_counts_ties_half() {
    assert!(close(percentile_rank(5.0, &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0]), 45.0));
    assert_eq!(percentile_rank(11.0, &(0..10).map(|i| i as f64).collect::<Vec<_>>()), 100.0);
    assert!(percentile_rank(1.0, &[]).is_nan());
}

// Not ported: test_atm_iv_history (needs the telemetry store and history.py, other crates).
