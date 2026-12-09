"""Step 5: simulator upgrade (shared by both sides)."""
import math
from datetime import timedelta

import pytest

from conftest import at, priced_at
from optionselling.feeds import ManualFeed, SyntheticFeed
from optionselling.buyer import GuardrailError
from optionselling.simulator import SafeExitRule, Simulator
from optionselling.strategies import LIBRARY, BUYING_LIBRARY, build
from optionselling.telemetry import TelemetryStore


@pytest.fixture
def sim(tmp_path, cfg):
    store = TelemetryStore(tmp_path / "sim.db", cfg)
    yield Simulator(cfg, store=store)
    store.close()


def test_place_track_exit_short_straddle_and_iron_condor(sim, t0, p0):
    """Done when: both can be placed, tracked and exited, and the journal records every step."""
    a = sim.place(build(LIBRARY["short_straddle"], p0), p0, t0)
    b = sim.place(build(LIBRARY["iron_condor"], p0), p0, t0)
    assert a.family == b.family == "selling"
    assert a.sl_gd < 0 < a.target_gd and a.costs_paid > 0

    t1 = t0 + timedelta(minutes=30)
    marks = {m.trade_id: m for m in sim.mark(priced_at(t1, 24050), t1)}
    ma = marks[a.trade_id]
    assert ma.distance_to_sl == pytest.approx(ma.gd - a.sl_gd)
    assert ma.distance_to_target == pytest.approx(a.target_gd - ma.gd)
    assert ma.margin_used > 0 and math.isnan(ma.premium_left_pct)
    assert ma.net_greeks.theta > 0          # selling earns theta
    assert ma.net_greeks.gamma < 0
    assert abs(ma.breakeven_distance) < 300
    assert marks[b.trade_id].margin_used < ma.margin_used  # defined risk needs less

    t2 = t0 + timedelta(minutes=60)
    sim.mark(priced_at(t2, 24600), t2)
    assert a.status == b.status == "exited"
    assert a.exit_reason == b.exit_reason == "sl"
    assert a.final_gd < a.sl_gd                      # filled where the move put it
    for pos in (a, b):
        actions = [x["action"] for x in sim.journal(pos.trade_id)]
        assert actions == ["place", "exit"]
        stored = [x["action"] for x in sim.store.sim_actions(pos.trade_id)]
        assert stored == actions
        record = sim.store.sim_trade_journal(pos.trade_id)
        assert record["status"] == "exited" and record["exit_reason"] == "sl"
        assert record["gd"] == pytest.approx(pos.final_gd)


def test_target_exit(sim, t0, p0):
    pos = sim.place(build(LIBRARY["short_straddle"], p0), p0, t0)
    when = at(12, 2, 14, 0)
    sim.mark(priced_at(when, 24000), when)
    assert pos.exit_reason == "target" and pos.final_gd > pos.target_gd


def test_time_exit(sim, t0, p0):
    pos = sim.place(build(LIBRARY["short_straddle"], p0), p0, t0)
    when = at(12, 2, 15, 1)
    sim.mark(priced_at(when, 24180), when)
    assert pos.exit_reason == "time"


def test_safe_exit_arms_then_exits_at_cost(sim, t0, p0):
    pos = sim.place(build(LIBRARY["short_straddle"], p0), p0, t0, safe_exit=SafeExitRule(0.5, 0.0))
    first = at(12, 1, 14, 0)
    sim.mark(priced_at(first, 24000), first)
    assert pos.status == "open" and pos.safe_exit_armed
    second = at(12, 1, 14, 30)
    sim.mark(priced_at(second, 24200), second)
    assert pos.exit_reason == "safe_exit"
    assert pos.sl_gd < pos.final_gd <= 0
    assert [x["action"] for x in sim.journal(pos.trade_id)] == ["place", "safe_exit_armed", "exit"]


def test_expiry_settlement(sim, t0, p0):
    pos = sim.place(build(LIBRARY["short_strangle"], p0), p0, t0)
    after = at(12, 2, 16, 0)
    sim.mark(priced_at(after, 24000), after)
    assert pos.exit_reason in ("expiry", "time")


def test_mode_switch_is_logged_and_feeds_work(sim, t0):
    sim.set_feed(SyntheticFeed(seed=2, move_spot=False), "live", t0)
    assert sim.snapshot(t0).frame.spot > 0
    frame = SyntheticFeed(seed=2, move_spot=False).fetch_frame(t0)
    sim.set_feed(ManualFeed(frame.spot, frame.rows, vix=frame.vix), "manual", t0)
    assert sim.snapshot(t0).frame.source == "manual"
    assert [x["detail"]["mode"] for x in sim.journal() if x["action"] == "mode"] == ["live", "manual"]
    with pytest.raises(ValueError):
        sim.set_feed(None, "sideways")


def test_sl_guardrails(sim, t0, p0):
    pos = sim.place(build(LIBRARY["iron_condor"], p0), p0, t0)
    original = pos.sl_gd
    sim.set_sl(pos.trade_id, original / 2, "tighten", t0)          # tighter: closer to zero
    assert pos.sl_gd == pytest.approx(original / 2)
    with pytest.raises(GuardrailError):
        sim.set_sl(pos.trade_id, original * 0.9, "loosen", t0)     # wider without a rule
    with pytest.raises(GuardrailError):
        sim.set_sl(pos.trade_id, original * 1.5, "loosen", t0, widen_rule="volatility")  # beyond the plan
    sim.set_sl(pos.trade_id, original, "back to plan", t0, widen_rule="explicit")
    with pytest.raises(GuardrailError):
        sim.set_sl(pos.trade_id, None, "remove", t0)
    changes = sim.store.sim_trade_journal(pos.trade_id)["changes"]
    assert [c["reason"] for c in changes] == ["tighten", "back to plan"]


def test_buying_tracker_fields(sim, t0, p0):
    pos = sim.place(build(BUYING_LIBRARY["long_call"], p0), p0, t0)
    assert pos.family == "buying" and pos.direction == 1
    assert pos.sl_gd == pytest.approx(-0.35 * pos.premium_paid)
    t1 = t0 + timedelta(minutes=15)
    m = sim.mark(priced_at(t1, 24030), t1)[0]
    assert 90 < m.premium_left_pct < 130
    assert m.premium_paid == pytest.approx(pos.premium_paid)
    assert m.decay_per_day < 0                          # time works against the buyer
    assert m.margin_used == 0
    assert m.breakeven_distance > 0                 # the spot must rise to break even


def test_manual_exit_and_state(sim, t0, p0):
    pos = sim.place(build(LIBRARY["short_strangle"], p0), p0, t0)
    sim.exit(pos.trade_id, "manual", p0, t0 + timedelta(minutes=5))
    state = sim.state(t0)
    assert state["positions"][0]["exit_reason"] == "manual"
    assert state["journal"][0]["action"] == "exit"
    with pytest.raises(ValueError):
        sim.exit(pos.trade_id, "again", p0, t0)


def test_touch_fills_exit_at_the_quote(cfg, t0, p0):
    mid = Simulator(cfg)
    touch = Simulator(cfg, touch_fills=True)
    t = t0 + timedelta(minutes=30)
    later = priced_at(t, 24050)
    results = []
    for sim in (mid, touch):
        pos = sim.place(build(BUYING_LIBRARY["long_call"], p0), p0, t0)
        sim.exit(pos.trade_id, "manual", later, t)
        results.append(pos.final_gd)
    assert results[1] < results[0]           # divesting at the bid gives up the half gap


def test_full_booking_stops_further_actions(cfg, t0, p0):
    from optionselling.harness import fixed_buyer_rules

    sim = Simulator(cfg)
    pos = sim.place(build(BUYING_LIBRARY["long_call"], p0, units=2), p0, t0,
                    buyer_rules=fixed_buyer_rules())
    t = t0 + timedelta(minutes=40)
    sim.mark(priced_at(t, 24150), t)
    assert pos.status == "exited" and pos.exit_reason == "target_book"


def test_trade_ids_continue_after_a_restart_on_the_same_store(tmp_path, cfg, t0, p0):
    path = tmp_path / "shared.db"
    first_store = TelemetryStore(path, cfg)
    first = Simulator(cfg, store=first_store).place(build(LIBRARY["iron_condor"], p0), p0, t0)
    first_store.close()
    store = TelemetryStore(path, cfg)
    sim = Simulator(cfg, store=store)                  # a new session on the same SQLite
    second = sim.place(build(LIBRARY["iron_condor"], p0), p0, t0)
    assert second.trade_id != first.trade_id
    assert [a["action"] for a in sim.journal(second.trade_id)] == ["place"]
    with pytest.raises(ValueError):
        sim.place(build(LIBRARY["iron_condor"], p0), p0, t0, trade_id=first.trade_id)
    assert list(sim.positions) == [second.trade_id]       # nothing half-placed
    store.close()
