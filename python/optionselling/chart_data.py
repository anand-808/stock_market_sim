"""Nifty 1-minute bars for the Charts page, kept in the desk database.

The bars come from INDstocks' 1-minute candles while its daily token is valid; a finished day is stored in the
table `chart_bars` and never fetched again, today is fetched again at most every 20 seconds. Without a token
the page still gets whatever is stored, and for days with nothing stored, 1-minute bars built from the desk's
own recorded spot ticks. The page computes the indicators itself (charts.js), so the server only sends bars.

Algo trades (entries and exits, book and shadow) are sent with the bars as markers, the open trades' stops and
targets as levels, and on request one rule's backtest trades over the same days (trained/algo_backtest_trades.json,
written by tools/export_playbook.py).
"""
from __future__ import annotations

import json
import logging
import sqlite3
import time as _time
from datetime import date, datetime
from pathlib import Path
from typing import Callable

from .clock import market_zone, now_local, previous_trading_days, session_bounds
from .config import DEFAULT, Settings

log = logging.getLogger(__name__)

SCHEMA = """
CREATE TABLE IF NOT EXISTS chart_bars (
    symbol TEXT NOT NULL,
    ts INTEGER NOT NULL,
    o REAL, h REAL, l REAL, c REAL,
    PRIMARY KEY (symbol, ts)
);
"""
BACKTEST_TRADES = Path(__file__).resolve().parent / "trained" / "algo_backtest_trades.json"
NIFTY_CODE = "NIDX_40000001"
VIX_CODE = "NIDX_40000107"
FULL_DAY = 370                 # a stored day with at least this many 1-minute bars counts as complete
TODAY_REFRESH_SECONDS = 20.0
PAST_RETRY_SECONDS = 1800.0    # a past day the download left short is asked for again after this long, not every minute
LINKS = {
    "groww": "https://groww.in/charts/indices/nifty",
    "groww_options": "https://groww.in/options/nifty",
    "tradingview": "https://www.tradingview.com/chart/?symbol=NSE%3ANIFTY",
}


class ChartBars:
    """Bars of one series (Nifty 1-minute by default; India VIX 5-minute for the algo), stored by symbol.

    `lock` (the desk's) is held only around database work, never during a download."""

    def __init__(self, conn: sqlite3.Connection, feed_getter: Callable[[], object | None], cfg: Settings = DEFAULT,
                 holidays=frozenset(), symbol: str = "NIFTY", code: str = NIFTY_CODE, interval: int = 1, lock=None):
        self.conn = conn
        self.feed_getter = feed_getter
        self.cfg = cfg
        self.holidays = holidays
        self.symbol, self.code, self.interval = symbol, code, int(interval)
        self.full_day = FULL_DAY // self.interval
        self.lock = lock if lock is not None else _NoLock()
        self._today_fetched = 0.0
        self._past_tried: dict[date, float] = {}    # past day -> when its download last came back short
        self._complete: dict[date, list[tuple]] = {}  # complete past days, kept in memory (they no longer change)
        with self.lock, self.conn:
            self.conn.executescript(SCHEMA)

    def _window(self, day: date) -> tuple[int, int]:
        open_dt, close_dt = session_bounds(day, self.cfg)
        return int(open_dt.timestamp()), int(close_dt.timestamp())

    def stored(self, day: date) -> list[tuple]:
        lo, hi = self._window(day)
        with self.lock:
            rows = self.conn.execute("SELECT ts, o, h, l, c FROM chart_bars WHERE symbol = ? AND ts >= ? AND ts < ? "
                                     "ORDER BY ts", (self.symbol, lo, hi)).fetchall()
        return [tuple(r) for r in rows]

    def _fetch(self, day: date) -> int:
        feed = self.feed_getter()
        if feed is None:
            return 0
        from .history_days import IndstocksHistory
        try:
            got = IndstocksHistory(feed, self.cfg).candles([self.code], day, self.interval).get(self.code) or []
        except Exception as err:
            log.info("%s bars for %s not fetched: %s", self.symbol, day, err)
            return 0
        rows = [(self.symbol, int(c["ts"]), c.get("o"), c.get("h"), c.get("l"), c.get("c")) for c in got
                if c.get("ts") is not None and c.get("c")]
        lo, hi = self._window(day)
        rows = [r for r in rows if lo <= r[1] < hi]
        with self.lock, self.conn:
            self.conn.executemany("INSERT OR REPLACE INTO chart_bars (symbol, ts, o, h, l, c) VALUES (?, ?, ?, ?, ?, ?)",
                                  rows)
        return len(rows)

    def _from_ticks(self, day: date) -> list[tuple]:
        if self.symbol != "NIFTY" or self.interval != 1:
            return []
        lo, hi = self._window(day)
        try:
            with self.lock:
                ticks = self.conn.execute("SELECT ts, spot FROM market_ticks WHERE ts >= ? AND ts < ? AND spot > 0 "
                                          "ORDER BY ts", (lo, hi)).fetchall()
        except sqlite3.Error:
            return []
        bars: dict[int, list[float]] = {}
        for ts, spot in ticks:
            m = int(ts) // 60 * 60
            b = bars.get(m)
            if b is None:
                bars[m] = [spot, spot, spot, spot]
            else:
                b[1], b[2], b[3] = max(b[1], spot), min(b[2], spot), spot
        return [(m, *v) for m, v in sorted(bars.items())]

    def days(self, count: int, now: datetime) -> list[date]:
        today = now.date()
        past = previous_trading_days(today, count, self.holidays)
        days = sorted(d for d in past if d < today)
        if today.weekday() < 5 and today not in self.holidays and now >= session_bounds(today, self.cfg)[0]:
            days.append(today)
        return days[-count:]

    def series(self, count: int = 5, now: datetime | None = None) -> tuple[list[tuple], set[str]]:
        """(bars of the last `count` sessions as (ts, o, h, l, c), the sources they came from)."""
        now = now or now_local(self.cfg)
        out, sources = [], set()
        wanted = self.days(count, now)
        for day in list(self._complete):
            if day not in wanted:
                del self._complete[day]
        for day in wanted:
            is_today = day == now.date()
            have = self._complete.get(day) if not is_today else None
            if have is not None:
                sources.add("indstocks")
                out.extend(have)
                continue
            have = self.stored(day)
            clock = _time.monotonic()
            stale = is_today and clock - self._today_fetched > TODAY_REFRESH_SECONDS
            retry = not is_today and clock - self._past_tried.get(day, -PAST_RETRY_SECONDS) >= PAST_RETRY_SECONDS
            if len(have) < self.full_day and (stale or retry):
                if is_today:
                    self._today_fetched = clock
                if self._fetch(day):
                    have = self.stored(day)
                if not is_today and len(have) < self.full_day:
                    self._past_tried[day] = clock
            if not is_today and len(have) >= self.full_day:
                self._complete[day] = have
                self._past_tried.pop(day, None)
            if have:
                sources.add("indstocks")
            else:
                have = self._from_ticks(day)
                if have:
                    sources.add("desk ticks")
            out.extend(have)
        return out, sources

    def bars(self, count: int = 5, now: datetime | None = None, rule: str | None = None) -> dict:
        count = max(1, min(int(count), 30))
        out, sources = self.series(count, now)
        since = out[0][0] if out else None
        markers = self.markers(since)
        names, built, tested = backtest_trades(since, rule)
        zone = market_zone(self.cfg)
        return {"symbol": "NIFTY 50", "bars": [[t, o, h, l, c] for t, o, h, l, c in out],
                "source": ", ".join(sorted(sources)) or "none", "tz_offset_seconds": int(
                    datetime.now(zone).utcoffset().total_seconds()) if zone else 19800,
                "markers": markers, "levels": self.levels(), "links": LINKS,
                "backtest_rules": names, "backtest_built": built, "backtest": tested,
                "note": ("Bars come from INDstocks while its token is valid; set it in Settings to fill missing days."
                         if "indstocks" not in sources else "")}

    def markers(self, since: int | None) -> list[dict]:
        """Entries and exits of the algo's paper trades (book and shadow) since `since` (epoch seconds)."""
        if since is None:
            return []
        try:
            with self.lock:
                rows = self.conn.execute(
                    "SELECT entry_ts, exit_ts, side, source, net, shadow, reason, trade, strike, kind FROM algo_trades "
                    "WHERE entry_ts >= ? ORDER BY entry_ts", (since,)).fetchall()
        except sqlite3.Error:
            return []
        out = []
        for entry_ts, exit_ts, side, rule, net, shadow, reason, trade, strike, kind in rows:
            what = f"{trade} {int(strike or 0)} {kind}"
            out.append({"time": int(entry_ts), "kind": "entry", "side": int(side), "shadow": bool(shadow),
                        "text": f"{rule} {what}"})
            if exit_ts:
                out.append({"time": int(exit_ts), "kind": "exit", "side": int(side), "shadow": bool(shadow),
                            "text": f"{rule} {reason or ''} {'+' if (net or 0) >= 0 else ''}{round(net or 0)}"})
        return out

    def levels(self) -> list[dict]:
        """Nifty stop and target of each open algo trade (the stop moves when it trails)."""
        try:
            with self.lock:
                rows = self.conn.execute("SELECT source, shadow, side, stop, target, moved FROM algo_trades "
                                         "WHERE status = 'open' ORDER BY id").fetchall()
        except sqlite3.Error:
            return []
        return [{"source": r[0], "shadow": bool(r[1]), "side": int(r[2]), "stop": r[3], "target": r[4],
                 "trailing": bool(r[5])} for r in rows]


_BT_CACHE: dict = {"mtime": None, "data": None}


def backtest_trades(since: int | None, rule: str | None, path: Path = BACKTEST_TRADES):
    """(rules with backtest trades, when the file was built, `rule`'s trades entered at or after `since`)."""
    try:
        mtime = path.stat().st_mtime
    except OSError:
        return [], None, []
    if _BT_CACHE["mtime"] != mtime or _BT_CACHE.get("path") != str(path):
        try:
            _BT_CACHE.update(mtime=mtime, path=str(path), data=json.loads(path.read_text(encoding="utf-8")))
        except (OSError, ValueError):
            return [], None, []
    data = _BT_CACHE["data"] or {}
    trades = data.get("trades") or {}
    names = sorted(trades)
    if not rule or since is None or rule not in trades:
        return names, data.get("built"), []
    cols = data.get("columns") or []
    rows = [dict(zip(cols, t)) for t in trades[rule]]
    return names, data.get("built"), [t for t in rows if int(t.get("entry", 0)) >= since]


class _NoLock:
    def __enter__(self):
        return self

    def __exit__(self, *exc):
        return False
