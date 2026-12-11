"""Track record: forecasts saved after the close, replayed past days, and scoring against what happened."""
from datetime import datetime

import pytest

from optionselling import track_record as tr
from optionselling import webui
from optionselling.carry import trained_gap_model
from optionselling.clock import market_zone
from optionselling.config import DEFAULT
from optionselling.telemetry import TelemetryStore
from optionselling.trained import load_model_json, seed_daily_bars, seed_events_and_cues


@pytest.fixture
def store(tmp_path):
    st = TelemetryStore(str(tmp_path / "desk.db"), DEFAULT)
    seed_daily_bars(st)
    seed_events_and_cues(st)
    yield st
    st.close()


def _bars(days_closes_opens):
    return [{"day": d, "open": o, "high": max(o, c), "low": min(o, c), "close": c, "vix_close": 15.0,
             "source": "kite"} for d, c, o in days_closes_opens]


def test_gap_model_sees_only_nights_up_to_its_history():
    if load_model_json("gap") is None:
        pytest.skip("no trained gap model")
    st = TelemetryStore(":memory:", DEFAULT)
    seed_daily_bars(st)
    bars = [b for b in st.daily_bars() if b["day"] <= "2024-06-28"]
    model = trained_gap_model(bars)
    assert max(r["day"] for r in model.records) <= "2024-06-28"
    st.close()


def test_scoring_hits_and_misses():
    bars = _bars([("2026-01-01", 100.0, 100.0), ("2026-01-02", 101.0, 100.6), ("2026-01-05", 99.0, 101.0),
                  ("2026-01-06", 99.5, 99.0)])
    gap = {"next_open": "2026-01-02", "nights": 100, "q": {"q05": -0.5, "q25": -0.2, "q50": 0.0, "q75": 0.2,
                                                         "q95": 0.5}, "beyond_half": 0.2, "beyond_one": 0.05}
    rows = [
        {"day": "2026-01-01", "source": "replay",
         "payload": {"vix": 15.0, "gap": gap, "regime": {"regime": "calm"},
                     "volatility": {"sigma": 0.15, "sessions": 2, "realized_20": 0.12}}},
        {"day": "2026-01-02", "source": "live", "payload": {"gap": gap}},     # next open 101.0 = its close: no gap
        {"day": "2026-01-06", "source": "live", "payload": {"gap": gap}},     # next open not in yet
    ]
    scored = tr.score_rows(rows, bars)
    first, second, pending = scored
    assert first["gap"]["actual"] == pytest.approx(0.5982, abs=1e-3) and first["gap"]["in90"] is False
    assert second["gap"]["in90"] is True and second["gap"]["in50"] is True
    assert pending["gap"]["actual"] is None
    v = first["volatility"]
    assert v["realized"] is not None and v["move_pct"] == pytest.approx(-1.005, abs=1e-2)
    assert v["inside"] is (abs(v["move_pct"]) <= v["band_pct"])
    summary = tr.summarize(scored)
    assert summary["gap"]["n"] == 2 and summary["gap"]["in90"] == 0.5
    assert summary["gap"]["verdict"] == "too few results yet"
    card = tr.scorecard(rows, bars, cutoff="2026-01-01")
    assert [g["key"] for g in card["groups"]] == ["live", "replay"]
    assert card["recent"][0]["day"] == "2026-01-06" and card["recent"][-1]["source"] == "replay"


def test_replay_writes_once_and_redoes_after_retraining(store, monkeypatch):
    if load_model_json("gap") is None:
        pytest.skip("no trained models")
    assert tr.replay(store, DEFAULT, days=3) == 3
    assert tr.replay(store, DEFAULT, days=3) == 0                          # already there
    rows = tr.load(store.conn)
    assert len(rows) == 3 and all(r["source"] == "replay" for r in rows)
    p = rows[-1]["payload"]
    assert {"gap", "volatility", "regime"} <= set(p) and p["gap"]["q"]["q05"] < p["gap"]["q"]["q95"]
    card = tr.scorecard(rows, store.daily_bars(), tr.training_cutoff())
    assert card["groups"] and card["groups"][0]["summary"].get("gap", {}).get("n", 0) >= 2
    monkeypatch.setattr(tr, "models_signature", lambda: "retrained")
    assert tr.replay(store, DEFAULT, days=2) == 2                          # old replay dropped, redone
    assert len(tr.load(store.conn)) == 2


def test_desk_saves_forecasts_after_the_close(tmp_path, monkeypatch):
    if load_model_json("gap") is None:
        pytest.skip("no trained models")
    db = str(tmp_path / "desk.db")
    st = TelemetryStore(db, DEFAULT)
    seed_daily_bars(st)
    seed_events_and_cues(st)
    last = st.daily_bars()[-1]["day"]
    st.close()
    after_close = datetime.fromisoformat(f"{last}T16:00").replace(tzinfo=market_zone(DEFAULT))
    monkeypatch.setattr(webui, "now_local", lambda cfg=None: after_close)
    state = webui.DeskState(DEFAULT, db, seed=7)
    try:
        state._record_track_forecast()
        state._record_track_forecast()                                     # once a day
        page = state.track_record_page()
        assert page["forecasts"] == 1 and page["recent"][0]["source"] == "live"
        assert page["recent"][0]["day"] == last and page["recent"][0]["gap"]["actual"] is None   # pending
        assert any("Track record" in e["text"] for e in state.away_log)
    finally:
        state.close()


@pytest.fixture(autouse=True)
def _no_calibration():
    from optionselling import calibration
    calibration.reset()
    yield
    calibration.reset()


def test_walk_forward_scale_uses_only_earlier_nights(monkeypatch):
    monkeypatch.setattr(tr, "GAP_MIN", 5)
    # Ten nights: the gap lands at 1.5× the range's edge on every night (a range that is too narrow).
    scored = [{"day": f"2026-01-{d:02d}", "source": "replay",
               "gap": {"actual": 0.9, "r90": 1.5, "r50": 3.0, "in90": False, "in50": False}} for d in range(1, 11)]
    cal = tr.walk_forward(scored)
    assert "scale" not in scored[4]["gap"]                    # only 4 nights before it: no scale yet
    assert scored[5]["gap"]["scale"] == pytest.approx(1.5) and scored[5]["gap"]["in90_cal"] is True
    assert cal["gap"]["scale"] == pytest.approx(1.5) and cal["gap"]["nights"] == 10


def test_gap_ranges_widen_with_the_calibration():
    from optionselling import calibration
    from optionselling.carry import GapModel

    gm = GapModel(min_count=1)
    gm.records = [{"day": "2026-01-01", "gap": g, "intraday": 0.0, "regime": "calm", "strength": "mid",
                   "event": False, "long_break": False, "cue": "flat", "vix": 15.0}
                  for g in (-0.01, -0.005, 0.0, 0.005, 0.01)]
    raw, _ = gm.scaled_sample(15.0, calibrate=True)
    calibration.set_scale("gap", 1.5, nights=100)
    wide, basis = gm.scaled_sample(15.0)
    assert wide.max() == pytest.approx(raw.max() * 1.5) and "×1.50" in basis
    assert gm.scaled_sample(15.0, calibrate=False)[0].max() == pytest.approx(raw.max())
    assert gm.conditional()[0].min() == pytest.approx(-0.015)
    assert gm.all_gaps(calibrate=False).min() == pytest.approx(-0.01)


def test_official_bar_replaces_only_the_desks_own(tmp_path):
    from datetime import date

    st = TelemetryStore(str(tmp_path / "t.db"), DEFAULT)
    try:
        st.save_daily_bar(date(2026, 12, 10), 100, 110, 95, 105, 14.0, "kite")
        st.save_daily_bar(date(2026, 12, 11), 101, 104, 100, 103, 14.5, "own")
        bar = {"open": 99.0, "high": 106.0, "low": 98.0, "close": 105.5, "vix_close": 14.8}
        assert st.save_official_bar(date(2026, 12, 11), bar) is True
        assert st.daily_bars()[-1] == {"day": "2026-12-11", "open": 99.0, "high": 106.0, "low": 98.0,
                                       "close": 105.5, "vix_close": 14.8, "source": "broker"}
        assert st.save_official_bar(date(2026, 12, 10), bar) is False            # an import stays
        stale = {"open": 99.0, "high": 106.0, "low": 98.0, "close": 105.5, "vix_close": 14.8}
        assert st.save_official_bar(date(2026, 12, 14), stale) is False          # same figures: no session
    finally:
        st.close()


def test_partial_ticks_make_no_bar(tmp_path):
    from datetime import date, timedelta

    from optionselling.clock import session_bounds

    st = TelemetryStore(str(tmp_path / "t.db"), DEFAULT)
    try:
        day = date(2026, 12, 11)
        open_dt, close_dt = session_bounds(day, DEFAULT)
        for t, spot in ((open_dt + timedelta(minutes=6), 100.0), (close_dt - timedelta(hours=2), 101.0)):
            st.save_tick(t, spot, vix=15.0)
        assert st.build_daily_bar(day, full_session_minutes=20) is None         # stopped two hours early
        st.save_tick(close_dt - timedelta(minutes=3), 102.0, vix=15.0)
        assert st.build_daily_bar(day, full_session_minutes=20)["close"] == 102.0
    finally:
        st.close()


def test_desk_takes_the_brokers_bar_and_resaves_the_forecast(tmp_path, monkeypatch):
    if load_model_json("gap") is None:
        pytest.skip("no trained models")
    db = str(tmp_path / "desk.db")
    st = TelemetryStore(db, DEFAULT)
    seed_daily_bars(st)
    last = st.daily_bars()[-1]
    st.conn.execute("UPDATE daily_bars SET source = 'own' WHERE day = ?", (last["day"],))
    st.conn.commit()
    st.close()
    after_close = datetime.fromisoformat(f"{last['day']}T19:00").replace(tzinfo=market_zone(DEFAULT))
    monkeypatch.setattr(webui, "now_local", lambda cfg=None: after_close)
    state = webui.DeskState(DEFAULT, db, seed=7)
    try:
        state._record_track_forecast()                       # from the desk's own bar
        first = state.track_record_page()["recent"][0]
        official = {"open": last["open"] - 50, "high": last["high"] + 20, "low": last["low"] - 60,
                    "close": last["close"] + 30, "vix_close": 15.0}

        class Feed:
            def fetch_day_bar(self):
                return official

            def close(self):
                pass

        state.live_feed = Feed()
        state._own_daily_bar()
        st = TelemetryStore(db, DEFAULT)
        assert st.daily_bars()[-1]["source"] == "broker" and st.daily_bars()[-1]["close"] == official["close"]
        st.close()
        state._track_day, state._track_try = None, 0.0
        state._record_track_forecast()                       # the bar changed: saved again from it
        page = state.track_record_page()
        assert page["forecasts"] == 1 and page["recent"][0]["day"] == first["day"]
        assert any("again, the day bar changed" in e["text"] for e in state.away_log)
    finally:
        state.live_feed = None
        state.close()
