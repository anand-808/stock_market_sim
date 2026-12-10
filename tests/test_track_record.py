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
