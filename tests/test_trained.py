"""The shipped real history and the trained model files in optionselling/trained/."""
import math

from optionselling.config import DEFAULT
from optionselling.telemetry import TelemetryStore
from optionselling.trained import HISTORY_CSV, history_bars, load_model_json, seed_daily_bars
from optionselling.volatility import (GJRGARCHForecaster, HARRVForecaster, fit_cached, is_real_history,
                                      synthetic_daily_bars, trained_forecaster)
from datetime import date


def test_history_is_clean():
    bars = history_bars()
    assert HISTORY_CSV.exists() and len(bars) > 4000
    days = [b["day"] for b in bars]
    assert days == sorted(days) and len(set(days)) == len(days)
    for b in bars:
        assert 0 < b["low"] <= min(b["open"], b["close"]) <= max(b["open"], b["close"]) <= b["high"]
    assert is_real_history(bars)


def test_seed_daily_bars_adds_and_replaces_only_own_bars(tmp_path):
    store = TelemetryStore(tmp_path / "t.db", DEFAULT)
    first = history_bars()[0]
    store.save_daily_bar(date.fromisoformat(first["day"]), 1, 2, 0.5, 1.5, source="nse")
    last = history_bars()[-1]
    store.save_daily_bar(date.fromisoformat(last["day"]), 1, 2, 0.5, 1.5, source="own")
    added = seed_daily_bars(store)
    stored = store.daily_bars()
    assert added == len(history_bars()) - 1          # the nse day kept, the own day replaced
    assert stored[0]["close"] == 1.5 and stored[0]["source"] == "nse"
    assert stored[-1]["close"] == last["close"] and stored[-1]["source"] == "kite"
    assert seed_daily_bars(store) == 0               # running it again changes nothing
    store.close()


def test_forecaster_round_trip():
    bars = history_bars()[-800:]
    g = GJRGARCHForecaster().fit(bars)
    g2 = GJRGARCHForecaster.from_dict(g.to_dict()).refilter(bars)
    assert math.isclose(g.forecast(5), g2.forecast(5), rel_tol=1e-9)
    h = HARRVForecaster().fit(bars)
    h2 = HARRVForecaster.from_dict(h.to_dict()).refilter(bars)
    assert math.isclose(h.forecast(5), h2.forecast(5), rel_tol=1e-9)


def test_trained_parameters_only_for_real_history():
    raw = load_model_json("volatility")
    assert raw and raw["kind"] == "volatility"
    real = history_bars()
    model = trained_forecaster("gjr_garch", real)
    assert model is not None and math.isclose(model.params.beta, raw["gjr_garch"]["beta"])
    assert fit_cached("gjr_garch", real).params == model.params
    synthetic = synthetic_daily_bars(date(2022, 1, 3), 300, seed=3)
    assert trained_forecaster("gjr_garch", synthetic) is None


def test_regime_model_round_trip_and_trend_split():
    from optionselling.regime import HiddenMarkovModel, regime_observations

    bars = history_bars()[-700:]
    _, X = regime_observations(bars)
    m = HiddenMarkovModel(seed=0, n_init=2).fit(X)
    m2 = HiddenMarkovModel.from_dict(m.to_dict())
    a, b = m.calls(X), m2.calls(X)
    assert all(math.isclose(x[k], y[k], abs_tol=1e-9) for x, y in zip(a, b) for k in x)
    m2.names = {0: "stressed", 1: "calm", 2: "calm"}
    m2.trend_split = 1.0
    calls = m2.calls(X)
    for row, p in zip(X, calls):
        if row[0] < 1.0:
            assert p["trending"] == 0.0
        else:
            assert p["calm"] == 0.0
        assert math.isclose(sum(p.values()), 1.0)


def test_trained_regime_only_for_real_history():
    from optionselling.regime import regime_model_for, regime_observations, trained_regime_model

    raw = load_model_json("regime")
    if raw is None:   # not trained yet in this checkout
        return
    real = history_bars()
    assert trained_regime_model(real) is not None
    synthetic = synthetic_daily_bars(date(2022, 1, 3), 300, seed=3)
    assert trained_regime_model(synthetic) is None
    _, X = regime_observations(synthetic)
    assert regime_model_for(synthetic, X).loglik != raw["model"]["loglik"]


def test_trained_fall_table_only_for_real_history():
    from optionselling.fall_response import FallResponseTable, fall_table_cached, trained_fall_table

    raw = load_model_json("fall")
    if raw is None:   # not trained yet in this checkout
        return
    table = FallResponseTable.from_dict(raw["table"])
    real = history_bars()
    assert trained_fall_table(real) is not None
    assert fall_table_cached(real).study == table.study
    synthetic = synthetic_daily_bars(date(2022, 1, 3), 300, seed=3)
    assert trained_fall_table(synthetic) is None
    hit = table.lookup(-1.5, "calm")
    assert hit.is_fall and hit.count >= 15 and hit.vix_change


def test_trained_gap_model_skips_unreal_opens_and_adds_new_nights():
    from optionselling.carry import GAP_HISTORY_START, gap_model_for, trained_gap_model

    raw = load_model_json("gap")
    if raw is None:   # not trained yet in this checkout
        return
    assert raw["records_first_day"] >= GAP_HISTORY_START
    real = history_bars()
    model = trained_gap_model(real)
    assert model is not None and model.n == len(raw["records"])
    extra = dict(real[-1], day="2099-01-05", open=real[-1]["close"] * 1.01, close=real[-1]["close"] * 1.02)
    longer = real + [extra]
    assert trained_gap_model(longer).n == len(raw["records"]) + 1
    synthetic = synthetic_daily_bars(date(2022, 1, 3), 300, seed=3)
    assert trained_gap_model(synthetic) is None
    assert gap_model_for(synthetic).n == len(synthetic) - 1


def test_export_datasets_one_folder_per_model(tmp_path):
    import csv

    from optionselling.training import export_datasets

    bars = history_bars()
    counts = export_datasets(bars, tmp_path, say=lambda *_: None)
    assert counts["volatility"] == len(bars)
    for name in ("volatility", "regime", "fall"):
        assert (tmp_path / name / "raw_nifty_vix_daily.csv").exists()
        with open(tmp_path / name / f"{name}_dataset.csv", newline="") as fh:
            rows = list(csv.DictReader(fh))
        assert len(rows) == counts[name] and rows[0]["day"] <= rows[-1]["day"]
    assert (tmp_path / "premium" / "PENDING.md").exists() and (tmp_path / "README.md").exists()


def test_gap_model_recent_window():
    from optionselling.carry import GapModel, trained_gap_model

    m = GapModel(min_count=1, recent=3)
    m.records = [{"gap": g, "regime": "calm", "strength": "mid", "event": False, "long_break": False, "cue": None,
                  "vix": math.nan, "intraday": 0.0} for g in (0.1, 0.2, 0.3, 0.4, 0.5)]
    gaps, _ = m.conditional()
    assert sorted(gaps.tolist()) == [0.3, 0.4, 0.5]
    raw = load_model_json("gap")
    if raw is not None:
        assert trained_gap_model(history_bars()).recent == raw["recent_nights"]
