"""Real 1-minute prices of expired Nifty options from INDstocks, one gzip CSV per trading day (Phase 0.3).

For each trading day: every strike from the day's low - PAD to its high + PAD, calls and puts, of the day's
EXPIRIES nearest expiries. A day is fetched only once all of those expiries have expired (INDstocks serves
expired contracts' candles), so a written day is complete; index.json records how many expiries each file
holds, and a file written with fewer (an earlier fetch) is fetched again once it can be completed.

The desk server runs OptionMinutesAuto after the close in its background beat, with the INDstocks token the
desk already has (nothing is printed but counts). tools/pull_option_minutes.py copies new files to the laptop
(Downloads/optionselling_training_data/options_1m_raw) and merges them into data/options_1m (option_store).
"""
from __future__ import annotations

import csv
import gzip
import json
import logging
import os
import threading
import time as _time
from datetime import date, datetime, time, timedelta
from pathlib import Path
from typing import Callable

from .clock import localize, now_local
from .config import DEFAULT, Settings

log = logging.getLogger(__name__)

FIRST_DAY = date(2025, 3, 24)      # INDstocks' expired-contract candles start about here
PAD = 750.0                        # Nifty points beyond the day's range
EXPIRIES = 2                       # the nearest expiries on or after the day
PAUSE = 0.3                        # seconds between requests
DAYS_PER_RUN = 25                  # a run stays short; the next day's run continues
RUN_AFTER = time(16, 5)
HEADER = ("expiry", "strike", "kind", "ts", "open", "high", "low", "close", "volume")


def _retry(fn: Callable, *args, pause: float = PAUSE, sleep=_time.sleep):
    for attempt in range(5):
        try:
            out = fn(*args)
            sleep(pause)
            return out
        except Exception as err:            # network, 429, 5xx: back off and try again
            if attempt == 4:
                raise
            text = str(err)
            sleep(3 * (attempt + 1) + (20 if "429" in text else 0))
    return None


def expired_expiries(hist, today: date, sleep=_time.sleep) -> list[date]:
    """Every Nifty expiry INDstocks lists as expired, before `today`."""
    out: set[date] = set()
    for year in range(FIRST_DAY.year, today.year + 1):
        to = min(date(year, 12, 31), today)
        got = _retry(hist._json, "/market/instruments/expired/expiries",
                     {"underlying": "NIFTY", "segment": "DERIVATIVE", "expiry_from": f"{year}-01-01",
                      "expiry_to": to.isoformat()}, sleep=sleep)
        out |= {date.fromisoformat(str(x)[:10]) for x in ((got or {}).get("data") or [])}
    return sorted(e for e in out if e < today)


def complete_days(ranges: list[tuple[date, float, float]], expired: list[date], have: dict[date, int],
                  expiries: int = EXPIRIES) -> list[tuple[date, float, float, list[date]]]:
    """Days to fetch now: not stored with all their expiries, and every one of those expiries has expired."""
    out = []
    for day, lo, hi in ranges:
        if have.get(day, 0) >= expiries:
            continue
        picks = [e for e in expired if e >= day][:expiries]
        if len(picks) < expiries:           # the nearest expiries are still trading: later
            continue
        out.append((day, lo, hi, picks))
    return out


def fetch_day(hist, day: date, lo: float, hi: float, picks: list[date], cache: dict, today: date,
              pad: float = PAD, sleep=_time.sleep) -> list[tuple]:
    lines = []
    for exp in picks:
        if exp not in cache:
            cache[exp] = _retry(hist.contracts, exp, today, sleep=sleep)
        want = {sym: (k, kind) for (k, kind), sym in cache[exp].items() if lo - pad <= k <= hi + pad}
        if not want:
            continue
        got = _retry(hist.expired_candles, list(want), day, 1, sleep=sleep) or {}
        for sym, candles in got.items():
            k, kind = want.get(sym, (None, None))
            if k is None:
                continue
            for c in candles:
                lines.append((exp.isoformat(), k, getattr(kind, "value", kind), c.get("ts"), c.get("o"), c.get("h"),
                              c.get("l"), c.get("c"), c.get("v")))
    return lines


def write_day(path: Path, lines: list[tuple]) -> None:
    tmp = path.with_suffix(".tmp")
    with gzip.open(tmp, "wt", newline="") as fh:
        w = csv.writer(fh)
        w.writerow(HEADER)
        w.writerows(lines)
    os.replace(tmp, path)


def _expiries_in(path: Path) -> int:
    with gzip.open(path, "rt", newline="") as fh:
        r = csv.reader(fh)
        next(r, None)
        return len({row[0] for row in r if row})


def day_index(folder: Path) -> dict[date, int]:
    """Day -> expiries in its file; files from before the index are read once and added."""
    path = folder / "index.json"
    try:
        raw = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        raw = {}
    idx = {date.fromisoformat(k): int(v) for k, v in raw.items()}
    changed = False
    for f in folder.glob("*.csv.gz"):
        d = date.fromisoformat(f.name[:10])
        if d not in idx:
            idx[d] = _expiries_in(f)
            changed = True
    if changed:
        save_index(folder, idx)
    return idx


def save_index(folder: Path, idx: dict[date, int]) -> None:
    tmp = folder / "index.tmp"
    tmp.write_text(json.dumps({d.isoformat(): n for d, n in sorted(idx.items())}, indent=0), encoding="utf-8")
    os.replace(tmp, folder / "index.json")


def fetch_missing(hist, ranges: list[tuple[date, float, float]], folder: Path, today: date,
                  limit: int | None = DAYS_PER_RUN, sleep=_time.sleep) -> dict:
    """Fetch the days that can be completed now (oldest first, at most `limit`). Returns counts only."""
    folder.mkdir(parents=True, exist_ok=True)
    idx = day_index(folder)
    expired = expired_expiries(hist, today, sleep=sleep)
    todo = complete_days(ranges, expired, idx)
    cache: dict = {}
    done = rows = 0
    for day, lo, hi, picks in todo[:limit] if limit else todo:
        lines = fetch_day(hist, day, lo, hi, picks, cache, today, sleep=sleep)
        write_day(folder / f"{day.isoformat()}.csv.gz", lines)
        idx[day] = len({ln[0] for ln in lines}) if lines else len(picks)
        save_index(folder, idx)
        done += 1
        rows += len(lines)
    return {"days": done, "candles": rows, "waiting": len(todo) - done, "stored": len(idx)}


class OptionMinutesAuto:
    """After the close, in the desk server's background beat: fetch the option days that can be completed."""

    def __init__(self, cfg: Settings = DEFAULT, clock=None):
        self.cfg = cfg
        self.clock = clock or (lambda: now_local(cfg))
        self.status: dict = {}
        self._done: date | None = None
        self._busy = threading.Lock()

    def folder(self, state) -> Path:
        return Path(getattr(state, "db_path", "data/desk.db")).resolve().parent / "expired_1m" / "days"

    def tick(self, state) -> None:
        if state.sim is None or not getattr(state, "background", False) or self._busy.locked():
            return
        now = localize(self.clock(), self.cfg)
        if now.time() < RUN_AFTER or self._done == now.date():
            return
        feed = state._history_feed()
        if feed is None:                         # no valid INDstocks token now: try at a later beat
            return
        self._done = now.date()
        threading.Thread(target=self.run, args=(state, feed, now), name="option-minutes", daemon=True).start()

    def run(self, state, feed, now: datetime, sleep=_time.sleep) -> dict:
        from .history_days import IndstocksHistory
        with self._busy:
            try:
                store = state.sim.store
                with state.lock:
                    rows = store.daily_bars(start=FIRST_DAY, end=now.date() - timedelta(days=1))
                ranges = [(date.fromisoformat(str(r["day"])[:10]), float(r["low"]), float(r["high"])) for r in rows]
                res = fetch_missing(IndstocksHistory(feed, self.cfg), ranges, self.folder(state), now.date(),
                                    sleep=sleep)
                self.status = dict(res, at=now.isoformat(timespec="seconds"))
                log.info("option minutes: %(days)s days, %(candles)s candles fetched, %(waiting)s waiting, "
                         "%(stored)s stored", res)
            except Exception as err:
                self.status = {"error": str(err)[:200], "at": now.isoformat(timespec="seconds")}
                log.warning("option minutes not fetched: %s", err)
            return self.status
