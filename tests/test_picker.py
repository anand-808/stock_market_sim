"""Step 12: strategy picker."""
import math
from dataclasses import replace
from datetime import date

import pytest

from optionselling.harness import Plan, bars_from_history, price_history, backtest, synthetic_history, synthetic_regime_path
from optionselling.picker import (
    NO_TRADE,
    PickerRules,
    Situation,
    candidates_for,
    pick,
    pick_view,
    picker_builder,
    rank_with_evaluator,
    situation,
)
from optionselling.strategies import FULL_LIBRARY, LIBRARY
from optionselling.volatility import synthetic_daily_bars

UP = {"bull_put_spread", "long_call"}
DOWN = {"bear_call_spread", "long_put"}
DEFINED_OR_NOTHING = {NO_TRADE, "iron_condor", "iron_butterfly"}


def sit(**kw) -> Situation:
    base = dict(day="2026-11-30", spot=24000.0, regime="calm", regime_probability=0.9, regime_source="given", trend=0,
                trend_z=0.2, strong_trend=False, iv=0.14, forecast=0.11, iv_gap=0.03, iv_verdict="rich",
                call_wall=24300.0, put_wall=23700.0, inside_range=True, event=None, sharp_fall=False,
                iv_spiked=False)
    base.update(kw)
    return Situation(**base)


def top(s, side):
    return candidates_for(s, side)[0].key


def keys(s, side, n=2):
    return [c.key for c in candidates_for(s, side)[:n]]


# ---- selling rules -----------------------------------------------------------------------------


def test_selling_high_iv_sideways_suggests_strangle_or_iron_condor():
    assert set(keys(sit(), "selling")) == {"short_strangle", "iron_condor"}


def test_selling_trend_suggests_rule_set_in_trend_direction():
    up = sit(regime="trending", trend=1, trend_z=1.6)
    down = sit(regime="trending", trend=-1, trend_z=-1.6)
    assert top(up, "selling") == "bull_put_spread"
    assert top(down, "selling") == "bear_call_spread"
    assert top(sit(regime="calm", trend=1, trend_z=2.4, strong_trend=True), "selling") == "bull_put_spread"
    assert top(sit(regime="calm", trend=1, trend_z=1.2), "selling") in {"short_strangle", "iron_condor"}


def test_selling_stressed_suggests_defined_risk_or_no_trade():
    assert top(sit(regime="stressed"), "selling") in DEFINED_OR_NOTHING
    assert top(sit(regime="stressed", iv_verdict="cheap", iv_gap=-0.05), "selling") == NO_TRADE
    for c in candidates_for(sit(regime="stressed"), "selling"):
        assert c.key == NO_TRADE or c.defined_risk


def test_selling_cheap_iv_and_events_push_towards_no_trade():
    assert top(sit(iv_verdict="cheap", iv_gap=-0.03), "selling") == NO_TRADE
    before = candidates_for(sit(event="Policy"), "selling")
    assert before[0].key in DEFINED_OR_NOTHING
    open_risk = {c.key: c.score for c in before if not c.defined_risk}
    calm = {c.key: c.score for c in candidates_for(sit(), "selling")}
    assert all(open_risk[k] < calm[k] for k in open_risk)


def test_chain_levels_change_the_scores():
    inside = {c.key: c.score for c in candidates_for(sit(), "selling")}
    outside = {c.key: c.score for c in candidates_for(sit(inside_range=False, spot=24400.0), "selling")}
    assert outside["short_strangle"] < inside["short_strangle"]


# ---- buying rules ---------------------------------------------------------------------------


def test_buying_clear_trend_with_fair_iv_suggests_futures_in_trend_direction():
    up = sit(regime="trending", trend=1, trend_z=1.8, iv_verdict="cheap", iv_gap=-0.02)
    down = sit(regime="trending", trend=-1, trend_z=-1.8, iv_verdict="fair", iv_gap=-0.005)
    assert top(up, "buying") == "long_call"
    assert top(down, "buying") == "long_put"
    rich = replace(up, iv_verdict="rich", iv_gap=0.03)
    assert top(rich, "buying") == NO_TRADE


def test_buying_event_with_high_iv_suggests_outlay_set_or_no_buy():
    flat = sit(event="Policy")
    assert top(flat, "buying") == NO_TRADE
    trending = sit(event="Policy", regime="trending", trend=-1, trend_z=-1.5)
    assert top(trending, "buying") == NO_TRADE
    assert "long_put" in keys(trending, "buying")


def test_buying_sideways_without_catalyst_is_no_buy():
    cands = candidates_for(sit(iv_verdict="cheap", iv_gap=-0.02), "buying")
    assert cands[0].key == NO_TRADE and cands[0].score >= 0.8


def test_buying_after_sharp_fall_unless_iv_already_spiked():
    fall = sit(regime="stressed", sharp_fall=True, iv_verdict="fair", iv_gap=0.0)
    assert set(keys(fall, "buying")) == {"long_put"}
    spiked = replace(fall, iv_spiked=True)
    assert top(spiked, "buying") == NO_TRADE
    assert "long_put" not in [c.key for c in candidates_for(spiked, "buying")]


def test_sides_share_one_situation_and_output_and_validate():
    s = sit()
    for side in ("selling", "buying"):
        cands = candidates_for(s, side)
        assert cands and all(c.side == side and 0 <= c.score <= 1 and c.reasons for c in cands)
        assert all(c.key == NO_TRADE or FULL_LIBRARY[c.key].family == side for c in cands)
        assert [c.score for c in cands] == sorted((c.score for c in cands), reverse=True)
    with pytest.raises(ValueError):
        candidates_for(s, "both")
    with pytest.raises(ValueError):
        picker_builder("both")


# ---- situation from data and the evaluator ranking -------------------------------------------


@pytest.fixture(scope="module")
def daily_bars():
    return synthetic_daily_bars(date(2025, 1, 1), 160, seed=5)


def test_situation_from_frame_and_bars(priced, daily_bars, now):
    s = situation(priced, daily_bars, now)
    assert s.regime in ("calm", "trending", "stressed") and s.regime_source == "model"
    assert math.isfinite(s.iv) and math.isfinite(s.forecast) and s.iv_verdict in ("rich", "fair", "cheap")
    assert s.iv_gap == pytest.approx(s.iv - s.forecast)
    assert s.put_wall < s.call_wall
    short = situation(priced, daily_bars[:30], now)
    assert short.regime_source == "rules"
    given = situation(priced, daily_bars, now, regime="stressed")
    assert given.regime == "stressed" and given.regime_source == "given"


def test_situation_flags_sharp_fall_and_iv_spike(priced, daily_bars, now):
    bars = [dict(b) for b in daily_bars]
    bars[-1]["close"] = bars[-2]["close"] * 0.95           # a five percent fall in the last session
    for b in bars[-5:]:
        b["vix_close"] = priced.frame.vix - 6.0
    s = situation(priced, bars, now, rules=PickerRules(forecaster="baseline"))
    assert s.sharp_fall and s.iv_spiked


def test_evaluator_ranking_keeps_every_candidate(priced, daily_bars, now):
    p = pick(priced, daily_bars, "selling", now, regime="calm", forecast=0.08)
    ranked = rank_with_evaluator(p, priced, daily_bars, now, top=3)
    assert sorted(c.key for c in ranked.candidates) == sorted(c.key for c in p.candidates)
    evaluated = [c for c in ranked.candidates if c.evaluation is not None]
    assert evaluated and all("expected_value" in c.evaluation or c.evaluation["take"] is False for c in evaluated)
    first = ranked.candidates[0]
    if first.key != NO_TRADE:
        assert first.evaluation is not None and first.evaluation["take"]


def test_pick_view_for_the_desk(priced, daily_bars, now):
    for side in ("selling", "buying"):
        v = pick_view(priced, daily_bars, side, now)
        assert v["side"] == side and v["candidates"] and v["situation"]["regime"]
    assert pick_view(priced, daily_bars[:5], "selling", now) is None


# ---- done when ---------------------------------------------------------------------------------

SEEDS = (1, 2, 3, 4)
DAYS = 160


def _true_trend_signs(path, bars):
    """Net direction of each true trending episode (from the close before it to its last close)."""
    sign, i = {}, 0
    while i < len(path):
        if path[i] != "trending":
            i += 1
            continue
        j = i
        while j + 1 < len(path) and path[j + 1] == "trending":
            j += 1
        s = 1 if bars[j]["close"] > bars[max(i - 1, 0)]["close"] else -1
        sign.update({k: s for k in range(i, j + 1)})
        i = j + 1
    return sign


@pytest.fixture(scope="module")
def regime_replays():
    from optionselling.config import DEFAULT

    out = []
    for seed in SEEDS:
        path = synthetic_regime_path(DAYS, seed=seed)
        world = price_history(synthetic_history(date(2025, 1, 6), DAYS, DEFAULT, interval_minutes=60, seed=seed,
                                                strikes_each_side=10, regime_path=path), DEFAULT)
        bars = bars_from_history(world)
        item = {"path": path, "bars": bars, "index": {b["day"]: i for i, b in enumerate(bars)}}
        same_days = lambda p, c: True if len(c["bars"]) >= 30 else "warming up"  # noqa: E731
        for side, fixed_key in (("selling", "short_strangle"), ("buying", "long_strangle")):
            builder = picker_builder(side, DEFAULT)
            item[side] = {
                "picker": backtest(Plan("regime-based choice", LIBRARY["short_strangle"], builder=builder), world, DEFAULT),
                "fixed": backtest(Plan(f"fixed {fixed_key}", FULL_LIBRARY[fixed_key], entry_filter=same_days), world, DEFAULT),
                "picks": builder.picks,
            }
        out.append(item)
    return out


@pytest.mark.parametrize("side", ["selling", "buying"])
def test_regime_based_choice_beats_a_fixed_strategy(regime_replays, side):
    """Done when: the backtester shows the regime-based choice beats a fixed strategy."""
    picker_trades, fixed_trades, wins = [], [], 0
    for item in regime_replays:
        pk, fx = item[side]["picker"], item[side]["fixed"]
        picker_trades += pk.trades
        fixed_trades += fx.trades
        wins += pk.risk_adjusted()["ratio"] > fx.risk_adjusted()["ratio"]
    p = pk.risk_adjusted(picker_trades)
    f = fx.risk_adjusted(fixed_trades)
    assert p["trades"] >= 40
    assert p["ratio"] > f["ratio"] and p["ratio"] > 0
    assert sum(r.gd for r in picker_trades) > sum(r.gd for r in fixed_trades)
    assert p["max_drawdown"] < f["max_drawdown"]
    assert wins >= 3


def test_sensible_candidates_on_past_days(regime_replays):
    """Done when: it gives sensible candidates on past days (checked against the true regimes)."""
    tally = {k: [0, 0] for k in ("sort_stressed", "sort_calm", "sort_trend_dir", "proc_calm", "proc_trend_dir")}

    def score(name, ok):
        tally[name][0] += bool(ok)
        tally[name][1] += 1

    for item in regime_replays:
        path, index = item["path"], item["index"]
        signs = _true_trend_signs(path, item["bars"])
        for side in ("selling", "buying"):
            for p in item[side]["picks"]:
                i = index[p.situation.day]
                key, regime = p.top().key, path[i]
                assert p.candidates and p.situation.day == item["bars"][i]["day"]
                direction = 1 if key in UP else -1 if key in DOWN else 0
                if side == "selling":
                    if regime == "stressed":
                        score("sort_stressed", key in DEFINED_OR_NOTHING)
                    elif regime == "calm":
                        score("sort_calm", direction == 0)
                    elif direction:
                        score("sort_trend_dir", direction == signs[i])
                else:
                    if regime == "calm":
                        score("proc_calm", key == NO_TRADE)
                    elif regime == "trending" and direction:
                        score("proc_trend_dir", direction == signs[i])
    share = {k: v[0] / v[1] for k, v in tally.items() if v[1]}
    assert all(v[1] >= 20 for v in tally.values()), tally
    assert share["sort_stressed"] >= 0.6, share
    assert share["sort_calm"] >= 0.75, share
    assert share["sort_trend_dir"] >= 0.65, share
    assert share["proc_calm"] >= 0.7, share
    assert share["proc_trend_dir"] >= 0.65, share
