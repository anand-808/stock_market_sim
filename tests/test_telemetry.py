import json
from datetime import date, datetime, time, timedelta

import pytest

from optionselling.backends import parquet_available, read_parquet
from optionselling.clock import market_zone, capture_grid, trading_days, session_bounds
from optionselling.feeds import FileFeed, ManualFeed, SyntheticFeed
from optionselling.model import Event, Kind, ChainFrame, ChainRow
from optionselling.telemetry import (
    Collector,
    TelemetryStore,
    import_nse_vix,
    import_nse_daily_bars,
    import_nse_chain,
    validate_frame,
)


def fill_day(store, day, cfg, skip=(), seed=3, eod=True):
    feed = SyntheticFeed(seed=seed, cfg=cfg)
    for slot in capture_grid(day, cfg):
        if any(a <= slot < b for a, b in skip):
            continue
        store.save_frame(feed.fetch_frame(slot + timedelta(seconds=20)))
    if eod:
        close = session_bounds(day, cfg)[1]
        store.save_frame(feed.fetch_frame(close + timedelta(minutes=6)), kind="eod")


def test_save_and_replay(store, cfg, now):
    feed = SyntheticFeed(seed=5, cfg=cfg)
    first = feed.fetch_frame(now)
    second = feed.fetch_frame(now + timedelta(minutes=3))
    id1 = store.save_frame(first)
    id2 = store.save_frame(second)
    hit = store.replay_chain(now + timedelta(minutes=2))
    assert hit.capture_id == id1
    assert hit.staleness_seconds == pytest.approx(120, abs=1)
    assert hit.frame.spot == pytest.approx(first.spot)
    saved = {r.key(): r for r in first.rows}
    assert len(hit.frame.rows) == len(saved)
    for r in hit.frame.rows:
        orig = saved[r.key()]
        assert (r.ltp, r.oi, r.volume, r.bid, r.ask) == (orig.ltp, orig.oi, orig.volume, orig.bid, orig.ask)
    assert store.replay_chain(now + timedelta(minutes=4)).capture_id == id2
    assert store.replay_chain(now - timedelta(minutes=1)) is None
    assert store.replay_chain(now + timedelta(minutes=30), max_staleness_minutes=10) is None


def test_validation_flags(cfg, now):
    h = now.date() + timedelta(days=2)
    rows = [ChainRow(h, 24000 + 50 * i, Kind.UPPER, ltp=10, bid=11, ask=10.5) for i in range(3)]
    rows.append(ChainRow(h, 24500, Kind.LOWER, ltp=-1))
    rows.append(ChainRow(h, 24500, Kind.LOWER, ltp=5, oi=-10))
    flags = validate_frame(ChainFrame(now, 0.0, rows), cfg)
    for flag in ("spot_missing", "crossed_quote", "negative_price", "negative_count", "duplicate_rows", "few_strikes"):
        assert flag in flags
    assert validate_frame(ChainFrame(now, 24000.0, []), cfg)[:1] == ["empty"]


def test_stale_frame_flagged(store, cfg, now):
    frame = SyntheticFeed(seed=5, move_spot=False, cfg=cfg).fetch_frame(now)
    store.save_frame(frame)
    again = ChainFrame(now + timedelta(minutes=3), frame.spot, frame.rows, frame.futures, frame.vix)
    cid = store.save_frame(again)
    assert "stale" in store.replay_chain(now + timedelta(minutes=3)).flags
    assert store.replay_chain(now + timedelta(minutes=3)).capture_id == cid


def test_gap_report(store, cfg, session_day):
    open_dt, _ = session_bounds(session_day, cfg)
    hole = (open_dt + timedelta(minutes=60), open_dt + timedelta(minutes=75))
    fill_day(store, session_day, cfg, skip=[hole])
    report = store.gap_report(session_day)
    assert report.eod_present
    assert len(report.gaps) == 1
    start, end = report.gaps[0]
    assert start < hole[0] + timedelta(minutes=1) and end > hole[1]
    assert not report.ok
    assert "gap" in report.text()


def test_missing_eod_and_empty_day(store, cfg, session_day):
    fill_day(store, session_day, cfg, eod=False)
    report = store.gap_report(session_day)
    assert not report.gaps and not report.eod_present and not report.ok
    empty = store.gap_report(session_day + timedelta(days=1))
    assert empty.captured == 0 and len(empty.gaps) == 1


def test_ten_day_clean_streak_with_holiday(tmp_path, cfg, session_day):
    store = TelemetryStore(tmp_path / "streak.db", cfg)
    holiday = session_day + timedelta(days=3)
    store.add_event(Event(day=holiday, category="holiday", title="Closed"))
    days = trading_days(session_day, session_day + timedelta(days=20), store.holidays())[:10]
    assert holiday not in days
    for i, day in enumerate(days):
        fill_day(store, day, cfg, seed=i)
    assert all(r.ok for r in store.coverage(days[0], days[-1]))
    assert store.clean_streak(days[-1], 10)
    store.close()


def test_collector_schedule(store, cfg, session_day):
    feed = SyntheticFeed(seed=9, cfg=cfg)
    collector = Collector(feed, store, cfg, pause=lambda s: None)
    zone = market_zone(cfg)
    at = lambda hh, mm, ss=0: datetime.combine(session_day, time(hh, mm, ss), zone)  # noqa: E731
    assert collector.step(at(9, 0)) == "idle"
    assert collector.step(at(9, 15, 5)) == "captured"
    assert collector.step(at(9, 16)) == "waiting"
    assert collector.step(at(9, 18, 2)) == "captured"
    assert collector.step(at(15, 32)) == "idle"
    assert collector.step(at(15, 36)) == "eod"
    assert collector.step(at(15, 40)) == "idle"
    assert Collector(feed, store, cfg).step(at(16, 0)) == "idle"  # restart does not repeat the end-of-day capture
    saturday = session_day + timedelta(days=(5 - session_day.weekday()) % 7)
    assert collector.step(datetime.combine(saturday, time(10, 0), zone)) == "idle"


def test_collector_retries_and_logs(store, cfg, session_day):
    class Flaky:
        def __init__(self):
            self.attempts = 0

        def fetch_frame(self, now):
            self.attempts += 1
            raise ConnectionError("feed down")

    flaky = Flaky()
    collector = Collector(flaky, store, cfg, pause=lambda s: None)
    when = datetime.combine(session_day, time(11, 0), market_zone(cfg))
    assert collector.step(when) == "failed"
    assert flaky.attempts == cfg.capture_retries
    assert len(store.collector_messages("error")) == cfg.capture_retries


def test_sim_trade_journal(store, now):
    comps = [{"kind": "U", "strike": 24000, "side": "inverse"}, {"kind": "L", "strike": 24000, "side": "inverse"}]
    store.open_sim_trade("r1", "short_straddle", comps, 14000.0, -7000.0, 7000.0, {"spot": 24010}, ts=now)
    store.change_sim_trade("r1", "sl", -7000.0, -5000.0, "tighten", {"spot": 24060}, ts=now + timedelta(minutes=30))
    store.change_sim_trade("r1", "target", 7000.0, 8000.0, "trail", {"spot": 24000}, ts=now + timedelta(minutes=40))
    store.close_sim_trade("r1", "target", 6000.0, 8000.0, {"spot": 23990}, ts=now + timedelta(hours=1))
    journal = store.sim_trade_journal("r1")
    assert journal["status"] == "exited" and journal["exit_reason"] == "target"
    assert journal["sl"] == -5000.0 and journal["target"] == 8000.0
    assert [c["field"] for c in journal["changes"]] == ["sl", "target"]
    assert journal["changes"][0]["market_state"] == {"spot": 24060}
    assert journal["legs"] == comps
    with pytest.raises(KeyError):
        store.close_sim_trade("r1", "again", 0, 0, {})


def test_events_between(store, session_day):
    store.add_event(Event(day=session_day, category="rbi", title="Policy", importance=3, at="10:00"))
    store.add_event(Event(day=session_day, category="rbi", title="Policy", importance=3, at="10:00"))
    store.add_event(Event(day=session_day + timedelta(days=1), category="budget", title="Budget day"))
    events = store.events_between(session_day, session_day + timedelta(days=5))
    assert [e.title for e in events] == ["Policy", "Budget day"]
    assert store.events_between(session_day, session_day, ("budget",)) == []


def test_nse_imports(store, tmp_path, session_day):
    bars = tmp_path / "bars.csv"
    bars.write_text("Date,Open,High,Low,Close,VIX\n"
                    f"{session_day:%d-%b-%Y},23900,24100,23850,24050,13.1\n")
    count = import_nse_daily_bars(
        store, bars, {"day": "Date", "open": "Open", "high": "High", "low": "Low", "close": "Close", "vix_close": "VIX"}
    )
    assert count == 1 and store.daily_bars()[0]["close"] == 24050

    eod = tmp_path / "eod.csv"
    h = session_day + timedelta(days=2)
    lines = ["Day,Expiry,Strike,Kind,Last,Volume,OI"]
    for i in range(12):
        lines.append(f"{session_day},{h},{23700 + 50 * i},X,{10 + i},{1000 * i},{5000 + i}")
        lines.append(f"{session_day},{h},{23700 + 50 * i},Y,{20 + i},{900 * i},{4000 + i}")
        lines.append(f"{session_day},{h},{23700 + 50 * i},Z,1,1,1")
    eod.write_text("\n".join(lines) + "\n")
    frames = import_nse_chain(
        store, eod,
        {"day": "Day", "expiry": "Expiry", "strike": "Strike", "kind": "Kind", "ltp": "Last", "volume": "Volume",
         "oi": "OI", "spot": None},
        {"X": "U", "Y": "L"},
    )
    assert frames == 1
    close = session_bounds(session_day, store.cfg)[1]
    hit = store.replay_chain(close)
    assert hit.kind == "import" and hit.frame.spot == 24050 and len(hit.frame.rows) == 24
    assert store.gap_report(session_day).eod_present


def test_bar_import_reads_exported_files_and_merges_closing_vix(store, tmp_path):
    bars = tmp_path / "bars.csv"
    bars.write_text("\ufeffDate ,Open ,High ,Low ,Close ,Units \n"
                    "05 Jan 2026,\"24,000.50\",\"24,180.00\",\"23,910.25\",\"24,150.75\",123\n"
                    "06 Jan 2026,24140,24160,23880,23900,99\n", encoding="utf-8")
    assert import_nse_daily_bars(store, bars) == 2                # no column map: headers matched loosely
    first = store.daily_bars()[0]
    assert first["day"] == "2026-01-05" and first["open"] == 24000.5 and first["close"] == 24150.75
    assert first["vix_close"] is None or first["vix_close"] != first["vix_close"]

    vix = tmp_path / "vix.csv"
    vix.write_text("\ufeffDate ,Open ,High ,Low ,Close ,Prev. Close \n"
                  "05-Jan-2026,13.0,14.2,12.9,14.0,13.1\n"
                  "06-Jan-2026,14.0,14.5,13.0,13.25,14.0\n"
                  "07-Jan-2026,13.2,13.4,12.4,12.5,13.25\n"
                  "08-Jan-2026,,,,-,\n", encoding="utf-8")
    assert import_nse_vix(store, vix) == (2, 1)                     # 07 Jan has no bar; 08 Jan has no value
    assert [b["vix_close"] for b in store.daily_bars()] == [14.0, 13.25]
    assert store.set_vix_close(date(2026, 1, 9), 11.0) is False

    named = tmp_path / "named.csv"
    named.write_text("When,Shut\n2026-01-06,15.5\n")
    assert import_nse_vix(store, named, {"day": "When", "vix_close": "Shut"}) == (1, 0)
    assert store.daily_bars()[1]["vix_close"] == 15.5
    with pytest.raises(ValueError):
        import_nse_vix(store, named)


def test_manual_and_file_feeds(tmp_path, now):
    h = now.date() + timedelta(days=2)
    manual = ManualFeed(24000.0, [ChainRow(h, 24000, "U", ltp=100)], vix=12.0)
    manual.set_prices(spot=24010.0)
    frame = manual.fetch_frame(now)
    assert frame.spot == 24010.0 and frame.rows[0].ltp == 100
    payload = {"spot": 24020.5, "vix": 13.0, "rows": [{"expiry": h.isoformat(), "strike": 24000, "kind": "L", "ltp": 90}]}
    path = tmp_path / "payload.json"
    path.write_text(json.dumps(payload))
    from_file = FileFeed(path).fetch_frame(now)
    assert from_file.spot == 24020.5 and from_file.rows[0].kind is Kind.LOWER


@pytest.mark.skipif(not parquet_available(), reason="Parquet libraries not installed")
def test_parquet_export(store, cfg, now, tmp_path):
    store.save_frame(SyntheticFeed(seed=1, cfg=cfg).fetch_frame(now))
    path = store.export_day_parquet(now.date(), tmp_path / "cols")
    records = read_parquet(path)
    assert len(records) == 2 * 2 * 41
    assert {"strike", "kind", "ltp", "oi", "spot"} <= set(records[0])


# ---- step 1 additions: carry-trade snapshots, daily bars, global cues, session gap ---------

def trade_collector_day(store, cfg, day, seed=4):
    feed = SyntheticFeed(seed=seed, cfg=cfg)
    collector = Collector(feed, store, cfg, pause=lambda s: None)
    open_dt, close_dt = session_bounds(day, cfg)
    t = open_dt + timedelta(seconds=5)
    while t <= close_dt + timedelta(minutes=10):
        collector.step(t)
        t += timedelta(minutes=1)
    return collector


def test_collector_tags_post_open_and_pre_close(store, cfg, session_day):
    trade_collector_day(store, cfg, session_day)
    start, end = session_bounds(session_day, cfg)
    caps = store.captures_between(start - timedelta(hours=1), end + timedelta(hours=2))
    kinds = [c["kind"] for c in caps]
    assert kinds.count("post_open") == 1 and kinds.count("pre_close") == 1 and kinds.count("eod") == 1
    post = next(c for c in caps if c["kind"] == "post_open")
    pre = next(c for c in caps if c["kind"] == "pre_close")
    assert start.timestamp() + cfg.post_open_minutes * 60 <= post["ts"] <= start.timestamp() + 6 * 60
    pre_due = datetime.combine(session_day, cfg.pre_close_time, start.tzinfo).timestamp()
    assert pre_due <= pre["ts"] <= pre_due + cfg.capture_interval_minutes * 60
    report = store.gap_report(session_day)
    # stepping from 5 s past each minute, the 15:30 slot lands just after the close
    assert report.ok and report.captured >= len(capture_grid(session_day, cfg)) - 1


def test_daily_bar_and_cues_at_end_of_day(store, cfg, session_day):
    trade_collector_day(store, cfg, session_day)
    bar = store.daily_bars(session_day, session_day)[0]
    assert bar["source"] == "own" and bar["low"] <= bar["open"] <= bar["high"] and bar["low"] <= bar["close"] <= bar["high"]
    cues = store.global_cues(session_day)
    assert set(cues) == {"gift_nifty", "us_close"}
    store.save_daily_bar(session_day, 1, 2, 0.5, 1.5, source="nse")
    store.build_daily_bar(session_day)
    assert store.daily_bars(session_day, session_day)[0]["source"] == "nse"   # never replaces another source
    with pytest.raises(ValueError):
        store.save_global_cue(session_day, "weather", 1.0)


def test_session_gap(store, cfg, session_day):
    from optionselling.clock import next_operating_day
    nxt = next_operating_day(session_day)
    store.save_daily_bar(session_day, 24000, 24100, 23900, 24050)
    store.save_global_cue(session_day, "gift_nifty", 24120)
    store.save_global_cue(session_day, "us_close", 6100)
    open_dt = session_bounds(nxt, cfg)[0]
    frame = SyntheticFeed(spot=24160, seed=1, move_spot=False, cfg=cfg).fetch_frame(open_dt + timedelta(minutes=3))
    store.save_frame(frame, kind="post_open")
    gap = store.session_gap(nxt)
    assert gap["prev_close"] == 24050 and gap["open"] == pytest.approx(frame.spot)
    assert gap["gap_points"] == pytest.approx(frame.spot - 24050)
    assert gap["gift_nifty"] == 24120 and gap["us_close"] == 6100
    assert store.session_gap(nxt + timedelta(days=30)) is None


def test_sim_journal_roundtrip(store, now):
    store.log_sim_action("R1", "place", {"strategy": "x"}, now)
    store.log_sim_action(None, "mode", {"mode": "manual"}, now + timedelta(seconds=1))
    assert [a["action"] for a in store.sim_actions()] == ["place", "mode"]
    assert store.sim_actions("R1")[0]["detail"] == {"strategy": "x"}
