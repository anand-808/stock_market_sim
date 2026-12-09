"""Step 6: volatility forecast and IV vs vol gap."""
import math
from datetime import date

import numpy as np
import pytest

from optionselling.clock import is_operating_day
from optionselling.volatility import (
    GJRGARCHForecaster,
    HARRVForecaster,
    BaselineForecaster,
    daily_variances,
    forecast_report,
    garman_klass_variance,
    parkinson_variance,
    realized,
    rule_regime,
    synthetic_daily_bars,
    walk_forward_validation,
    variance_risk_premium,
)


@pytest.fixture(scope="module")
def bars():
    return synthetic_daily_bars(date(2022, 1, 3), 900, seed=11)


def test_estimators_on_a_known_bar():
    bar = {"open": 100.0, "high": 102.0, "low": 99.0, "close": 101.0}
    hl = math.log(102 / 99)
    assert parkinson_variance(bar) == pytest.approx(hl * hl / (4 * math.log(2)))
    assert garman_klass_variance(bar) == pytest.approx(0.5 * hl * hl - (2 * math.log(2) - 1) * math.log(1.01) ** 2)
    two = [{"day": "d1", "open": 100, "high": 101, "low": 99, "close": 100},
           {"day": "d2", "open": 101, "high": 103, "low": 100, "close": 102}]
    total = daily_variances(two, "total")
    assert total[1] == pytest.approx(math.log(101 / 100) ** 2 + garman_klass_variance(two[1]))


def test_synthetic_bars_are_consistent(bars):
    assert len(bars) == 900
    for b in bars[:200]:
        assert b["low"] <= min(b["open"], b["close"]) <= max(b["open"], b["close"]) <= b["high"]
        assert is_operating_day(date.fromisoformat(b["day"]))
    r = np.diff(np.log([b["close"] for b in bars]))
    assert realized(bars, 20, "close") == pytest.approx(math.sqrt(np.mean(r[-20:] ** 2) * 252))


def test_forecasters_fit_and_recover_asymmetry(bars):
    asym = GJRGARCHForecaster().fit(bars)
    assert asym.params.persistence < 1
    assert asym.params.lean > asym.params.alpha          # falls raise volatility more than rises
    for model in (BaselineForecaster().fit(bars), HARRVForecaster().fit(bars), asym):
        one, ten = model.forecast(1), model.forecast(10)
        assert 0.02 < one < 1.0 and 0.02 < ten < 1.0
    with pytest.raises(ValueError):
        GJRGARCHForecaster().fit(bars[:30])


@pytest.mark.parametrize("make", [GJRGARCHForecaster, HARRVForecaster])
def test_walk_forward_error_beats_the_baseline(bars, make):
    """Done when: walk-forward error beats the baseline."""
    res = walk_forward_validation(bars, make, start=400, refit_every=50)
    assert res["days"] > 400
    assert res["beats_baseline"] and res["qlike_model"] < res["qlike_baseline"]


def test_uncertainty_gap_and_report(bars):
    assert variance_risk_premium(0.16, 0.12).verdict == "rich"
    assert variance_risk_premium(0.16, 0.12).favours == "sellers"
    assert variance_risk_premium(0.10, 0.14).verdict == "cheap"
    assert variance_risk_premium(0.10, 0.14).favours == "buyers"
    assert variance_risk_premium(0.12, 0.125).verdict == "fair"
    rep = forecast_report(bars, iv=0.2, days_to_expiry=7)
    assert set(rep["forecasts"]) == {"baseline", "har_rv", "gjr_garch"}
    assert rep["model"] == "gjr_garch" and rep["sessions_to_expiry"] == 5
    assert rep["gap"]["gap"] == pytest.approx(0.2 - rep["to_expiry"])
    quick = forecast_report(bars, models=("har_rv",), model="har_rv")
    assert set(quick["forecasts"]) == {"baseline", "har_rv"}


def test_rule_regime(bars):
    regimes = rule_regime(bars)
    assert set(regimes.values()) <= {"calm", "trending", "stressed"}
    crash = [dict(b) for b in bars[:120]]
    crash[100] = dict(crash[100], close=crash[99]["close"] * 0.9, low=crash[99]["close"] * 0.89)
    assert rule_regime(crash)[crash[101]["day"]] == "stressed"
