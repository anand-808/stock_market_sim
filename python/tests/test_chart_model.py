"""Step 3: the data layout, the parsers, the chart dataset's targets and the network's plumbing (made-up data)."""

from __future__ import annotations

import math
import sys
from pathlib import Path

import numpy as np
import pandas as pd
import pytest

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from optionselling import chart_model as cm  # noqa: E402
from optionselling import market_data as md  # noqa: E402


def walk(n: int = 400, seed: int = 0, start: str = "2015-01-01", ohlc: bool = True) -> pd.DataFrame:
    rng = np.random.default_rng(seed)
    day = pd.bdate_range(start, periods=n, name="day")
    c = 100 * np.exp(np.cumsum(rng.normal(0, 0.01, n)))
    o = np.r_[c[0], c[:-1]] * np.exp(rng.normal(0, 0.004, n))
    h = np.maximum(o, c) * np.exp(np.abs(rng.normal(0, 0.004, n)))
    lo = np.minimum(o, c) * np.exp(-np.abs(rng.normal(0, 0.004, n)))
    df = pd.DataFrame({"open": o, "high": h, "low": lo, "close": c, "volume": np.nan}, index=day)
    if not ohlc:
        df[["open", "high", "low"]] = np.nan
    return df


# ---- data layout and parsers --------------------------------------------------------------------------------------

def test_yahoo_chart_parse_dates_by_exchange_day():
    # two Indian sessions stamped at 09:15 IST (03:45 UTC), the second with a missing close
    ts = [1735789500, 1735875900, 1735962300]
    payload = {"chart": {"result": [{"timestamp": ts, "meta": {"exchangeTimezoneName": "Asia/Kolkata"},
                                     "indicators": {"quote": [{"open": [1, 2, 3], "high": [2, 3, 4], "low": [0.5, 1, 2],
                                                               "close": [1.5, None, 3.5], "volume": [10, 20, 30]}]}}]}}
    df = md.parse_yahoo_chart(payload, drop_open_session=False)
    assert [str(d.date()) for d in df.index] == ["2025-01-02", "2025-01-04"]
    assert df["close"].tolist() == [1.5, 3.5]


def test_clean_daily_marks_close_only_and_flat_bars():
    df = walk(5)
    df.iloc[1, df.columns.get_loc("open")] = np.nan
    df.iloc[2, [0, 1, 2]] = df.iloc[2]["close"]          # a flat bar: open = high = low = close
    out = md.clean_daily(df)
    assert out.iloc[1][["open", "high", "low"]].isna().all()
    assert out.iloc[2][["open", "high", "low"]].isna().all()
    assert out.iloc[3][["open", "high", "low"]].notna().all()


def test_fo_lot_file_leaves_out_indexes():
    text = ("UNDERLYING,SYMBOL,DEC-26,JAN-27\n"
            "NIFTY 50,NIFTY,75,75\n"
            "DERIVATIVES ON INDIVIDUAL SECURITIES,,,\n"
            "RELIANCE INDUSTRIES LIMITED,RELIANCE,500,500\n"
            "HDFC BANK LIMITED,HDFCBANK, 550 ,550\n")
    rows = md.parse_fo_lots(text)
    assert rows == [{"symbol": "RELIANCE", "lot": "500"}, {"symbol": "HDFCBANK", "lot": "550"}]


def test_nse_index_weights_from_free_float_caps():
    payload = {"name": "NIFTY BANK", "data": [
        {"symbol": "NIFTY BANK", "priority": 1, "ffmc": 100},
        {"symbol": "HDFCBANK", "priority": 0, "ffmc": 600},
        {"symbol": "ICICIBANK", "priority": 0, "ffmc": 400},
        {"symbol": "OLD", "priority": 0, "ffmc": "-"}]}
    w = md.parse_nse_index_json(payload)
    assert w == [{"symbol": "HDFCBANK", "weight": 0.6}, {"symbol": "ICICIBANK", "weight": 0.4}]


def test_weights_drift_with_price_and_reset_on_a_real_snapshot(tmp_path):
    days = pd.bdate_range("2025-01-01", periods=4)
    closes = pd.DataFrame({"A": [100, 200, 200, 200], "B": [100, 100, 100, 100]}, index=days)
    md.add_weights(tmp_path, "nifty", days[0], [{"symbol": "A", "weight": 0.5}, {"symbol": "B", "weight": 0.5}],
                   "snapshot")
    md.add_weights(tmp_path, "nifty", days[2], [{"symbol": "A", "weight": 0.5}, {"symbol": "B", "weight": 0.5}],
                   "factsheet")
    w = md.drift_weights(md.read_weights(tmp_path, "nifty"), closes)
    a = w[w["symbol"] == "A"].set_index("day")
    assert a.loc[days[0], "weight"] == pytest.approx(0.5) and a.loc[days[0], "source"] == "snapshot"
    assert a.loc[days[1], "weight"] == pytest.approx(2 / 3) and a.loc[days[1], "source"] == "drifted"
    assert a.loc[days[2], "weight"] == pytest.approx(0.5) and a.loc[days[2], "source"] == "factsheet"


def test_layout_round_trip_and_load(tmp_path):
    md.write_bars(tmp_path, "aaa", walk(400))
    md.write_bars(tmp_path, "bbb", walk(400, seed=1, ohlc=False))
    md.register(tmp_path, "aaa", "index", "us", "^AAA", "test")
    md.register(tmp_path, "bbb", "index", "asia", "^BBB", "test")
    rows = {r["key"]: r for r in md.read_markets(tmp_path)}
    assert float(rows["aaa"]["ohlc"]) == pytest.approx(1.0) and float(rows["bbb"]["ohlc"]) == 0.0
    loaded = md.load_daily(tmp_path)
    assert set(loaded) == {"aaa", "bbb"} and len(loaded["aaa"][1]) == 400


# ---- the standard trade -------------------------------------------------------------------------------------------

def paths(o, c, fav, adv):
    a = lambda v: np.array([v], dtype=float)  # noqa: E731
    return cm.trade_paths(a(o), a(c), a(fav), a(adv))


def test_trade_gap_through_stop_loses_more_than_1r():
    r = paths([-1.6, 0, 0, 0, 0], [-1.5, 0, 0, 0, 0], [0.1, 0, 0, 0, 0], [-1.7, 0, 0, 0, 0])
    assert r["r"][0] == pytest.approx(-1.6) and r["stop"][0] == 1 and r["tail"][0] == 0


def test_trade_stop_checked_before_target_in_one_bar():
    r = paths([0.1, 0, 0, 0, 0], [0.5, 0, 0, 0, 0], [2.5, 0, 0, 0, 0], [-1.2, 0, 0, 0, 0])
    assert r["r"][0] == -1 and r["stop"][0] == 1 and r["target"][0] == 0


def test_trade_target_then_time_exit():
    r = paths([0.1, 0.3, 0, 0, 0], [0.2, 1.0, 0, 0, 0], [0.5, 2.1, 0, 0, 0], [-0.2, 0.1, 0, 0, 0])
    assert r["r"][0] == 2 and r["target"][0] == 1
    r = paths([0, 0, 0, 0, 0], [0.1, 0.2, 0.3, 0.4, 0.7], [0.5] * 5, [-0.5] * 5)
    assert r["r"][0] == pytest.approx(0.7) and r["stop"][0] == 0 and r["target"][0] == 0


def test_tail_is_a_gap_beyond_2r():
    r = paths([0.1, -2.4, 0, 0, 0], [0.0, -2.2, 0, 0, 0], [0.2, -2.0, 0, 0, 0], [-0.3, -2.6, 0, 0, 0])
    assert r["r"][0] == pytest.approx(-2.4) and r["tail"][0] == 1


# ---- the dataset -------------------------------------------------------------------------------------------------

def markets():
    return {"aaa": ({"region": "us"}, walk(500)), "bbb": ({"region": "asia"}, walk(500, seed=2, ohlc=False))}


def test_build_shapes_and_masks():
    ds = cm.build(markets())
    assert ds.seq.shape[1:] == (cm.SEQ_LEN, len(cm.SEQ_CHANNELS))
    assert ds.y.shape[1] == len(cm.TARGET_COLS) and ds.x.shape[1] == len(ds.x_cols)
    close_only = ds.y[ds.market == "bbb"]
    known = [t for i, t in enumerate(cm.QUANT_TARGETS + cm.PROB_TARGETS) if np.isfinite(close_only[:, i]).any()]
    assert set(known) == cm.CLOSE_TARGETS            # a close-only market trains only the close-based heads
    full = ds.y[ds.market == "aaa"]
    assert np.isfinite(full[:, cm.TARGET_COLS.index("t_long_stop")]).sum() > 300
    assert np.isfinite(ds.seq).all()


def test_targets_read_the_future_and_inputs_do_not():
    mk = markets()
    df = mk["aaa"][1]
    ds = cm.build(mk)
    a = ds.take(ds.market == "aaa")
    i = len(a) // 2
    day = pd.Timestamp(a.day[i])
    pos = df.index.get_loc(day)
    sig = cm.sigma(df["close"]).iloc[pos]
    want = math.log(df["close"].iloc[pos + 1] / df["close"].iloc[pos]) / sig
    assert a.y[i, cm.TARGET_COLS.index("t_ret1")] == pytest.approx(want, rel=1e-4)
    # changing every bar after the decision day leaves that day's inputs alone
    later = df.copy()
    later.iloc[pos + 1:] *= 1.5
    b = cm.build({"aaa": ({"region": "us"}, later)})
    j = int(np.flatnonzero(b.day == a.day[i])[0])
    assert np.allclose(b.seq[j], a.seq[i], equal_nan=True)
    assert np.allclose(b.x[j], a.x[i], equal_nan=True)


def test_shifted_inputs_come_from_the_bar_before():
    mk = markets()
    a = cm.build(mk)
    s = cm.build(mk, shift_inputs=1)
    day = s.day[100]
    i, j = int(np.flatnonzero(a.day == day)[0]), 100
    assert s.market[j] == a.market[i]
    assert np.allclose(s.seq[j], a.seq[i - 1], equal_nan=True)
    assert np.allclose(s.y[j], a.y[i], equal_nan=True)


def test_splits_embargo_before_the_later_years():
    ds = cm.build({"aaa": ({"region": "us"}, walk(2600, start="2015-01-01"))})
    sp = cm.Splits()
    dev = sp.develop(ds)
    assert ds.day[dev].max() <= np.datetime64("2023-12-21")
    assert sp.period(ds, sp.choose).sum() > 200


def test_climatology_has_no_skill_and_losses_are_masked():
    ds = cm.build(markets())
    clim = cm.climatology(ds.y)
    pred = np.tile(clim, (len(ds), 1))
    loss = cm.target_losses(ds.y, pred)
    assert cm.skill(loss, loss)["mean"] == pytest.approx(0.0)
    cov = cm.coverage(ds.y, pred)
    assert 0.8 < cov["ret1"] < 0.98


# ---- the network ---------------------------------------------------------------------------------------------------

def test_pretrain_finetune_and_export(tmp_path):
    pytest.importorskip("torch")
    from optionselling import chart_net as cn

    ds = cm.build(markets())
    cfg = cn.NetConfig(epochs=2, head_epochs=2, batch=256)
    base = cn.pretrain(ds, ds, seed=0, cfg=cfg)
    p = base.predict(ds)
    assert p.shape == (len(ds), cm.N_OUT) and np.isfinite(p).all()
    probs = p[:, len(cm.QUANT_TARGETS) * len(cm.QUANTILES):]
    assert ((probs > 0) & (probs < 1)).all()
    a = ds.take(ds.market == "aaa")
    head = cn.finetune_heads(base, a, a, seed=0, cfg=cfg)
    assert np.allclose(head.embed(a), base.embed(a))      # the encoder is frozen: only the heads move
    cn.export_numpy(head, tmp_path / "w.npz")
    w = np.load(tmp_path / "w.npz")
    assert "head__weight" in w and "scaler_mu" in w


def test_lightgbm_baseline_predicts_every_output():
    pytest.importorskip("lightgbm")
    ds = cm.build(markets())
    models = cm.fit_lgbm(ds, n_estimators=20)
    p = cm.predict_lgbm(models, ds, cm.climatology(ds.y))
    assert p.shape == (len(ds), cm.N_OUT) and np.isfinite(p).all()
