import json

from optionselling.desk_merge import bundle_from_json, export_bundle, import_bundle
from optionselling.session_store import restore_session, save_session
from optionselling.webui import DeskState, handle_request


def _post(state, path, body):
    return handle_request(state, "POST", path, json.dumps(body).encode("utf-8"))


def _place(state, key="short_strangle"):
    status, payload = _post(state, "/data/view", {"source": {"mode": "synthetic", "action": "none"},
                                                  "simulator": {"action": "place", "key": key}})
    assert status == 200, payload
    return [p for p in state.sim.positions]


def test_phone_trades_move_to_the_laptop_once(tmp_path):
    phone = DeskState(db_path=str(tmp_path / "phone" / "desk.db"))
    laptop = DeskState(db_path=str(tmp_path / "laptop" / "desk.db"))
    try:
        phone_ids = _place(phone)
        laptop_ids = _place(laptop)
        assert phone_ids == laptop_ids == ["R0001"]           # the clash the prefix avoids

        bundle = bundle_from_json(json.dumps(handle_request(phone, "GET", "/data/export?source=phone")[1]))
        assert bundle["summary"]["open"] == 1
        status, report = _post(laptop, "/data/import", {"bundle": bundle})
        assert status == 200, report
        assert report["trades_added"] == 1 and report["positions_added"] == 1 and report["open_added"] == 1
        assert set(laptop.sim.positions) == {"R0001", "P-R0001"}
        assert laptop.sim.store.has_sim_trade("P-R0001")
        assert any(a["trade_id"] == "P-R0001" for a in laptop.sim.actions)

        again = import_bundle(laptop, bundle)
        assert again["trades_added"] == 0 and again["positions_added"] == 0
        assert again["trades_skipped"] == 1 and again["positions_skipped"] == 1

        history = handle_request(laptop, "GET", "/data/trades")[1]
        assert {t["trade_id"] for t in history["trades"]} == {"R0001", "P-R0001"} and history["open"] == 2

        _post(laptop, "/data/view", {"source": {"mode": "synthetic", "action": "step"}})
        assert laptop.sim.positions["P-R0001"].last_mark is not None   # marked here from now on
    finally:
        phone.close()
        laptop.close()


def test_a_session_that_cannot_be_used_is_kept_and_exported(tmp_path):
    folder = tmp_path / "phone"
    phone = DeskState(db_path=str(folder / "desk.db"))
    try:
        _place(phone)
        session = folder / "session.pickle"
        assert save_session(phone, session)

        def broken(state):
            raise RuntimeError("does not fit this version")

        # The app was updated and the old session does not work with it.
        assert not restore_session(phone, session, extra_files=(__file__,), check=broken)
        kept = list(folder.glob("session.pickle.set-aside-*"))
        assert len(kept) == 1 and not session.exists()

        phone.sim.positions.clear()               # the updated app started fresh
        phone.session_path = session
        bundle = export_bundle(phone, "phone")
        assert any(s["name"].startswith("session.pickle.set-aside-") for s in bundle["sims"])
    finally:
        phone.close()

    laptop = DeskState(db_path=str(tmp_path / "laptop" / "desk.db"))
    try:
        report = import_bundle(laptop, bundle, prefix="P-")
        assert report["positions_added"] == 1 and "P-R0001" in laptop.sim.positions
    finally:
        laptop.close()


def test_rejects_other_files(tmp_path):
    laptop = DeskState(db_path=str(tmp_path / "desk.db"))
    try:
        status, payload = _post(laptop, "/data/import", {"bundle": {"format": "something-else"}})
        assert status == 400 and "not a desk export" in payload["error"]
    finally:
        laptop.close()
