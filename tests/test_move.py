"""Step 21: move signals."""
import math
from datetime import date, time

import pytest

from optionselling.config import DEFAULT
from optionselling.edge import edge_check
from optionselling.harness import synthetic_history
from optionselling.model import Kind
from optionselling.move import FEATURES, MoveModel, BaselineSignal, available_backend, build_samples, walk_forward_validate


def world(bias, seed, days=420):
    return synthetic_history(date(2024, 1, 8), days, DEFAULT, interval_minutes=60, seed=seed, realized_ratio=1.0,
                             strikes_each_side=8, gap_bias=bias)


@pytest.fixture(scope="module")
def biased():
    return build_samples(world(2.0, 4), decision_time=time(15, 10), window_end="open")


@pytest.fixture(scope="module")
def noise():
    return build_samples(world(0.0, 9), decision_time=time(15, 10), window_end="open")


def test_samples_have_no_look_ahead_and_correct_labels():
    hist = world(0.0, 2, days=40)
    samples = build_samples(hist, decision_time=time(15, 10), window_end="open")
    assert samples and set(samples[0].features) == set(FEATURES)
    by_day = {}
    for ts, frame in hist:
        by_day.setdefault(ts.date(), []).append((ts, frame))
    days = sorted(by_day)
    s = samples[0]
    i = days.index(s.day)
    decision = next(f for ts, f in by_day[s.day] if ts.time() >= time(15, 10))
    next_open = by_day[days[i + 1]][0][1]
    assert s.spot == decision.spot
    assert s.move == pytest.approx(math.log(next_open.spot / decision.spot))
    prev_close = by_day[days[i - 1]][-1][1].spot
    assert s.features["ret_1d"] == pytest.approx(math.log(s.spot / prev_close))
    assert 0 <= s.features["close_strength"] <= 1
    assert s.features["day_of_week"] == s.day.weekday()


def test_model_outputs(biased):
    model = MoveModel().fit(biased[:200])
    preds = model.predict(biased[200:220])
    for p in preds:
        assert 0 <= p["p_up"] <= 1 and 0 <= p["p_down"] <= 1
        assert p["q10"] <= p["q50"] <= p["q90"]
        assert p["signal"] in ("up", "down", "no_signal")
        assert MoveModel.expected_abs_move(p, 24000) > 0
    assert model.backend == available_backend()
    with pytest.raises(ValueError):
        MoveModel().fit(biased[:30])
    ref = BaselineSignal().fit(biased[:200])
    assert all(p["signal"] == ("up" if s.features["ret_1d"] >= 0 else "down")
               for s, p in zip(biased[200:220], ref.predict(biased[200:220])))


def test_model_beats_baseline_where_there_is_signal(biased):
    """Done when: it beats the baseline consistently in walk-forward tests, including after costs."""
    rep = walk_forward_validate(biased, folds=4, min_train=150)
    assert rep["verdict"] == "model" and rep["folds_won"] >= 3
    m, r = rep["overall"]["model"], rep["overall"]["baseline"]
    assert m["brier"] < r["brier"] and m["avg_move_after_costs"] > r["avg_move_after_costs"] > -math.inf
    assert set(rep["by_day_type"]) <= {"weekday", "pre-weekend"}
    assert rep["by_regime"]


def test_model_that_finds_nothing_leaves_the_rules(noise):
    """A model that finds nothing is a valid result, and then the buyer side stays rule-based."""
    rep = walk_forward_validate(noise, folds=4, min_train=150)
    assert rep["verdict"] == "rules"
    assert rep["overall"]["model"]["calls"] < len(noise) // 4      # it mostly abstains


def test_move_model_feeds_the_edge_check(biased, priced):
    model = MoveModel().fit(biased[:250])
    fn = model.move_function(biased[260])
    expiry = priced.nearest_expiry()
    v = edge_check(priced, Kind.UPPER, priced.central_strike(expiry), expiry, 1.0, 0.13, move_model=fn)
    assert v.model_move is not None and v.model_move > 0
