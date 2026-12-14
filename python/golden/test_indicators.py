from datetime import date, timedelta

import numpy as np
import pandas as pd

from optionselling import indicators as ind


def minute_bars(days: int = 6, seed: int = 1) -> pd.DataFrame:
    rng = np.random.default_rng(seed)
    idx, d = [], date(2026, 11, 2)
    while len({i.date() for i in idx}) < days:
        if d.weekday() < 5:
            idx += list(pd.date_range(f"{d} 09:15", periods=375, freq="min"))
        d += timedelta(days=1)
    idx = pd.DatetimeIndex(idx, name="ts")
    close = 24000 * np.exp(np.cumsum(rng.normal(0, 0.0006, len(idx))))
    open_ = np.r_[close[0], close[:-1]] * (1 + rng.normal(0, 0.0001, len(idx)))
    high = np.maximum(open_, close) * (1 + np.abs(rng.normal(0, 0.0003, len(idx))))
    low = np.minimum(open_, close) * (1 - np.abs(rng.normal(0, 0.0003, len(idx))))
    return pd.DataFrame({"open": open_, "high": high, "low": low, "close": close, "volume": 0.0}, index=idx)


def test_rsi_extremes_and_wilder_seed():
    up = pd.Series(np.arange(1.0, 40.0))
    assert ind.rsi(up, 14).dropna().eq(100.0).all()
    zig = pd.Series([100.0 + (i % 2) for i in range(60)])
    assert abs(ind.rsi(zig, 14).iloc[-1] - 50) < 5
    w = ind.wilder(pd.Series([1.0, 2.0, 3.0, 4.0, 5.0]), 3)
    assert np.isnan(w.iloc[1]) and w.iloc[2] == 2.0 and abs(w.iloc[3] - (2 + (4 - 2) / 3)) < 1e-12


def test_supertrend_follows_the_trend():
    n = 120
    close = np.r_[np.linspace(100, 160, n // 2), np.linspace(160, 100, n // 2)]
    df = pd.DataFrame({"open": close, "high": close + 0.5, "low": close - 0.5, "close": close})
    st = ind.supertrend(df, 10, 3)
    assert st["st_dir"].iloc[50] == 1 and st["st_dir"].iloc[-1] == -1


def test_levels_use_only_the_previous_day():
    m = minute_bars(3)
    lv = ind.day_levels(m)
    days = sorted(set(m.index.normalize()))
    first, second = m[m.index.normalize() == days[0]], m.index.normalize() == days[1]
    assert lv.loc[second, "pdh"].eq(first["high"].max()).all()
    assert lv.loc[second, "pdc"].eq(first["close"].iloc[-1]).all()
    assert lv.loc[m.index.normalize() == days[0], "pdh"].isna().all()
    orr = ind.opening_range(m, 15)
    day2 = m.index[second]
    assert orr.loc[day2[13], "or15_hi"] != orr.loc[day2[13], "or15_hi"]          # not ready at 09:28
    assert orr.loc[day2[14], "or15_hi"] == m.loc[day2[:15], "high"].max()


def test_no_look_ahead_anywhere_in_the_feature_frame():
    m = minute_bars(6)
    vix = ind.resample(m.assign(open=14.0, high=14.5, low=13.5, close=14.0 + np.sin(np.arange(len(m)) / 50)), 5)
    full = ind.feature_frame(m, vix)
    for cut in (m.index[1200], m.index[1503], m.index[-200]):
        part = ind.feature_frame(m[m.index <= cut], vix[vix.index <= cut])
        a, b = full.loc[cut], part.loc[cut]
        same = (a == b) | (a.isna() & b.isna()) | np.isclose(a.astype(float), b.astype(float), rtol=1e-9, atol=1e-9)
        assert same.all(), list(a.index[~same])


def test_align_shows_a_bar_from_its_close():
    m = minute_bars(2)
    five = ind.resample(m, 5)["close"]
    shown = ind.align(five, m.index, 5)
    t0 = m.index[0]
    assert np.isnan(shown.loc[t0 + pd.Timedelta(minutes=3)])
    assert shown.loc[t0 + pd.Timedelta(minutes=4)] == m["close"].iloc[4]
