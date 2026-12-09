"""Step 11: entry evaluator."""
import math
from datetime import date, timedelta

import pytest

from conftest import priced_at
from optionselling.config import DEFAULT
from optionselling.evaluator import (
    EvaluatorSettings,
    HardRules,
    build_from_legs,
    evaluate_entry,
    review_simulator_trades,
    review_verdicts,
)
from optionselling.harness import Plan, bars_from_history, price_history, backtest, synthetic_history, synthetic_regime_path
from optionselling.model import Event
from optionselling.regime import regimes_for_entry, regimes_without_look_ahead
from optionselling.simulator import Simulator
from optionselling.strategies import LIBRARY, BUYING_LIBRARY, build
from optionselling.telemetry import TelemetryStore
from optionselling.volatility import synthetic_daily_bars

FAST = EvaluatorSettings(paths=800)


@pytest.fixture(scope="module")
def bars():
    raw = synthetic_daily_bars(date(2025, 1, 6), 200, seed=3, long_trade_vol=0.10)
    scale = 24000.0 / raw[-1]["close"]
    return [dict(b, open=b["open"] * scale, high=b["high"] * scale, low=b["low"] * scale, close=b["close"] * scale)
            for b in raw]


def test_numbers_for_selling_and_buying(priced, bars, now):
    sort = evaluate_entry(build(LIBRARY["short_strangle"], priced), priced, bars, now, settings=FAST)
    n = sort.numbers
    for key in ("prob_profit", "prob_sl", "prob_target"):
        assert 0 <= n[key] <= 1
    assert n["worst_case"] <= n["tail_loss"] <= n["expected_value"] <= n["best_case"]
    assert n["margin_used"] > 0 and n["costs"] > 0 and n["sessions"] > 1
    assert {c.name for c in sort.checks} == {"IV vs forecast", "Chain walls", "Event calendar", "Time to expiry"}
    proc = evaluate_entry(build(BUYING_LIBRARY["long_call"], priced), priced, bars, now, "intraday", settings=FAST)
    m = proc.numbers
    assert proc.side == "buying" and m["sessions"] < 1
    assert m["prob_past_balance_in_window"] >= m["prob_profit"]
    assert m["premium_at_risk"] == pytest.approx(0.35 * m["premium_paid"])
    assert m["scenario_worst"] < 0 < m["scenario_best"] and m["implied_move"] > 0
    carry = evaluate_entry(build(BUYING_LIBRARY["long_call"], priced), priced, bars, now, "btst", settings=FAST)
    assert carry.numbers["premium_at_risk"] == pytest.approx(carry.numbers["premium_paid"])
    assert carry.numbers["planned_loss"] == pytest.approx(carry.numbers["premium_paid"] + carry.numbers["costs"])


def test_garch_paths(priced, bars, now):
    v = evaluate_entry(build(LIBRARY["short_strangle"], priced), priced, bars, now,
                        settings=EvaluatorSettings(paths=500, method="garch"))
    assert v.numbers["method"] == "garch" and math.isfinite(v.numbers["expected_value"])


def test_hard_rules_are_always_applied(priced, bars, now):
    b = build(LIBRARY["short_straddle"], priced)
    assert evaluate_entry(b, priced, bars, now, settings=FAST).breaches == []
    v = evaluate_entry(b, priced, bars, now, settings=FAST, hard=HardRules(max_loss_per_trade=1_000))
    assert not v.take and "maximum loss per trade" in v.breaches[0]
    v = evaluate_entry(b, priced, bars, now, settings=FAST, book={"realized_today": -29_000})
    assert not v.take and any("maximum loss per day" in x for x in v.breaches)
    v = evaluate_entry(b, priced, bars, now, settings=FAST, book={"open_margin": 600_000})
    assert not v.take and any("maximum margin use" in x for x in v.breaches)
    ev = Event(day=now.date(), category="rbi", title="Policy", importance=3, at="14:00")
    v = evaluate_entry(b, priced, bars, now, settings=FAST, events=[ev])
    assert not v.take and any("no new trades before Policy" in x for x in v.breaches)


def test_regime_fit(priced, bars, now):
    open_risk = evaluate_entry(build(LIBRARY["short_straddle"], priced), priced, bars, now, settings=FAST,
                                regime="stressed")
    fit = next(c for c in open_risk.checks if c.name == "Regime fit")
    assert fit.status == "fail" and not open_risk.take
    defined = evaluate_entry(build(LIBRARY["iron_condor"], priced), priced, bars, now, settings=FAST,
                              regime="stressed")
    assert next(c for c in defined.checks if c.name == "Regime fit").status == "warn"
    calm_buy = evaluate_entry(build(BUYING_LIBRARY["long_call"], priced), priced, bars, now, settings=FAST,
                                   regime="calm")
    assert next(c for c in calm_buy.checks if c.name == "Regime fit").status == "warn"


def test_review_verdicts_and_rebuild():
    rv = review_verdicts([(True, 100), (True, -50), (False, -200), (False, 30)])
    assert rv["take"]["expectancy"] == 25 and rv["skip"]["expectancy"] == -85 and rv["agreement"] == 0.5
    b = build_from_legs([{"kind": "U", "strike": 24000, "expiry": "2026-12-02", "side": "inverse", "units": 2,
                                "entry": 100.0, "entry_iv": 0.13}], 75)
    assert b.legs[0].units == 2 and b.net_premium() == pytest.approx(15_000)


@pytest.fixture(scope="module")
def regime_world():
    raw = synthetic_history(date(2025, 1, 6), 200, DEFAULT, interval_minutes=60, seed=3, strikes_each_side=10,
                            regime_path=synthetic_regime_path(200, seed=3))
    bars = bars_from_history(raw)
    regime_at = regimes_for_entry(regimes_without_look_ahead(bars, warmup=60, refit_every=40), bars)
    return price_history(raw, DEFAULT), regime_at


@pytest.mark.parametrize("template", [LIBRARY["short_strangle"], BUYING_LIBRARY["long_straddle"]])
def test_verdicts_line_up_with_how_trades_ended(regime_world, template):
    """Done when: applied to past simulator trades, its verdicts line up with how those trades ended."""
    hist, regime_at = regime_world
    settings = EvaluatorSettings(paths=500, return_window=10, require_profit_ge_loss=False)

    def tag(priced, b, ctx):
        regime = regime_at.get(ctx["day"].isoformat())
        if len(ctx["bars"]) < 12 or regime is None:
            return None
        return "take" if evaluate_entry(b, priced, ctx["bars"], ctx["ts"], "intraday", DEFAULT, settings,
                                         regime=regime).take else "skip"

    res = backtest(Plan("tagged", template, tag=tag), hist, DEFAULT)
    rv = review_verdicts([(r.tag == "take", r.gd) for r in res.trades if r.tag])
    assert rv["take"]["trades"] >= 10 and rv["skip"]["trades"] >= 10
    assert rv["take"]["expectancy"] > rv["skip"]["expectancy"]
    if template.family == "selling":
        assert rv["agreement"] > 0.5 and rv["take"]["win_rate"] > rv["skip"]["win_rate"]


def test_review_stored_simulator_trades(tmp_path, cfg, t0, p0):
    store = TelemetryStore(tmp_path / "trades.db", cfg)
    store.save_frame(p0.frame)
    sim = Simulator(cfg, store=store)
    pos = sim.place(build(LIBRARY["short_strangle"], p0), p0, t0)
    later = t0 + timedelta(minutes=60)
    p1 = priced_at(later, 24500)
    store.save_frame(p1.frame)
    sim.mark(p1, later)
    assert pos.status == "exited"
    bars = synthetic_daily_bars(date(2026, 6, 1), 120, seed=4)
    report = review_simulator_trades(store, bars, cfg, EvaluatorSettings(paths=300))
    assert report["trades"] == 1 and report["details"][0]["trade_id"] == pos.trade_id
    store.close()


def test_avoid_when_max_loss_exceeds_max_profit(priced, bars, now):
    # Iron condor has finite max loss > finite max profit -> must be Avoid (not a take).
    iron_condor = build(LIBRARY["iron_condor"], priced)
    v_iron_condor = evaluate_entry(iron_condor, priced, bars, now, settings=FAST)
    assert not v_iron_condor.take
    assert any("max loss" in r and "greater than max profit" in r for r in v_iron_condor.reasons)

    # Open-risk short strangle has unbounded max loss > max profit -> must be Avoid (not a take).
    strangle = build(LIBRARY["short_strangle"], priced)
    v_strangle = evaluate_entry(strangle, priced, bars, now, settings=FAST)
    assert not v_strangle.take
    assert any("unbounded" in r and "greater than max profit" in r for r in v_strangle.reasons)

    # Iron butterfly has max profit > abs(max loss) -> not rejected by the max-loss rule.
    fly = build(LIBRARY["iron_butterfly"], priced)
    v_fly = evaluate_entry(fly, priced, bars, now, settings=FAST)
    assert not any("greater than max profit" in r for r in v_fly.reasons)
