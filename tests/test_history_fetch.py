"""Real past days in History: NSE closing files, INDstocks 5-minute candles, labels and the 7-day keep."""

import io
import json
import zipfile
from datetime import date, datetime, timedelta

import pytest

from optionselling import history_days as hist
from optionselling.clock import localize, session_bounds
from optionselling.config import DEFAULT
from optionselling.model import Kind
from optionselling.telemetry import TelemetryStore
from optionselling.webui import DeskState, handle_request

EXPIRY = date(2026, 12, 15)
STRIKES = [25700 + 50 * i for i in range(9)]   # 25700 .. 26100


def _zip(text: str) -> bytes:
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        z.writestr("file.csv", text)
    return buf.getvalue()


def udiff_file(day: date, oi_base: int = 1000, spot: float = 25900.0) -> bytes:
    cols = ["TradDt", "TckrSymb", "FinInstrmTp", "XpryDt", "StrkPric", "OptnTp", "OpnPric", "HghPric", "LwPric",
            "ClsPric", "SttlmPric", "OpnIntrst", "TtlTradgVol", "UndrlygPric"]
    lines = [",".join(cols)]
    for k in STRIKES:
        for side in ("CE", "PE"):
            close = max(spot - k, 0) + 50 if side == "CE" else max(k - spot, 0) + 50
            lines.append(",".join(map(str, [day.isoformat(), "NIFTY", "IDO", EXPIRY.isoformat(), f"{k}.00", side,
                                             close + 5, close + 20, close - 20, close, close, oi_base + k // 10,
                                             5000, spot])))
    lines.append(",".join(map(str, [day.isoformat(), "BANKNIFTY", "IDO", EXPIRY.isoformat(), "50000.00", "CE",
                                     1, 1, 1, 1, 1, 1, 1, 1])))
    return _zip("\n".join(lines))


def old_file() -> bytes:
    text = ("INSTRUMENT,SYMBOL,EXPIRY_DT,STRIKE_PR,OPTION_TYP,OPEN,HIGH,LOW,CLOSE,SETTLE_PR,CONTRACTS,VAL_INLAKH,"
            "OPEN_INT,CHG_IN_OI,TIMESTAMP,\n"
            "OPTIDX,NIFTY,28-Dec-2017,10300,CE,165.35,173.15,136.85,151.05,151.05,114298,1,3141975,0,15-DEC-2017,\n"
            "OPTIDX,NIFTY,28-Dec-2017,10300,PE,86.8,100.85,76.95,94.05,94.05,217946,1,3962925,0,15-DEC-2017,\n"
            "OPTIDX,NIFTY,28-Dec-2017,9000,PE,0,0,0,0,0.65,0,0,100,0,15-DEC-2017,\n"
            "FUTIDX,NIFTY,28-Dec-2017,0,XX,1,1,1,1,1,1,1,1,0,15-DEC-2017,\n")
    return _zip(text)


INDEX_FILE = (b"Index Name,Index Date,Open Index Value,High Index Value,Low Index Value,Closing Index Value,"
              b"Points Change,Change(%),Volume\n"
              b"Nifty 50,10-12-2026,25891.15,26008,25704,25719.45,-243.9,-.94,1\n"
              b"India VIX,10-12-2026,14.45,14.6,13.9,14.52,0.07,.48,-\n")


def fake_nse(files: dict[date, bytes], index: bytes | None = INDEX_FILE):
    """http_get for NSE: the UDiFF file for each day in `files`, the index file for any day."""
    calls = []

    def get(url: str):
        calls.append(url)
        if "ind_close_all" in url:
            return index
        for day, raw in files.items():
            if day.strftime("%Y%m%d") in url:
                return raw
        return None
    get.calls = calls
    return get


class FakeResp:
    status_code = 200

    def __init__(self, data):
        self._data = data

    def json(self):
        return self._data


class FakeIndstocks:
    """Answers the INDstocks history endpoints with steady 5-minute candles for every code asked."""

    name = "indstocks"

    def __init__(self, day: date, missing: set[str] | None = None):
        self.day = day
        self.missing = missing or set()
        self.paths = []

    def is_token_expired(self):
        return False

    def _candles(self, code: str, base: float) -> dict:
        start = session_bounds(self.day, DEFAULT)[0]
        return {"candles": [{"ts": int((start + timedelta(minutes=5 * i)).timestamp()), "o": base + i,
                             "h": base + i + 2, "l": base + i - 2, "c": base + i + 0.5, "v": 100}
                            for i in range(75)]}

    def _get(self, path, params=None, timeout=0):
        self.paths.append(path)
        params = params or {}
        if path == "/market/instruments/expired/contracts":
            return FakeResp({"data": [{"trading_symbol": f"NIFTY26DEC15{k}{s}", "strike_price": k, "option_type": s}
                                      for k in STRIKES for s in ("CE", "PE")]})
        if path == "/market/instruments/search":
            rows = [{"security_id": str(1000 + i), "strike_price": k, "option_type": s}
                    for i, (k, s) in enumerate((k, s) for k in STRIKES for s in ("CE", "PE"))]
            return FakeResp({"data": {"count": len(rows), "instruments": rows}})
        if path.startswith("/market/historical/expired/"):
            syms = params["trading-symbols"].split(",")
            assert len(syms) <= hist.EXPIRED_BATCH
            return FakeResp({"data": {s: self._candles(s, 40.0) for s in syms if s not in self.missing}})
        if path.startswith("/market/historical/"):
            codes = params["scrip-codes"].split(",")
            assert len(codes) <= hist.LIVE_BATCH
            base = {"NIDX_40000001": 25900.0, "NIDX_40000107": 14.0}
            return FakeResp({"data": {c: self._candles(c, base.get(c, 40.0)) for c in codes if c not in self.missing}})
        if path.endswith("expiries"):
            return FakeResp({"data": [EXPIRY.isoformat()]})
        raise AssertionError(path)


# ---- NSE files ---------------------------------------------------------------------------------

def test_parse_both_nse_formats():
    new = hist.parse_bhavcopy(udiff_file(date(2026, 12, 10)))
    assert len(new) == len(STRIKES) * 2 and all(r.expiry == EXPIRY for r in new)
    call = next(r for r in new if r.strike == 25800 and r.kind is Kind.UPPER)
    assert call.close == 150 and call.oi == 1000 + 2580 and call.underlying == 25900

    old = hist.parse_bhavcopy(old_file())
    assert {(r.strike, r.kind.value) for r in old} == {(10300, "U"), (10300, "L"), (9000, "L")}
    untraded = next(r for r in old if r.strike == 9000)
    assert untraded.close == 0.65            # no trades: NSE's settlement price stands in for the close
    assert next(r for r in old if r.kind is Kind.UPPER).oi == 3141975


def test_old_days_use_the_old_file_url():
    seen = []
    hist.nse_bhavcopy(date(2017, 12, 15), lambda url: seen.append(url))
    assert seen == ["https://nsearchives.nseindia.com/content/historical/DERIVATIVES/2017/DEC/fo15DEC2017bhav.csv.zip"]
    seen.clear()
    hist.nse_bhavcopy(date(2026, 12, 9), lambda url: seen.append(url))
    assert seen[0].endswith("BhavCopy_NSE_FO_0_0_0_20261209_F_0000.csv.zip")


# ---- building a day ------------------------------------------------------------------------------

def test_without_indstocks_a_day_is_the_closing_chain_only():
    day = date(2026, 12, 9)
    got = hist.fetch_day(day, http_get=fake_nse({day: udiff_file(day)}), today=date(2026, 12, 10))
    assert [k for _, k in got.frames] == ["eod"]
    frame = got.frames[0][0]
    assert frame.spot == 25719.45 and frame.vix == 14.52 and len(frame.rows) == len(STRIKES) * 2
    assert got.available["eod_chain"] and not got.available["nifty_intraday"]
    assert got.available["options_intraday"] == 0
    assert any("INDstocks is not connected" in n for n in got.notes)
    assert "NSE closing chain ✓" in hist.describe(got.available)


def test_expired_day_full_replay_with_previous_day_oi():
    day, prev = date(2026, 12, 9), date(2026, 12, 8)
    feed = FakeIndstocks(day)
    nse = fake_nse({day: udiff_file(day, oi_base=5000), prev: udiff_file(prev, oi_base=1000)})
    got = hist.fetch_day(day, feed=feed, http_get=nse, today=date(2026, 12, 20), strikes_each_side=3)
    kinds = [k for _, k in got.frames]
    assert kinds.count("intraday") == 76 and kinds[-1] == "eod"       # 09:15 open + 75 candle closes + NSE close
    first, last_intra = got.frames[0][0], got.frames[-2][0]
    assert first.ts == localize(datetime(2026, 12, 9, 9, 15), DEFAULT) and first.spot == 25900.0
    assert last_intra.ts == localize(datetime(2026, 12, 9, 15, 30), DEFAULT)
    assert len(first.rows) == 7 * 2                                    # 3 strikes each side of the open
    row = first.index()[(EXPIRY, 25900.0, Kind.UPPER)]
    assert row.oi == 1000 + 2590                                       # the morning knows yesterday's OI, not today's
    assert last_intra.index()[(EXPIRY, 25900.0, Kind.UPPER)].volume == 75 * 100
    assert got.frames[-1][0].index()[(EXPIRY, 25900.0, Kind.UPPER)].oi == 5000 + 2590
    assert got.available["options_intraday"] == 14 and got.available["start_oi_from"] == prev.isoformat()
    assert "/market/instruments/expired/contracts" in feed.paths
    assert any(p.startswith("/market/historical/expired/") for p in feed.paths)


def test_live_expiry_uses_the_live_endpoint_in_batches_of_five():
    day = date(2026, 12, 10)
    feed = FakeIndstocks(day)
    got = hist.fetch_day(day, feed=feed, http_get=fake_nse({}), today=day, strikes_each_side=2)
    assert any("not out yet" in n for n in got.notes)
    assert got.frames and got.frames[-1][1] == "eod"                  # no NSE file yet: the last candle is the close
    assert "/market/instruments/search" in feed.paths
    assert not any("expired" in p for p in feed.paths)


def test_missing_option_candles_are_reported_not_invented():
    day = date(2026, 12, 9)
    feed = FakeIndstocks(day, missing={f"NIFTY26DEC15{k}{s}" for k in STRIKES for s in ("CE", "PE")})
    got = hist.fetch_day(day, feed=feed, http_get=fake_nse({day: udiff_file(day)}), today=date(2026, 12, 20))
    assert [k for _, k in got.frames] == ["eod"]
    assert got.available["nifty_intraday"] and got.available["options_intraday"] == 0
    assert any("no 5-minute option prices" in n for n in got.notes)


def test_weekend_and_future_days_are_refused():
    with pytest.raises(ValueError, match="Saturday"):
        hist.fetch_day(date(2026, 12, 5), http_get=fake_nse({}), today=date(2026, 12, 10))
    with pytest.raises(ValueError, match="not happened"):
        hist.fetch_day(date(2026, 12, 11), http_get=fake_nse({}), today=date(2026, 12, 10))


# ---- labels, keep and which days stay -----------------------------------------------------------------

def _store_with_day(store, day: date, source: str):
    frame = hist.fetch_day(day, http_get=fake_nse({day: udiff_file(day)}), today=day + timedelta(days=1)).frames[0][0]
    frame.source = {"demo": "synthetic", "fetched": hist.SOURCE_EOD}.get(source, "indstocks")
    store.save_frame(frame, kind="eod")


def test_last_five_trading_days_stay_and_fetched_days_go_the_next_day(tmp_path):
    store = TelemetryStore(str(tmp_path / "h.db"), DEFAULT)
    t0 = localize(datetime(2026, 12, 1, 19, 0), DEFAULT)                   # Tuesday evening
    old, on_demand = date(2026, 11, 20), date(2026, 10, 15)
    for d in (old, date(2026, 11, 27), date(2026, 11, 30), date(2026, 12, 1), on_demand):
        _store_with_day(store, d, "recorded")
    hist.register_day(store, old, "recorded", t0 - timedelta(days=11))     # recorded back then
    hist.register_day(store, on_demand, "fetched", t0)                     # fetched from the calendar tonight
    assert hist.recent_days(t0.date()) == [date(2026, 11, d) for d in (25, 26, 27, 30)] + [date(2026, 12, 1)]
    listed = {d["day"]: d for d in hist.day_list(store, t0)}
    assert listed["2026-12-01"]["recent"] and listed["2026-12-01"]["expires"] == "2026-12-08"
    assert listed["2026-11-27"]["expires"] == "2026-12-04"                 # drops off after 5 more trading days
    assert not listed["2026-10-15"]["recent"] and listed["2026-10-15"]["expires"] == "2026-12-02"

    assert hist.rotate(store, t0, DEFAULT) == ["2026-11-20"]               # out of the last 5, arrived earlier
    assert "2026-10-15" in [d.isoformat() for d in store.capture_days()]   # fetched today: stays until tomorrow
    hist.set_keep(store, date(2026, 11, 30), True)

    assert hist.rotate(store, localize(datetime(2026, 12, 2, 8, 0), DEFAULT), DEFAULT) == ["2026-10-15"]
    removed = hist.rotate(store, localize(datetime(2026, 12, 8, 8, 0), DEFAULT), DEFAULT)
    assert removed == ["2026-12-01", "2026-11-27"]
    assert store.capture_days() == [date(2026, 11, 30)]                    # the kept day stays
    assert store.conn.execute("SELECT COUNT(*) FROM chain_rows").fetchone()[0] == len(STRIKES) * 2
    store.close()


def test_legacy_days_are_labelled_from_their_snapshots(tmp_path):
    store = TelemetryStore(str(tmp_path / "h.db"), DEFAULT)
    _store_with_day(store, date(2026, 12, 7), "demo")
    _store_with_day(store, date(2026, 12, 8), "fetched")
    labels = {d["day"]: d["label"] for d in hist.day_list(store, localize(datetime(2026, 12, 10, 9), DEFAULT))}
    assert labels == {"2026-12-07": "Demo", "2026-12-08": "Fetched"}
    store.close()


# ---- the desk --------------------------------------------------------------------------------------

def test_desk_fetch_keep_delete_and_offline_refusal(tmp_path):
    state = DeskState(db_path=str(tmp_path / "desk.db"))
    day = date(2026, 12, 9)
    nse = fake_nse({day: udiff_file(day)})
    out = state.history_fetch(day, http_get=nse)
    assert out["saved"] == 1 and "NSE closing chain ✓" in out["describe"]

    status, view = handle_request(state, "GET", "/data/captures?day=2026-12-09")
    info = {d["day"]: d for d in view["day_info"]}
    assert status == 200 and info["2026-12-09"]["label"] == "Fetched" and view["can_fetch"] is True

    body = json.dumps({"action": "keep", "day": "2026-12-09"}).encode()
    status, view = handle_request(state, "POST", "/data/history", body)
    assert status == 200 and next(d for d in view["day_info"] if d["day"] == "2026-12-09")["keep"] is True

    status, view = handle_request(state, "POST", "/data/history",
                                  json.dumps({"action": "fetch", "day": "2026-12-08"}).encode(), offline=True)
    assert status == 400 and "desk server" in view["error"]
    status, view = handle_request(state, "GET", "/data/captures", offline=True)
    assert view["can_fetch"] is False

    status, view = handle_request(state, "POST", "/data/history",
                                  json.dumps({"action": "delete", "day": "2026-12-09"}).encode())
    assert status == 200 and "2026-12-09" not in [d["day"] for d in view["day_info"]]


def test_evening_housekeeping_fetches_the_day_once(tmp_path):
    state = DeskState(db_path=str(tmp_path / "desk.db"))
    day = date(2026, 12, 9)
    nse = fake_nse({day: udiff_file(day)})
    early = state.history_housekeeping(localize(datetime(2026, 12, 9, 17, 0), DEFAULT), http_get=nse)
    assert "fetched" not in early
    done = state.history_housekeeping(localize(datetime(2026, 12, 9, 18, 50), DEFAULT), http_get=nse)
    assert done["fetched"]["saved"] == 1
    again = state.history_housekeeping(localize(datetime(2026, 12, 9, 19, 30), DEFAULT), http_get=nse)
    assert "fetched" not in again


def test_live_recording_every_five_minutes_and_labelled(tmp_path):
    state = DeskState(db_path=str(tmp_path / "desk.db"))
    store = state._store()
    day = date(2026, 12, 9)
    frame = hist.fetch_day(day, http_get=fake_nse({day: udiff_file(day)}), today=date(2026, 12, 10)).frames[0][0]
    saved = []
    for minute in (0, 3, 5, 9, 10):
        frame.ts = localize(datetime(2026, 12, 9, 10, minute), DEFAULT)
        saved.append(state._record_live(frame, store))
    assert saved == [True, False, True, False, True]
    assert hist.day_list(store, localize(datetime(2026, 12, 9, 12), DEFAULT))[0]["label"] == "Recorded"
    store.close()


def test_backfill_replaces_demo_days_and_fills_missing_ones_newest_first(tmp_path):
    state = DeskState(db_path=str(tmp_path / "desk.db"))
    store = state._store()
    t0 = localize(datetime(2026, 12, 11, 9, 0), DEFAULT)
    for d in (date(2026, 12, 9), date(2026, 12, 10)):                  # what --fill-days used to leave behind
        _store_with_day(store, d, "demo")
        hist.register_day(store, d, "demo", t0, replace=True)
    store.close()
    days = [date(2026, 12, d) for d in (4, 7, 8, 9, 10)]
    nse = fake_nse({d: udiff_file(d) for d in days if d != date(2026, 12, 7)})   # 7 Dec: no NSE file
    now = localize(datetime(2026, 12, 11, 10, 0), DEFAULT)
    done = [state.history_housekeeping(now + timedelta(minutes=i), http_get=nse).get("backfill") for i in range(6)]
    assert [(b["day"], b["saved"]) for b in done if b] == [
        ("2026-12-10", 1), ("2026-12-09", 1), ("2026-12-08", 1), ("2026-12-07", 0)]
    assert done[4] is None and done[5] is None          # 7 Dec is not asked for again today; 4 Dec is past the window
    store = state._store()
    labels = {d["day"]: d["label"] for d in hist.day_list(store, now, DEFAULT)}
    store.close()
    assert labels == {"2026-12-10": "Fetched", "2026-12-09": "Fetched", "2026-12-08": "Fetched"}
    next_day = localize(datetime(2026, 12, 12, 10, 0), DEFAULT)    # a new day: 7 Dec is tried once more
    assert "2026-12-07" in _backfill_all(state, next_day, nse)


def _backfill_all(state, now, nse) -> dict:
    """Run the background housekeeping until the backfill has nothing left; the days it touched, with what it saved."""
    seen = {}
    for i in range(20):
        out = state.history_housekeeping(now + timedelta(minutes=i), http_get=nse).get("backfill")
        if out is None:
            return seen
        seen[out["day"]] = out["saved"]
    raise AssertionError("the backfill did not finish")


def test_backfill_gets_5_minute_prices_once_indstocks_connects(tmp_path):
    state = DeskState(db_path=str(tmp_path / "desk.db"))
    day = date(2026, 12, 9)
    nse = fake_nse({day: udiff_file(day)})
    now = localize(datetime(2026, 12, 10, 10, 0), DEFAULT)
    assert _backfill_all(state, now, nse)["2026-12-09"] == 1                  # closing chain only
    assert _backfill_all(state, now, nse) == {}                                # each day is tried once a day
    feed = FakeIndstocks(day)
    state._history_feed = lambda: feed                                         # INDstocks connects
    again = _backfill_all(state, now + timedelta(minutes=30), nse)
    assert again["2026-12-09"] > 70                                            # the full 5-minute day
    assert _backfill_all(state, now + timedelta(hours=1), nse) == {}


def test_demo_days_start_at_the_real_nifty_of_that_day(tmp_path):
    from optionselling.clock import day_bounds, now_local, previous_trading_days

    state = DeskState(db_path=str(tmp_path / "desk.db"))
    store = state._store()
    day = previous_trading_days(now_local(DEFAULT).date() - timedelta(days=1), 1, store.holidays())[0]
    store.save_daily_bar(day, 25891.15, 26008.0, 25704.0, 25719.45, 14.52, source="test")
    store.close()
    assert state.fill_demo(1)["written_days"] == [day.isoformat()]
    store = state._store()
    first = store.captures_between(*day_bounds(day, DEFAULT))[0]
    spot = store.load_frame(first["capture_id"]).spot
    store.close()
    assert abs(spot - 25891.15) < 150


# ---- the index strip: the day's previous close, open, high, low and close ----------------------------

def test_nse_index_file_gives_the_whole_day_and_a_fetch_stores_it(tmp_path):
    day = date(2026, 12, 9)
    idx = hist.nse_index_close(day, fake_nse({}))
    assert idx["nifty"]["high"] == 26008 and idx["nifty"]["low"] == 25704
    assert abs(idx["nifty"]["prev_close"] - 25963.35) < 1e-6              # the close less NSE's points change
    state = DeskState(db_path=str(tmp_path / "desk.db"))
    state.history_fetch(day, http_get=fake_nse({day: udiff_file(day)}))
    store = state._store()
    bar = store.daily_bars(day, day)[0]
    store.close()
    assert (bar["open"], bar["high"], bar["low"], bar["close"], bar["source"]) == (
        25891.15, 26008.0, 25704.0, 25719.45, "nse")


def test_history_strip_shows_the_days_figures_and_the_snapshots_price(tmp_path):
    state = DeskState(db_path=str(tmp_path / "desk.db"))
    store = state._store()
    store.save_daily_bar(date(2026, 12, 9), 25937.9, 26041.85, 25840.2, 25963.35, 14.45)
    store.save_daily_bar(date(2026, 12, 10), 25891.15, 26008.0, 25704.0, 25719.45, 14.52)
    store.close()
    strip = state.index_strip({"mode": "stored", "ts": "2026-12-10T10:00:00+05:30", "spot": 25800.0})
    nifty = strip["items"][0]
    assert strip["history"] and len(strip["items"]) == 1
    assert (nifty["prev_close"], nifty["open"], nifty["high"], nifty["low"], nifty["close"]) == (
        25963.35, 25891.15, 26008.0, 25704.0, 25719.45)
    assert nifty["ltp"] == 25800.0 and abs(nifty["change"] - (25800.0 - 25963.35)) < 1e-6
    assert "Thu 10 Dec 2026" in strip["note"] and "NSE" in strip["note"]
    empty = state.index_strip({"mode": "stored", "ts": "2017-12-15T15:35:00+05:30", "spot": 10333.25})
    assert empty["items"][0]["open"] is None and "no open" in empty["note"]


def test_live_strip_waits_for_the_open_and_the_close(tmp_path):
    state = DeskState(db_path=str(tmp_path / "desk.db"))
    strip = {"live": True, "items": [{"key": "NIFTY", "name": "Nifty 50", "ltp": 25900.0, "prev_close": 25719.45,
                                      "open": 25800.0, "high": 25880.0, "low": 25750.0}]}
    at = lambda h, m, d=11: localize(datetime(2026, 12, d, h, m), DEFAULT)   # noqa: E731
    pre = state._live_session(strip, at(8, 50))
    assert pre["session"] == "pre" and pre["items"][0]["open"] is None and pre["items"][0]["close"] is None
    live = state._live_session(strip, at(11, 0))["items"][0]
    assert live["open"] == 25800.0 and live["close"] is None and live["high"] == 25900.0   # the price now counts
    closed = state._live_session(strip, at(15, 31))["items"][0]
    assert closed["close"] == 25900.0
    weekend = state._live_session(strip, at(11, 0, d=12))
    assert weekend["session"] == "closed" and weekend["items"][0]["close"] == 25900.0


def test_simulation_tab_gets_the_same_three_indices(tmp_path):
    state = DeskState(db_path=str(tmp_path / "desk.db"))
    status, strip = handle_request(state, "GET", "/data/indices?for=simlab")
    assert status == 200 and [i["key"] for i in strip["items"]] == ["NIFTY", "BANKNIFTY", "SENSEX"]
    assert strip["live"] is False and strip["items"][0]["ltp"] == state.simlab.sim_spot   # no broker: the sim's Nifty
    assert "simulation's" in strip["note"]

    class Feed:                                  # a broker: the same live box as the market page
        def fetch_indices(self):
            return [{"key": k, "name": n, "ltp": 100.0, "prev_close": 99.0, "change": 1.0, "change_pct": 1.0,
                     "open": 99.5, "high": 100.5, "low": 99.0}
                    for k, n in (("NIFTY", "Nifty 50"), ("BANKNIFTY", "Bank Nifty"), ("SENSEX", "Sensex"))]
    state.live_feed = Feed()
    state._index_cache = None
    status, strip = handle_request(state, "GET", "/data/indices?for=simlab")
    assert strip["live"] is True and len(strip["items"]) == 3 and "session" in strip
    assert strip["note"] == "Live index prices; the positions below are the simulation's."
    status, _ = handle_request(state, "GET", "/data/indices?for=market")
    assert status == 400
