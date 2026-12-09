"""Step 13: exit manager."""
from dataclasses import replace
from datetime import date, timedelta

import pytest

from conftest import at, priced_at
from optionselling.harness import Plan, price_history, backtest, synthetic_history, synthetic_regime_path
from optionselling.model import Event
from optionselling.buyer import evaluate_buyer_exits
from optionselling.exits import ExitManager, ExitManagerRules
from optionselling.simulator import Simulator
from optionselling.strategies import LIBRARY, BUYING_LIBRARY, build


@pytest.fixture
def placed(cfg, t0, p0):
    sim = Simulator(cfg)
    return sim, sim.place(build(LIBRARY["short_strangle"], p0), p0, t0)


def kinds(acts):
    return [(a.kind, a.reason) for a in acts]


def sl_of(acts):
    found = [a for a in acts if a.kind == "sl"]
    assert len(found) <= 1                      # only the tightest SL is proposed
    return found[0] if found else None


def test_exit_before_close_on_expiry_day(cfg, placed, p0):
    _, pos = placed
    mgr = ExitManager(cfg=cfg)
    assert pos.build.expiry == date(2026, 12, 2)
    assert kinds(mgr.evaluate(pos, pos.last_mark, p0, at(12, 2, 14, 50))) == [("exit", "exit_time")]
    assert ("exit", "exit_time") not in kinds(mgr.evaluate(pos, pos.last_mark, p0, at(12, 2, 14, 30)))


def test_near_expiry_tightens_once(cfg, placed, p0):
    _, pos = placed
    mgr = ExitManager(cfg=cfg)
    early = mgr.evaluate(pos, pos.last_mark, p0, at(12, 1, 10, 0))
    assert sl_of(early) is None
    acts = mgr.evaluate(pos, pos.last_mark, p0, at(12, 1, 16, 0))         # under one day to the close
    g = sl_of(acts)
    assert g.reason == "near_expiry" and g.value == pytest.approx(pos.sl_gd * 0.5)
    assert ("flag", "near_expiry") in kinds(acts)
    pos.flags["near_expiry"] = True
    assert sl_of(mgr.evaluate(pos, pos.last_mark, p0, at(12, 1, 16, 30))) is None


def test_sl_to_cost_after_decay(cfg, placed, p0, t0):
    _, pos = placed
    mgr = ExitManager(cfg=cfg)
    half_left = replace(pos.last_mark, open_value=pos.last_mark.open_value * 0.4)  # 60 percent of the premium decayed
    g = sl_of(mgr.evaluate(pos, half_left, p0, t0 + timedelta(hours=1)))
    assert g.reason == "sl_to_cost_after_decay" and g.value == 0.0


def test_profit_lock_trails_the_wall(cfg, placed, p0, t0):
    _, pos = placed
    mgr = ExitManager(ExitManagerRules(cost_after_decay=1.0), cfg)
    small = replace(pos.last_mark, gd=0.3 * pos.max_profit_at_entry)
    assert sl_of(mgr.evaluate(pos, small, p0, t0 + timedelta(hours=1))) is None
    big = replace(pos.last_mark, gd=0.6 * pos.max_profit_at_entry)
    g = sl_of(mgr.evaluate(pos, big, p0, t0 + timedelta(hours=1)))
    assert g.reason == "profit_lock" and g.value == pytest.approx(0.3 * pos.max_profit_at_entry)


def test_event_rules(cfg, placed, p0, t0):
    _, pos = placed
    now = t0 + timedelta(hours=1)
    event = Event(day=t0.date(), category="rbi", title="Policy", importance=3, at="15:00")
    minor = Event(day=t0.date(), category="results", title="Minor", importance=1, at="15:00")
    tighten = ExitManager(cfg=cfg).evaluate(pos, pos.last_mark, p0, now, events=[event])
    assert sl_of(tighten).reason == "event_ahead: Policy" and ("flag", "event_tightened") in kinds(tighten)
    assert sl_of(ExitManager(cfg=cfg).evaluate(pos, pos.last_mark, p0, now, events=[minor])) is None
    exit = ExitManager(ExitManagerRules(event_action="exit"), cfg).evaluate(pos, pos.last_mark, p0, now, [event])
    assert kinds(exit) == [("exit", "event")]
    hedge = ExitManager(ExitManagerRules(event_action="hedge"), cfg).evaluate(pos, pos.last_mark, p0, now, [event])
    assert any(a.kind == "alert" and a.reason.startswith("hedge suggested") for a in hedge)
    later = Event(day=t0.date() + timedelta(days=3), category="rbi", title="Later", importance=3)
    assert sl_of(ExitManager(cfg=cfg).evaluate(pos, pos.last_mark, p0, now, events=[later])) is None


def test_vix_rise_tightens_then_spike_exits(cfg, placed, t0):
    _, pos = placed
    mgr = ExitManager(cfg=cfg)
    now = t0 + timedelta(hours=1)
    calm = mgr.evaluate(pos, pos.last_mark, priced_at(now, 24000, vix=13.5), now)
    assert sl_of(calm) is None
    rise = mgr.evaluate(pos, pos.last_mark, priced_at(now, 24000, vix=15.5), now)
    assert sl_of(rise).reason == "vix_rise"
    assert kinds(mgr.evaluate(pos, pos.last_mark, priced_at(now, 24000, vix=17.5), now)) == [("exit", "vix_spike")]


def test_wall_break_exit_tighten_or_off(cfg, placed, p0, t0):
    _, pos = placed
    now = t0 + timedelta(hours=1)
    wall = pos.levels_at_entry["call_wall"]
    above = replace(pos.last_mark, spot=wall + 10)
    inside = replace(pos.last_mark, spot=wall - 10)
    assert kinds(ExitManager(cfg=cfg).evaluate(pos, above, p0, now)) == [("exit", "wall_break")]
    assert ("exit", "wall_break") not in kinds(ExitManager(cfg=cfg).evaluate(pos, inside, p0, now))
    below = replace(pos.last_mark, spot=pos.levels_at_entry["put_wall"] - 10)
    assert kinds(ExitManager(cfg=cfg).evaluate(pos, below, p0, now)) == [("exit", "wall_break")]
    tight = ExitManager(ExitManagerRules(wall_break="tighten"), cfg).evaluate(pos, above, p0, now)
    assert sl_of(tight).reason == "wall_break"
    assert ExitManager(ExitManagerRules(wall_break="off"), cfg).evaluate(pos, above, p0, now) == []


def test_simulator_applies_and_journals_with_guardrails(cfg, t0, p0):
    sim = Simulator(cfg, exit_manager=ExitManager(ExitManagerRules(wall_break="off"), cfg))
    pos = sim.place(build(LIBRARY["short_strangle"], p0), p0, t0)
    before = pos.sl_gd
    event = Event(day=t0.date(), category="rbi", title="Policy", importance=3, at="15:00")
    t1 = t0 + timedelta(hours=1)
    sim.mark(priced_at(t1, 24000), t1, events=[event])
    assert pos.status == "open" and pos.sl_gd == pytest.approx(before * 0.5) and pos.flags["event_tightened"]
    logged = [x for x in sim.journal(pos.trade_id) if x["action"] == "sl"]
    assert logged and logged[-1]["detail"]["reason"] == "event_ahead: Policy"
    t2 = t0 + timedelta(hours=2)
    sim.mark(priced_at(t2, 24000), t2, events=[event])                  # one-off: not tightened again
    assert pos.sl_gd == pytest.approx(before * 0.5)
    sls = [x["detail"]["new"] for x in sim.journal(pos.trade_id) if x["action"] == "sl"]
    assert all(b >= a for a, b in zip([before] + sls, sls))       # SL only ever tightens
    t3 = at(12, 2, 14, 50)
    sim.mark(priced_at(t3, 24000), t3)
    assert pos.exit_reason == "exit_time"


def test_hedge_suggestion_is_journaled_as_alert(cfg, t0, p0):
    rules = ExitManagerRules(event_action="hedge", wall_break="off")
    sim = Simulator(cfg, exit_manager=ExitManager(rules, cfg))
    pos = sim.place(build(LIBRARY["short_strangle"], p0), p0, t0)
    event = Event(day=t0.date(), category="rbi", title="Policy", importance=3, at="15:00")
    t1 = t0 + timedelta(hours=1)
    sim.mark(priced_at(t1, 24000), t1, events=[event])
    alerts = [x for x in sim.journal(pos.trade_id) if x["action"] == "alert"]
    assert len(alerts) == 1 and pos.flags["hedge_suggested"]
    t2 = t0 + timedelta(hours=2)
    sim.mark(priced_at(t2, 24000), t2, events=[event])
    assert len([x for x in sim.journal(pos.trade_id) if x["action"] == "alert"]) == 1


def test_bought_trades_use_the_step_20_rules(cfg, t0, p0):
    sim = Simulator(cfg)
    pos = sim.place(build(BUYING_LIBRARY["long_call"], p0), p0, t0)
    t1 = t0 + timedelta(hours=1)
    m = replace(pos.last_mark, spot=24050)
    assert ExitManager(cfg=cfg).evaluate(pos, m, p0, t1) == evaluate_buyer_exits(pos, m, t1, cfg)


def test_rules_validate():
    with pytest.raises(ValueError):
        ExitManagerRules(event_action="widen")
    with pytest.raises(ValueError):
        ExitManagerRules(wall_break="sometimes")


@pytest.fixture(scope="module")
def regime_worlds():
    from optionselling.config import DEFAULT
    return [price_history(synthetic_history(date(2025, 1, 6), 120, DEFAULT, interval_minutes=60, seed=seed,
                                            strikes_each_side=10, regime_path=synthetic_regime_path(120, seed=seed)), DEFAULT)
            for seed in (5, 6, 7, 8)]


@pytest.mark.parametrize("key", ["short_strangle", "iron_condor"])
def test_rule_set_improves_risk_adjusted_results(cfg, regime_worlds, key):
    """Done when: the backtester shows the rule set improves risk-adjusted results compared
    with fixed SL and target (pooled over four regime-switching worlds the rules were not tuned on)."""
    fixed_trades, managed_trades, better = [], [], 0
    for world in regime_worlds:
        fixed = backtest(Plan("fixed", LIBRARY[key]), world, cfg)
        managed = backtest(Plan("managed", LIBRARY[key]), world, cfg, exit_manager=ExitManager(cfg=cfg))
        fixed_trades += fixed.trades
        managed_trades += managed.trades
        better += managed.risk_adjusted()["ratio"] > fixed.risk_adjusted()["ratio"]
    f = fixed.risk_adjusted(fixed_trades)
    m = managed.risk_adjusted(managed_trades)
    assert m["trades"] >= 0.8 * f["trades"]
    assert m["ratio"] > f["ratio"]
    assert m["tail"] > f["tail"]
    assert m["max_drawdown"] < f["max_drawdown"]
    assert better >= 3
