"""Practice market changes in place, and the live chain recorded for the History tab."""

import json
from datetime import datetime

from optionselling.clock import localize
from optionselling.feeds import SyntheticFeed
from optionselling.telemetry import TelemetryStore
from optionselling.webui import DeskState, handle_request


def _view(state, source, **extra):
    body = dict({"source": source}, **extra)
    return handle_request(state, "POST", "/data/view", json.dumps(body).encode())


def _open(payload):
    return [p for p in payload["simulator"]["positions"] if p["status"] == "open"]


def test_changing_the_practice_market_keeps_the_time_and_open_trades(tmp_path, cfg):
    state = DeskState(cfg, str(tmp_path / "desk.db"), seed=7)
    status, before = _view(state, {"mode": "synthetic", "action": "none"},
                           simulator={"action": "place", "key": "short_strangle"})
    assert status == 200 and len(_open(before)) == 1
    clock = state.clock

    spot = before["spot"] + 50
    status, after = _view(state, {"mode": "synthetic", "action": "adjust", "market": {"spot": spot, "vix": 14}})
    assert status == 200
    assert state.clock == clock                        # same minute: nothing was restarted
    assert after["market"]["spot"] == spot and after["market"]["vix"] == 14
    assert after["spot"] == spot
    assert len(_open(after)) == 1                      # the paper trade is still there, marked at the new prices
    assert after["simulator"]["positions"][0]["trade_id"] == before["simulator"]["positions"][0]["trade_id"]

    # A big move is felt at once: the short strangle hits its stop-loss without waiting for a step.
    status, crash = _view(state, {"mode": "synthetic", "action": "adjust", "market": {"spot": spot + 500, "vix": 20}})
    assert status == 200 and not _open(crash)
    assert crash["simulator"]["positions"][0]["exit_reason"] == "sl"


def test_only_the_changed_inputs_move(tmp_path, cfg):
    state = DeskState(cfg, str(tmp_path / "desk.db"), seed=7)
    _view(state, {"mode": "synthetic", "action": "step"})
    _view(state, {"mode": "synthetic", "action": "step"})
    walked = state.frame.spot                          # the spot has walked away from where it started
    status, view = _view(state, {"mode": "synthetic", "action": "adjust", "market": {"vix": 25}})
    assert status == 200
    assert view["spot"] == walked                      # changing VIX did not put the spot back
    assert view["vix"] == 25


def test_a_bad_practice_input_is_refused_and_changes_nothing(tmp_path, cfg):
    state = DeskState(cfg, str(tmp_path / "desk.db"), seed=7)
    vix = state.frame.vix
    status, payload = _view(state, {"mode": "synthetic", "action": "adjust", "market": {"vix": 999}})
    assert status == 400 and "vix" in payload["error"]
    assert state.frame.vix == vix


def test_a_new_seed_still_starts_a_new_market(tmp_path, cfg):
    state = DeskState(cfg, str(tmp_path / "desk.db"), seed=7)
    status, view = _view(state, {"mode": "synthetic", "action": "reset", "seed": 11, "market": {}})
    assert status == 200 and view["seed"] == 11


def test_the_live_chain_is_recorded_for_history_once_per_interval(tmp_path, cfg):
    state = DeskState(cfg, str(tmp_path / "desk.db"), seed=7)
    feed = SyntheticFeed(cfg=cfg)
    store = TelemetryStore(str(tmp_path / "desk.db"), cfg)
    try:
        in_session = localize(datetime(2026, 12, 9, 10, 0), cfg)
        assert state._record_live(feed.fetch_frame(in_session), store) is True
        one_min_later = localize(datetime(2026, 12, 9, 10, 1), cfg)
        assert state._record_live(feed.fetch_frame(one_min_later), store) is False    # too soon
        three_min_later = localize(datetime(2026, 12, 9, 10, 3), cfg)
        assert state._record_live(feed.fetch_frame(three_min_later), store) is False  # still inside 5 minutes
        five_min_later = localize(datetime(2026, 12, 9, 10, 5), cfg)
        assert state._record_live(feed.fetch_frame(five_min_later), store) is True
        evening = localize(datetime(2026, 12, 9, 19, 0), cfg)
        assert state._record_live(feed.fetch_frame(evening), store) is False          # market closed
        sunday = localize(datetime(2026, 12, 13, 10, 0), cfg)
        assert state._record_live(feed.fetch_frame(sunday), store) is False
    finally:
        store.close()

    captures = state.captures()
    assert captures["day"] == "2026-12-09" and len(captures["captures"]) == 2
