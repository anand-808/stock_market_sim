import math

import pytest

from optionselling.model import Kind, finite
from optionselling.pricing import (
    IVSmile,
    black_scholes_greeks,
    black_scholes_value,
    finite_difference_greeks,
    parity_futures,
    solve_iv,
    black_76_greeks,
    black_76_value,
)

RATE = 0.065
FWD = 24000.0
KINDS = (Kind.UPPER, Kind.LOWER)


@pytest.mark.parametrize("kind", KINDS)
@pytest.mark.parametrize("strike_ratio", [0.9, 0.97, 1.0, 1.03, 1.1])
@pytest.mark.parametrize("tau", [2 / 365, 30 / 365, 0.5])
@pytest.mark.parametrize("iv", [0.08, 0.15, 0.4, 1.5])
def test_black_76_iv_round_trip(kind, strike_ratio, tau, iv):
    strike = FWD * strike_ratio
    price = black_76_value(FWD, strike, tau, iv, RATE, kind)
    floor = math.exp(-RATE * tau) * max((FWD - strike) if kind is Kind.UPPER else (strike - FWD), 0.0)
    if price - floor < 1e-6:
        pytest.skip("no time value left to solve from")
    solved = solve_iv(price, FWD, strike, tau, RATE, kind)
    assert finite(solved)
    assert black_76_value(FWD, strike, tau, solved, RATE, kind) == pytest.approx(price, abs=1e-7)
    if black_76_greeks(FWD, strike, tau, iv, RATE, kind).vega > 1e-4:
        assert solved == pytest.approx(iv, rel=1e-5)


@pytest.mark.parametrize("kind", KINDS)
@pytest.mark.parametrize("strike", [22000.0, 23800.0, 24000.0, 24250.0, 26000.0])
def test_black_scholes_iv_round_trip(kind, strike):
    spot, tau, iv, yld = 23900.0, 20 / 365, 0.14, 0.012
    price = black_scholes_value(spot, strike, tau, iv, RATE, yld, kind)
    fwd = spot * math.exp((RATE - yld) * tau)
    solved = solve_iv(price, fwd, strike, tau, RATE, kind)
    assert solved == pytest.approx(iv, rel=1e-6)


def test_unsolvable_prices_return_nan():
    tau = 10 / 365
    floor = math.exp(-RATE * tau) * (FWD - 23500.0)
    assert math.isnan(solve_iv(floor - 1.0, FWD, 23500.0, tau, RATE, Kind.UPPER))
    assert math.isnan(solve_iv(FWD * 1.01, FWD, 23500.0, tau, RATE, Kind.UPPER))
    assert math.isnan(solve_iv(-1.0, FWD, 24000.0, tau, RATE, Kind.LOWER))
    assert math.isnan(solve_iv(100.0, FWD, 24000.0, 0.0, RATE, Kind.LOWER))


@pytest.mark.parametrize("kind", KINDS)
@pytest.mark.parametrize("strike", [23000.0, 24000.0, 25200.0])
@pytest.mark.parametrize("tau", [3 / 365, 45 / 365])
def test_black_76_greeks_match_finite_difference(kind, strike, tau):
    iv = 0.16
    analytic = black_76_greeks(FWD, strike, tau, iv, RATE, kind)
    numeric = finite_difference_greeks(
        lambda f, t, v: black_76_value(f, strike, t, v, RATE, kind), FWD, tau, iv
    )
    assert analytic.delta == pytest.approx(numeric.delta, abs=1e-6)
    assert analytic.gamma == pytest.approx(numeric.gamma, rel=1e-3, abs=1e-9)
    assert analytic.theta == pytest.approx(numeric.theta, rel=1e-4, abs=1e-6)
    assert analytic.vega == pytest.approx(numeric.vega, rel=1e-5, abs=1e-8)


@pytest.mark.parametrize("kind", KINDS)
@pytest.mark.parametrize("strike", [23000.0, 24000.0, 25200.0])
def test_black_scholes_greeks_match_finite_difference(kind, strike):
    spot, tau, iv, yld = 23950.0, 12 / 365, 0.18, 0.01
    analytic = black_scholes_greeks(spot, strike, tau, iv, RATE, yld, kind)
    numeric = finite_difference_greeks(
        lambda s, t, v: black_scholes_value(s, strike, t, v, RATE, yld, kind), spot, tau, iv
    )
    assert analytic.delta == pytest.approx(numeric.delta, abs=1e-6)
    assert analytic.gamma == pytest.approx(numeric.gamma, rel=1e-3, abs=1e-9)
    assert analytic.theta == pytest.approx(numeric.theta, rel=1e-4, abs=1e-6)
    assert analytic.vega == pytest.approx(numeric.vega, rel=1e-5, abs=1e-8)


@pytest.mark.parametrize("kind", KINDS)
def test_black_scholes_equals_black_76_on_carried_futures(kind):
    spot, strike, tau, iv, yld = 23800.0, 24100.0, 25 / 365, 0.13, 0.015
    fwd = spot * math.exp((RATE - yld) * tau)
    assert black_scholes_value(spot, strike, tau, iv, RATE, yld, kind) == pytest.approx(
        black_76_value(fwd, strike, tau, iv, RATE, kind), abs=1e-9
    )
    cf = black_scholes_greeks(spot, strike, tau, iv, RATE, yld, kind)
    sg = black_76_greeks(fwd, strike, tau, iv, RATE, kind)
    assert cf.delta == pytest.approx(sg.delta * fwd / spot, rel=1e-9)
    assert cf.vega == pytest.approx(sg.vega, rel=1e-9)


def test_upper_lower_parity():
    strike, tau, iv = 24300.0, 9 / 365, 0.2
    diff = black_76_value(FWD, strike, tau, iv, RATE, Kind.UPPER) - black_76_value(FWD, strike, tau, iv, RATE, Kind.LOWER)
    assert diff == pytest.approx(math.exp(-RATE * tau) * (FWD - strike), abs=1e-9)


def test_expiry_value_is_intrinsic():
    assert black_76_value(FWD, 23900.0, 0.0, 0.2, RATE, Kind.UPPER) == pytest.approx(100.0)
    assert black_76_value(FWD, 23900.0, 0.0, 0.2, RATE, Kind.LOWER) == 0.0
    sens = black_76_greeks(FWD, 23900.0, 0.0, 0.2, RATE, Kind.UPPER)
    assert sens.delta == 1.0 and sens.gamma == 0.0


def test_iv_smile_recovers_quadratic():
    fwd, coeffs = 24000.0, (2.5, -0.5, 0.13)
    strikes = [fwd * (1 + x / 100) for x in range(-5, 6)]
    ivs = [coeffs[0] * math.log(n / fwd) ** 2 + coeffs[1] * math.log(n / fwd) + coeffs[2] for n in strikes]
    curve = IVSmile.fit(None, strikes, ivs, fwd, 0.05, degree=2)
    assert curve.rmse < 1e-10
    assert curve.coeffs == pytest.approx(coeffs, rel=1e-8)
    assert curve.iv_at(fwd) == pytest.approx(0.13)
    assert curve.asymmetry_pct(0.02) > 0  # negative slope term: lower side richer


def test_parity_futures_on_synthetic(frame, priced, cfg):
    expiry = priced.nearest_expiry()
    expected = frame.spot * math.exp(cfg.carry_rate * priced.taus[expiry])
    assert parity_futures(frame.rows_for(expiry), frame.spot, priced.taus[expiry], cfg.carry_rate) == pytest.approx(
        expected, abs=0.2
    )


def test_chain_model_values_match_market_after_solving_iv(priced, cfg):
    """Step 2 done-when: model values match chain values after solving IV."""
    checked = 0
    for expiry in priced.expiries():
        for p in priced.rows_of(expiry):
            if not finite(p.iv):
                continue
            model = black_76_value(p.futures, p.strike, p.tau, p.iv, cfg.carry_rate, p.kind)
            assert model == pytest.approx(p.market_value, abs=1e-6)
            checked += 1
    assert checked > 100


def test_chain_curve_gap_small_near_center(priced, frame):
    expiry = priced.nearest_expiry()
    curve = priced.curves[expiry]
    assert curve.rmse < 0.001
    step = frame.strike_step(expiry)
    center = priced.central_strike(expiry)
    near = [p for p in priced.rows_of(expiry) if abs(p.strike - center) <= 6 * step]
    assert near and all(abs(p.gap) < 0.1 for p in near)


def test_solved_iv_matches_broker_iv_near_center(priced, frame):
    expiry = priced.nearest_expiry()
    center = priced.central_strike(expiry)
    for p in priced.rows_of(expiry):
        if abs(p.strike - center) <= 300:
            assert p.iv == pytest.approx(p.row.iv, abs=0.002)


# ---- step 2 additions: holding-period tools ---------------------------------------------------

from optionselling.pricing import holding_decay_cost, implied_move, percentile_rank, scenario_grid


def test_scenario_grid_shape_and_spot_point():
    grid = scenario_grid(Kind.UPPER, 24000, FWD, 20 / 365, 0.14, RATE)
    assert grid["moves_pct"] == [-3, -2, -1, 0, 1, 2, 3]
    assert len(grid["rows"]) == 5 * 3
    base = next(r for r in grid["rows"] if r["days"] == 0 and r["iv_shift"] == 0.0)
    assert base["values"][3] == pytest.approx(black_76_value(FWD, 24000, 20 / 365, 0.14, RATE, Kind.UPPER))
    later = next(r for r in grid["rows"] if r["days"] == 5 and r["iv_shift"] == 0.0)
    assert later["values"][3] < base["values"][3]                 # theta over the hold
    assert base["values"] == sorted(base["values"])               # upper profits as the spot rises


def test_holding_decay_cost():
    cost = holding_decay_cost(Kind.LOWER, 24000, FWD, 10 / 365, 0.15, RATE, 3)
    expected = black_76_value(FWD, 24000, 10 / 365, 0.15, RATE, Kind.LOWER) - \
        black_76_value(FWD, 24000, 7 / 365, 0.15, RATE, Kind.LOWER)
    assert cost == pytest.approx(expected) and cost > 0


def test_implied_move(priced):
    expiry = priced.nearest_expiry()
    full = implied_move(priced, expiry)
    strike = priced.central_strike(expiry)
    market = priced.row(expiry, strike, Kind.UPPER).market_value + priced.row(expiry, strike, Kind.LOWER).market_value
    assert full["points"] == pytest.approx(market)
    assert full["pct"] == pytest.approx(market / priced.frame.spot * 100)
    day = implied_move(priced, expiry, window_days=1)
    assert 0 < day["points"] < full["points"]


def test_percentile_rank():
    assert percentile_rank(5, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]) == pytest.approx(45)
    assert percentile_rank(11, range(10)) == 100
    assert math.isnan(percentile_rank(1, []))


def test_atm_iv_history(store, now, cfg):
    from datetime import timedelta as td

    from optionselling.feeds import SyntheticFeed
    from optionselling.history import atm_iv_series, iv_percentile_now
    from optionselling.pricing import price_chain

    for i, vix in enumerate((11.0, 13.0, 15.0)):
        frame = SyntheticFeed(vix=vix, seed=i, move_spot=False, cfg=cfg).fetch_frame(now + td(days=i))
        store.save_frame(frame, kind="eod")
    series = atm_iv_series(store, now - td(days=1), now + td(days=5), cfg=cfg)
    assert len(series) == 3 and series[0][1] < series[1][1] < series[2][1]
    today = price_chain(SyntheticFeed(vix=14.0, seed=9, move_spot=False, cfg=cfg).fetch_frame(now), cfg, now)
    assert 50 <= iv_percentile_now(store, today, now - td(days=1), now + td(days=5), cfg=cfg) <= 80
