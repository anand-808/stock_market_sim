from datetime import date, datetime, time
from types import SimpleNamespace

from optionselling.clock import localize
from optionselling.config import DEFAULT
from optionselling.feeds import SyntheticFeed
from optionselling.opening_auto import (OpeningAuto, batches, gather_inputs, predict_batch, prints_from_frame,
                                        score_batch)
from optionselling.telemetry import TelemetryStore
from optionselling.webui import DeskState

OPEN = date(2026, 12, 9)                       # a Wednesday
STORED = [date(2026, 12, 15), date(2026, 12, 22), date(2026, 12, 29)]
LATER = STORED + [date(2027, 1, 26)]           # the broker also has a monthly the store never saw


def _at(day, hh, mm, ss=0):
    return localize(datetime.combine(day, time(hh, mm, ss)), DEFAULT)


def _feed(spot, expiries, seed=7):
    return SyntheticFeed(spot=spot, expiries=expiries, move_spot=False, seed=seed, cfg=DEFAULT)


def _store_with_close(tmp_path):
    store = TelemetryStore(str(tmp_path / "desk.db"), DEFAULT)
    store.save_frame(_feed(24000.0, STORED).fetch_frame(_at(date(2026, 12, 8), 15, 35)), kind="eod")
    return store


def test_inputs_are_fetched_for_every_expiry(tmp_path):
    store = _store_with_close(tmp_path)
    try:
        live = _feed(24080.0, LATER).fetch_frame(_at(OPEN, 9, 10))
        inputs = gather_inputs(store, None, _at(OPEN, 9, 10), live=live)
        assert inputs.open_date == OPEN
        assert sorted(inputs.books) == LATER                        # stored three + the live-only monthly
        assert inputs.sources["closes 2026-12-15"] == "stored snapshot"
        assert inputs.sources["closes 2027-01-26"].startswith("live chain")
        assert inputs.fut_preopen == live.futures and inputs.fut_close != inputs.fut_preopen
        assert inputs.sources["fut_close"].startswith("stored snapshot")
        assert all(len(ce) > 20 and len(pe) > 20 for ce, pe in inputs.books.values())   # the whole chain

        result = predict_batch(store.conn, store, inputs, _at(OPEN, 9, 10), "auto", n_mc=200)
        assert [r["expiry"] for r in result["runs"]] == [e.isoformat() for e in LATER] and not result["late"]
        assert sum(r["contracts"] for r in result["runs"]) == inputs.describe()["contracts"]

        first = _feed(24085.0, LATER, seed=8).fetch_frame(_at(OPEN, 9, 15, 30))
        scored = score_batch(store.conn, result["batch_id"], prints_from_frame(first), "test", n_mc=200)
        assert scored["summary"]["scored"] > 50
        listed = batches(store.conn)
        assert listed[0]["batch_id"] == result["batch_id"] and listed[0]["scored_at"] and len(listed[0]["runs"]) == 4
    finally:
        store.close()


def test_typed_values_win_and_a_missing_preopen_is_explained(tmp_path):
    store = _store_with_close(tmp_path)
    try:
        inputs = gather_inputs(store, None, _at(OPEN, 8, 0), fut_preopen=24111.0, fut_close=24001.0, vix_now=14.0)
        assert (inputs.fut_preopen, inputs.fut_close, inputs.vix_now) == (24111.0, 24001.0, 14.0)
        assert sorted(inputs.books) == STORED
        try:
            gather_inputs(store, None, _at(OPEN, 8, 0))
        except ValueError as err:
            assert "pre-open" in str(err)
        else:
            raise AssertionError("expected a missing pre-open price")
    finally:
        store.close()


def test_the_desk_predicts_at_910_and_scores_after_the_open(tmp_path):
    state = DeskState(db_path=str(tmp_path / "desk.db"))
    try:
        state.sim.store.save_frame(_feed(24000.0, STORED).fetch_frame(_at(date(2026, 12, 8), 15, 35)), kind="eod")
        clock = {"now": _at(OPEN, 9, 5)}
        live = {"frame": _feed(24060.0, LATER)}
        state.live_feed = SimpleNamespace(expiries=2, fetch_frame=lambda now: live["frame"].fetch_frame(now))
        auto = OpeningAuto(DEFAULT, clock=lambda: clock["now"])
        conn, store = state.sim.store.conn, state.sim.store
        assert auto.due(conn, store, clock["now"]) is None           # too early
        clock["now"] = _at(OPEN, 9, 10, 5)
        assert auto.due(conn, store, clock["now"]) == "predict"
        auto._run(state, "predict", clock["now"])
        assert auto.status["state"] == "predicted", auto.status
        assert auto.due(conn, store, clock["now"]) is None           # once a day
        clock["now"] = _at(OPEN, 9, 15, 25)
        assert auto.due(conn, store, clock["now"]) == "score"
        live["frame"] = _feed(24070.0, LATER, seed=9)
        auto._run(state, "score", clock["now"])
        assert auto.status["state"] == "scored", auto.status
        assert auto.due(conn, store, clock["now"]) is None
        assert any(e["kind"] == "opening" for e in state.away_log)

        shown = state.opening_action({"action": "batch", "batch_id": auto.status["batch_id"]})
        assert len(shown["runs"]) == 4 and shown["runs"][0]["summary"]["scored"] > 0
        assert state.opening_runs()["batches"][0]["source"] == "auto"
    finally:
        state.close()


def test_no_run_on_a_holiday_or_weekend(tmp_path):
    store = _store_with_close(tmp_path)
    try:
        auto = OpeningAuto(DEFAULT)
        assert auto.due(store.conn, store, _at(date(2026, 12, 12), 9, 11)) is None   # Saturday
    finally:
        store.close()


def test_the_broker_rate_limit_is_waited_out():
    from optionselling.feeds import IndstocksFeed

    calls, waits = [], []

    def http_get(url, headers=None, params=None, timeout=None):
        calls.append(url)
        code = 429 if len(calls) < 3 else 200
        return SimpleNamespace(status_code=code, headers={"Retry-After": "2"} if code == 429 else {}, text="", json=lambda: {})

    feed = IndstocksFeed.__new__(IndstocksFeed)
    feed._http_get, feed._sleep = http_get, waits.append
    feed._require_token = lambda now=None: "token"
    assert feed._get("/x").status_code == 200
    assert len(calls) == 3 and waits == [2.0, 2.5]


def test_demo_history_never_meets_a_real_preopen(tmp_path):
    store = _store_with_close(tmp_path)          # the stored close is synthetic demo data
    try:
        live = _feed(24080.0, LATER).fetch_frame(_at(OPEN, 9, 10))
        live.source = "indstocks"
        inputs = gather_inputs(store, None, _at(OPEN, 9, 10), live=live, fut_close=24050.0)
        assert all(v.startswith("live chain") for k, v in inputs.sources.items() if k.startswith("closes"))
        assert any("demo (synthetic)" in w for w in inputs.warnings)
    finally:
        store.close()


def test_the_evening_before_the_live_price_is_the_close(tmp_path):
    store = TelemetryStore(str(tmp_path / "desk.db"), DEFAULT)
    try:
        evening = _at(date(2026, 12, 8), 21, 0)
        live = _feed(24080.0, LATER).fetch_frame(evening)
        live.source = "indstocks"
        try:
            gather_inputs(store, None, evening, live=live)
        except ValueError as err:
            assert "9:08" in str(err)
        else:
            raise AssertionError("the pre-open price does not exist the evening before")
        inputs = gather_inputs(store, None, evening, live=live, fut_preopen=24100.0)
        assert inputs.open_date == OPEN and inputs.fut_close == live.futures
        assert "the last close" in inputs.sources["fut_close"]
    finally:
        store.close()


def test_errors_are_saved_every_day_with_their_features(tmp_path):
    import csv

    from optionselling.opening import daily_scores, error_rows, write_errors_csv

    store = _store_with_close(tmp_path)
    try:
        live = _feed(24080.0, LATER).fetch_frame(_at(OPEN, 9, 10))
        inputs = gather_inputs(store, None, _at(OPEN, 9, 10), live=live)
        result = predict_batch(store.conn, store, inputs, _at(OPEN, 9, 10), "auto", n_mc=100)
        first = _feed(24085.0, LATER, seed=8).fetch_frame(_at(OPEN, 9, 15, 30))
        score_batch(store.conn, result["batch_id"], prints_from_frame(first), "test", n_mc=100)

        scores = daily_scores(store.conn)
        assert len(scores) == 4 and {s["expiry"] for s in scores} == {e.isoformat() for e in LATER}
        s = scores[0]
        assert s["open_date"] == OPEN.isoformat() and s["contracts"] > 0 and s["mae_model"] >= 0
        assert s["in_band"] <= s["contracts"] and abs(s["gap"] - (inputs.fut_preopen - inputs.fut_close)) < 1e-9

        names, rows = error_rows(store.conn)
        assert len(rows) == sum(x["contracts"] for x in scores)
        row = dict(zip(names, rows[0]))
        for column in ("error", "abs_error", "prev_close_error", "in_band", "delta", "iv_ref", "var_minutes",
                       "days_to_expiry", "moneyness", "gap", "vix_ref"):
            assert row[column] is not None, column
        assert abs(row["error"] - (row["point"] - row["actual"])) < 1e-9

        out = tmp_path / "errors.csv"
        assert write_errors_csv(store.conn, out) == len(rows)
        with open(out, encoding="utf-8") as fh:
            assert len(list(csv.DictReader(fh))) == len(rows)

        # Scoring again replaces the day's summary instead of adding a second one.
        score_batch(store.conn, result["batch_id"], prints_from_frame(first), "again", n_mc=100)
        assert len(daily_scores(store.conn)) == 4
    finally:
        store.close()


def test_scoring_waits_for_the_open_and_skips_untraded_contracts(tmp_path):
    import pytest

    from optionselling.opening import daily_scores
    from optionselling.opening_auto import clear_score, score_timing

    open_time = datetime.combine(OPEN, time(9, 15))
    for early in (_at(OPEN, 9, 11, 4), _at(OPEN, 9, 15, 17), _at(date(2026, 12, 8), 16, 0)):
        with pytest.raises(ValueError, match="too early"):
            score_timing(open_time, early)
    assert score_timing(open_time, _at(OPEN, 9, 15, 20)) == "live"
    assert score_timing(open_time, _at(OPEN, 9, 50)) == "stored"
    assert score_timing(open_time, _at(date(2026, 12, 10), 9, 20)) == "stored"   # never the next day's chain

    store = _store_with_close(tmp_path)
    try:
        live = _feed(24080.0, LATER).fetch_frame(_at(OPEN, 9, 10))
        inputs = gather_inputs(store, None, _at(OPEN, 9, 10), live=live)
        result = predict_batch(store.conn, store, inputs, _at(OPEN, 9, 10), "manual", n_mc=100)
        run = result["runs"][0]
        closes = dict(store.conn.execute("SELECT contract, prev_close FROM opening_predictions WHERE run_id = ?",
                                         (run["run_id"],)))
        expiry = date.fromisoformat(run["expiry"])

        # Before the open the broker shows yesterday's closes: nothing may count as a first print.
        stale = {expiry: dict(closes)}
        assert score_batch(store.conn, result["batch_id"], stale, "pre-open", n_mc=100)["summary"].get("scored", 0) == 0
        assert not daily_scores(store.conn)

        # Half the contracts traded: only those are scored, the rest stay at the close and are skipped.
        tags = sorted(closes)
        mixed = {t: (closes[t] * 1.1 if i % 2 else closes[t]) for i, t in enumerate(tags)}
        score_batch(store.conn, result["batch_id"], {expiry: mixed}, "live", n_mc=100)
        (s,) = daily_scores(store.conn)
        assert s["contracts"] == len(tags) // 2 and s["mae_prev_close"] > 0

        # A bad score can be removed: first prints, daily errors and the batch's scored time.
        assert clear_score(store.conn, result["batch_id"]) == 1
        assert not daily_scores(store.conn)
        assert store.conn.execute("SELECT COUNT(*) FROM opening_predictions WHERE actual IS NOT NULL").fetchone()[0] == 0
        assert batches(store.conn)[0]["scored_at"] is None
    finally:
        store.close()


class _CandleBroker:
    """A broker with the INDstocks history endpoints: each contract's 09:15 one-minute candle opens at
    `first[tag]`; contracts missing from `first` have no 09:15 trade. The live chain is `frame`."""

    def __init__(self, first: dict, frame=None):
        self.first, self.frame, self.calls = first, frame, []
        self.ids = {}
        for expiry, tags in first.items():
            for tag in tags:
                self.ids[(expiry, tag)] = f"{len(self.ids) + 1000}"

    def fetch_frame(self, now):
        return self.frame

    def _get(self, path, params=None, timeout=None):
        from optionselling.opening import parse_tag

        self.calls.append(path)
        if path == "/market/instruments/search":
            expiry = date.fromisoformat(params["expiry"])
            rows = []
            for (e, tag), sid in self.ids.items():
                if e == expiry:
                    strike, kind = parse_tag(tag)
                    rows.append({"option_type": "CE" if tag.endswith("CE") else "PE", "strike_price": strike,
                                 "security_id": sid})
            data = {"instruments": rows, "count": len(rows)}
        elif path == "/market/historical/1minute":
            start = int(params["start_time"]) // 1000
            data = {}
            for code in params["scrip-codes"].split(","):
                (e, tag), = [k for k, v in self.ids.items() if f"NFO_{v}" == code]
                px = self.first[e][tag]
                data[code] = {"candles": [] if px is None else
                              [{"ts": start, "o": px, "h": px, "l": px, "c": px, "v": 100},
                               {"ts": start + 60, "o": px * 2, "h": px * 2, "l": px * 2, "c": px * 2, "v": 100}]}
        else:
            raise AssertionError(path)
        return SimpleNamespace(json=lambda: {"data": data})


def test_first_trades_come_from_the_0915_candles_and_late_chains_are_rescored(tmp_path):
    """The chain read at 09:21 shows six minutes of trading, not the open: the 09:15 candle's open is the
    first trade. A batch scored from a late chain (or never scored) is scored again from the candles."""
    from optionselling.opening import daily_scores
    from optionselling.opening_auto import CANDLE_SOURCE, pending_scores

    state = DeskState(db_path=str(tmp_path / "desk.db"))
    try:
        store = state.sim.store
        store.save_frame(_feed(24000.0, STORED).fetch_frame(_at(date(2026, 12, 8), 15, 35)), kind="eod")
        live = _feed(24060.0, LATER).fetch_frame(_at(OPEN, 9, 10))
        inputs = gather_inputs(store, None, _at(OPEN, 9, 10), live=live)
        result = predict_batch(store.conn, store, inputs, _at(OPEN, 9, 10), "auto", n_mc=100)
        bid = result["batch_id"]
        preds = {}
        for run in result["runs"]:
            rows = store.conn.execute("SELECT contract, point FROM opening_predictions WHERE run_id = ?",
                                      (run["run_id"],)).fetchall()
            preds[date.fromisoformat(run["expiry"])] = dict(rows)
        # The first trades: 2% above every prediction; one contract per expiry did not trade at 09:15.
        first = {e: {t: round(px * 1.02, 2) for t, px in rows.items()} for e, rows in preds.items()}
        for rows in first.values():
            rows[sorted(rows)[0]] = None

        # Scored at 09:21 from the live chain (the old way): a late chain.
        late = _feed(24140.0, LATER, seed=3).fetch_frame(_at(OPEN, 9, 21, 51))
        score_batch(store.conn, bid, prints_from_frame(late), "live chain at 09:21:51", n_mc=100)
        auto = OpeningAuto(DEFAULT)
        now = _at(OPEN, 15, 40)
        assert [b["batch_id"] for b in pending_scores(store.conn, now)] == [bid]
        assert auto.due(store.conn, store, now) is None                     # no candle broker: nothing to do
        assert auto.due(store.conn, store, now, candles=True) == "catch_up"

        state.live_feed = _CandleBroker(first)
        auto._run(state, "catch_up", now)
        assert auto.status["state"] == "scored", auto.status
        assert auto.due(store.conn, store, now, candles=True) is None
        scores = daily_scores(store.conn)
        assert {s["source"] for s in scores} == {CANDLE_SOURCE}
        for s in scores:
            want = sum(px for px in first[date.fromisoformat(s["expiry"])].values() if px)
            assert s["contracts"] == len([px for px in first[date.fromisoformat(s["expiry"])].values() if px])
            assert abs(s["pct_model"] - (s["mae_model"] * s["contracts"]) / want) < 1e-9
            assert 0.019 < s["pct_median"] < 0.0205                         # every contract off by 2%
            assert s["bias_model"] < 0
        # The candle's open, not the later minute, and the saved prediction, not a re-run.
        tag, px = next((t, v) for t, v in first[LATER[0]].items() if v)
        got = store.conn.execute("SELECT p.actual, p.point FROM opening_predictions p JOIN opening_runs r USING (run_id) "
                                 "WHERE r.batch_id = ? AND r.expiry = ? AND p.contract = ?",
                                 (bid, LATER[0].isoformat(), tag)).fetchone()
        assert tuple(got) == (px, preds[LATER[0]][tag])
        shown = state.opening_action({"action": "batch", "batch_id": bid})
        assert 0.019 < shown["runs"][0]["summary"]["pct"]["median"] < 0.0205
    finally:
        state.close()


def test_the_page_lists_one_batch_per_open_preferring_the_automatic_one(tmp_path):
    from optionselling.opening import daily_scores

    store = _store_with_close(tmp_path)
    try:
        live = _feed(24080.0, LATER).fetch_frame(_at(OPEN, 9, 10))
        inputs = gather_inputs(store, None, _at(OPEN, 9, 10), live=live)
        auto = predict_batch(store.conn, store, inputs, _at(OPEN, 9, 10), "auto", n_mc=100)
        manual = predict_batch(store.conn, store, inputs, _at(OPEN, 9, 12), "manual", n_mc=100)
        first = prints_from_frame(_feed(24085.0, LATER, seed=8).fetch_frame(_at(OPEN, 9, 15, 30)))
        score_batch(store.conn, manual["batch_id"], first, "test", n_mc=100)
        assert {s["batch_id"] for s in daily_scores(store.conn)} == {manual["batch_id"]}
        score_batch(store.conn, auto["batch_id"], first, "test", n_mc=100)
        assert {s["batch_id"] for s in daily_scores(store.conn)} == {auto["batch_id"]}
    finally:
        store.close()
