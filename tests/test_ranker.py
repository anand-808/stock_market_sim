"""Step 25: the strategy ranker trained on history, its replay, its validation and its place in Best for now."""
import json
import math
from datetime import date, timedelta

import numpy as np
import pytest

from optionselling.config import DEFAULT
from optionselling.costs import CostModel
from optionselling.ranker import (
    CORE,
    DAY_FEATURES,
    FEATURES,
    Ranker,
    compare,
    day_feature_table,
    day_picks,
    expiry_index,
    live_features,
    manage,
    real_value,
    replay_day,
    synthetic_priced,
    usable_for_desk,
)
from optionselling.strategies import FULL_LIBRARY, build
from optionselling.suggest import suggest
from optionselling.volatility import synthetic_daily_bars


def weekdays(start: date, n: int) -> list[date]:
    out, d = [], start
    while len(out) < n:
        if d.weekday() < 5:
            out.append(d)
        d += timedelta(days=1)
    return out


def test_expiry_is_the_next_weekly_thursday_then_tuesday_and_moves_back_for_a_holiday():
    days = weekdays(date(2024, 7, 1), 40)                      # Mon 1 Jul 2024
    assert days[expiry_index(days, 0)] == date(2024, 7, 4)     # Thursday
    assert days[expiry_index(days, 3)] == date(2024, 7, 11)    # on expiry day: the next one
    holiday = [d for d in days if d != date(2024, 7, 11)]
    assert holiday[expiry_index(holiday, 4)] == date(2024, 7, 10)   # the session before the holiday
    later = weekdays(date(2025, 9, 1), 20)                     # Mon 1 Sep 2025: Tuesday expiries
    assert later[expiry_index(later, 0)] == date(2025, 9, 2)
    assert expiry_index(days, len(days) - 1) is None           # no session after it yet


@pytest.fixture(scope="module")
def bars():
    return synthetic_daily_bars(date(2024, 1, 1), 330, seed=7)


def test_day_features_use_only_the_close_and_before(bars):
    table = day_feature_table(bars)
    t = next(i for i, f in enumerate(table) if f is not None)
    assert t >= 260 and set(DAY_FEATURES) <= set(table[t])
    changed = [dict(b) for b in bars]
    for b in changed[t + 1:]:
        b["close"] *= 1.2
        b["vix_close"] *= 2
    again = day_feature_table(changed)
    assert all(again[t][k] == table[t][k] or (math.isnan(again[t][k]) and math.isnan(table[t][k]))
               for k in DAY_FEATURES)


def test_live_features_match_the_close_features_for_the_same_day(bars):
    table = day_feature_table(bars)
    t = len(bars) - 10
    f = table[t]
    day = date.fromisoformat(bars[t]["day"])
    expiry = date.fromisoformat(bars[f["_expiry"]]["day"])
    live = live_features(bars[:t], bars[t]["close"], bars[t]["vix_close"],
                         _at(day), expiry, f["_expiry"] - t, today=bars[t])
    for k in DAY_FEATURES:
        if k != "weekday":
            assert live[k] == pytest.approx(f[k], rel=1e-9, abs=1e-12), k
    assert live_features(bars[:100], 24000.0, 14.0, _at(day), expiry, 2) is None   # too little history
    rough = live_features(bars[:t], bars[t]["close"], bars[t]["vix_close"], _at(day), expiry, 2)
    assert rough["gap"] == 0.0                                  # no open known: the previous close stands in


def _at(day):
    from datetime import datetime

    from optionselling.clock import market_zone
    return datetime.combine(day, DEFAULT.market_close, market_zone(DEFAULT))


def _short_straddle(spot=24000.0, vix=14.0, day=date(2026, 11, 30), expiry=date(2026, 12, 3)):
    priced = synthetic_priced(spot, vix, day, expiry, DEFAULT)
    return priced, build(FULL_LIBRARY["short_straddle"], priced, expiry, cfg=DEFAULT)


def test_a_sale_is_held_to_its_stop_target_or_expiry_and_a_buy_to_the_next_close():
    day, expiry = date(2026, 11, 30), date(2026, 12, 3)
    priced, b = _short_straddle(day=day, expiry=expiry)
    costs = CostModel.from_settings(DEFAULT)
    calm = [(day + timedelta(days=i), 24000.0, 14.0) for i in (1, 2, 3)]
    out = manage(b, "selling", calm, day, expiry, priced.rate, DEFAULT, costs)
    assert out.reason in ("target", "expiry") and out.pnl > 0 and out.capital > b.net_premium()
    crash = [(day + timedelta(days=1), 22800.0, 24.0)] + calm[1:]
    out = manage(b, "selling", crash, day, expiry, priced.rate, DEFAULT, costs)
    assert out.reason == "stop" and out.exit_session == 1 and out.pnl < 0
    long = build(FULL_LIBRARY["long_straddle"], priced, expiry, cfg=DEFAULT)
    out = manage(long, "buying", crash, day, expiry, priced.rate, DEFAULT, costs)
    assert out.reason == "next close" and out.exit_session == 1 and out.pnl > 0
    assert out.capital == pytest.approx(-long.net_premium())     # a plain buy ties up its premium


def test_real_prices_value_the_legs_and_fall_back_to_the_smile_when_missing():
    day, expiry = date(2026, 11, 30), date(2026, 12, 3)
    priced, b = _short_straddle(day=day, expiry=expiry)
    k = b.legs[0].strike
    nxt = day + timedelta(days=1)
    closes = {(nxt.isoformat(), expiry.isoformat(), k, "CE"): 10.0, (nxt.isoformat(), expiry.isoformat(), k, "PE"): 20.0}
    value = real_value(closes)
    entry = sum(c.entry for c in b.legs)
    assert value(b, nxt, 24000.0, 14.0, 0.0) == pytest.approx(b.multiple * (entry - 30.0))
    assert value(b, nxt + timedelta(days=1), 24000.0, 14.0, 0.0) is None
    at_expiry = value(b, expiry, k + 100, 14.0, 0.0)              # intrinsic: the call is worth 100
    assert at_expiry == pytest.approx(b.multiple * (entry - 100.0))
    costs = CostModel.from_settings(DEFAULT)
    path = [(nxt, 24000.0, 14.0), (nxt + timedelta(days=1), 24000.0, 14.0), (expiry, k, 14.0)]
    smile = manage(b, "selling", path, day, expiry, priced.rate, DEFAULT, costs)
    mixed = manage(b, "selling", path, day, expiry, priced.rate, DEFAULT, costs, value)
    assert mixed.reason == smile.reason or mixed.pnl != smile.pnl


def test_replaying_a_day_gives_one_row_per_strategy_with_features_and_a_label(bars):
    table = day_feature_table(bars)
    t = next(i for i, f in enumerate(table) if f is not None and i + 10 < len(bars))
    rows = replay_day(bars, t, table[t], DEFAULT, keys=CORE + ("long_straddle",))
    assert [r["key"] for r in rows] == list(CORE + ("long_straddle",))
    for r in rows:
        assert set(FEATURES) <= set(r) and math.isfinite(r["ret"]) and r["capital"] > 0
        assert r["exit"] in ("stop", "target", "expiry", "next close")
    assert {r["exit"] for r in rows if r["key"] == "long_straddle"} == {"next close"}


def _toy_rows(days=60):
    """Rows where the short straddle pays on calm days (vix_rank low) and every trade loses on wild ones."""
    rng = np.random.default_rng(1)
    rows = []
    for i in range(days):
        day = (date(2020, 1, 1) + timedelta(days=i * 7)).isoformat()
        wild = i % 3 == 0
        for j, key in enumerate(CORE):
            r = {f: 0.0 for f in FEATURES}
            r.update(vix_rank=1.0 if wild else 0.1, legs=float(j + 2), rule_fit=float(j), day=day, key=key)
            r["ret"] = -0.2 + rng.normal(0, 0.01) if wild else (0.05 if key == "short_straddle" else 0.01)
            rows.append(r)
        rows.append(dict(rows[-1], key="long_call", ret=0.0, rule_fit=9.0))
    return rows


class Fixed:
    """A stand-in model: fixed expectations per key."""

    def __init__(self, expected, min_edge=0.0):
        self.expected, self.min_edge, self.keys = expected, min_edge, CORE

    def predict(self, rows):
        return np.array([self.expected.get(r["key"], -1.0) for r in rows])


class Calm(Fixed):
    """Knows the toy rule: the straddle on calm days, nothing on wild ones."""

    def predict(self, rows):
        return np.array([0.02 if r["key"] == "short_straddle" and r["vix_rank"] < 0.5 else -0.1 for r in rows])


def test_the_model_learns_which_trade_pays_and_when_to_stand_aside():
    import optionselling.ranker as R

    rows = _toy_rows(240)
    saved = dict(R.TREE_PARAMS)
    R.TREE_PARAMS.update(min_leaf=20, early_stop=0)
    try:
        m = Ranker().fit(rows)
    finally:
        R.TREE_PARAMS.clear()
        R.TREE_PARAMS.update(saved)
    picks = day_picks(rows, lambda d: m)
    calm = [p for p, r in zip(picks["pick"], picks["short_straddle"]) if r > 0]
    wild = [p for p, r in zip(picks["pick"], picks["short_straddle"]) if r < 0]
    assert set(calm) == {"short_straddle"} and set(wild) == {""}
    assert all(g == 0.0 for g, p in zip(picks["model_gate"], picks["pick"]) if not p)
    assert picks["rules"][0] == 0.0                      # the rules' best fit there was the long call
    back = Ranker.from_dict(json.loads(json.dumps(m.to_dict())))
    assert np.allclose(back.predict(rows[:12]), m.predict(rows[:12]))


def test_comparison_counts_years_and_the_desk_uses_only_a_model_that_beat_the_rules():
    picks = day_picks(_toy_rows(120), lambda d: Calm({}))
    rep = compare(picks)
    assert rep["years"] == len({d[:4] for d in picks["day"]})
    assert rep["overall"]["model_gate"]["days"] == len(picks["day"])
    assert usable_for_desk({"synthetic": rep}) is True
    worse = compare(day_picks(_toy_rows(120), lambda d: Fixed({"iron_condor": 0.02})))
    assert worse["overall"]["model_gate"]["mean_pct"] < 0 and usable_for_desk({"synthetic": worse}) is False
    real_bad = {"overall": {"model_gate": {"mean_per_sd": 0.0}, "rules": {"mean_per_sd": 0.1}}}
    assert usable_for_desk({"synthetic": rep, "real": real_bad}) is False
    assert usable_for_desk({}) is False


@pytest.fixture(scope="module")
def long_bars():
    return synthetic_daily_bars(date(2025, 1, 1), 330, seed=5)


def test_best_for_now_follows_the_model_breaks_ties_in_its_order_and_stands_aside_with_it(priced, long_bars, cfg, now):
    lead = suggest(priced, long_bars, now, cfg=cfg, evaluate=6,
                   ranker=Fixed({"iron_condor": 0.03, "bull_put_spread": 0.02, "bear_call_spread": 0.02}))
    assert lead["ranked_by"] == "model"
    keys = [x["key"] for x in lead["top"] if not x["blocked"]]
    assert keys[:3] == ["iron_condor", "bull_put_spread", "bear_call_spread"][:len(keys)]
    assert lead["top"][0]["expected_pct"] == pytest.approx(3.0)
    assert lead["no_trade"]["best"] is False
    tie = suggest(priced, long_bars, now, cfg=cfg, evaluate=6, ranker=Fixed({k: 0.01 for k in CORE}))
    unblocked = [x["key"] for x in tie["top"] if not x["blocked"]]
    assert unblocked == sorted(unblocked, key=CORE.index)
    aside = suggest(priced, long_bars, now, cfg=cfg, evaluate=3, ranker=Fixed({k: -0.01 for k in CORE}))
    assert aside["no_trade"]["best"] is True
    assert any("none of the six core credit trades" in r for r in aside["no_trade"]["reasons"])
    rules = suggest(priced, long_bars, now, cfg=cfg, evaluate=3, ranker=False)
    assert rules["ranked_by"] == "rules" and all(x["expected_pct"] is None for x in rules["top"])
    short = suggest(priced, long_bars[:200], now, cfg=cfg, evaluate=3, ranker=Fixed({"iron_condor": 0.03}))
    assert short["ranked_by"] == "rules"                 # too little history for the model's features


def test_the_shipped_ranker_file_is_complete_and_honest():
    from optionselling.trained import load_model_json

    raw = load_model_json("ranker")
    assert raw and raw["kind"] == "strategy_ranker" and raw["samples"]["ranked"] == list(CORE)
    syn = raw["validation"]["synthetic"]
    assert syn["years"] >= 10 and set(syn["overall"]) >= {"model_gate", "rules", "short_straddle"}
    assert raw["used_by_desk"] == usable_for_desk(raw["validation"])
    m = Ranker.from_dict(raw["model"])
    assert m.keys == CORE and len(m.trees.trees) >= 1
