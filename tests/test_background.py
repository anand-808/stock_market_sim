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
        # a millisecond over each gap: exactly gap apart can round to a hair under it on a large clock
        steps = sum(state.background_tick(now_wall=t0 + (gap + 0.001) * (i + 1)) for i in range(150))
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


def test_a_session_from_older_code_is_carried_over(tmp_path):
    """A deploy changes the code fingerprint: the simulation (SimLab positions, paper trades) must survive it."""
    from optionselling.session_store import save_session
    from optionselling.webui import DeskState, session_works

    session = tmp_path / "desk.session.pickle"
    old = DeskState(db_path=str(tmp_path / "desk.db"))
    try:
        frame = old.frame
        old.simlab.seed(frame)
        e = frame.expiries()[0]
        strike = round(frame.spot / 50) * 50
        old.simlab.execute_basket("Short call", [{"kind": "U", "side": "sell", "strike": strike,
                                                  "expiry": e.isoformat(), "units": 1}])
        del old.simlab.positions[0].__dict__["auto_exit_armed"]     # as if this field came with newer code
        del old.simlab.__dict__["auto_exit_on_levels"]
        assert save_session(old, session, SERVER_SESSION_ATTRS)
    finally:
        old.close()

    new = DeskState(db_path=str(tmp_path / "desk.db"))
    try:
        # extra_files changes the fingerprint, like a deploy of new code
        assert restore_session(new, session, SERVER_SESSION_ATTRS, extra_files=(__file__,), check=session_works)
        assert [p.title for p in new.simlab.positions] == ["Short call"]
        assert new.simlab.positions[0].auto_exit_armed is True and new.simlab.auto_exit_on_levels is True
        assert session.exists() and not list(tmp_path.glob("*.set-aside-*"))
    finally:
        new.close()


def test_a_session_that_fails_the_check_leaves_a_fresh_desk(tmp_path):
    from optionselling.session_store import save_session
    from optionselling.webui import DeskState

    session = tmp_path / "desk.session.pickle"
    old = DeskState(db_path=str(tmp_path / "desk.db"))
    try:
        old.simlab.seed(old.frame)
        old.simlab.sim_spot = 12345.0
        assert save_session(old, session, SERVER_SESSION_ATTRS)
    finally:
        old.close()
    new = DeskState(db_path=str(tmp_path / "desk.db"))
    try:
        fresh_lab = new.simlab

        def broken(state):
            raise RuntimeError("no")

        assert not restore_session(new, session, SERVER_SESSION_ATTRS, check=broken)
        assert new.simlab is fresh_lab and new.simlab.sim_spot != 12345.0
        assert len(list(tmp_path.glob("desk.session.pickle.set-aside-*"))) == 1
    finally:
        new.close()
