"""The server's numpy indicator panel and model inputs must equal the pandas ones the models were trained on."""
import numpy as np
import pandas as pd

from optionselling import npcore
from optionselling.features import model_inputs
from optionselling.indicators import feature_frame
from test_indicators import minute_bars


def vix_bars(m1: pd.DataFrame) -> pd.DataFrame:
    five = m1.resample("5min").agg({"open": "first", "high": "max", "low": "min", "close": "last"}).dropna()
    return five / 1000.0 + 12.0


def as_bars(df: pd.DataFrame) -> npcore.Bars:
    return npcore.Bars(df.index.values, df.open.values, df.high.values, df.low.values, df.close.values)


def compare(a: np.ndarray, b: np.ndarray) -> tuple[int, float]:
    na, nb = np.isnan(a), np.isnan(b)
    both = ~na & ~nb
    rel = np.abs(a[both] - b[both]) / np.maximum(1.0, np.abs(a[both])) if both.any() else np.zeros(1)
    return int((na != nb).sum()), float(rel.max())


def test_panel_and_inputs_match_pandas():
    m1 = minute_bars(days=25, seed=3)
    m1 = m1.drop(m1.index[(m1.index.date == m1.index[400].date()) & (m1.index.minute % 7 == 0)])   # gaps
    v = vix_bars(m1)
    f = feature_frame(m1, v)
    x = model_inputs(f, days_left=np.linspace(5, 0.5, len(f)))
    b = as_bars(m1)
    p = npcore.feature_panel(b, as_bars(v))
    xi = npcore.model_inputs(p, b, days_left=np.linspace(5, 0.5, len(f)))
    assert list(p) == list(f.columns)
    assert list(xi) == list(x.columns)
    for col in f.columns:
        nan_diff, rel = compare(f[col].to_numpy(float), p[col])
        assert nan_diff == 0 and rel < 1e-7, (col, nan_diff, rel)
    for col in x.columns:
        nan_diff, rel = compare(x[col].to_numpy(float), xi[col].astype(float))
        assert nan_diff == 0 and rel < 1e-6, (col, nan_diff, rel)


def test_longer_daily_history_is_used_for_daily_indicators():
    m1 = minute_bars(days=8, seed=4)
    days = pd.bdate_range(end=m1.index[0].normalize() - pd.Timedelta(days=1), periods=260)
    rng = np.random.default_rng(0)
    close = 23000 * np.exp(np.cumsum(rng.normal(0, 0.01, len(days))))
    d = pd.DataFrame({"open": close, "high": close * 1.004, "low": close * 0.996, "close": close}, index=days)
    own = m1.groupby(m1.index.normalize()).agg({"open": "first", "high": "max", "low": "min", "close": "last"})
    daily = pd.concat([d, own])
    f = feature_frame(m1, None, daily_bars=daily)
    p = npcore.feature_panel(as_bars(m1), None, daily=npcore.daily_bars(daily.index.values, daily.open, daily.high,
                                                                      daily.low, daily.close))
    for col in ("sma200_d", "ema50_d", "rsi14_d", "adx_d", "st_dir_d"):
        nan_diff, rel = compare(f[col].to_numpy(float), p[col])
        assert nan_diff == 0 and rel < 1e-9, (col, nan_diff, rel)
    assert np.isfinite(p["sma200_d"]).all()


def test_pandas_ewm_gaps_are_aged():
    x = np.array([np.nan, 1.0, 2.0, np.nan, np.nan, 5.0, 4.0, np.nan, 3.0])
    ref = pd.Series(x).ewm(alpha=0.3, adjust=False, min_periods=2).mean().to_numpy()
    got = npcore._ewm_alpha(x, 0.3, 2)
    assert np.allclose(np.nan_to_num(ref, nan=-1), np.nan_to_num(got, nan=-1), atol=1e-12)


def test_shared_feature_panel_is_computed_once_and_equal():
    import numpy as np

    from optionselling import npcore
    ts = np.arange(np.datetime64("2026-12-10T09:15"), np.datetime64("2026-12-10T15:30"), np.timedelta64(1, "m"))
    rng = np.random.default_rng(3)
    c = 25000 + np.cumsum(rng.normal(0, 5, len(ts)))
    b = npcore.Bars(ts, c, c + 3, c - 3, c)
    calls = []
    real = npcore.feature_panel
    try:
        npcore.feature_panel = lambda *a, **k: calls.append(1) or real(*a, **k)
        p1 = npcore.shared_feature_panel(b)
        p2 = npcore.shared_feature_panel(npcore.Bars(ts.copy(), c.copy(), c + 3, c - 3, c.copy()))
        assert p1 is p2 and len(calls) == 1
        c2 = c.copy()
        c2[-1] += 1
        npcore.shared_feature_panel(npcore.Bars(ts, c2, c2 + 3, c2 - 3, c2))
        assert len(calls) == 2
    finally:
        npcore.feature_panel = real
    ref = real(b)
    assert all(np.array_equal(ref[k], p1[k], equal_nan=True) for k in ref)
