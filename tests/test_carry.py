"""Step 23: carry trade decision (BTST and swing)."""
from datetime import date, time, timedelta

import pytest

from conftest import at
from optionselling.carry import (
    CarryRules,
    GapModel,
    carry_decision,
    carry_rule_builder,
    close_strength,
    every_close_builder,
    strength_bin,
)
from optionselling.config import DEFAULT
from optionselling.harness import Plan, price_history, backtest, synthetic_history
from optionselling.model import Event
from optionselling.buyer import RiskBook, RiskLimits
from optionselling.strategies import BUYING_LIBRARY
from optionselling.volatility import synthetic_daily_bars

QUICK = dict(paths=200)


@pytest.fixture(scope="module")
def bars():
    """200 days of history ending in a gentle five-day rise into 24,000."""
    raw = synthetic_daily_bars(date(2025, 1, 6), 200, seed=5)
    scale = 24000.0 / raw[-1]["close"]
    out = [dict(b, open=b["open"] * scale, high=b["high"] * scale, low=b["low"] * scale, close=b["close"] * scale)
           for b in raw]
    for k, level in enumerate((23820, 23860, 23900, 23950, 23990)):
        out[-5 + k] = dict(out[-5 + k], open=level - 20, high=level + 30, low=level - 40, close=level)
    return out


def strong_today(spot):
    return {"day": "today", "open": spot * 0.995, "high": spot * 1.0005, "low": spot * 0.994, "close": spot}


def test_close_strength_and_bins():
    assert close_strength({"high": 110, "low": 100, "close": 109}) == pytest.approx(0.9)
    assert strength_bin(0.9) == "strong" and strength_bin(0.1) == "weak" and strength_bin(0.5) == "mid"


def test_gap_model_conditions_and_odds(bars):
    gm = GapModel(min_count=15).fit(bars)
    assert gm.n == len(bars) - 1
    gaps, basis = gm.conditional(regime="calm", strength="strong", event=False, long_break=True)
    assert len(gaps) >= 15 or basis == "all"
    odds = gm.probabilities(1, 0.0025, regime="calm", strength="strong", event=False, long_break=False)
    assert odds["favourable"] + odds["adverse"] + odds["flat"] == pytest.approx(1.0)
    assert odds["n"] > 0


def test_skip_without_clear_direction(priced, bars, now):
    mid = {"day": "today", "open": 24000, "high": 24100, "low": 23900, "close": priced.frame.spot}
    d = carry_decision(priced, bars, mid, now, rules=CarryRules(**QUICK))
    assert not d.carry and "no clear direction" in d.reasons[-1]


def test_skip_before_a_scheduled_event(priced, bars, now):
    ev = Event(day=now.date() + timedelta(days=1), category="rbi", title="Policy", importance=3)
    d = carry_decision(priced, bars, strong_today(priced.frame.spot), now, rules=CarryRules(**QUICK), events=[ev])
    assert not d.carry and "scheduled event ahead" in d.reasons[-1]
    allowed = carry_decision(priced, bars, strong_today(priced.frame.spot), now,
                             rules=CarryRules(allow_event=True, min_ev_points=-1e9, **QUICK), events=[ev])
    assert allowed.carry


def test_carry_with_plan_size_and_rules(priced, bars, now):
    rules = CarryRules(min_ev_points=-1e9, default_units=2, **QUICK)
    d = carry_decision(priced, bars, strong_today(priced.frame.spot), now, rules=rules)
    assert d.carry and d.direction == 1 and d.kind == "U" and d.holding == "btst"
    assert d.build.legs[0].units == 2 and d.units == 2
    assert d.sl_gd == pytest.approx(-0.35 * d.premium * 2 * DEFAULT.unit_multiple)
    assert d.target_gd == pytest.approx(-d.sl_gd)
    assert [p["gap"].split(",")[0] for p in d.morning_plan] == ["favourable", "flat", "adverse"]
    assert d.buyer_rules.gap_plan == "exit_early"
    assert set(d.ev) == {"one_night", "two_nights", "until_target"}
    high_vix = carry_decision(priced, bars, strong_today(priced.frame.spot), now,
                             rules=CarryRules(min_ev_points=-1e9, default_units=2, vix_high=10.0, **QUICK))
    assert high_vix.size_factor == 0.5 and high_vix.units == 1


def test_size_under_the_risk_cap(priced, bars, now):
    tiny = RiskBook(RiskLimits(capital=50_000, risk_per_trade_pct=0.01))
    d = carry_decision(priced, bars, strong_today(priced.frame.spot), now,
                       rules=CarryRules(min_ev_points=-1e9, **QUICK), risk=tiny)
    assert not d.carry and "size rounds to zero" in d.reasons[-1]


def test_decay_and_ev_filters(priced, bars, now):
    d = carry_decision(priced, bars, strong_today(priced.frame.spot), now, rules=CarryRules(max_decay_share=1e-6, **QUICK))
    assert not d.carry and "theta" in d.reasons[-1]
    d = carry_decision(priced, bars, strong_today(priced.frame.spot), now, rules=CarryRules(min_ev_points=1e9, **QUICK))
    assert not d.carry and "expected value" in d.reasons[-1]


def test_swing_keeps_clear_of_expiry_and_flags_weekends(priced, bars, now):
    rules = CarryRules(max_sessions=3, min_ev_points=-1e9, max_decay_share=1e9, **QUICK)
    d = carry_decision(priced, bars, strong_today(priced.frame.spot), now, rules=rules)
    assert d.carry and d.holding == "swing"
    assert (d.expiry - now.date()).days >= 3 + 2            # never the expiry two days away
    friday = at(12, 4, 15, 10)
    from conftest import priced_at
    fri = priced_at(friday, 24000)
    d = carry_decision(fri, bars, strong_today(24000), friday, rules=CarryRules(min_ev_points=-1e9, **QUICK))
    assert any("non-operating day" in r for r in d.reasons)


def test_carry_rule_beats_buying_at_every_close():
    """Done when: carry trades chosen by the rule have a better expectancy after costs than buying at
    every close, and losses from adverse gaps stay within the premium budget."""
    hist = price_history(synthetic_history(date(2025, 1, 6), 120, DEFAULT, interval_minutes=60, seed=6,
                                           strikes_each_side=10, gap_bias=2.0), DEFAULT)
    limits = RiskLimits(risk_per_trade_pct=0.05, max_open_risk_pct=1.0, max_premium_per_trade=30_000,
                        max_premium_per_day=60_000, max_premium_per_week=300_000)
    results = {}
    for name, builder in (("rule", carry_rule_builder(DEFAULT, CarryRules(paths=300))),
                          ("every close", every_close_builder(DEFAULT))):
        plan = Plan(name, BUYING_LIBRARY["long_call"], entry_times=(time(15, 10),), holding="btst",
                    builder=builder)
        results[name] = backtest(plan, hist, DEFAULT, risk_limits=limits)
    rule, every = results["rule"], results["every close"]
    assert rule.metrics()["trades"] >= 20
    assert rule.metrics()["expectancy"] > every.metrics()["expectancy"]
    for res in results.values():
        assert all(r.gd >= -(r.premium_paid + r.costs) - 1e-6 for r in res.trades)   # capped at the premium
        per_day: dict = {}
        for r in res.trades:
            per_day[r.day] = per_day.get(r.day, 0.0) + r.premium_paid
        assert max(per_day.values()) <= limits.max_premium_per_day
