"""Step 8: regime model."""
from datetime import date

import numpy as np
import pytest

from optionselling.config import DEFAULT
from optionselling.harness import Plan, bars_from_history, price_history, backtest, synthetic_history, synthetic_regime_path
from optionselling.regime import (
    REGIMES,
    HiddenMarkovModel,
    compare_with_rules,
    current_regime,
    regime_observations,
    regime_separation,
    regimes_for_entry,
    regimes_without_look_ahead,
)
from optionselling.strategies import BUYING_LIBRARY
from optionselling.volatility import rule_regime


@pytest.fixture(scope="module")
def world():
    regime_path = synthetic_regime_path(300, seed=2)
    raw = synthetic_history(date(2025, 1, 6), 300, DEFAULT, interval_minutes=60, seed=2, strikes_each_side=10,
                            regime_path=regime_path)
    bars = bars_from_history(raw)
    truth = {b["day"]: r for b, r in zip(bars, regime_path)}
    calls = regimes_without_look_ahead(bars, warmup=120, refit_every=40)
    return raw, bars, truth, calls


def test_observations_do_not_look_ahead(world):
    _, bars, _, _ = world
    days, X = regime_observations(bars)
    days_short, X_short = regime_observations(bars[:200])
    assert days[: len(days_short)] == days_short
    assert np.allclose(X[: len(X_short)], X_short)
    assert X.shape[1] == 3


def test_model_fit_names_and_filtering(world):
    _, bars, _, _ = world
    days, X = regime_observations(bars)
    model = HiddenMarkovModel().fit(X)
    assert set(model.names.values()) == set(REGIMES)
    probs = model.filter(X)
    assert np.allclose(probs.sum(axis=1), 1.0)
    i = 150
    assert np.allclose(model.filter(X[: i + 1])[-1], probs[i])       # filtering never uses later days
    stressed = next(s for s, n in model.names.items() if n == "stressed")
    calm = next(s for s, n in model.names.items() if n == "calm")
    assert model.means[stressed, 1] > model.means[calm, 1]
    with pytest.raises(ValueError):
        HiddenMarkovModel().fit(X[:20])
    call = current_regime(bars, model)
    assert call.regime in REGIMES and 0 < call.probability <= 1


def test_model_finds_true_regimes_better_than_rules(world):
    _, bars, truth, calls = world
    cmp = compare_with_rules(bars, calls, truth)
    assert cmp["model_vs_truth"] >= 0.85
    assert cmp["model_vs_truth"] > cmp["rules_vs_truth"]


def test_regimes_for_entry_use_the_previous_day(world):
    _, bars, _, calls = world
    shifted = regimes_for_entry(calls, bars)
    day_list = [b["day"] for b in bars]
    some = next(d for d in day_list[1:] if day_list[day_list.index(d) - 1] in calls)
    assert shifted[some] == calls[day_list[day_list.index(some) - 1]].regime


def test_strategies_behave_clearly_differently_per_regime(world):
    """Done when: strategies backtested per regime show clearly different behaviour."""
    raw, bars, _, calls = world
    hist = price_history(raw, DEFAULT)
    plan = Plan("same-day long straddle", BUYING_LIBRARY["long_straddle"])
    model_trades = backtest(plan, hist, DEFAULT, regimes=regimes_for_entry(calls, bars))
    rules_trades = backtest(plan, hist, DEFAULT, regimes=regimes_for_entry(rule_regime(bars), bars))
    sep = regime_separation(model_trades.trades, "stressed", "calm")
    assert sep["n_a"] >= 10 and sep["n_b"] >= 10
    assert sep["mean_a"] > 0 > sep["mean_b"] and sep["t"] > 2
    assert sep["t"] > regime_separation(rules_trades.trades, "stressed", "calm")["t"]
