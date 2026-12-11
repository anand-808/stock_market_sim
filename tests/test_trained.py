"""The shipped real history and the trained model files in optionselling/trained/."""
import math

from optionselling.config import DEFAULT
from optionselling.telemetry import TelemetryStore
from optionselling.trained import HISTORY_CSV, history_bars, load_model_json, seed_daily_bars
from optionselling.volatility import (GJRGARCHForecaster, HARRVForecaster, fit_cached, is_real_history,
                                      synthetic_daily_bars, trained_forecaster)
from datetime import date


def test_history_is_clean():
    bars = history_bars()
    assert HISTORY_CSV.exists() and len(bars) > 4000
    days = [b["day"] for b in bars]
    assert days == sorted(days) and len(set(days)) == len(days)
    for b in bars:
        assert 0 < b["low"] <= min(b["open"], b["close"]) <= max(b["open"], b["close"]) <= b["high"]
    assert is_real_history(bars)


def test_seed_daily_bars_adds_and_replaces_only_own_bars(tmp_path):
    store = TelemetryStore(tmp_path / "t.db", DEFAULT)
    first = history_bars()[0]
    store.save_daily_bar(date.fromisoformat(first["day"]), 1, 2, 0.5, 1.5, source="nse")
    last = history_bars()[-1]
    store.save_daily_bar(date.fromisoformat(last["day"]), 1, 2, 0.5, 1.5, source="own")
    added = seed_daily_bars(store)
    stored = store.daily_bars()
    assert added == len(history_bars()) - 1          # the nse day kept, the own day replaced
    assert stored[0]["close"] == 1.5 and stored[0]["source"] == "nse"
    assert stored[-1]["close"] == last["close"] and stored[-1]["source"] == "kite"
    assert seed_daily_bars(store) == 0               # running it again changes nothing
    store.close()


def test_forecaster_round_trip():
    bars = history_bars()[-800:]
    g = GJRGARCHForecaster().fit(bars)
    g2 = GJRGARCHForecaster.from_dict(g.to_dict()).refilter(bars)
    assert math.isclose(g.forecast(5), g2.forecast(5), rel_tol=1e-9)
    h = HARRVForecaster().fit(bars)
    h2 = HARRVForecaster.from_dict(h.to_dict()).refilter(bars)
    assert math.isclose(h.forecast(5), h2.forecast(5), rel_tol=1e-9)


def test_trained_parameters_only_for_real_history():
    raw = load_model_json("volatility")
    assert raw and raw["kind"] == "volatility"
    real = history_bars()
    model = trained_forecaster("gjr_garch", real)
    assert model is not None and math.isclose(model.params.beta, raw["gjr_garch"]["beta"])
    assert fit_cached("gjr_garch", real).params == model.params
    synthetic = synthetic_daily_bars(date(2022, 1, 3), 300, seed=3)
    assert trained_forecaster("gjr_garch", synthetic) is None


def test_regime_model_round_trip_and_trend_split():
    from optionselling.regime import HiddenMarkovModel, regime_observations

    bars = history_bars()[-700:]
    _, X = regime_observations(bars)
    m = HiddenMarkovModel(seed=0, n_init=2).fit(X)
    m2 = HiddenMarkovModel.from_dict(m.to_dict())
    a, b = m.calls(X), m2.calls(X)
    assert all(math.isclose(x[k], y[k], abs_tol=1e-9) for x, y in zip(a, b) for k in x)
    m2.names = {0: "stressed", 1: "calm", 2: "calm"}
    m2.trend_split = 1.0
    calls = m2.calls(X)
    for row, p in zip(X, calls):
        if row[0] < 1.0:
            assert p["trending"] == 0.0
        else:
            assert p["calm"] == 0.0
        assert math.isclose(sum(p.values()), 1.0)


def test_trained_regime_only_for_real_history():
    from optionselling.regime import regime_model_for, regime_observations, trained_regime_model

    raw = load_model_json("regime")
    if raw is None:   # not trained yet in this checkout
        return
    real = history_bars()
    assert trained_regime_model(real) is not None
    synthetic = synthetic_daily_bars(date(2022, 1, 3), 300, seed=3)
    assert trained_regime_model(synthetic) is None
    _, X = regime_observations(synthetic)
    assert regime_model_for(synthetic, X).loglik != raw["model"]["loglik"]


def test_trained_fall_table_only_for_real_history():
    from optionselling.fall_response import FallResponseTable, fall_table_cached, trained_fall_table

    raw = load_model_json("fall")
    if raw is None:   # not trained yet in this checkout
        return
    table = FallResponseTable.from_dict(raw["table"])
    real = history_bars()
    assert trained_fall_table(real) is not None
    assert fall_table_cached(real).study == table.study
    synthetic = synthetic_daily_bars(date(2022, 1, 3), 300, seed=3)
    assert trained_fall_table(synthetic) is None
    hit = table.lookup(-1.5, "calm")
    assert hit.is_fall and hit.count >= 15 and hit.vix_change


def test_trained_gap_model_skips_unreal_opens_and_adds_new_nights():
    from optionselling.carry import GAP_HISTORY_START, gap_model_for, trained_gap_model

    raw = load_model_json("gap")
    if raw is None:   # not trained yet in this checkout
        return
    assert raw["records_first_day"] >= GAP_HISTORY_START
    real = history_bars()
    model = trained_gap_model(real)
    assert model is not None and model.n == len(raw["records"])
    extra = dict(real[-1], day="2099-01-05", open=real[-1]["close"] * 1.01, close=real[-1]["close"] * 1.02)
    longer = real + [extra]
    assert trained_gap_model(longer).n == len(raw["records"]) + 1
    synthetic = synthetic_daily_bars(date(2022, 1, 3), 300, seed=3)
    assert trained_gap_model(synthetic) is None
    assert gap_model_for(synthetic).n == len(synthetic) - 1


def test_export_datasets_one_folder_per_model(tmp_path):
    import csv

    from optionselling.training import export_datasets

    bars = history_bars()
    counts = export_datasets(bars, tmp_path, say=lambda *_: None)
    assert counts["volatility"] == len(bars)
    for name in ("volatility", "regime", "fall"):
        assert (tmp_path / name / "raw_nifty_vix_daily.csv").exists()
        with open(tmp_path / name / f"{name}_dataset.csv", newline="") as fh:
            rows = list(csv.DictReader(fh))
        assert len(rows) == counts[name] and rows[0]["day"] <= rows[-1]["day"]
    assert (tmp_path / "premium" / "PENDING.md").exists() and (tmp_path / "README.md").exists()


def test_gap_model_recent_window():
    from optionselling.carry import GapModel, trained_gap_model

    m = GapModel(min_count=1, recent=3)
    m.records = [{"gap": g, "regime": "calm", "strength": "mid", "event": False, "long_break": False, "cue": None,
                  "vix": math.nan, "intraday": 0.0} for g in (0.1, 0.2, 0.3, 0.4, 0.5)]
    gaps, _ = m.conditional()
    assert sorted(gaps.tolist()) == [0.3, 0.4, 0.5]
    raw = load_model_json("gap")
    if raw is not None:
        assert trained_gap_model(history_bars()).recent == raw["recent_nights"]


def _fo_csv(tmp_path, bars):
    """A small Nifty F&O file in tools/fetch_nse_fo_bhavcopy.py's layout: two expiries, a futures row, one untraded."""
    import csv

    path = tmp_path / "fo.csv"
    fields = ("day", "instrument", "expiry", "strike", "kind", "open", "high", "low", "close", "settle", "contracts",
              "oi", "oi_change", "underlying")
    with open(path, "w", newline="", encoding="utf-8") as fh:
        w = csv.DictWriter(fh, fields)
        w.writeheader()
        for b in bars:
            spot = b["close"]
            w.writerow({"day": b["day"], "instrument": "FUT", "expiry": "2099-01-29", "close": spot + 30})
            for expiry in ("2099-01-08", "2099-01-15"):
                for k in range(-3, 4):
                    strike = round(spot / 50) * 50 + 50 * k
                    for kind in ("CE", "PE"):
                        w.writerow({"day": b["day"], "instrument": "OPT", "expiry": expiry, "strike": strike,
                                    "kind": kind, "close": 100 + 10 * abs(k), "contracts": 0 if k == 3 else 5,
                                    "oi": 1000})
    return path


def test_chain_history_from_bhavcopy(tmp_path):
    from optionselling.model import Kind
    from optionselling.training import chain_history

    bars = history_bars()[-3:]
    hist = chain_history(_fo_csv(tmp_path, bars), bars)
    assert [ts.date().isoformat() for ts, _ in hist] == [b["day"] for b in bars]
    ts, frame = hist[-1]
    assert frame.spot == bars[-1]["close"] and frame.futures == bars[-1]["close"] + 30
    assert frame.vix == bars[-1]["vix_close"] and frame.source == "nse_bhavcopy"
    assert len(frame.rows) == 2 * 6 * 2           # untraded strikes left out
    assert {r.kind for r in frame.rows} == {Kind.UPPER, Kind.LOWER}


def test_premium_model_trained_only_for_real_and_validated(monkeypatch):
    from optionselling import premium_model as pm

    real = history_bars()[-60:]
    synthetic = [{**b, "source": "synthetic"} for b in real]
    assert pm.trained_premium_model(synthetic) is None
    monkeypatch.setattr(pm, "_TRAINED", {})
    raw = load_model_json("premium")
    got = pm.trained_premium_model(real)
    if raw is None or not pm.usable_for_desk(raw["validation"]):
        assert got is None
    else:
        assert got is not None and got.features == tuple(raw["features"]) or list(got.features) == raw["features"]


def test_premium_model_needs_better_premiums_too():
    from optionselling.premium_model import usable_for_desk

    assert usable_for_desk({"beats_baseline": True, "premium": {"improvement_pct": 3.0}})
    assert not usable_for_desk({"beats_baseline": True, "premium": {"improvement_pct": -26.0}})
    assert not usable_for_desk({"beats_baseline": False, "premium": {"improvement_pct": 3.0}})


def test_staged_trees_weights():
    import numpy as np

    from optionselling.premium_model import StagedTrees

    rng = np.random.default_rng(1)
    X = rng.normal(size=(800, 2))
    y = np.where(X[:, 0] > 0, 1.0, 0.0) + rng.normal(scale=0.1, size=800)
    plain = StagedTrees(n_trees=40, early_stop=0, seed=2, clip=0).fit(X, y)
    ones = StagedTrees(n_trees=40, early_stop=0, seed=2, clip=0).fit(X, y, np.ones(800))
    assert np.allclose(plain.predict(X), ones.predict(X))
    # rows on the right count 9 times more: the base moves to their side
    w = np.where(X[:, 0] > 0, 9.0, 1.0)
    weighted = StagedTrees(n_trees=1, early_stop=0, seed=2, clip=0, learning_rate=1e-9).fit(X, y, w)
    assert weighted.base > plain.base + 0.3


def test_premium_model_weighting_round_trip():
    from optionselling.premium_model import PremiumModel, StagedTrees

    m = PremiumModel(1, StagedTrees(), weighting="vega2")
    assert PremiumModel.from_dict({**m.to_dict(), "trees": StagedTrees().to_dict()}).weighting == "vega2"


def test_gap_exposed_opens_by_event_time():
    from datetime import date, time

    from optionselling.carry import gap_exposed_opens
    from optionselling.model import Event

    days = ["2024-06-03", "2024-06-04", "2024-06-05", "2024-06-07", "2024-06-10"]
    ev = [Event(day="2024-06-04", category="other", title="results", importance=3, at=time(8, 0)),     # before open
          Event(day="2024-06-07", category="rbi", title="rbi", importance=3, at=time(10, 0)),          # in session
          Event(day="2024-06-07", category="fed", title="fomc", importance=3, at=time(23, 30)),        # after close
          Event(day="2024-06-05", category="global", title="minor", importance=2, at=time(23, 30))]
    assert gap_exposed_opens(ev, days) == {date(2024, 6, 4), date(2024, 6, 10)}


def test_history_cues_and_events():
    from optionselling.trained import global_daily, history_cues, history_events

    us = {r["day"]: r["spx"] for r in global_daily()}
    if not us:
        return
    cues = history_cues(["2024-06-04", "2024-06-10"])
    assert cues["2024-06-04"]["us_close"] == us["2024-06-03"]      # the US session before the Indian day
    assert cues["2024-06-10"]["us_close"] == us["2024-06-07"]      # over the weekend: Friday's close
    ev = history_events()
    cats = {e.category for e in ev}
    assert {"fed", "rbi", "budget", "other"} <= cats and all(e.at is not None for e in ev)
    fed_2024 = [e for e in ev if e.category == "fed" and e.day.year == 2024]
    assert len(fed_2024) == 8 and all(e.at.hour in (23, 0) for e in fed_2024)


def test_seed_events_and_cues(tmp_path):
    from optionselling.telemetry import TelemetryStore
    from optionselling.trained import seed_daily_bars, seed_events_and_cues

    store = TelemetryStore(str(tmp_path / "d.db"))
    try:
        seed_daily_bars(store)
        events, cues = seed_events_and_cues(store)
        assert events > 200 and cues > 4000
        assert seed_events_and_cues(store) == (0, 0)          # nothing twice
    finally:
        store.close()


def test_carry_counts_tonights_fomc_as_ahead():
    from datetime import datetime, time

    from optionselling.carry import gap_exposed_opens
    from optionselling.clock import market_zone
    from optionselling.model import Event

    tonight = Event(day="2024-06-12", category="fed", title="fomc", importance=3, at=time(23, 30))
    now = datetime(2024, 6, 12, 15, 10, tzinfo=market_zone())
    assert now < datetime.combine(tonight.day, tonight.at, market_zone())
    assert datetime(2024, 6, 13).date() in gap_exposed_opens([tonight], ["2024-06-12", "2024-06-13"])


def test_trained_gap_model_uses_only_chosen_conditions():
    from optionselling.carry import GapModel, trained_gap_model

    raw = load_model_json("gap")
    if raw is None:
        return
    m = trained_gap_model(history_bars())
    used = raw.get("conditions_used") or {}
    assert m.use_event == bool(used.get("event")) and m.use_cue == bool(used.get("cue"))
    plain = GapModel(min_count=1, use_event=False)
    plain.records = [{"gap": g, "regime": "calm", "strength": "mid", "event": e, "long_break": False, "cue": None,
                      "vix": math.nan, "intraday": 0.0} for g, e in ((0.1, True), (0.2, False))]
    assert sorted(plain.conditional(event=True)[0].tolist()) == [0.1, 0.2]   # event ignored
