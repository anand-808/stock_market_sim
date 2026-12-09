"""Server-side background running: auto step without a page, the away log, and restart restore."""

import json

from optionselling.session_store import restore_session
from optionselling.webui import AUTORUN_PACES, SERVER_SESSION_ATTRS, BackgroundRunner, DeskState, handle_request


def _post(state, path, body):
    return handle_request(state, "POST", path, json.dumps(body).encode())


def test_autorun_needs_the_server_runner(tmp_path):
    state = DeskState(db_path=str(tmp_path / "desk.db"))
    status, payload = _post(state, "/data/autorun", {"on": True})
    assert status == 400 and "server" in payload["error"]
    status, payload = handle_request(state, "GET", "/data/autorun")
    assert status == 200 and payload["available"] is False


def test_background_steps_log_trades_and_survive_a_restart(tmp_path):
    state = DeskState(db_path=str(tmp_path / "desk.db"))
    runner = BackgroundRunner(state, tmp_path / "desk.session.pickle", beat=3600)  # beats driven by hand
    runner.start()
    try:
        assert _post(state, "/data/autorun", {"on": True, "pace": "fast"})[1]["on"] is True
        assert _post(state, "/data/autorun", {"pace": "hourly"})[0] == 400
        _post(state, "/data/view", {"source": {"mode": "synthetic", "action": "none"},
                                    "simulator": {"action": "place", "key": "short_strangle"}})
        start_clock = state.clock
        t0 = state._autorun_last_wall
        gap = AUTORUN_PACES["fast"]
        assert state.background_tick(now_wall=t0 + gap / 2) == 0  # not due yet
        steps = sum(state.background_tick(now_wall=t0 + gap * (i + 1)) for i in range(150))
        assert steps == 150 and state.clock > start_clock
    finally:
        runner.stop()  # saves the session

    status, payload = handle_request(state, "GET", "/data/autorun?since=0")
    assert payload["steps"] == 150
    kinds = [e["kind"] for e in payload["events"]]
    assert kinds[0] == "autorun" and "trade" in kinds  # the paper trade's exit happened in the background
    assert payload["events_total"] == len(payload["events"])
    seq = payload["seq"]
    assert handle_request(state, "GET", f"/data/autorun?since={seq}")[1]["events"] == []

    again = DeskState(db_path=str(tmp_path / "desk.db"))
    assert restore_session(again, tmp_path / "desk.session.pickle", SERVER_SESSION_ATTRS)
    assert again.clock == state.clock and again.autorun["on"] is True and again.autorun_steps == 150
    assert again.away_seq == seq
