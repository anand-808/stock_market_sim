"""The exit guard process and its hand-off with the desk (optionselling/exit_guard.py)."""
import json
from datetime import datetime

import pytest

from optionselling import exit_guard as eg
from optionselling.clock import market_zone
from optionselling.webui import DeskState

IN_SESSION = datetime(2026, 12, 9, 11, 0, tzinfo=market_zone())     # a Wednesday, market open
AFTER_CLOSE = datetime(2026, 12, 9, 18, 0, tzinfo=market_zone())


class FakeFeed:
    def __init__(self, frame):
        self.frame = frame
        self.fetches = 0

    def fetch_frame(self, now):
        self.fetches += 1
        return self.frame

    def close(self):
        pass


def _desk_with_position(tmp_path, cfg, sl_gd):
    state = DeskState(cfg, str(tmp_path / "desk.db"), seed=7)
    view = state.view({"source": {"mode": "synthetic", "action": "none"}})
    condor = next(s for s in view["strategies"] if s["key"] == "iron_condor")
    state.simlab_action({"action": "execute", "title": condor["title"], "legs": condor["legs"],
                         "sl_gd": -50000.0, "target_gd": 5000.0})
    state.simlab.set_live_mode(True)
    state.simlab.positions[0].sl_gd = sl_gd     # opening checks the levels at once: breach only afterwards
    return state


def _guard(tmp_path, cfg, frame):
    broker = tmp_path / "desk.broker.json"
    broker.write_text(json.dumps({"broker": "kite", "credentials": {"token": "t"}}), encoding="utf-8")
    feed = FakeFeed(frame)
    return eg.ExitGuard(tmp_path / "desk.db", cfg, feed_factory=lambda *a, **k: feed, broker_path=broker), feed


def test_guard_exits_and_desk_applies(tmp_path, cfg):
    state = _desk_with_position(tmp_path, cfg, sl_gd=1e9)      # P and L is below this SL: SL hit
    guard, _ = _guard(tmp_path, cfg, state.frame)
    try:
        state._exit_guard_beat(1.0)                             # publishes the book
        book = eg.read_book(guard.conn)
        assert len(book) == 1 and book[0]["legs"]
        out = guard.run_once(IN_SESSION)
        assert len(out["exits"]) == 1 and out["exits"][0]["hit"] == "sl_hit"
        assert guard.run_once(IN_SESSION)["exits"] == []        # recorded once, not every check
        state._exit_guard_beat(2.0)
        pos = state.simlab.positions[0]
        assert pos.status == "exited" and "exit guard" in pos.sl_note
        prices = out["exits"][0]["prices"]
        assert all(leg.exit_price == pytest.approx(prices[leg.leg_id]) for leg in pos.legs)
        assert eg.pending_exits(guard.conn) == []
        assert any("closed by the exit guard" in e["text"] for e in state.away_log)
    finally:
        guard.close()
        state.close()


def test_exit_recorded_while_desk_down_applies_after_restart(tmp_path, cfg):
    state = _desk_with_position(tmp_path, cfg, sl_gd=1e9)
    guard, _ = _guard(tmp_path, cfg, state.frame)
    try:
        state._exit_guard_beat(1.0)
        guard.run_once(IN_SESSION)                              # the desk is "down": nothing applies it yet
        assert state.simlab.positions[0].status == "open"
        assert len(eg.pending_exits(guard.conn)) == 1
        state._exit_guard_beat(500.0)                           # the desk's next beat (after a restart)
        assert state.simlab.positions[0].status == "exited"
    finally:
        guard.close()
        state.close()


def test_trader_change_after_the_check_wins(tmp_path, cfg):
    state = _desk_with_position(tmp_path, cfg, sl_gd=1e9)
    guard, _ = _guard(tmp_path, cfg, state.frame)
    try:
        state._exit_guard_beat(1.0)
        guard.run_once(IN_SESSION)
        tid = state.simlab.positions[0].trade_id
        state.simlab.auto_exit_on_levels = False                # keep the desk from exiting on its own here
        state.simlab.set_position_levels(tid, sl_gd=-50000.0)   # the trader widens the SL after the guard's check
        state.simlab.auto_exit_on_levels = True
        state._exit_guard_beat(2.0)
        assert state.simlab.positions[0].status == "open"
        row = guard.conn.execute("SELECT outcome FROM exit_events").fetchone()
        assert row["outcome"].startswith("skipped: SL/target or legs changed")
    finally:
        guard.close()
        state.close()


def test_desk_leaves_watched_positions_to_the_guard_and_takes_over_when_it_stops(tmp_path, cfg):
    state = _desk_with_position(tmp_path, cfg, sl_gd=-50000.0)   # far away: no exit
    guard, _ = _guard(tmp_path, cfg, state.frame)
    try:
        state._exit_guard_beat(1.0)
        out = guard.run_once(IN_SESSION)
        pos = state.simlab.positions[0]
        assert out["watching"] == {pos.trade_id: pos.levels_version}
        state._exit_guard_beat(2.0)
        assert state.guard_info["running"] and state._guard_holder == "guard"
        pos.sl_gd = 1e9                                          # breached (not a trader change: same version)
        state.simlab.evaluate_levels()
        assert pos.status == "open" and pos.level_status == "sl_hit"     # the guard's job now
        eg.beat(guard.conn, eg.GUARD, "stopped")                 # the guard stops
        state._exit_guard_beat(3.0)
        assert state._guard_holder == "desk"
        state.simlab.evaluate_levels()
        assert pos.status == "exited"                            # the desk exits it itself
    finally:
        guard.close()
        state.close()


def test_guard_idle_outside_hours_and_without_quotes(tmp_path, cfg):
    state = _desk_with_position(tmp_path, cfg, sl_gd=1e9)
    guard, feed = _guard(tmp_path, cfg, state.frame)
    try:
        state._exit_guard_beat(1.0)
        out = guard.run_once(AFTER_CLOSE)
        assert out["status"] == "closed" and feed.fetches == 0 and out["watching"] == {}
        book = eg.read_book(guard.conn)
        book[0]["legs"][0]["strike"] = 1.0                       # a leg the chain has no quote for
        eg.publish_book(guard.conn, book)
        out = guard.run_once(IN_SESSION)
        assert out["exits"] == [] and out["watching"] == {}     # left to the desk
        assert eg.heartbeat(guard.conn, eg.GUARD)["detail"]["unpriced"] == [book[0]["trade_id"]]
    finally:
        guard.close()
        state.close()


def test_no_broker_means_desk_keeps_exits(tmp_path, cfg):
    state = _desk_with_position(tmp_path, cfg, sl_gd=1e9)
    guard = eg.ExitGuard(tmp_path / "desk.db", cfg, feed_factory=lambda *a, **k: None,
                         broker_path=tmp_path / "missing.json")
    try:
        state._exit_guard_beat(1.0)
        out = guard.run_once(IN_SESSION)
        assert out["status"] == "no_feed" and eg.guard_watching(guard.conn) == {}
    finally:
        guard.close()
        state.close()


def test_remove_one_simlab_position(tmp_path, cfg):
    state = DeskState(cfg, str(tmp_path / "desk.db"), seed=7)
    try:
        view = state.view({"source": {"mode": "synthetic", "action": "none"}})
        condor = next(s for s in view["strategies"] if s["key"] == "iron_condor")
        for _ in range(2):
            state.simlab_action({"action": "execute", "title": condor["title"], "legs": condor["legs"],
                                 "sl_gd": -50000.0, "target_gd": 5000.0})
        first, second = (p.trade_id for p in state.simlab.positions)
        state.simlab.exit_position(first)                        # an exit in the undo history
        state.simlab_action({"action": "remove_position", "trade_id": first})
        assert [p.trade_id for p in state.simlab.positions] == [second]
        assert state.simlab.undo_exit() == 0                     # the removed legs cannot come back
        state.simlab_action({"action": "remove_position", "trade_id": second})   # an open one too
        assert state.simlab.positions == []
        assert any("removed while open" in e["text"] for e in state.away_log)
    finally:
        state.close()
