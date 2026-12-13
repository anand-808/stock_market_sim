"""Trained models and the real history they were trained on, shipped with the code.

* nifty_vix_daily.csv: Nifty 50 daily open, high, low and close with the India VIX close, from 3 Mar 2008
  (broker daily candles; built and refreshed with tools/merge_daily_history.py). The desk copies it into
  its daily_bars table when it starts (seed_daily_bars), so every model fitted on the stored history uses
  real days, on the laptop and on the server alike.
* <name>.json: one file per trained model, written by `python -m optionselling.cli train <name>`. Each file
  says what it is ("kind"), the history it was fitted on, its fitted numbers and its validation scores.
  README.md lists them.

Everything here is plain CSV and JSON (no pickle), so a file can be read, diffed and reviewed in git.
"""
from __future__ import annotations

import csv
import json
import math
from pathlib import Path

from ..underlyings import ACTIVE as _U

HERE = Path(__file__).resolve().parent          # shared files (events, overseas closes)
MODELS = _U.trained_dir                         # this underlying's model files (trained/ for Nifty)
HISTORY_CSV = _U.history_csv
HISTORY_SOURCE = "kite"


def model_path(name: str) -> Path:
    return MODELS / f"{name}.json"


def load_model_json(name: str) -> dict | None:
    """The stored file of a trained model, or None when it has not been trained."""
    path = model_path(name)
    if not path.exists():
        return None
    return json.loads(path.read_text(encoding="utf-8"))


def save_model_json(name: str, payload: dict) -> Path:
    path = model_path(name)
    path.write_text(json.dumps(payload, indent=1, default=_json_default) + "\n", encoding="utf-8")
    return path


def _json_default(value):
    if hasattr(value, "item"):          # numpy scalars
        value = value.item()
    if hasattr(value, "tolist"):        # numpy arrays
        return value.tolist()
    if isinstance(value, float) and not math.isfinite(value):
        return None
    raise TypeError(f"cannot store {type(value).__name__}")


def history_bars(path: Path = HISTORY_CSV) -> list[dict]:
    """The shipped history as daily bar dicts (vix_close None where the day has no VIX close)."""
    if not path.exists():
        return []
    out = []
    with open(path, newline="", encoding="utf-8") as fh:
        for r in csv.DictReader(fh):
            out.append({"day": r["day"], "open": float(r["open"]), "high": float(r["high"]), "low": float(r["low"]),
                        "close": float(r["close"]),
                        "vix_close": float(r["vix_close"]) if r.get("vix_close") not in (None, "") else None,
                        "source": HISTORY_SOURCE})
    return out


def seed_daily_bars(store, path: Path = HISTORY_CSV) -> int:
    """Copy the shipped history into a store's daily_bars. A day the store already has from an import
    stays as it is; a day it only built from its own snapshots ("own") is replaced by the shipped bar,
    which has the true high and low. Returns the number of days added or replaced."""
    bars = history_bars(path)
    if not bars:
        return 0
    conn = store.conn
    have = {r[0]: r[1] for r in conn.execute("SELECT day, source FROM daily_bars")}
    rows = [(b["day"], b["open"], b["high"], b["low"], b["close"], b["vix_close"], b["source"])
            for b in bars if b["day"] not in have or have[b["day"]] == "own"]
    if rows:
        with conn:
            conn.executemany("INSERT OR REPLACE INTO daily_bars (day, open, high, low, close, vix_close, source) "
                             "VALUES (?, ?, ?, ?, ?, ?, ?)", rows)
    return len(rows)


# ---- overseas indexes and the event calendar (tools/fetch_market_history.py) ------------------------

GLOBAL_CSV = HERE / "global_daily.csv"
EVENTS_CSV = HERE / "events_history.csv"


def global_daily(path: Path = GLOBAL_CSV) -> list[dict]:
    """Overseas closes by the exchange's own date: spx, ndx, us_vix, nikkei (None where missing)."""
    if not path.exists():
        return []
    with open(path, newline="", encoding="utf-8") as fh:
        return [{"day": r["day"], **{k: float(v) if v not in (None, "") else None for k, v in r.items() if k != "day"}}
                for r in csv.DictReader(fh)]


def history_cues(days, path: Path = GLOBAL_CSV) -> dict[str, dict]:
    """{indian_day: {"us_close": level}}: the S&P 500 close of the last US session dated before that Indian day,
    which is what is known at its close (a US session ends at 01:30-02:30 IST the next morning)."""
    import bisect

    us = [(r["day"], r["spx"]) for r in global_daily(path) if r.get("spx")]
    us_days = [d for d, _ in us]
    out = {}
    for day in days:
        i = bisect.bisect_left(us_days, str(day)[:10]) - 1
        if i >= 0:
            out[str(day)[:10]] = {"us_close": us[i][1]}
    return out


def history_events(path: Path = EVENTS_CSV) -> list:
    """The shipped calendar of scheduled market events (FOMC, RBI policy, Union Budget, election results)."""
    from ..model import Event

    if not path.exists():
        return []
    with open(path, newline="", encoding="utf-8") as fh:
        return [Event(day=r["day"], category=r["category"], title=r["title"], importance=int(r["importance"]),
                      at=r["at"] or None, source=r["source"]) for r in csv.DictReader(fh)]


def seed_events_and_cues(store) -> tuple[int, int]:
    """Copy the shipped event calendar into a store's events (existing rows stay) and the US close known at each
    stored day's close into its global_cues (a cue the desk recorded itself stays). Returns (events, cues) added."""
    before = store.conn.execute("SELECT COUNT(*) FROM events").fetchone()[0]
    for e in history_events():
        store.add_event(e)
    events = store.conn.execute("SELECT COUNT(*) FROM events").fetchone()[0] - before
    days = [r[0] for r in store.conn.execute("SELECT day FROM daily_bars")]
    have = {r[0] for r in store.conn.execute("SELECT day FROM global_cues WHERE name = 'us_close'")}
    rows = [(d, c["us_close"]) for d, c in history_cues(days).items() if d not in have]
    if rows:
        with store.conn:
            store.conn.executemany(
                "INSERT OR IGNORE INTO global_cues (day, name, value, ts, ts_local, source) "
                "VALUES (?, 'us_close', ?, 0, '', 'yahoo history')", rows)
    return events, len(rows)
