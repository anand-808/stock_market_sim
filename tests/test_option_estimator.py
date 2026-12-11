from datetime import date, datetime, timedelta

import numpy as np
import pandas as pd

from optionselling.option_estimator import (
    YEAR_DAYS, ChainSurfaces, OptionEstimator, TradingClock, calibrate, expiry_calendar, implied_vol, next_expiries)
from optionselling.pricing import black_76_value_array


def weekdays(a: date, b: date, holidays=()) -> list[date]:
    out, d = [], a
    while d <= b:
        if d.weekday() < 5 and d not in holidays:
            out.append(d)
        d += timedelta(days=1)
    return out


def test_expiry_calendar_follows_the_exchange_rules():
    holiday = date(2019, 3, 21)                                        # Holi, a Thursday
    days = weekdays(date(2018, 11, 1), date(2025, 9, 30), holidays={holiday})
    cal = expiry_calendar(days, date(2018, 11, 1), date(2025, 9, 30))
    # monthly only before weekly options: last Thursdays
    assert [d for d in cal if d < date(2019, 2, 1)] == [date(2018, 11, 29), date(2018, 12, 27), date(2019, 1, 31)]
    assert date(2019, 2, 14) in cal and date(2019, 2, 21) in cal       # weekly from February 2019
    assert holiday not in cal and date(2019, 3, 20) in cal             # holiday moves it a day earlier
    assert date(2025, 8, 28) in cal and date(2025, 9, 2) in cal         # last Thursday, then Tuesdays
    assert date(2025, 9, 4) not in cal
    assert next_expiries(cal, datetime(2025, 9, 2, 15, 29))[0] == date(2025, 9, 2)
    assert next_expiries(cal, datetime(2025, 9, 2, 15, 30))[0] == date(2025, 9, 9)


def test_trading_clock_counts_sessions_nights_and_weekends():
    days = weekdays(date(2026, 11, 2), date(2026, 11, 30))
    clock = TradingClock(days, weekend_weight=0.2, overnight_share=0.37)
    tue = date(2026, 11, 17)
    assert clock.tau(datetime(2026, 11, 17, 15, 30), tue) == 0.0
    assert abs(clock.tau(datetime(2026, 11, 17, 9, 15), tue) * YEAR_DAYS - 0.63) < 1e-9
    assert abs(clock.tau(datetime(2026, 11, 17, 8, 0), tue) * YEAR_DAYS - 1.0) < 1e-9
    # Friday's close to Tuesday's: Saturday and Sunday 0.2 each, Monday and Tuesday 1 each
    assert abs(clock.tau_at_close(date(2026, 11, 13), tue) * YEAR_DAYS - 2.4) < 1e-9
    arr = clock.tau(np.array(["2026-11-16T09:15", "2026-11-16T12:22", "2026-11-16T15:30"], dtype="datetime64[ns]"), tue)
    assert arr[0] > arr[1] > arr[2] and abs(arr[2] * YEAR_DAYS - 1.0) < 1e-9


def test_implied_vol_round_trip():
    fwd, tau = 24000.0, 5 / YEAR_DAYS
    strikes = np.array([23000.0, 23500.0, 24000.0, 24500.0, 25000.0])
    ivs = np.array([0.18, 0.15, 0.13, 0.12, 0.14])
    calls = black_76_value_array(np.full(5, fwd), strikes, tau, ivs, 0.065, "U")
    got = implied_vol(calls, fwd, strikes, tau, True)
    assert np.allclose(got, ivs, atol=1e-6)
    assert np.isnan(implied_vol(0.0, fwd, 25000.0, tau, True))


def synthetic_estimator() -> OptionEstimator:
    est = OptionEstimator()
    est.atm_a = [0.0] * len(est.dte_edges)
    est.atm_b = [1.0] * len(est.dte_edges)
    grid = np.asarray(est.x_grid)
    est.smile = [list(1.0 + 0.02 * grid ** 2 - 0.03 * grid) for _ in est.smile_groups]
    est.carry = 0.07
    return est


def test_estimator_prices_are_sane():
    est = synthetic_estimator()
    spot, tau, vix = 24000.0, 3 / YEAR_DAYS, 14.0
    strikes = np.arange(23000.0, 25001.0, 100.0)
    c = est.price(spot, strikes, tau, vix, True)
    p = est.price(spot, strikes, tau, vix, False)
    fwd = est.forward(spot, tau)
    assert np.allclose(c - p, np.exp(-est.rate * tau) * (fwd - strikes), atol=1e-6)   # put-call parity
    assert np.all(np.diff(c) < 0) and np.all(np.diff(p) > 0)
    assert np.all(est.price(spot, strikes, tau, 20.0, True) > c)                       # higher VIX, dearer
    assert np.allclose(est.price(spot, strikes, 0.0, vix, True), np.maximum(spot - strikes, 0))
    k = est.strike_for_delta(spot, tau, vix, True, 0.5)
    assert abs(k - fwd) <= 100
    d = est.delta(spot, 24000.0, tau, vix, True)
    assert 0.4 < float(d) < 0.65


def synthetic_chain(est: OptionEstimator, clock: TradingClock, days: list[date], expiry: date) -> pd.DataFrame:
    rows = []
    rng = np.random.default_rng(3)
    spot = 24000.0
    for d in days:
        if d >= expiry:
            break
        spot *= float(np.exp(rng.normal(0, 0.008)))
        vix = 13.0 + float(rng.normal(0, 0.5))
        tau = clock.tau_at_close(d, expiry)
        for k in np.arange(round(spot / 50) * 50 - 1500, round(spot / 50) * 50 + 1501, 50.0):
            for call in (True, False):
                px = float(est.price(spot, k, tau, vix, call))
                rows.append({"day": pd.Timestamp(d), "expiry": pd.Timestamp(expiry), "strike": k,
                             "kind": "CE" if call else "PE", "close": round(px, 2), "contracts": 500,
                             "spot": spot, "vix": vix, "tau": tau, "dte": tau * YEAR_DAYS, "is_call": call})
    return pd.DataFrame(rows)


def test_calibrate_and_anchored_surfaces_recover_a_known_model():
    true = synthetic_estimator()
    days = weekdays(date(2026, 10, 1), date(2026, 11, 30))
    clock = TradingClock(days)
    chain = pd.concat([synthetic_chain(true, clock, days, e) for e in (date(2026, 11, 10), date(2026, 11, 24))])
    chain = chain[chain["close"] > 0.5]
    est, rows = calibrate(chain, min_contracts=10)
    assert len(rows) > 1000
    assert abs(est.carry - true.carry) < 0.01
    probe = chain[(chain["day"] == pd.Timestamp("2026-11-03")) & chain["close"].between(5, 400)]
    got = est.price(probe["spot"], probe["strike"], probe["tau"], probe["vix"], probe["is_call"])
    assert float(np.median(np.abs(got / probe["close"] - 1))) < 0.03
    surfaces = ChainSurfaces.build(est, chain, clock=clock)
    s = surfaces.anchor(date(2026, 11, 4), date(2026, 11, 10))
    assert s is not None and s.day == date(2026, 11, 3)
    # at the anchor's own spot, VIX and time the anchored price reproduces the close it was built from
    again = surfaces.price_from(s, probe["tau"].to_numpy(), probe["spot"].to_numpy(), probe["vix"].to_numpy(),
                                probe["strike"].to_numpy(), probe["is_call"].to_numpy())
    assert float(np.median(np.abs(again / probe["close"] - 1))) < 0.01
    path = surfaces.price_path(date(2026, 11, 4), date(2026, 11, 10),
                               np.array(["2026-11-04T09:15", "2026-11-04T15:29"], dtype="datetime64[ns]"),
                               np.array([24000.0, 24000.0]), np.array([13.0, 13.0]), 24000.0, True)
    assert path[0] > path[1] > 0                                          # time decay through the day
