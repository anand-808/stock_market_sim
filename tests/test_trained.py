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

