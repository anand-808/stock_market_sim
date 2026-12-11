from datetime import date

import numpy as np
import pandas as pd
import pytest

from optionselling.minute_store import MinuteStore, classify_series, daily, resample


def _day(day: str, start_price: float, n: int = 375, step: int = 1, vol: float = 0.0) -> pd.DataFrame:
    ts = pd.date_range(f"{day} 09:15", periods=n, freq=f"{step}min")
    rng = np.random.default_rng(abs(hash(day)) % 2**32)
    close = start_price * np.exp(np.cumsum(rng.normal(0, vol or 1e-4, n)))
    open_ = np.r_[start_price, close[:-1]]
    return pd.DataFrame({"ts": ts, "open": open_, "high": np.maximum(open_, close) * 1.0002,
                         "low": np.minimum(open_, close) * 0.9998, "close": close, "volume": 0.0})


def test_classify_by_level_and_spacing():
    assert classify_series(_day("2024-01-02", 21_700)) == "nifty_1m"
    assert classify_series(_day("2024-01-02", 14.5, n=75, step=5)) == "vix_5m"
    assert classify_series(_day("2024-01-02", 900.0)) is None


def test_merge_replaces_and_keeps(tmp_path):
    store = MinuteStore(tmp_path)
    a = _day("2024-01-02", 21_700)
    store.merge("nifty_1m", a)
    b = _day("2024-01-03", 21_800)
    changed = a.iloc[:10].copy()
    changed["close"] = 1.0 + changed["close"]
    store.merge("nifty_1m", pd.concat([b, changed]))
    df = store.load("nifty_1m")
    assert len(df) == 750
    assert df["close"].iloc[0] == pytest.approx(a["close"].iloc[0] + 1.0)
    assert store.load("nifty_1m", start=date(2024, 1, 3), end=date(2024, 1, 3)).index[0].day == 3


def test_resample_anchors_at_open_and_daily_matches():
    df = _day("2024-01-02", 21_700).set_index("ts")
    five = resample(df, 5)
    assert five.index[0] == pd.Timestamp("2024-01-02 09:15") and five.index[1] == pd.Timestamp("2024-01-02 09:20")
    assert len(five) == 75
    assert five["open"].iloc[0] == df["open"].iloc[0]
    assert five["close"].iloc[0] == df["close"].iloc[4]
    assert five["high"].iloc[0] == df["high"].iloc[:5].max()
    d = daily(df)
    assert d["close"].iloc[0] == df["close"].iloc[-1] and d["low"].iloc[0] == df["low"].min()


def test_coverage_flags_short_days(tmp_path):
    store = MinuteStore(tmp_path)
    store.merge("nifty_1m", pd.concat([_day("2024-01-02", 21_700), _day("2024-11-01", 24_000, n=60)]))
    cov = store.coverage("nifty_1m")
    assert bool(cov.loc[date(2024, 1, 2), "full"]) and not bool(cov.loc[date(2024, 11, 1), "full"])
