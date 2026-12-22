"""Stock options picker (plan Part 2b): the scan's measures, filters, movement, version 0 ranking, the standard
trade's label, the training data and the walk-forward test."""
from __future__ import annotations

import json
import math
import sys
from pathlib import Path

import numpy as np
import pandas as pd
import pytest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / "tools"))

from optionselling import market_data as md  # noqa: E402
from optionselling import stock_picker as sp  # noqa: E402


def quiet_bars(n=80, price=500.0, vol=1_000_000.0, start="2024-01-01", seed=1, drift=0.0):
    rng = np.random.default_rng(seed)
    days = pd.bdate_range(start, periods=n).strftime("%Y-%m-%d")
    c = price * np.exp(np.cumsum(rng.normal(drift, 0.008, n)))
    o = np.r_[price, c[:-1]] * (1 + rng.normal(0, 0.002, n))
    h = np.maximum(o, c) * (1 + np.abs(rng.normal(0, 0.004, n)))
    lo = np.minimum(o, c) * (1 - np.abs(rng.normal(0, 0.004, n)))
    v = vol * (1 + rng.normal(0, 0.1, n)).clip(0.5)
    return pd.DataFrame({"day": days, "open": o, "high": h, "low": lo, "close": c, "volume": v})


def with_breakout(bars, up=True, size_atr=2.5, vol_mult=3.0):
    """Make the last bar a strong breakout on heavy volume, closing near its high (or low)."""
    b = bars.copy()
    m = sp.measures(b.iloc[:-1])
    prev = b["close"].iloc[-2]
    d = 1 if up else -1
    close = prev + d * size_atr * m.atr
    o = prev + d * 0.1 * m.atr
    b.loc[b.index[-1], ["open", "close"]] = [o, close]
    b.loc[b.index[-1], "high"] = max(o, close) + 0.05 * m.atr
    b.loc[b.index[-1], "low"] = min(o, close) - 0.05 * m.atr
    b.loc[b.index[-1], "volume"] = b["volume"].iloc[-21:-1].mean() * vol_mult
    return b


def test_measures_by_hand():
    n = 70
    days = pd.bdate_range("2025-01-01", periods=n).strftime("%Y-%m-%d")
    c = np.full(n, 100.0)
    df = pd.DataFrame({"day": days, "open": c, "high": c + 1, "low": c - 1, "close": c, "volume": np.full(n, 1e6)})
    df.loc[n - 1, ["open", "high", "low", "close", "volume"]] = [101.0, 106.0, 100.5, 105.0, 3e6]
    m = sp.measures(df)
    assert m.day == days[-1]
    assert m.atr == pytest.approx(2.0)  # every earlier bar's true range is 2
    assert m.vol_ratio == pytest.approx(3.0)
    assert m.turnover20 == pytest.approx(100.0 * 1e6)
    assert m.range_atr == pytest.approx(5.5 / 2)
    assert m.gap_atr == pytest.approx(0.5)
    assert m.move_atr == pytest.approx(2.5)
    assert m.close_loc == pytest.approx((105 - 100.5) / 5.5)
    assert (m.break20, m.break55) == (1, 1)
    assert sp.measures(df.iloc[:59]) is None  # needs 60 bars


def test_filters_and_movement():
    s = sp.PickerSettings()
    m = sp.measures(quiet_bars(price=500, vol=1e6))  # turnover ~ Rs 50 crore
    assert sp.filter_reasons(m, s) == []
    assert sp.filter_reasons(m, s, banned=True, results_soon=True) == ["ban", "results"]
    cheap = sp.measures(quiet_bars(price=30, vol=1e8))
    assert "price" in sp.filter_reasons(cheap, s)
    thin = sp.measures(quiet_bars(price=500, vol=1e4))
    assert sp.filter_reasons(thin, s) == ["turnover"]
    assert sp.movement_reasons(m, s) == []
    moving = sp.measures(with_breakout(quiet_bars()))
    assert {"volume", "move", "breakout"} <= set(sp.movement_reasons(moving, s))


def test_score_direction_and_range():
    up = sp.score_v0(sp.measures(with_breakout(quiet_bars(), up=True)))
    dn = sp.score_v0(sp.measures(with_breakout(quiet_bars(), up=False)))
    assert (up.direction, dn.direction) == (1, -1)
    for sig in (up, dn):
        assert 0 < sig.confidence <= 1 and 0.5 <= sig.expected_move_atr <= 3
        assert sig.score == pytest.approx(sig.expected_move_atr * sig.confidence)
    weak = sp.score_v0(sp.measures(with_breakout(quiet_bars(), size_atr=1.1, vol_mult=1.0)))
    assert weak.score < up.score


def test_scan_ranks_the_strong_breakout_first():
    uni = {f"Q{i}": quiet_bars(seed=i) for i in range(8)}
    uni["BIG"] = with_breakout(quiet_bars(seed=50), size_atr=3.0, vol_mult=4.0)
    uni["SMALL"] = with_breakout(quiet_bars(seed=51), size_atr=1.2, vol_mult=1.6)
    uni["PENNY"] = with_breakout(quiet_bars(seed=52, price=20, vol=1e8))
    uni["SHORT"] = quiet_bars(n=30)
    res = sp.scan(uni, banned={"Q0"})
    syms = [r.symbol for r in res["picks"]]
    assert syms[0] == "BIG" and "SMALL" in syms  # a quiet random walk can also move on its last day
    assert "PENNY" not in syms and res["short_history"] == ["SHORT"]
    assert res["scanned"] == 11 and res["filtered"] == 2  # PENNY and the banned Q0
    assert json.dumps(res["picks"][0].to_dict())  # serialisable


def _trade_bars(path):
    """Bars where bar 0 is the decision bar; `path` is [(open, high, low, close)] from bar 1 on."""
    rows = [(100, 100, 100, 100)] + list(path)
    return pd.DataFrame({"day": [f"2025-01-{i + 1:02d}" for i in range(len(rows))],
                         "open": [r[0] for r in rows], "high": [r[1] for r in rows], "low": [r[2] for r in rows],
                         "close": [r[3] for r in rows], "volume": 1.0})


def test_standard_trade_label():
    s = sp.PickerSettings(cost_frac=0.0)
    # atr 5: stop 95, target 110 for a long entered at 100
    assert sp.standard_trade_r(_trade_bars([(100, 104, 98, 103), (103, 111, 102, 109)]), 0, 1, 5.0, s) == pytest.approx(2.0)
    assert sp.standard_trade_r(_trade_bars([(100, 104, 94, 96)]), 0, 1, 5.0, s) == pytest.approx(-1.0)
    # one bar touches both: the stop counts
    assert sp.standard_trade_r(_trade_bars([(100, 112, 94, 105)]), 0, 1, 5.0, s) == pytest.approx(-1.0)
    # a short: target 90
    assert sp.standard_trade_r(_trade_bars([(100, 101, 89, 90)]), 0, -1, 5.0, s) == pytest.approx(2.0)
    # time exit after hold_days at the last close
    s3 = sp.PickerSettings(cost_frac=0.0, hold_days=2)
    assert sp.standard_trade_r(_trade_bars([(100, 103, 98, 101), (101, 104, 99, 103), (103, 120, 103, 120)]), 0, 1, 5.0, s3) == pytest.approx(0.6)
    # costs come off in R: 0.1% of 100 over a 5-point risk
    assert sp.standard_trade_r(_trade_bars([(100, 104, 94, 96)]), 0, 1, 5.0) == pytest.approx(-1.02)
    assert sp.standard_trade_r(_trade_bars([]), 0, 1, 5.0) is None


def synthetic_universe(n_stocks=12, days=700, seed=3):
    """Random walks with planted breakouts that keep going (so a good ranking exists to be learned)."""
    rng = np.random.default_rng(seed)
    uni = {}
    for k in range(n_stocks):
        b = quiet_bars(n=days, seed=seed * 100 + k, start="2021-01-01")
        c = b["close"].to_numpy().copy()
        for t in rng.choice(np.arange(70, days - 10), size=days // 40, replace=False):
            d = rng.choice([-1, 1])
            jump = c[t - 1] * 0.03 * d
            c[t:] += jump
            c[t + 1:t + 6] += np.linspace(0.5, 2.5, 5) * abs(jump) * d * 0.4
            c[t + 6:] += 2.5 * abs(jump) * d * 0.4
            b.loc[t, "volume"] *= 3
        c = np.maximum(c, 5.0)
        b["open"] = np.r_[c[0], c[:-1]]
        b["close"] = c
        b["high"] = np.maximum(b["open"], c) * 1.004
        b["low"] = np.minimum(b["open"], c) * 0.996
        uni[f"S{k}"] = b
    return uni


def test_dataset_has_no_look_ahead_and_walk_forward_runs():
    uni = synthetic_universe()
    data = sp.build_dataset(uni)
    assert len(data) > 100 and set(sp.FEATURES) <= set(data.columns)
    assert data.groupby("day").size().max() <= len(uni)
    # features of a day do not change when the bars after it are cut off
    day = data["day"].iloc[len(data) // 2]
    cut = {s: b[b["day"] <= day] for s, b in uni.items()}
    b = sp.build_dataset(cut)
    # the cut data has no label for its last day, so it has no rows there: compare one day earlier instead
    prev = data[data["day"] < day]["day"].iloc[-1]
    a = data[data["day"] == prev].set_index("symbol")[["move_atr", "vol_ratio", "v0_score", "label_r"]]
    bb = b[b["day"] == prev].set_index("symbol")[["move_atr", "vol_ratio", "v0_score"]]
    pd.testing.assert_frame_equal(a[["move_atr", "vol_ratio", "v0_score"]], bb)

    v0 = sp.walk_forward(data, None, k=2)
    assert v0["years"] and v0["all"]["days"] > 0
    assert math.isfinite(v0["all"]["model_r"]) and math.isfinite(v0["all"]["random_r"])

    class Oracle:  # a "model" that knows the answer must beat random: checks the plumbing, not the picker
        def predict(self, X):
            return X["_label"].to_numpy()

    data2 = data.assign(_label=data["label_r"])
    feats = list(sp.FEATURES)
    sp_feats = sp.FEATURES
    try:
        sp.FEATURES = tuple(feats + ["_label"])
        res = sp.walk_forward(data2, lambda train: Oracle(), k=2)
    finally:
        sp.FEATURES = sp_feats
    assert res["all"]["beats_random"] and res["all"]["beats_volume_spike"]


def test_lightgbm_ranker_trains():
    pytest.importorskip("lightgbm")
    data = sp.build_dataset(synthetic_universe())
    model = sp.train_ranker(data, rounds=30)
    assert len(model.predict(data[list(sp.FEATURES)])) == len(data)


def test_tool_scans_and_tests_v0(tmp_path, capsys):
    import train_stock_picker as tool

    chart = tmp_path / "chart"
    for sym, b in synthetic_universe(n_stocks=6, days=600).items():
        md.write_bars(chart, f"fo_{sym}", b.set_index(pd.to_datetime(b["day"]))[list(md.BAR_COLS)])
        md.register(chart, f"fo_{sym}", "fo_stock", "india", sym, "test")
    out = tmp_path / "out"
    assert tool.main(["--chart-dir", str(chart), "--out-dir", str(out), "--top", "2"]) == 0
    picks = json.loads((out / "picks.json").read_text())
    assert picks["scanned"] == 6
    wf = json.loads((out / "walkforward.json").read_text())
    assert wf["v0"]["years"] and "verdict" in wf
    assert "| All |" in (out / "walkforward.md").read_text()
    assert tool.main(["--chart-dir", str(tmp_path / "none"), "--out-dir", str(out)]) == 1
