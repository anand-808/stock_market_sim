"""Golden data for the store crate: the telemetry database (saves, replays, gap reports, daily bars, cues,
journals), the collector's schedule, the NSE importers, headlines and the news rules, history days (NSE files and
INDstocks candles through recorded fakes), minute-bar timeframes, chart markers and bars, expired option minutes,
the watchdog and the shipped-history seeding.

It also writes rust/golden/data/store_py.db, a database written by the Python TelemetryStore, which the Rust
tests read; and with `--read <db>` it prints what Python reads from a database the Rust tests wrote.

Run from the repo root: python3 -I rust/golden/gen_store.py [out.json]
"""
import gzip
import io
import json
import math
import os
import sqlite3
import sys
import zipfile
from datetime import date, datetime, time, timedelta
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))

import numpy as np  # noqa: E402
import pandas as pd  # noqa: E402

from optionselling import chart_data, history_days as hist, minute_store, news, option_fetch, watchdog  # noqa: E402
from optionselling.clock import capture_grid, localize, market_zone, session_bounds  # noqa: E402
from optionselling.config import DEFAULT as cfg  # noqa: E402
from optionselling.feeds import SyntheticFeed  # noqa: E402
from optionselling.model import ChainFrame, Event, Kind  # noqa: E402
from optionselling.telemetry import (Collector, TelemetryStore, import_nse_chain, import_nse_daily_bars,  # noqa: E402
                                     import_nse_vix, validate_frame)
from optionselling.trained import seed_daily_bars, seed_events_and_cues  # noqa: E402

DATA = ROOT / "rust" / "golden" / "data"
ZONE = market_zone(cfg)
DAY = date(2026, 11, 30)          # a Monday
PREV = date(2026, 11, 27)


def clean(o):
    """NaN and infinities as None (JSON has no NaN); tuples as lists; dates as ISO text."""
    if isinstance(o, float):
        return o if math.isfinite(o) else None
    if isinstance(o, dict):
        return {str(k): clean(v) for k, v in o.items()}
    if isinstance(o, (list, tuple)):
        return [clean(v) for v in o]
    if isinstance(o, datetime):
        return o.isoformat()
    if isinstance(o, date):
        return o.isoformat()
    if isinstance(o, np.floating):
        return clean(float(o))
    if isinstance(o, np.integer):
        return int(o)
    return o


def at(day, hh, mm, ss=0):
    return datetime.combine(day, time(hh, mm, ss), ZONE)


def replay_json(hit):
    if hit is None:
        return None
    return {"capture_id": hit.capture_id, "kind": hit.kind, "staleness_seconds": hit.staleness_seconds,
            "flags": list(hit.flags), "frame": hit.frame.to_record()}


def gap_json(r):
    return {"day": r.day.isoformat(), "expected": r.expected, "captured": r.captured,
            "gaps": [[a.isoformat(), b.isoformat()] for a, b in r.gaps], "eod_present": r.eod_present,
            "flagged": r.flagged, "ok": r.ok, "text": r.text()}


# ---- the database: what Python writes, and what it reads back ------------------------------------------------

def build_store(store, out):
    """Every kind of write, recorded as inputs for the Rust side."""
    feed = SyntheticFeed(seed=3, strikes_each_side=5, cfg=cfg)
    open_dt, close_dt = session_bounds(DAY, cfg)
    hole = (open_dt + timedelta(minutes=60), open_dt + timedelta(minutes=75))
    saves, validate, prev = [], [], None
    for n, slot in enumerate(capture_grid(DAY, cfg)):
        if hole[0] <= slot < hole[1] or (n % 3 == 1 and slot > open_dt + timedelta(minutes=200)):
            continue
        frame = feed.fetch_frame(slot + timedelta(seconds=20))
        kind = "post_open" if slot == open_dt + timedelta(minutes=3) else "intraday"
        saves.append({"kind": kind, "record": frame.to_record()})
        validate.append(validate_frame(frame, cfg, prev))
        prev = frame
    same = ChainFrame.from_record(saves[-1]["record"])           # an unchanged chain: flagged stale
    same.ts = same.ts + timedelta(seconds=30)
    saves.append({"kind": "intraday", "record": same.to_record()})
    validate.append(validate_frame(same, cfg, prev))
    saves.append({"kind": "eod", "record": feed.fetch_frame(close_dt + timedelta(minutes=6)).to_record()})
    prev_feed = SyntheticFeed(seed=8, spot=23900, strikes_each_side=2, move_spot=False, cfg=cfg)
    saves.append({"kind": "pre_close", "record": prev_feed.fetch_frame(at(PREV, 15, 20, 5)).to_record()})
    ids = [store.save_frame(ChainFrame.from_record(s["record"]), kind=s["kind"]) for s in saves]
    out["saves"], out["ids"], out["validate"] = clean(saves), ids, validate

    ticks = []
    for i in range(0, 375, 7):
        ts = open_dt + timedelta(minutes=i, seconds=13)
        ticks.append([ts.isoformat(), 24000 + 30 * math.sin(i / 40.0), (24100 + i * 0.1) if i % 3 else None,
                      13.0 + (i % 5) * 0.1, "synthetic" if i % 2 else "indstocks"])
    for ts, spot, fut, vix, src in ticks:
        store.save_tick(datetime.fromisoformat(ts), spot, math.nan if fut is None else fut, vix, src)
    out["ticks"] = ticks

    events = [[DAY.isoformat(), "rbi", "Policy", 3, "10:00", "manual"],
              [DAY.isoformat(), "rbi", "Policy", 3, "10:00", "manual"],
              [(DAY + timedelta(days=1)).isoformat(), "budget", "Budget day", 2, None, "import"],
              [(DAY + timedelta(days=3)).isoformat(), "holiday", "Closed", 1, None, "manual"]]
    for d, c, t, imp, a, s in events:
        store.add_event(Event(day=d, category=c, title=t, importance=imp, at=a, source=s))
    out["events"] = events

    bars = [[PREV.isoformat(), 23800, 23950, 23700, 23910, 13.4, "nse"],
            [(PREV - timedelta(days=1)).isoformat(), 23700, 23850, 23600, 23800, None, "own"]]
    for d, o, h, lo, c, v, s in bars:
        store.save_daily_bar(date.fromisoformat(d), o, h, lo, c, math.nan if v is None else v, source=s)
    out["bars"] = bars
    out["set_vix_close"] = [store.set_vix_close(PREV - timedelta(days=1), 12.75),
                            store.set_vix_close(DAY + timedelta(days=9), 11.0)]
    official = {"open": 24010.0, "high": 24090.5, "low": 23950.25, "close": 24040.0, "vix_close": 13.2}
    out["official"] = official
    out["official_saved"] = [store.save_official_bar(DAY + timedelta(days=1), official, source="broker"),
                             store.save_official_bar(PREV, official, source="broker")]
    out["build_daily_bar"] = clean(store.build_daily_bar(DAY))
    out["build_daily_bar_full"] = clean(store.build_daily_bar(DAY, full_session_minutes=30))

    cues = [[PREV.isoformat(), "gift_nifty", 24120.0, "feed", at(PREV, 15, 31).isoformat()],
            [PREV.isoformat(), "us_close", 6100.5, "manual", None],
            [DAY.isoformat(), "us_close", 6120.25, "manual", at(DAY, 7, 0).isoformat()]]
    for d, name, v, s, ts in cues:
        store.save_global_cue(date.fromisoformat(d), name, v, s, datetime.fromisoformat(ts) if ts else None)
    out["cues"] = cues

    t0 = at(DAY, 10, 30)
    comps = [{"kind": "U", "strike": 24000, "side": "inverse"}, {"kind": "L", "strike": 24000, "side": "inverse"}]
    store.open_sim_trade("r1", "short_straddle", comps, 14000.0, -7000.0, 7000.0, {"spot": 24010}, ts=t0)
    store.change_sim_trade("r1", "sl", -7000.0, -5000.0, "tighten", {"spot": 24060}, ts=t0 + timedelta(minutes=30))
    store.change_sim_trade("r1", "target", 7000.0, 8000.0, "trail", {"spot": 24000}, ts=t0 + timedelta(minutes=40))
    store.close_sim_trade("r1", "target", 6000.0, 8000.0, {"spot": 23990}, ts=t0 + timedelta(hours=1))
    store.open_sim_trade("r2", "iron_condor", comps[:1], 3000.5, -1500.0, 1500.0, {"spot": 24000.5}, ts=t0)
    store.log_sim_action("r1", "place", {"strategy": "short_straddle", "lots": 2}, t0)
    store.log_sim_action(None, "mode", {"mode": "manual"}, t0 + timedelta(seconds=1))
    store.log_sim_action("r2", "sl", {"old": -1500.0, "new": -1200.0}, t0 + timedelta(seconds=2))
    store.log_collector("info", "started", at(DAY, 9, 0))
    store.log_collector("error", "feed down: timeout", at(DAY, 9, 16))
    store.log_collector("warning", "slow feed", at(DAY, 9, 17))

    for ts, text in [(at(DAY, 9, 40), "Shares plunge as oil shock hits"), (at(DAY, 10, 5), "Traders await data"),
                     (at(DAY, 10, 5), "Traders await data"), (at(DAY, 11, 0), "Stocks surge after policy rate cut")]:
        news.save_news(store, news.make_item(ts, text, "wire", cfg=cfg))
    hist.register_day(store, DAY, "recorded", at(DAY, 9, 15))
    hist.register_day(store, PREV, "fetched", at(DAY, 8, 0), {"interval": 5, "eod_chain": True, "expiry": "2026-12-03"},
                      replace=True)
    hist.set_keep(store, PREV, True)


def reads(store):
    """What a program reads back from the database (the same reads run on a database the Rust tests wrote)."""
    out = {}
    out["replays"] = []
    for when, mx, kinds in [(at(DAY, 9, 10), None, None), (at(DAY, 9, 18), None, None), (at(DAY, 10, 0, 30), None, None),
                            (at(DAY, 10, 40), 10, None), (at(DAY, 11, 0), None, None), (at(DAY, 15, 29), None, None),
                            (at(DAY, 15, 29, 55), None, None), (at(DAY, 18, 0), None, ("eod",)),
                            (at(DAY, 18, 0), 30, None), (at(PREV, 15, 25), None, ("pre_close", "intraday")),
                            (at(DAY + timedelta(days=2), 10, 0), None, None)]:
        hit = store.replay_chain(when, mx, kinds) if kinds else store.replay_chain(when, mx)
        out["replays"].append({"at": when.isoformat(), "max": mx, "kinds": list(kinds) if kinds else None,
                               "result": replay_json(hit)})
    out["load_frame"] = [store.load_frame(i).to_record() for i in (1, 2, 40)]
    out["captures"] = store.captures_between(at(PREV, 0, 0), at(DAY, 23, 0))
    out["captures_eod"] = store.captures_between(at(DAY, 0, 0), at(DAY, 23, 0), ("eod", "post_open"))
    out["capture_days"] = [d.isoformat() for d in store.capture_days()]
    out["latest"] = store.latest_capture_time().isoformat()
    out["has"] = [store.has_capture_kind(DAY, "post_open"), store.has_capture_kind(DAY, "import"),
                  store.has_eod(DAY), store.has_eod(PREV)]
    out["gap_report"] = gap_json(store.gap_report(DAY))
    out["gap_report_prev"] = gap_json(store.gap_report(PREV))
    out["coverage"] = [gap_json(r) for r in store.coverage(PREV, DAY + timedelta(days=1))]
    out["clean_streak"] = [store.clean_streak(DAY, 1), store.clean_streak(DAY, 3)]
    out["ticks"] = store.ticks_between(at(DAY, 9, 0), at(DAY, 12, 0))
    out["events"] = [[e.day.isoformat(), e.category, e.title, e.importance, e.at.isoformat() if e.at else None, e.source]
                     for e in store.events_between(DAY, DAY + timedelta(days=10))]
    out["events_rbi"] = len(store.events_between(DAY, DAY + timedelta(days=10), ("rbi",)))
    out["holidays"] = sorted(d.isoformat() for d in store.holidays())
    out["daily_bars"] = store.daily_bars()
    out["daily_bars_range"] = store.daily_bars(PREV, PREV)
    out["global_cues"] = {d.isoformat(): store.global_cues(d) for d in (PREV, DAY)}
    out["session_gap"] = store.session_gap(DAY)
    out["session_gap_none"] = store.session_gap(DAY + timedelta(days=30))
    out["journal"] = {t: store.sim_trade_journal(t) for t in ("r1", "r2")}
    out["has_sim_trade"] = [store.has_sim_trade("r1"), store.has_sim_trade("zz")]
    out["sim_actions"] = store.sim_actions()
    out["sim_actions_r2"] = store.sim_actions("r2")
    out["collector_messages"] = store.collector_messages()
    out["collector_errors"] = store.collector_messages("error")
    out["news"] = [i.to_dict() for i in news.news_between(store, at(DAY, 9, 0), at(DAY, 12, 0))]
    out["day_list"] = hist.day_list(store, at(DAY, 19, 0), cfg)
    return clean(out)


def telemetry_section():
    out = {}
    path = DATA / "store_py.db"
    for suffix in ("", "-wal", "-shm"):
        Path(str(path) + suffix).unlink(missing_ok=True)
    store = TelemetryStore(path, cfg)
    build_store(store, out)
    out["reads"] = reads(store)
    store.close()
    for suffix in ("-wal", "-shm"):
        Path(str(path) + suffix).unlink(missing_ok=True)
    # a second reading after closing: the file alone holds everything
    store = TelemetryStore(path, cfg)
    assert reads(store) == out["reads"]
    store.close()
    for suffix in ("-wal", "-shm"):
        Path(str(path) + suffix).unlink(missing_ok=True)
    return out


# ---- the collector over a whole day, with the feed's frames and cues recorded -------------------------------

class RecordingFeed(SyntheticFeed):
    def __init__(self, **kw):
        super().__init__(**kw)
        self.frames, self.cue_list = [], []

    def fetch_frame(self, now):
        f = super().fetch_frame(now)
        self.frames.append(f.to_record())
        return f

    def fetch_global_cues(self, now):
        c = super().fetch_global_cues(now)
        self.cue_list.append(c)
        return c


def collector_section(tmp):
    store = TelemetryStore(tmp / "collector.db", cfg)
    feed = RecordingFeed(seed=4, strikes_each_side=2, cfg=cfg)
    collector = Collector(feed, store, cfg, pause=lambda s: None)
    steps = []
    open_dt, close_dt = session_bounds(DAY, cfg)
    t = open_dt - timedelta(minutes=20, seconds=-5)
    while t <= close_dt + timedelta(minutes=12):
        steps.append([t.isoformat(), collector.step(t)])
        t += timedelta(minutes=1, seconds=7)
    steps.append([at(DAY + timedelta(days=5), 11, 0).isoformat(), collector.step(at(DAY + timedelta(days=5), 11, 0))])
    out = {"frames": clean(feed.frames), "cues": feed.cue_list, "steps": steps,
           "captures": store.captures_between(at(DAY, 0, 0), at(DAY, 23, 59)),
           "daily_bars": clean(store.daily_bars()), "global_cues": clean(store.global_cues(DAY)),
           "gap_report": gap_json(store.gap_report(DAY)), "messages": store.collector_messages()}
    store.close()
    return out


# ---- the NSE importers ------------------------------------------------------------------------------------------

def imports_section(tmp):
    store = TelemetryStore(tmp / "imports.db", cfg)
    files = {
        "bars": ("﻿Date ,Open ,High ,Low ,Close ,Shares Traded \n"
                 "05 Jan 2026,\"24,000.50\",\"24,180.00\",\"23,910.25\",\"24,150.75\",123\n"
                 "06-JAN-2026,24140,24160,23880,23900,99\n\n"
                 "2026-01-07,23900,24010,23850,-,1\n"),
        "vix": ("Date ,Open ,High ,Low ,Close ,Prev. Close \n05-Jan-2026,13.0,14.2,12.9,14.0,13.1\n"
                "06-Jan-2026,14.0,14.5,13.0,13.25,14.0\n09-Jan-2026,13.2,13.4,12.4,12.5,13.25\n"),
        "chain": "\n".join(["\ufeffday,expiry,strike,kind,Last,volume,oi,Spot,iv"] +
                           [f"2026-01-0{5 + (i % 2)},2026-01-08,{23700 + 50 * (i // 2)},{'CE' if i % 3 else 'PE'},"
                            f"{10 + i}.5,{1000 * i},{5000 + i},{24000 + i if i > 1 else ''},0.{11 + i}" for i in range(30)] +
                          ["2026-01-05,2026-01-08,24000,XX,1,1,1,1,1"]) + "\n",
    }
    for name, text in files.items():
        (tmp / f"{name}.csv").write_text(text, encoding="utf-8")
    out = {"files": files}
    out["bars_count"] = import_nse_daily_bars(store, tmp / "bars.csv")
    out["vix_counts"] = list(import_nse_vix(store, tmp / "vix.csv"))
    out["chain_frames"] = import_nse_chain(store, tmp / "chain.csv", {"spot": "Spot", "ltp": "Last", "iv": "iv"},
                                         {"CE": "U", "PE": "L"})
    out["daily_bars"] = clean(store.daily_bars())
    out["captures"] = store.captures_between(at(date(2026, 1, 1), 0, 0), at(date(2026, 1, 10), 0, 0))
    out["frames"] = clean([store.load_frame(c["capture_id"]).to_record() for c in out["captures"]])
    store.close()
    return out


# ---- headlines and the news rules -----------------------------------------------------------------------------

def news_section(tmp):
    from optionselling.harness import synthetic_shocks

    out = {}
    heads = ["Shares plunge as oil shock hits, panic selloff", "Stocks surge after policy rate cut",
             "Traders await data", "Quarterly results do not miss estimates", "RBI holds repo rate, signals caution",
             "Fed hikes rates; Treasury yields jump", "Budget: fiscal deficit target cut, markets rally",
             "Nifty slips as FIIs sell", "No major moves; markets flat ahead of expiry", "War fears ease, crude falls",
             "Company misses estimates, shares tumble 8%", "Upgrade: brokerage raises target, stock gains",
             "Election results: ruling party wins majority", "Not a crash, says minister, as markets steady",
             "Rupee hits record low; inflation worries", ""]
    out["scores"] = [[h, news.score_headline(h)] for h in heads]
    now = at(DAY, 10, 30)
    items = [news.make_item(now - timedelta(minutes=m), h, "wire", cfg=cfg) for m, h in
             [(480, heads[0]), (300, heads[1]), (60, heads[0]), (45, heads[5]), (30, heads[2]), (5, heads[6])]]
    out["items"] = [i.to_dict() for i in items]
    out["features"] = [news.news_features(items, now + timedelta(minutes=m)) for m in (0, 90, 360)]
    out["features_rules"] = news.news_features(items, now, news.NewsRules(min_importance=2, min_sentiment=0.1,
                                                                            window_hours=10))
    events = [Event(day=date(2026, 12, 1), category="rbi", title="Policy", importance=3, at="10:00"),
              Event(day=DAY, category="results", title="Minor results", importance=1, at="14:00"),
              Event(day=DAY, category="fed", title="FOMC", importance=3, at="23:30"),
              Event(day=date(2026, 12, 2), category="holiday", title="Closed", importance=1),
              Event(day=date(2026, 12, 4), category="budget", title="Budget", importance=3)]
    out["events"] = [[e.day.isoformat(), e.category, e.title, e.importance, e.at.isoformat() if e.at else None]
                     for e in events]
    out["calendar"] = [news.calendar_features(events, now + timedelta(hours=h), cfg) for h in (0, 14, 30, 80)]
    out["calendar_wide"] = news.calendar_features(events, now, cfg, holidays={date(2026, 12, 3)}, hours=72,
                                                  min_importance=1)
    csv_text = ("ts,headline,importance,topic,source\n2026-11-30T10:05:00,Shares plunge on war fears,,,\n"
                "2026-11-30T09:40:00+05:30,Traders await data,2,results,desk\n"
                "2026-11-30 11:00,\"Stocks surge, then fade\",,,\n")
    (tmp / "news.csv").write_text(csv_text)
    jl_text = (json.dumps({"ts": "2026-11-30T11:00:00", "headline": "Stocks surge", "source": "wire"}) + "\n\n" +
               json.dumps({"ts": "2026-11-30T08:00:00", "headline": "RBI cuts repo rate", "importance": 2}) + "\n")
    (tmp / "news.jsonl").write_text(jl_text)
    out["load_csv"] = {"text": csv_text, "items": [i.to_dict() for i in news.load_news(tmp / "news.csv")]}
    out["load_jsonl"] = {"text": jl_text, "items": [i.to_dict() for i in news.load_news(tmp / "news.jsonl")]}

    alerts = []
    sl = news.NewsSL(items, news.NewsRules(), cfg)
    for m in (-400, -50, 0, 30, 200):
        alerts.append(sl.on_capture(None, None, now + timedelta(minutes=m)))
    out["sl_alerts"] = alerts
    out["sl_state"] = {"paused_until": sl.paused_until.isoformat() if sl.paused_until else None,
                       "alert_today": sl.alert_today(now)}

    syn = []
    for seed in (3, 5):
        shocks = synthetic_shocks(40, seed=seed, every=5)
        days, d = [], date(2025, 1, 6)
        while len(days) < 40:
            if d.weekday() < 5:
                days.append(d)
            d += timedelta(days=1)
        history = [(datetime.combine(day, time(9 + h, 15), ZONE), None) for day in days for h in range(6)]
        items_s = news.synthetic_news(history, shocks, cfg, seed=seed)
        syn.append({"seed": seed, "days": [x.isoformat() for x in days],
                    "shocks": [[i, s.size, s.category, s.at.isoformat() if s.at else None] for i, s in shocks.items()],
                    "items": [i.to_dict() for i in items_s],
                    "shock_times": {k.isoformat(): v.isoformat() for k, v in news.shock_times(history, shocks, cfg).items()}})
    out["synthetic"] = syn
    return clean(out)


# ---- history days: NSE files and INDstocks candles through recorded fakes ---------------------------------------

EXPIRY = date(2026, 12, 15)
STRIKES = [25700 + 50 * i for i in range(9)]


def udiff_text(day, oi_base=1000, spot=25900.0):
    cols = ["TradDt", "TckrSymb", "FinInstrmTp", "XpryDt", "StrkPric", "OptnTp", "OpnPric", "HghPric", "LwPric",
            "ClsPric", "SttlmPric", "OpnIntrst", "TtlTradgVol", "UndrlygPric"]
    lines = [", ".join(cols).replace(", ", ",")]
    for k in STRIKES:
        for side in ("CE", "PE"):
            close = max(spot - k, 0) + 50 if side == "CE" else max(k - spot, 0) + 50
            if k == 26100 and side == "CE":
                close = 0                                  # untraded: the settlement price stands in
            lines.append(",".join(map(str, [day.isoformat(), "NIFTY", "IDO", EXPIRY.isoformat(), f"{k}.00", side,
                                             close + 5, close + 20, close - 20, close, close + 1.5, oi_base + k // 10,
                                             5000, spot])))
    lines.append(",".join(map(str, [day.isoformat(), "NIFTY", "IDO", "2026-12-22", "25900.00", "CE",
                                     1, 1, 1, 77, 77, 9, 9, spot])))
    lines.append(",".join(map(str, [day.isoformat(), "BANKNIFTY", "IDO", EXPIRY.isoformat(), "50000.00", "CE",
                                     1, 1, 1, 1, 1, 1, 1, 1])))
    return "\n".join(lines)


OLD_TEXT = ("INSTRUMENT,SYMBOL,EXPIRY_DT,STRIKE_PR,OPTION_TYP,OPEN,HIGH,LOW,CLOSE,SETTLE_PR,CONTRACTS,VAL_INLAKH,"
            "OPEN_INT,CHG_IN_OI,TIMESTAMP,\n"
            "OPTIDX,NIFTY,28-Dec-2017,10300,CE,165.35,173.15,136.85,151.05,151.05,114298,1,3141975,0,15-DEC-2017,\n"
            "OPTIDX,NIFTY,28-Dec-2017,10300,PE,86.8,100.85,76.95,94.05,94.05,217946,1,3962925,0,15-DEC-2017,\n"
            "OPTIDX,NIFTY,28-Dec-2017,9000,PE,0,0,0,0,0.65,0,0,100,0,15-DEC-2017,\n"
            "OPTIDX,NIFTY,04-Jan-2018,10300,CE,200,210,190,205,205,1000,1,4000,0,15-DEC-2017,\n"
            "FUTIDX,NIFTY,28-Dec-2017,0,XX,1,1,1,1,1,1,1,1,0,15-DEC-2017,\n")

INDEX_TEXT = ("Index Name,Index Date,Open Index Value,High Index Value,Low Index Value,Closing Index Value,"
              "Points Change,Change(%),Volume\n"
              "Nifty 50,10-12-2026,25891.15,26008,25704,25719.45,-243.9,-.94,1\n"
              "Nifty Bank,10-12-2026,1,1,1,1,1,1,1\n"
              "India VIX,10-12-2026,14.45,14.6,13.9,14.52,0.07,.48,-\n")


def zipped(text):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr("file.csv", text)
    return buf.getvalue()


class RecordingNse:
    """NSE answers from texts by URL; every URL asked is recorded with its answer."""

    def __init__(self, texts):
        self.texts = texts
        self.calls = {}

    def __call__(self, url):
        text = None
        if "ind_close_all" in url:
            text = INDEX_TEXT
        else:
            for day, t in self.texts.items():
                if day.strftime("%Y%m%d") in url:
                    text = t
        self.calls[url] = text
        return None if text is None else (zipped(text) if "zip" in url else text.encode())


class FakeResp:
    def __init__(self, data):
        self._data = data

    def json(self):
        return self._data


class RecordingIndstocks:
    """Steady 5-minute candles for every code asked, with gaps; every request is recorded with its answer."""

    def __init__(self, day, missing=()):
        self.day, self.missing, self.calls = day, set(missing), []

    def _candles(self, code, base):
        start = session_bounds(self.day, cfg)[0]
        out = []
        for i in range(75):
            if (i + len(code)) % 17 == 3:
                continue                                   # a missing candle: the price carries over
            out.append({"ts": int((start + timedelta(minutes=5 * i)).timestamp()), "o": base + i * 0.7,
                        "h": base + i + 2, "l": base + i - 2, "c": base + i * 0.7 + 0.5, "v": 100 + i % 7})
        return {"candles": out}

    def _answer(self, path, params):
        if path == "/market/instruments/expired/contracts":
            return {"data": [{"trading_symbol": f"NIFTY26DEC15{k}{s}", "strike_price": k, "option_type": s}
                             for k in STRIKES for s in ("CE", "PE")]}
        if path == "/market/instruments/search":
            rows = [{"security_id": str(1000 + i), "strike_price": k, "option_type": s}
                    for i, (k, s) in enumerate((k, s) for k in STRIKES for s in ("CE", "PE"))]
            page = int(params["page"])
            return {"data": {"count": len(rows), "instruments": rows[(page - 1) * 10: page * 10] if False else rows}}
        if path.startswith("/market/historical/expired/"):
            syms = params["trading-symbols"].split(",")
            return {"data": {s: self._candles(s, 40.0 + STRIKES.index(int(s[12:17])) if s[12:17].isdigit() else 40.0)
                             for s in syms if s not in self.missing}}
        if path.startswith("/market/historical/"):
            codes = params["scrip-codes"].split(",")
            base = {"NIDX_40000001": 25900.0, "NIDX_40000107": 14.0}
            return {"data": {c: self._candles(c, base.get(c, 40.0)) for c in codes if c not in self.missing}}
        if path.endswith("expiries"):
            return {"data": [EXPIRY.isoformat(), "2026-12-22T00:00:00"]}
        raise AssertionError(path)

    def _get(self, path, params=None, timeout=0):
        params = params or {}
        data = self._answer(path, params)
        self.calls.append({"path": path, "params": {k: str(v) for k, v in params.items()}, "response": data})
        return FakeResp(data)


def frames_json(got):
    return {"frames": [[f.to_record(), k] for f, k in got.frames], "available": got.available, "notes": got.notes,
            "describe": hist.describe(got.available), "index_bar": got.index_bar, "summary": got.summary()}


def history_section(tmp):
    out = {"udiff": {d.isoformat(): udiff_text(d, oi) for d, oi in
                     [(date(2026, 12, 9), 5000), (date(2026, 12, 8), 1000), (date(2026, 12, 10), 3000)]},
           "old": OLD_TEXT, "index": INDEX_TEXT}
    texts = {date.fromisoformat(k): v for k, v in out["udiff"].items()}
    out["parse_udiff"] = [[r.expiry.isoformat(), r.strike, r.kind.value, r.open, r.high, r.low, r.close, r.volume, r.oi,
                           r.underlying] for r in hist.parse_bhavcopy(zipped(texts[date(2026, 12, 9)]))]
    out["parse_old"] = [[r.expiry.isoformat(), r.strike, r.kind.value, r.open, r.high, r.low, r.close, r.volume, r.oi,
                         r.underlying] for r in hist.parse_bhavcopy(OLD_TEXT.encode())]
    nse = RecordingNse(texts)
    out["index_close"] = hist.nse_index_close(date(2026, 12, 9), nse)
    cases = []
    for name, day, today, feed, each, missing in [
            ("eod_only", date(2026, 12, 9), date(2026, 12, 10), False, None, ()),
            ("expired_full", date(2026, 12, 9), date(2026, 12, 20), True, 3, ()),
            ("live_today", date(2026, 12, 10), date(2026, 12, 10), True, 2, ()),
            ("missing_options", date(2026, 12, 9), date(2026, 12, 20), True, 2,
             {f"NIFTY26DEC15{k}{s}" for k in STRIKES for s in ("CE", "PE")}),
            ("holiday", date(2026, 12, 7), date(2026, 12, 20), True, 2, ()),
            ("no_file_no_feed", date(2026, 12, 7), date(2026, 12, 20), False, None, ())]:
        nse = RecordingNse(texts)
        fake = RecordingIndstocks(day, missing) if feed else None
        got = hist.fetch_day(day, feed=fake, cfg=cfg, http_get=nse, today=today, strikes_each_side=each)
        cases.append({"name": name, "day": day.isoformat(), "today": today.isoformat(), "each": each,
                      "nse_calls": nse.calls, "broker_calls": fake.calls if fake else None, **frames_json(got)})
    out["cases"] = clean(cases)

    store = TelemetryStore(tmp / "hist.db", cfg)
    t0 = localize(datetime(2026, 12, 1, 19, 0), cfg)
    nse = RecordingNse(texts)
    for d in (date(2026, 12, 9),):
        got = hist.fetch_day(d, cfg=cfg, http_get=nse, today=date(2026, 12, 10))
        hist.save_fetched(store, got, t0)
    lists = [hist.day_list(store, t0, cfg)]
    for d, src in [(date(2026, 11, 20), "recorded"), (date(2026, 11, 27), "recorded"), (date(2026, 10, 15), "fetched")]:
        frame = hist.fetch_day(date(2026, 12, 8), cfg=cfg, http_get=nse, today=date(2026, 12, 10)).frames[-1][0]
        frame.ts = localize(datetime.combine(d, time(15, 35)), cfg)
        frame.source = "indstocks"
        store.save_frame(frame, kind="eod")
    hist.register_day(store, date(2026, 11, 20), "recorded", t0 - timedelta(days=11))
    hist.register_day(store, date(2026, 10, 15), "fetched", t0)
    lists.append(hist.day_list(store, t0, cfg))
    rot = [hist.rotate(store, t0, cfg)]
    hist.set_keep(store, date(2026, 11, 27), True)
    rot.append(hist.rotate(store, localize(datetime(2026, 12, 2, 8, 0), cfg), cfg))
    rot.append(hist.rotate(store, localize(datetime(2026, 12, 18, 8, 0), cfg), cfg))
    lists.append(hist.day_list(store, localize(datetime(2026, 12, 18, 8, 0), cfg), cfg))
    out["store"] = clean({"lists": lists, "rotate": rot, "days": [d.isoformat() for d in store.capture_days()],
                          "daily_bars": store.daily_bars(),
                          "recent": [d.isoformat() for d in hist.recent_days(date(2026, 12, 1), cfg)]})
    out["describe"] = [hist.describe({}), hist.describe({"interval": 5, "options_wanted": 0}),
                       hist.describe({"interval": None, "nifty_intraday": True, "options_wanted": 4,
                                      "options_intraday": 3, "start_oi_from": "2026-12-08", "expiry": "2026-12-15"})]
    store.close()
    return clean(out)


# ---- minute bars --------------------------------------------------------------------------------------------------

def minute_section():
    rng = np.random.default_rng(11)
    frames = []
    for day, n, start in [("2024-01-02", 375, 21700.0), ("2024-01-03", 375, 21800.0), ("2024-11-01", 60, 24000.0),
                          ("2024-11-02", 120, 24050.0)]:
        ts = pd.date_range(f"{day} 09:15", periods=n, freq="1min")
        close = start * np.exp(np.cumsum(rng.normal(0, 3e-4, n)))
        open_ = np.r_[start, close[:-1]]
        frames.append(pd.DataFrame({"ts": ts, "open": open_, "high": np.maximum(open_, close) * 1.0003,
                                    "low": np.minimum(open_, close) * 0.9997, "close": close,
                                    "volume": rng.integers(0, 1000, n).astype(float)}))
    early = pd.DataFrame({"ts": pd.to_datetime(["2024-01-03 09:05", "2024-01-03 09:12"]), "open": [21790.0, 21795.0],
                          "high": [21800.0, 21801.0], "low": [21780.0, 21785.0], "close": [21795.0, 21799.0],
                          "volume": [5.0, 6.0]})
    df = pd.concat(frames + [early]).sort_values("ts").reset_index(drop=True)
    df.loc[10, "high"] = np.nan
    df.loc[11, "close"] = np.nan
    df.loc[400, "volume"] = np.nan
    ix = df.set_index("ts")

    def table(x):
        return {"ts": [t.isoformat() for t in x.index], **{c: [None if pd.isna(v) else float(v) for v in x[c]]
                                                          for c in ("open", "high", "low", "close", "volume")}}

    out = {"bars": table(ix)}
    out["resample"] = {str(m): table(minute_store.resample(ix, m)) for m in (3, 5, 15, 60)}
    out["daily"] = table(minute_store.daily(ix))
    vix = ix.copy()
    for c in ("open", "high", "low", "close"):
        vix[c] = vix[c] / 1500.0
    out["classify"] = [minute_store.classify_series(df), minute_store.classify_series(vix.reset_index()),
                       minute_store.classify_series(minute_store.resample(ix, 5).reset_index()),
                       minute_store.classify_series(minute_store.resample(ix, 60).reset_index())]
    clean_df = df.dropna(subset=["open", "high", "low", "close"])
    clean_df = clean_df[(clean_df[["open", "high", "low", "close"]] > 0).all(axis=1)]
    store = minute_store.MinuteStore(Path("unused"))
    store.load = lambda series, start=None, end=None: clean_df.set_index("ts")
    cov = store.coverage("nifty_1m")
    out["coverage"] = [[d.isoformat(), int(r["bars"]), r["first"].isoformat(), r["last"].isoformat(), bool(r["full"])]
                       for d, r in cov.iterrows()]
    out["full_days"] = sorted(d.isoformat() for d in minute_store.full_days(store, "nifty_1m"))
    out["session_days"] = sorted(d.isoformat() for d in minute_store.session_days(store, "nifty_1m"))
    return clean(out)


# ---- chart data ---------------------------------------------------------------------------------------------------

def chart_section(tmp):
    from optionselling.algo_auto import SCHEMA as ALGO_SCHEMA

    sql = ALGO_SCHEMA + """
INSERT INTO algo_trades (source, style, shadow, side, trade, expiry, strike, kind, lots, qty, entry_ts, stop, target,
    moved, status, exit_ts, reason, net) VALUES
    ('ema_cross_5m', 'intraday', 1, 1, 'sell', '2026-12-15', 25750, 'PE', 1, 65, 1000, 25600, 25900, 0, 'closed', 1600,
     'target', 1491.9),
    ('ema_cross_5m', 'intraday', 0, -1, 'sell', '2026-12-15', 25750.5, 'CE', 1, 65, 1200, 25600, 25900, 0, 'closed',
     1700, NULL, -2.5),
    ('vwap', 'positional', 0, 1, 'buy', '2026-12-15', NULL, 'CE', 1, 65, 1300, NULL, NULL, 1, 'closed', 1800, 'stop', NULL),
    ('orb_15m', 'intraday', 0, -1, 'buy', '2026-12-15', 25700, 'PE', 2, 130, 2000, 25800, 25500, 1, 'open', NULL, NULL,
     NULL),
    ('orb_15m', 'intraday', 1, 1, 'buy', '2026-12-15', 25800, 'CE', 2, 130, 500, 25700.25, 26000, 0, 'open', NULL, NULL,
     NULL);
"""
    store = TelemetryStore(tmp / "chart.db", cfg)
    store.conn.executescript(sql)
    open_dt = session_bounds(DAY, cfg)[0]
    ticks = []
    for i in range(0, 200, 3):
        ts = open_dt + timedelta(seconds=17 * i)
        ticks.append([ts.isoformat(), 24000 + 25 * math.sin(i / 9.0) if i % 11 else -1.0])
    for ts, spot in ticks:
        store.save_tick(datetime.fromisoformat(ts), spot, math.nan, 13.0, "test")
    bars = chart_data.ChartBars(store.conn, lambda: None, cfg)
    vix = chart_data.ChartBars(store.conn, lambda: None, cfg, symbol="VIX", code=chart_data.VIX_CODE, interval=5)
    with store.conn:
        store.conn.executemany("INSERT INTO chart_bars (symbol, ts, o, h, l, c) VALUES (?, ?, ?, ?, ?, ?)",
                               [("NIFTY", int(open_dt.timestamp()) - 86400 * 3 + 60 * i, 100 + i, 101 + i, 99 + i, 100.5 + i)
                                for i in range(5)])
    now = at(DAY, 11, 0)
    series, sources = bars.series(3, now)
    out = {"sql": sql, "ticks": ticks, "markers": bars.markers(0), "markers_since": bars.markers(1250),
           "levels": bars.levels(), "series": [list(b) for b in series], "sources": sorted(sources),
           "vix_series": [list(b) for b in vix.series(2, now)[0]], "days": [d.isoformat() for d in bars.days(5, now)],
           "days_early": [d.isoformat() for d in bars.days(5, at(DAY, 8, 0))], "full_day": [bars.full_day, vix.full_day]}
    bt = {"built": "2026-12-12T02:00:00", "columns": ["entry", "exit", "side", "reason", "net"],
          "trades": {"ema_cross_5m": [[900, 950, 1, "stop", -10.0], [1500, 1600, -1, "target", 20.0]],
                     "orb_15m": [[1000, 1100, 1, "time", 1.5]]}}
    (tmp / "bt.json").write_text(json.dumps(bt))
    out["backtest_file"] = bt
    out["backtest"] = [list(chart_data.backtest_trades(s, r, tmp / "bt.json"))
                       for s, r in [(1000, "ema_cross_5m"), (0, "orb_15m"), (None, "orb_15m"), (0, None), (0, "nope")]]
    store.close()
    return clean(out)


# ---- expired option minutes ---------------------------------------------------------------------------------------

class FakeHist:
    def __init__(self, expiries):
        self.expiries = expiries

    def _json(self, path, params):
        lo, hi = date.fromisoformat(params["expiry_from"]), date.fromisoformat(params["expiry_to"])
        return {"data": [e.isoformat() for e in self.expiries if lo <= e <= hi]}

    def contracts(self, expiry, today):
        return {(k, kind): f"N{expiry:%m%d}{int(k)}{kind.value}" for k in (23000.0, 24000.0, 24500.0, 25000.0, 26500.0)
                for kind in (Kind.UPPER, Kind.LOWER)}

    def expired_candles(self, symbols, day, interval):
        return {s: [{"ts": 1700000000 + 60 * i, "o": 10 + i, "h": 11.5, "l": 9, "c": 10.25 + i, "v": i * 5}
                    for i in range(1 + len(s) % 3)] for s in symbols if not s.endswith("26500L")}


def option_fetch_section(tmp):
    expiries = [date(2025, 3, 27), date(2025, 4, 3), date(2025, 4, 9), date(2025, 4, 17), date(2026, 1, 6)]
    hist_ = FakeHist(expiries)
    ranges = [(date(2025, 3, 24), 22800.0, 23200.0), (date(2025, 4, 1), 24400.0, 24600.0),
              (date(2025, 4, 7), 24300.0, 24900.0), (date(2025, 4, 15), 24400.0, 24600.0)]
    folder = tmp / "opt"
    runs = [option_fetch.fetch_missing(hist_, ranges, folder, today=date(2025, 4, 18), limit=2, sleep=lambda s: None),
            option_fetch.fetch_missing(hist_, ranges, folder, today=date(2025, 4, 18), sleep=lambda s: None),
            option_fetch.fetch_missing(hist_, ranges, folder, today=date(2026, 2, 1), sleep=lambda s: None)]
    files = {}
    for f in sorted(folder.glob("*.csv.gz")):
        with gzip.open(f, "rt", newline="") as fh:
            files[f.name] = fh.read()
    return clean({"expiries": expiries, "ranges": ranges, "runs": runs, "files": files,
                  "index": (folder / "index.json").read_text(),
                  "expired": option_fetch.expired_expiries(hist_, date(2025, 4, 10), sleep=lambda s: None),
                  "complete": [[d.isoformat(), lo, hi, [p.isoformat() for p in picks]] for d, lo, hi, picks in
                               option_fetch.complete_days(ranges, expiries, {date(2025, 4, 1): 1})]})


# ---- the watchdog over the Python database ------------------------------------------------------------------------

def watchdog_section():
    db = DATA / "store_py.db"
    out = []
    for when in [at(DAY, 8, 0), at(DAY, 9, 20), at(DAY, 9, 40), at(DAY, 10, 25), at(DAY, 10, 27), at(DAY, 15, 45),
                 at(DAY, 15, 29), at(DAY + timedelta(days=1), 9, 50), at(DAY + timedelta(days=3), 11, 0),
                 at(DAY + timedelta(days=5), 11, 0)]:
        h = watchdog.check(db, when, cfg)
        out.append({"at": when.isoformat(), "ok": h.ok, "in_session": h.in_session, "reason": h.reason,
                    "last_capture": h.last_capture.isoformat() if h.last_capture else None,
                    "silence_minutes": h.silence_minutes})
    rules = watchdog.WatchdogRules(max_silence_minutes=3, grace_after_open_minutes=1)
    h = watchdog.check(db, at(DAY, 10, 25), cfg, rules)
    out.append({"at": "strict", "ok": h.ok, "in_session": h.in_session, "reason": h.reason,
                "last_capture": h.last_capture.isoformat() if h.last_capture else None,
                "silence_minutes": h.silence_minutes})
    return clean(out)


# ---- seeding from the shipped history -----------------------------------------------------------------------------

def seed_section(tmp):
    store = TelemetryStore(tmp / "seed.db", cfg)
    store.save_daily_bar(date(2024, 1, 2), 1, 2, 0.5, 1.5, source="own")
    store.save_daily_bar(date(2024, 1, 3), 1, 2, 0.5, 1.5, source="nse")
    store.save_global_cue(date(2024, 1, 4), "us_close", 1.0)
    first = seed_daily_bars(store)
    again = seed_daily_bars(store)
    ev = seed_events_and_cues(store)
    ev2 = seed_events_and_cues(store)
    bars = store.daily_bars()
    cues = store.conn.execute("SELECT day, value, ts, ts_local, source FROM global_cues ORDER BY day").fetchall()
    events = store.conn.execute("SELECT day, at, category, title, importance, source FROM events "
                                "ORDER BY day, title").fetchall()
    out = {"seeded": [first, again], "events_cues": [list(ev), list(ev2)], "bars_count": len(bars),
           "bars_head": bars[:3], "bars_tail": bars[-3:], "bar_2024_01_02": store.daily_bars(date(2024, 1, 2), date(2024, 1, 3)),
           "close_sum": sum(b["close"] for b in bars), "vix_count": sum(b["vix_close"] is not None for b in bars),
           "cues_count": len(cues), "cues_head": [list(c) for c in cues[:3]], "cue_sum": sum(c[1] for c in cues),
           "events_count": len(events), "events_head": [list(e) for e in events[:5]]}
    store.close()
    return clean(out)


def main():
    if len(sys.argv) > 2 and sys.argv[1] == "--read":
        store = TelemetryStore(sys.argv[2], cfg)
        print(json.dumps(reads(store)))
        store.close()
        return
    import tempfile

    out_path = Path(sys.argv[1]) if len(sys.argv) > 1 else DATA / "store.json"
    DATA.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as t:
        tmp = Path(t)
        out = {"telemetry": telemetry_section(), "collector": collector_section(tmp), "imports": imports_section(tmp),
               "news": news_section(tmp), "history": history_section(tmp), "minute": minute_section(),
               "chart": chart_section(tmp), "option_fetch": option_fetch_section(tmp), "watchdog": watchdog_section(),
               "seed": seed_section(tmp)}
    for suffix in ("-wal", "-shm"):
        Path(str(DATA / "store_py.db") + suffix).unlink(missing_ok=True)
    out_path.write_text(json.dumps(clean(out)))
    print(f"wrote {out_path} ({out_path.stat().st_size:,} bytes) and {DATA / 'store_py.db'}")


if __name__ == "__main__":
    os.environ.setdefault("TZ", "UTC")
    main()
