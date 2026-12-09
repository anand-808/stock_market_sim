"""Step 9: premium model upgrade (IV change model, sequential lightGBM, walk-forward validation)."""
import math
from datetime import date

import numpy as np
import pytest

from optionselling.evaluator import EvaluatorSettings, evaluate_entry
from optionselling.harness import price_history
from optionselling.premium_model import (
    FEATURES,
    PremiumModel,
    StagedTrees,
    iv_change_rows,
    synthetic_iv_history,
    walk_forward_validation,
)
from optionselling.strategies import LIBRARY, BUYING_LIBRARY, build
from optionselling.volatility import synthetic_daily_bars


@pytest.fixture(scope="module")
def learnable():
    return price_history(synthetic_iv_history(date(2024, 1, 1), 320, seed=5))


@pytest.fixture(scope="module")
def rows(learnable):
    return iv_change_rows(learnable)


def test_trees_learn_steps_and_missing_values(tmp_path):
    rng = np.random.default_rng(0)
    X = rng.normal(size=(4000, 3))
    X[rng.random(4000) < 0.2, 1] = np.nan
    y = np.where(X[:, 0] > 0.3, 1.0, 0.0) + np.where(np.isnan(X[:, 1]), 0.5, 0.0) + 0.1 * rng.normal(size=4000)
    trees = StagedTrees(n_trees=200, learning_rate=0.1, min_leaf=20, seed=1).fit(X, y)
    Xt = np.array([[1.0, 0.0, 0.0], [-1.0, 0.0, 0.0], [1.0, np.nan, 0.0], [-1.0, np.nan, 0.0]])
    p = trees.predict(Xt)
    assert p == pytest.approx([1.0, 0.0, 1.5, 0.5], abs=0.1)
    assert trees.profit[0] > trees.profit[2] and trees.profit[1] > trees.profit[2]
    again = StagedTrees.from_dict(trees.to_dict())
    assert np.allclose(again.predict(Xt), p)


def test_trees_stay_flat_without_signal():
    rng = np.random.default_rng(1)
    X, y = rng.normal(size=(3000, 4)), rng.normal(size=3000)
    trees = StagedTrees(seed=2).fit(X, y)
    assert len(trees.trees) < 60                      # early stopping keeps it short
    assert np.std(trees.predict(X)) < 0.2 * np.std(y)
    with pytest.raises(ValueError):
        StagedTrees().fit(X[:50], y[:50])


def test_rows(rows, learnable):
    assert rows.X.shape == (len(rows), len(FEATURES))
    assert np.isfinite(rows.y).all() and np.abs(rows.y).max() <= 0.5
    assert (rows.days_to_expiry >= 1.0).all()
    assert (np.diff(rows.day_index) >= 0).all()                         # sorted by time
    assert rows.day_index.max() + rows.ahead < len(rows.days)
    assert set(rows.regime.tolist()) <= {"calm", "trending", "stressed", ""}
    for name in ("vix", "iv", "days_to_expiry", "moneyness", "move_1d", "kind"):
        assert np.isfinite(rows.X[:, FEATURES.index(name)]).mean() > 0.99
    two = iv_change_rows(learnable, ahead=2)
    assert two.ahead == 2 and len(two) < len(rows) + 2000


def test_done_when_beats_no_change_consistently(rows):
    rep = walk_forward_validation(rows, min_train_sessions=100)
    assert rep["beats_baseline"], rep["reasons"]
    assert rep["overall"]["improvement_pct"] > 5 and rep["block_win_share"] >= 0.65 and rep["t_stat"] >= 2
    assert rep["without_best"]["improvement_pct"] > 0
    assert rep["premium"]["improvement_pct"] > 0                  # premium error once the spot move is known
    assert set(rep["by_regime"]) and set(rep["by_days_to_expiry"])
    assert sum(v["rows"] for v in rep["by_regime"].values()) == rep["rows"]


def test_nothing_to_learn_is_not_called_a_win():
    data = iv_change_rows(price_history(synthetic_iv_history(date(2024, 1, 1), 320, seed=5, learnable=False)))
    rep = walk_forward_validation(data, min_train_sessions=100)
    assert not rep["beats_baseline"] and rep["reasons"]


def test_validation_never_trains_on_the_block_it_predicts(rows):
    seen = []

    class Recording(PremiumModel):
        def fit(self, data):
            seen.append(int(data.day_index.max()) + data.ahead)
            return super().fit(data)

    rep = walk_forward_validation(rows, lambda: Recording(rows.ahead, StagedTrees(n_trees=30)), min_train_sessions=100,
                              block_sessions=20, refit_every=20)
    starts = [rows.days.index(b["first"]) for b in rep["per_block"]]
    assert len(seen) == len(starts) and all(s <= b for s, b in zip(seen, starts))


def test_model_save_load_and_live_predictions(rows, learnable, tmp_path):
    model = PremiumModel(1, StagedTrees(n_trees=80, seed=3)).fit(rows)
    path = tmp_path / "model.json"
    model.save(path)
    again = PremiumModel.load(path)
    assert np.allclose(again.predict(rows.X[:200]), model.predict(rows.X[:200]))
    assert again.meta["rows"] == len(rows) and [k for k, _ in again.importance()] and again.importance(3)
    ts, priced = learnable[-1]
    prev = learnable[-2][1]
    from optionselling.harness import bars_from_history

    bars = bars_from_history(learnable)
    table = again.predict_chain(priced, bars, regime="calm", prev=prev)
    assert table and all(math.isfinite(r["iv_change"]) and r["iv_next"] == pytest.approx(r["iv"] + r["iv_change"])
                         for r in table)
    b = build(BUYING_LIBRARY["long_call"], priced)
    preds = again.predict_legs(b.legs, priced, bars, regime="calm")
    assert len(preds) == len(b.legs) and all(p is not None and math.isfinite(p) for p in preds)
    bad = again.to_dict()
    bad["features"] = bad["features"][:-1]
    with pytest.raises(ValueError):
        PremiumModel.from_dict(bad)


class FixedModel:
    """Stands in for a fitted model: the same IV change for every leg."""

    ahead, warn_share, fail_share = 1, 0.03, 0.08

    def __init__(self, change):
        self.change = change

    def predict_legs(self, legs, priced, bars, regime=None, now=None, cfg=None, prev=None):
        return [self.change for _ in legs]


def test_evaluator_premium_check(priced, now):
    raw = synthetic_daily_bars(date(2025, 1, 6), 200, seed=3, long_trade_vol=0.10)
    k = priced.frame.spot / raw[-1]["close"]
    bars = [dict(x, open=x["open"] * k, high=x["high"] * k, low=x["low"] * k, close=x["close"] * k) for x in raw]
    fast = EvaluatorSettings(paths=600)
    proc_b = build(BUYING_LIBRARY["long_call"], priced)
    falling = evaluate_entry(proc_b, priced, bars, now, "intraday", settings=fast, premium_model=FixedModel(-0.03))
    check = next(c for c in falling.checks if c.name == "Premium model")
    assert check.status == "fail" and "premium expected to fall" in check.detail and not falling.take
    assert falling.numbers["premium_model"]["value_change"] < 0
    rising = evaluate_entry(proc_b, priced, bars, now, "intraday", settings=fast, premium_model=FixedModel(0.01))
    assert next(c for c in rising.checks if c.name == "Premium model").status == "pass"
    sort_b = build(LIBRARY["short_strangle"], priced)
    eases = evaluate_entry(sort_b, priced, bars, now, settings=fast, premium_model=FixedModel(-0.01))
    assert next(c for c in eases.checks if c.name == "Premium model").status == "pass"
    assert eases.numbers["premium_model"]["value_change"] > 0          # sold options profit when IV eases
    plain = evaluate_entry(sort_b, priced, bars, now, settings=fast)
    assert "Premium model" not in {c.name for c in plain.checks}


def test_cli_premium_model(tmp_path, capsys):
    from optionselling.cli import main

    path = tmp_path / "model.json"
    main(["premium-model", "--days", "220", "--trees", "40", "--min-train", "100", "--save", str(path)])
    out = capsys.readouterr().out
    assert "Walk-forward validation:" in out and "Beats the baseline consistently:" in out and path.exists()
    main(["evaluate", "--strategy", "long_call", "--premium-model", str(path)])
    assert "Premium model:" in capsys.readouterr().out
