"""Step 1: data logger.

Keeps every snapshot, market tick, event and simulator trade in the SQLite so any model can
be trained or replayed later:

* validate_frame flags bad snapshots (crossed quotes, negative values, stale repeats, ...).
* TelemetryStore saves frames, ticks, events, daily bars and simulator trades with every SL or
  target change, and rebuilds the option chain at any past minute (replay_chain).
* gap_report / coverage / clean_streak check the "10 trading days with no gaps" criterion.
* Collector captures on a fixed grid during market hours plus one end-of-day snapshot, and
  tags the carry-trade snapshots: one near the close and one in the first minutes after the open.
* Daily open, high, low and close of Nifty from our own snapshots, global cues (GIFT Nifty,
  US market close) and the gap between two sessions, for carry-trade decisions.
* A trade journal for the simulator: every action with its details.
* NSE end-of-day importers fill past daily history from CSV files.
"""
from __future__ import annotations

import csv
import json
import logging
import math
import time as _wallclock
from dataclasses import dataclass, field
from datetime import date, datetime, timedelta
from pathlib import Path

from .backends import PARQUET_SUFFIX, parquet_available, open_sqlite, write_parquet
from .clock import (
    capture_grid,
    day_bounds,
    is_operating_day,
    previous_operating_day,
    localize,
    now_local,
    trading_days,
    previous_trading_days,
    session_bounds,
    slot_start,
)
from .config import DEFAULT, Settings
from .model import Event, Kind, ChainFrame, ChainRow, as_float, finite

log = logging.getLogger(__name__)

CAPTURE_KINDS = ("intraday", "eod", "import", "pre_close", "post_open")
SESSION_KINDS = ("intraday", "pre_close", "post_open")  # snapshots taken during market hours
GLOBAL_CUES = ("gift_nifty", "us_close")

SCHEMA = """
CREATE TABLE IF NOT EXISTS snapshots (
    capture_id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts INTEGER NOT NULL,
    ts_local TEXT NOT NULL,
    kind TEXT NOT NULL,
    spot REAL,
    futures REAL,
    vix REAL,
    source TEXT,
    row_count INTEGER NOT NULL,
    flags TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS ix_snapshots_ts ON snapshots (ts);

CREATE TABLE IF NOT EXISTS chain_rows (
    capture_id INTEGER NOT NULL REFERENCES snapshots (capture_id),
    expiry TEXT NOT NULL,
    strike REAL NOT NULL,
    kind TEXT NOT NULL,
    ltp REAL,
    bid REAL,
    ask REAL,
    bid_qty REAL,
    ask_qty REAL,
    volume REAL,
    oi REAL,
    iv REAL,
    PRIMARY KEY (capture_id, expiry, strike, kind)
);
CREATE INDEX IF NOT EXISTS ix_chain_rows_option ON chain_rows (expiry, strike, kind);

CREATE TABLE IF NOT EXISTS market_ticks (
    ts INTEGER NOT NULL,
    ts_local TEXT NOT NULL,
    spot REAL,
    futures REAL,
    vix REAL,
    source TEXT
);
CREATE INDEX IF NOT EXISTS ix_market_ticks_ts ON market_ticks (ts);

CREATE TABLE IF NOT EXISTS events (
    event_id INTEGER PRIMARY KEY AUTOINCREMENT,
    day TEXT NOT NULL,
    at TEXT,
    category TEXT NOT NULL,
    title TEXT NOT NULL,
    importance INTEGER NOT NULL DEFAULT 1,
    source TEXT,
    UNIQUE (day, category, title)
);

CREATE TABLE IF NOT EXISTS daily_bars (
    day TEXT PRIMARY KEY,
    open REAL,
    high REAL,
    low REAL,
    close REAL,
    vix_close REAL,
    source TEXT
);

CREATE TABLE IF NOT EXISTS sim_trades (
    trade_id TEXT PRIMARY KEY,
    opened_ts INTEGER NOT NULL,
    opened_local TEXT NOT NULL,
    strategy TEXT NOT NULL,
    legs TEXT NOT NULL,
    entry_premium REAL,
    sl REAL,
    target REAL,
    market_state TEXT,
    status TEXT NOT NULL DEFAULT 'open',
    closed_ts INTEGER,
    closed_local TEXT,
    exit_reason TEXT,
    exit_value REAL,
    gd REAL,
    exit_state TEXT
);

CREATE TABLE IF NOT EXISTS sim_trade_changes (
    change_id INTEGER PRIMARY KEY AUTOINCREMENT,
    trade_id TEXT NOT NULL REFERENCES sim_trades (trade_id),
    ts INTEGER NOT NULL,
    ts_local TEXT NOT NULL,
    field TEXT NOT NULL,
    old_value REAL,
    new_value REAL,
    reason TEXT,
    market_state TEXT
);

CREATE TABLE IF NOT EXISTS global_cues (
    day TEXT NOT NULL,
    name TEXT NOT NULL,
    value REAL,
    ts INTEGER NOT NULL,
    ts_local TEXT NOT NULL,
    source TEXT,
    PRIMARY KEY (day, name)
);

CREATE TABLE IF NOT EXISTS sim_journal (
    action_id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts INTEGER NOT NULL,
    ts_local TEXT NOT NULL,
    trade_id TEXT,
    action TEXT NOT NULL,
    detail TEXT
);

CREATE TABLE IF NOT EXISTS collector_log (
    ts INTEGER NOT NULL,
    ts_local TEXT NOT NULL,
    level TEXT NOT NULL,
    message TEXT NOT NULL
);
"""


def _db(value):
    """SQLite value for a float: NULL for NaN or None."""
    if value is None:
        return None
    value = float(value)
    return None if math.isnan(value) else value


def _num(value) -> float:
    return math.nan if value is None else float(value)


def _signature(frame: ChainFrame) -> tuple:
    content = sorted(
        (r.expiry.isoformat(), r.strike, r.kind.value, r.ltp if finite(r.ltp) else -1.0, r.oi, r.volume)
        for r in frame.rows
    )
    return (frame.spot if finite(frame.spot) else -1.0, tuple(content))


# --------------------------------------------------------------------------------------------
# Validation
# --------------------------------------------------------------------------------------------


def validate_frame(frame: ChainFrame, cfg: Settings = DEFAULT, prev: ChainFrame | None = None) -> list[str]:
    """Data-quality flags for a snapshot. An empty list means the frame looks clean."""
    flags: list[str] = []
    if not frame.rows:
        flags.append("empty")
    if not (finite(frame.spot) and frame.spot > 0):
        flags.append("spot_missing")

    hits = {
        "duplicate_rows": False,
        "negative_price": False,
        "crossed_quote": False,
        "negative_count": False,
        "no_price": False,
    }
    seen = set()
    for r in frame.rows:
        if r.key() in seen:
            hits["duplicate_rows"] = True
        seen.add(r.key())
        if r.ltp < 0 or r.bid < 0 or r.ask < 0:
            hits["negative_price"] = True
        if r.bid > 0 and r.ask > 0 and r.bid > r.ask:
            hits["crossed_quote"] = True
        if r.oi < 0 or r.volume < 0 or r.bid_qty < 0 or r.ask_qty < 0:
            hits["negative_count"] = True
        if not finite(r.mid()):
            hits["no_price"] = True
    flags.extend(name for name, hit in hits.items() if hit)

    if frame.rows:
        expiry = frame.nearest_expiry() or frame.expiries()[0]
        if len(frame.strikes(expiry)) < cfg.min_strikes_per_frame:
            flags.append("few_strikes")
    if prev is not None and frame.rows and prev.rows and _signature(frame) == _signature(prev):
        flags.append("stale")
    return flags


# --------------------------------------------------------------------------------------------
# Store
# --------------------------------------------------------------------------------------------


@dataclass
class ReplayResult:
    frame: ChainFrame
    capture_id: int
    kind: str
    staleness_seconds: float
    flags: list[str] = field(default_factory=list)


@dataclass
class GapReport:
    day: date
    expected: int
    captured: int
    gaps: list[tuple[datetime, datetime]]
    eod_present: bool
    flagged: int

    @property
    def ok(self) -> bool:
        return not self.gaps and self.eod_present

    def text(self) -> str:
        state = "ok" if self.ok else "GAPS"
        lines = [
            f"{self.day} {state}: {self.captured}/{self.expected} intraday snapshots, "
            f"end-of-day {'yes' if self.eod_present else 'no'}, flagged {self.flagged}"
        ]
        for a, b in self.gaps:
            lines.append(f"  gap {a:%H:%M} -> {b:%H:%M} ({(b - a).total_seconds() / 60:.0f} min)")
        return "\n".join(lines)


class TelemetryStore:
    """SQLite-backed store for snapshots, ticks, events, daily bars and simulator trades."""

    def __init__(self, path: str | Path | None = None, cfg: Settings = DEFAULT, shared: bool = False):
        self.cfg = cfg
        self.path = str(path or cfg.sqlite_path)
        self.conn = open_sqlite(self.path, shared=shared)
        self.conn.executescript(SCHEMA)
        self._align_chain_columns()
        self._last_intraday: ChainFrame | None = None

    CHAIN_COLUMNS = ("capture_id", "expiry", "strike", "kind", "ltp", "bid", "ask", "bid_qty",
                      "ask_qty", "volume", "oi", "iv")

    def _align_chain_columns(self) -> None:
        """A SQLite written under other column names for the queue quantities is brought to the
        current names, column by column in schema sequence, so its stored rows stay readable."""
        cols = [r[1] for r in self.conn.execute("PRAGMA table_info(chain_rows)").fetchall()]
        if len(cols) != len(self.CHAIN_COLUMNS):
            return
        with self.conn:
            for have, want in zip(cols, self.CHAIN_COLUMNS):
                if have != want and want not in cols:
                    self.conn.execute(f'ALTER TABLE chain_rows RENAME COLUMN "{have}" TO "{want}"')

    def close(self) -> None:
        self.conn.close()

    def _stamp(self, ts: datetime | None) -> tuple[int, str]:
        ts = localize(ts or now_local(self.cfg), self.cfg)
        return int(ts.timestamp()), ts.isoformat()

    # ---- snapshots --------------------------------------------------------------------

    def save_frame(self, frame: ChainFrame, kind: str = "intraday") -> int:
        """Store a full snapshot (always, even when flagged) and return its capture id."""
        if kind not in CAPTURE_KINDS:
            raise ValueError(f"kind must be one of {CAPTURE_KINDS}")
        prev = self._last_intraday if kind in SESSION_KINDS else None
        flags = validate_frame(frame, self.cfg, prev)
        ts, ts_local = self._stamp(frame.ts)
        unique = {r.key(): r for r in frame.rows}
        with self.conn:
            cur = self.conn.execute(
                "INSERT INTO snapshots (ts, ts_local, kind, spot, futures, vix, source, row_count, flags) "
                "VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                (ts, ts_local, kind, _db(frame.spot), _db(frame.futures), _db(frame.vix), frame.source,
                 len(frame.rows), ",".join(flags)),
            )
            capture_id = int(cur.lastrowid)
            self.conn.executemany(
                "INSERT INTO chain_rows (capture_id, expiry, strike, kind, ltp, bid, ask, bid_qty, "
                "ask_qty, volume, oi, iv) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                [
                    (capture_id, r.expiry.isoformat(), r.strike, r.kind.value, _db(r.ltp), _db(r.bid),
                     _db(r.ask), _db(r.bid_qty), _db(r.ask_qty), _db(r.volume), _db(r.oi), _db(r.iv))
                    for r in unique.values()
                ],
            )
            self.conn.execute(
                "INSERT INTO market_ticks (ts, ts_local, spot, futures, vix, source) VALUES (?, ?, ?, ?, ?, ?)",
                (ts, ts_local, _db(frame.spot), _db(frame.futures), _db(frame.vix), frame.source),
            )
        if kind in SESSION_KINDS:
            self._last_intraday = frame
        if flags:
            log.warning("snapshot %s flagged: %s", capture_id, ",".join(flags))
        return capture_id

    def load_frame(self, capture_id: int) -> ChainFrame:
        head = self.conn.execute("SELECT * FROM snapshots WHERE capture_id = ?", (capture_id,)).fetchone()
        if head is None:
            raise KeyError(capture_id)
        rows = [
            ChainRow(
                expiry=r["expiry"], strike=r["strike"], kind=r["kind"], ltp=_num(r["ltp"]), bid=_num(r["bid"]),
                ask=_num(r["ask"]), bid_qty=_num(r["bid_qty"]), ask_qty=_num(r["ask_qty"]),
                volume=_num(r["volume"]), oi=_num(r["oi"]), iv=_num(r["iv"]),
            )
            for r in self.conn.execute("SELECT * FROM chain_rows WHERE capture_id = ?", (capture_id,))
        ]
        return ChainFrame(
            ts=datetime.fromisoformat(head["ts_local"]),
            spot=_num(head["spot"]),
            rows=rows,
            futures=_num(head["futures"]),
            vix=_num(head["vix"]),
            source=head["source"] or "feed",
        )

    def replay_chain(
        self,
        at: datetime,
        max_staleness_minutes: float | None = None,
        kinds: tuple[str, ...] = CAPTURE_KINDS,
    ) -> ReplayResult | None:
        """Rebuild the option chain as it stood at `at`: the latest snapshot at or before it."""
        at = localize(at, self.cfg)
        marks = ",".join("?" * len(kinds))
        latest = self.conn.execute(
            f"SELECT MAX(ts) AS ts FROM snapshots WHERE ts <= ? AND kind IN ({marks})",
            (int(at.timestamp()), *kinds),
        ).fetchone()["ts"]
        if latest is None:
            return None
        staleness = at.timestamp() - latest
        if max_staleness_minutes is not None and staleness > max_staleness_minutes * 60:
            return None
        head = self.conn.execute(
            f"SELECT * FROM snapshots WHERE capture_id = "
            f"(SELECT MAX(capture_id) FROM snapshots WHERE ts = ? AND kind IN ({marks}))",
            (latest, *kinds),
        ).fetchone()
        flags = [f for f in (head["flags"] or "").split(",") if f]
        return ReplayResult(self.load_frame(head["capture_id"]), head["capture_id"], head["kind"], staleness, flags)

    def captures_between(self, start: datetime, end: datetime, kinds: tuple[str, ...] = CAPTURE_KINDS) -> list[dict]:
        marks = ",".join("?" * len(kinds))
        rows = self.conn.execute(
            f"SELECT capture_id, ts, ts_local, kind, flags FROM snapshots "
            f"WHERE ts >= ? AND ts < ? AND kind IN ({marks})",
            (int(localize(start, self.cfg).timestamp()), int(localize(end, self.cfg).timestamp()), *kinds),
        ).fetchall()
        return sorted((dict(r) for r in rows), key=lambda r: (r["ts"], r["capture_id"]))

    def capture_days(self) -> list[date]:
        rows = self.conn.execute("SELECT DISTINCT substr(ts_local, 1, 10) AS day FROM snapshots").fetchall()
        return sorted(date.fromisoformat(r["day"]) for r in rows)

    def latest_capture_time(self) -> datetime | None:
        row = self.conn.execute(
            "SELECT ts_local FROM snapshots WHERE ts = (SELECT MAX(ts) FROM snapshots)"
        ).fetchone()
        return datetime.fromisoformat(row["ts_local"]) if row else None

    def has_capture_kind(self, day: date, kind: str) -> bool:
        start, end = day_bounds(day, self.cfg)
        return any(c["kind"] == kind for c in self.captures_between(start, end))

    def has_eod(self, day: date) -> bool:
        return self.has_capture_kind(day, "eod")

    # ---- gaps -----------------------------------------------------------------------------

    def gap_report(self, day: date) -> GapReport:
        cfg = self.cfg
        open_dt, close_dt = session_bounds(day, cfg)
        open_ts, close_ts = int(open_dt.timestamp()), int(close_dt.timestamp())
        start, end = day_bounds(day, cfg)
        caps = self.captures_between(start, end)
        intraday = [c["ts"] for c in caps if c["kind"] in SESSION_KINDS and open_ts <= c["ts"] <= close_ts]
        tolerance = cfg.capture_interval_minutes * 60 * cfg.gap_tolerance_factor
        marks = [open_ts, *intraday, close_ts]
        zone = open_dt.tzinfo
        gaps = [
            (datetime.fromtimestamp(a, zone), datetime.fromtimestamp(b, zone))
            for a, b in zip(marks, marks[1:])
            if b - a > tolerance
        ]
        eod_present = any(c["kind"] in ("eod", "import") and c["ts"] >= close_ts for c in caps)
        flagged = sum(1 for c in caps if c["flags"])
        return GapReport(day, len(capture_grid(day, cfg)), len(intraday), gaps, eod_present, flagged)

    def coverage(self, start: date, end: date) -> list[GapReport]:
        return [self.gap_report(d) for d in trading_days(start, end, self.holidays())]

    def clean_streak(self, end: date, days: int = 10) -> bool:
        """True when each of the last `days` trading days up to `end` has no gaps."""
        return all(self.gap_report(d).ok for d in previous_trading_days(end, days, self.holidays()))

    # ---- market ticks ------------------------------------------------------------------------

    def save_tick(self, ts: datetime, spot: float, futures: float = math.nan, vix: float = math.nan,
                  source: str = "feed") -> None:
        stamp, local = self._stamp(ts)
        with self.conn:
            self.conn.execute(
                "INSERT INTO market_ticks (ts, ts_local, spot, futures, vix, source) VALUES (?, ?, ?, ?, ?, ?)",
                (stamp, local, _db(spot), _db(futures), _db(vix), source),
            )

    def ticks_between(self, start: datetime, end: datetime) -> list[dict]:
        rows = self.conn.execute(
            "SELECT * FROM market_ticks WHERE ts >= ? AND ts < ?",
            (int(localize(start, self.cfg).timestamp()), int(localize(end, self.cfg).timestamp())),
        ).fetchall()
        return sorted((dict(r) for r in rows), key=lambda r: r["ts"])

    # ---- events -----------------------------------------------------------------------------

    def add_event(self, event: Event) -> None:
        with self.conn:
            self.conn.execute(
                "INSERT OR IGNORE INTO events (day, at, category, title, importance, source) VALUES (?, ?, ?, ?, ?, ?)",
                (event.day.isoformat(), event.at.isoformat() if event.at else None, event.category, event.title,
                 event.importance, event.source),
            )

    def events_between(self, start: date, end: date, categories: tuple[str, ...] | None = None) -> list[Event]:
        rows = self.conn.execute(
            "SELECT * FROM events WHERE day >= ? AND day <= ?", (start.isoformat(), end.isoformat())
        ).fetchall()
        out = [
            Event(day=r["day"], category=r["category"], title=r["title"], importance=r["importance"],
                  at=r["at"], source=r["source"] or "manual")
            for r in rows
            if categories is None or r["category"] in categories
        ]
        return sorted(out, key=lambda e: (e.day, e.at or datetime.min.time(), e.title))

    def holidays(self) -> set[date]:
        rows = self.conn.execute("SELECT day FROM events WHERE category = 'holiday'").fetchall()
        return {date.fromisoformat(r["day"]) for r in rows}

    # ---- daily bars -------------------------------------------------------------------------

    def save_daily_bar(self, day: date, open_: float, high: float, low: float, close: float,
                       vix_close: float = math.nan, source: str = "nse") -> None:
        with self.conn:
            self.conn.execute(
                "INSERT OR REPLACE INTO daily_bars (day, open, high, low, close, vix_close, source) "
                "VALUES (?, ?, ?, ?, ?, ?, ?)",
                (day.isoformat(), _db(open_), _db(high), _db(low), _db(close), _db(vix_close), source),
            )

    def set_vix_close(self, day: date, vix_close: float) -> bool:
        """Closing VIX for a stored bar; False when that day has no bar."""
        with self.conn:
            cur = self.conn.execute("UPDATE daily_bars SET vix_close = ? WHERE day = ?", (_db(vix_close), day.isoformat()))
        return cur.rowcount > 0

    def daily_bars(self, start: date | None = None, end: date | None = None) -> list[dict]:
        lo = (start or date.min).isoformat()
        hi = (end or date.max).isoformat()
        rows = self.conn.execute("SELECT * FROM daily_bars WHERE day >= ? AND day <= ?", (lo, hi)).fetchall()
        return sorted((dict(r) for r in rows), key=lambda r: r["day"])

    def save_official_bar(self, day: date, bar: dict, source: str = "broker") -> bool:
        """The exchange's own figures for a day from the broker. Replaces a bar the desk built from its own ticks,
        never an imported one (kite, nse). False when it was not saved."""
        existing = self.conn.execute("SELECT source FROM daily_bars WHERE day = ?", (day.isoformat(),)).fetchone()
        if existing is not None and existing["source"] not in ("own", source):
            return False
        prev = self.conn.execute("SELECT open, high, low, close FROM daily_bars WHERE day < ? ORDER BY day DESC LIMIT 1",
                                 (day.isoformat(),)).fetchone()
        if prev is not None and all(abs(float(prev[k]) - float(bar[k])) < 1e-6 for k in ("open", "high", "low", "close")):
            return False        # the previous day's figures again: no session today
        vix = bar.get("vix_close")
        self.save_daily_bar(day, bar["open"], bar["high"], bar["low"], bar["close"],
                            float(vix) if vix is not None else math.nan, source)
        return True

    def build_daily_bar(self, day: date, source: str = "own", full_session_minutes: float | None = None) -> dict | None:
        """Open, high, low and close of Nifty from our own snapshots and ticks for one day.

        Never replaces a bar from another source (for example a NSE import). With `full_session_minutes` the ticks
        must start that close to the open and end that close to the close, else no bar (a bar from part of the
        day has the wrong open, close and range).
        """
        open_dt, close_dt = session_bounds(day, self.cfg)
        start, end = int(open_dt.timestamp()), int(close_dt.timestamp()) + 3600
        rows = self.conn.execute(
            "SELECT ts, spot, vix FROM market_ticks WHERE ts >= ? AND ts <= ? AND spot IS NOT NULL", (start, end)
        ).fetchall()
        if not rows:
            return None
        rows = sorted(rows, key=lambda r: r["ts"])
        if full_session_minutes is not None:
            slack = full_session_minutes * 60
            if rows[0]["ts"] > open_dt.timestamp() + slack or rows[-1]["ts"] < close_dt.timestamp() - slack:
                return None
        spots = [r["spot"] for r in rows]
        vixs = [r["vix"] for r in rows if r["vix"] is not None]
        existing = self.conn.execute("SELECT source FROM daily_bars WHERE day = ?", (day.isoformat(),)).fetchone()
        bar = {"day": day.isoformat(), "open": spots[0], "high": max(spots), "low": min(spots),
               "close": spots[-1], "vix_close": vixs[-1] if vixs else None, "source": source}
        if existing is None or existing["source"] == source:
            self.save_daily_bar(day, bar["open"], bar["high"], bar["low"], bar["close"],
                                _num(bar["vix_close"]), source)
        return bar

    # ---- global cues and the gap between sessions ---------------------------------------------

    def save_global_cue(self, day: date, name: str, value: float, source: str = "manual",
                        ts: datetime | None = None) -> None:
        if name not in GLOBAL_CUES:
            raise ValueError(f"cue must be one of {GLOBAL_CUES}")
        stamp, local = self._stamp(ts)
        with self.conn:
            self.conn.execute(
                "INSERT OR REPLACE INTO global_cues (day, name, value, ts, ts_local, source) VALUES (?, ?, ?, ?, ?, ?)",
                (day.isoformat(), name, _db(value), stamp, local, source),
            )

    def global_cues(self, day: date) -> dict[str, float]:
        rows = self.conn.execute("SELECT name, value FROM global_cues WHERE day = ?", (day.isoformat(),)).fetchall()
        return {r["name"]: _num(r["value"]) for r in rows}

    def _capture_spot(self, day: date, kinds: tuple[str, ...], latest: bool) -> float:
        start, end = day_bounds(day, self.cfg)
        caps = [c for c in self.captures_between(start, end) if c["kind"] in kinds]
        if not caps:
            return math.nan
        pick = caps[-1] if latest else caps[0]
        return self.load_frame(pick["capture_id"]).spot

    def session_gap(self, day: date) -> dict | None:
        """Gap between the previous session's close and this session's open, with the global cues.

        Prefers daily bars; falls back to the near-close and just-after-open snapshots.
        """
        prev = previous_operating_day(day, self.holidays())
        bars = {b["day"]: b for b in self.daily_bars(prev, day)}
        prev_close = _num((bars.get(prev.isoformat()) or {}).get("close"))
        if not finite(prev_close):
            prev_close = self._capture_spot(prev, ("eod", "pre_close", "intraday"), latest=True)
        day_open = self._capture_spot(day, ("post_open",), latest=False)
        if not finite(day_open):
            day_open = _num((bars.get(day.isoformat()) or {}).get("open"))
        if not finite(day_open):
            day_open = self._capture_spot(day, SESSION_KINDS, latest=False)
        if not (finite(prev_close) and finite(day_open)):
            return None
        cues = self.global_cues(prev)
        return {
            "day": day.isoformat(),
            "prev_day": prev.isoformat(),
            "prev_close": prev_close,
            "open": day_open,
            "gap_points": day_open - prev_close,
            "gap_pct": (day_open / prev_close - 1.0) * 100.0,
            "gift_nifty": cues.get("gift_nifty", math.nan),
            "us_close": cues.get("us_close", math.nan),
        }

    # ---- simulator trades ---------------------------------------------------------------------

    def open_sim_trade(self, trade_id: str, strategy: str, legs: list[dict], entry_premium: float,
                     sl: float, target: float, market_state: dict, ts: datetime | None = None) -> None:
        stamp, local = self._stamp(ts)
        with self.conn:
            self.conn.execute(
                "INSERT INTO sim_trades (trade_id, opened_ts, opened_local, strategy, legs, entry_premium, sl, "
                "target, market_state) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                (trade_id, stamp, local, strategy, json.dumps(legs, default=str), _db(entry_premium),
                 _db(sl), _db(target), json.dumps(market_state, default=str)),
            )

    def change_sim_trade(self, trade_id: str, field_name: str, old_value: float, new_value: float, reason: str,
                       market_state: dict, ts: datetime | None = None) -> None:
        """Log an SL, target or other change together with the market state at that moment."""
        stamp, local = self._stamp(ts)
        with self.conn:
            self.conn.execute(
                "INSERT INTO sim_trade_changes (trade_id, ts, ts_local, field, old_value, new_value, reason, market_state) "
                "VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                (trade_id, stamp, local, field_name, _db(old_value), _db(new_value), reason,
                 json.dumps(market_state, default=str)),
            )
            if field_name in ("sl", "target"):
                self.conn.execute(f"UPDATE sim_trades SET {field_name} = ? WHERE trade_id = ?", (_db(new_value), trade_id))

    def close_sim_trade(self, trade_id: str, reason: str, exit_value: float, gd: float, market_state: dict,
                      ts: datetime | None = None) -> None:
        stamp, local = self._stamp(ts)
        with self.conn:
            cur = self.conn.execute(
                "UPDATE sim_trades SET status = 'exited', closed_ts = ?, closed_local = ?, exit_reason = ?, "
                "exit_value = ?, gd = ?, exit_state = ? WHERE trade_id = ? AND status = 'open'",
                (stamp, local, reason, _db(exit_value), _db(gd), json.dumps(market_state, default=str), trade_id),
            )
            if cur.rowcount != 1:
                raise KeyError(f"no open simulator trade {trade_id!r}")

    def has_sim_trade(self, trade_id: str) -> bool:
        return self.conn.execute("SELECT 1 FROM sim_trades WHERE trade_id = ?", (trade_id,)).fetchone() is not None

    def sim_trade_journal(self, trade_id: str) -> dict:
        head = self.conn.execute("SELECT * FROM sim_trades WHERE trade_id = ?", (trade_id,)).fetchone()
        if head is None:
            raise KeyError(trade_id)
        record = dict(head)
        for key in ("legs", "market_state", "exit_state"):
            if record.get(key):
                record[key] = json.loads(record[key])
        changes = [dict(r) for r in self.conn.execute("SELECT * FROM sim_trade_changes WHERE trade_id = ?", (trade_id,))]
        for ch in changes:
            ch["market_state"] = json.loads(ch["market_state"]) if ch["market_state"] else {}
        record["changes"] = sorted(changes, key=lambda c: (c["ts"], c["change_id"]))
        return record

    def log_sim_action(self, trade_id: str | None, action: str, detail: dict, ts: datetime | None = None) -> None:
        stamp, local = self._stamp(ts)
        with self.conn:
            self.conn.execute(
                "INSERT INTO sim_journal (ts, ts_local, trade_id, action, detail) VALUES (?, ?, ?, ?, ?)",
                (stamp, local, trade_id, action, json.dumps(detail, default=str)),
            )

    def sim_actions(self, trade_id: str | None = None) -> list[dict]:
        if trade_id is None:
            rows = self.conn.execute("SELECT * FROM sim_journal").fetchall()
        else:
            rows = self.conn.execute("SELECT * FROM sim_journal WHERE trade_id = ?", (trade_id,)).fetchall()
        out = [dict(r) for r in rows]
        for r in out:
            r["detail"] = json.loads(r["detail"]) if r["detail"] else {}
        return sorted(out, key=lambda r: (r["ts"], r["action_id"]))

    # ---- collector log and Parquet export -------------------------------------------------

    def log_collector(self, level: str, message: str, ts: datetime | None = None) -> None:
        stamp, local = self._stamp(ts)
        with self.conn:
            self.conn.execute(
                "INSERT INTO collector_log (ts, ts_local, level, message) VALUES (?, ?, ?, ?)",
                (stamp, local, level, message),
            )
        getattr(log, level if level in ("info", "warning", "error") else "info")(message)

    def collector_messages(self, level: str | None = None) -> list[dict]:
        rows = [dict(r) for r in self.conn.execute("SELECT * FROM collector_log")]
        return [r for r in rows if level is None or r["level"] == level]

    def export_day_parquet(self, day: date, out_dir: str | Path | None = None) -> Path | None:
        """Write one day's chain rows (with market state) to a Parquet file."""
        if not parquet_available():
            log.warning("Parquet libraries not installed; skipping export")
            return None
        start, end = day_bounds(day, self.cfg)
        rows = self.conn.execute(
            "SELECT c.capture_id, c.ts_local, c.kind AS capture_kind, c.spot, c.futures, c.vix, c.flags, "
            "m.expiry, m.strike, m.kind, m.ltp, m.bid, m.ask, m.bid_qty, m.ask_qty, m.volume, m.oi, m.iv "
            "FROM chain_rows m JOIN snapshots c ON c.capture_id = m.capture_id WHERE c.ts >= ? AND c.ts < ?",
            (int(start.timestamp()), int(end.timestamp())),
        ).fetchall()
        if not rows:
            return None
        folder = Path(out_dir or self.cfg.parquet_dir)
        return write_parquet([dict(r) for r in rows], folder / f"chain_{day.isoformat()}{PARQUET_SUFFIX}")


# --------------------------------------------------------------------------------------------
# Collector
# --------------------------------------------------------------------------------------------


class Collector:
    """Captures the chain on a fixed grid during market hours plus one end-of-day snapshot.

    `step(now)` decides and performs at most one action and returns its name, which keeps the
    schedule testable with a fake clock; `loop()` repeats it unattended.
    """

    def __init__(self, feed, store: TelemetryStore, cfg: Settings | None = None, clock=None, pause=None):
        self.feed = feed
        self.store = store
        self.cfg = cfg or store.cfg
        self.clock = clock or (lambda: now_local(self.cfg))
        self.pause = pause or _wallclock.sleep
        self._last_slot: datetime | None = None
        self._eod_day: date | None = None
        self._holidays = store.holidays()
        self._holidays_day: date | None = None
        self._tagged: dict[str, date] = {}

    def _session_kind(self, now: datetime, open_dt: datetime) -> str:
        """Tag the first grid capture after the open window and after the near-close time."""
        day = now.date()
        post_open_at = open_dt + timedelta(minutes=self.cfg.post_open_minutes)
        pre_close_at = datetime.combine(day, self.cfg.pre_close_time, open_dt.tzinfo)
        for kind, due in (("post_open", post_open_at), ("pre_close", pre_close_at)):
            if now >= due and self._tagged.get(kind) != day and not self.store.has_capture_kind(day, kind):
                return kind
        return "intraday"

    def _store_cues(self, now: datetime) -> None:
        fetch = getattr(self.feed, "fetch_global_cues", None)
        cues = fetch(now) if fetch else None
        for name, value in (cues or {}).items():
            if name in GLOBAL_CUES and finite(value):
                self.store.save_global_cue(now.date(), name, value, getattr(self.feed, "name", "feed"), now)

    def capture(self, now: datetime, kind: str = "intraday") -> int | None:
        attempts = max(1, self.cfg.capture_retries)
        for attempt in range(1, attempts + 1):
            try:
                frame = self.feed.fetch_frame(now)
                return self.store.save_frame(frame, kind=kind)
            except NotImplementedError:
                raise
            except Exception as err:  # keep collecting through feed hiccups
                self.store.log_collector("error", f"{kind} snapshot attempt {attempt} failed: {err}", now)
                if attempt < attempts:
                    self.pause(self.cfg.capture_retry_pause_seconds)
        return None

    def _refresh_holidays(self, day: date) -> None:
        if self._holidays_day != day:
            self._holidays = self.store.holidays()
            self._holidays_day = day

    def step(self, now: datetime | None = None) -> str:
        now = localize(now or self.clock(), self.cfg)
        day = now.date()
        self._refresh_holidays(day)
        if not is_operating_day(day, self._holidays):
            return "idle"
        open_dt, close_dt = session_bounds(day, self.cfg)
        if open_dt <= now <= close_dt:
            slot = slot_start(now, open_dt, self.cfg.capture_interval_minutes)
            if slot == self._last_slot:
                return "waiting"
            self._last_slot = slot
            kind = self._session_kind(now, open_dt)
            if self.capture(now, kind) is None:
                return "failed"
            if kind != "intraday":
                self._tagged[kind] = day
                if kind == "pre_close":
                    self._store_cues(now)
            return "captured"
        eod_at = close_dt + timedelta(minutes=self.cfg.eod_capture_delay_minutes)
        if now >= eod_at and self._eod_day != day:
            if self.store.has_eod(day):
                self._eod_day = day
                return "idle"
            if self.capture(now, "eod") is not None:
                self._eod_day = day
                self.store.build_daily_bar(day)
                self._store_cues(now)
                return "eod"
            return "failed"
        return "idle"

    def loop(self, poll_seconds: float = 15.0, max_steps: int | None = None) -> None:
        steps = 0
        self.store.log_collector("info", "collector started")
        while max_steps is None or steps < max_steps:
            action = self.step()
            if action in ("captured", "eod", "failed"):
                log.info("collector: %s", action)
            steps += 1
            self.pause(poll_seconds)


# --------------------------------------------------------------------------------------------
# NSE end-of-day importers
# --------------------------------------------------------------------------------------------

DATE_FORMATS = ("%Y-%m-%d", "%d-%m-%Y", "%d-%b-%Y", "%d/%m/%Y", "%Y%m%d", "%d-%b-%y", "%d %b %Y", "%d %B %Y")

BAR_COLUMNS = {"day": "day", "open": "open", "high": "high", "low": "low", "close": "close", "vix_close": "vix_close"}

CHAIN_COLUMNS = {
    "day": "day",
    "expiry": "expiry",
    "strike": "strike",
    "kind": "kind",
    "ltp": "ltp",
    "volume": "volume",
    "oi": "oi",
    "spot": "spot",
}

OPTIONAL_CHAIN_FIELDS = ("bid", "ask", "bid_qty", "ask_qty", "iv")


def parse_day(text: str) -> date:
    text = str(text).strip()
    for fmt in DATE_FORMATS:
        try:
            return datetime.strptime(text, fmt).date()
        except ValueError:
            continue
    raise ValueError(f"unrecognised date: {text!r}")


def _clean(rec: dict) -> dict:
    return {k.strip(): v for k, v in rec.items() if k}


HEADER_ALIASES = {"day": ("date",)}


def _field(rec: dict, name: str, wanted: str):
    """A CSV value by its mapped header: exact first, then ignoring case, then the usual aliases
    (a "Date" column for the day)."""
    if wanted in rec:
        return rec[wanted]
    folded = {k.casefold(): v for k, v in rec.items()}
    for key in (wanted, *HEADER_ALIASES.get(name, ())):
        if key.casefold() in folded:
            return folded[key.casefold()]
    return None


def _number(value) -> float:
    return as_float(value.replace(",", "") if isinstance(value, str) else value)


def import_nse_daily_bars(store: TelemetryStore, path: str | Path, columns: dict | None = None,
                               source: str = "nse") -> int:
    """Import daily spot bars (and VIX close when present). `columns` maps our names to CSV headers."""
    cols = {**BAR_COLUMNS, **(columns or {})}
    count = 0
    with open(path, newline="", encoding="utf-8-sig") as fh:
        for rec in csv.DictReader(fh):
            rec = _clean(rec)
            day = _field(rec, "day", cols["day"])
            if day is None:
                raise ValueError(f"no {cols['day']!r} column in {path}")
            store.save_daily_bar(
                parse_day(day),
                _number(_field(rec, "open", cols["open"])),
                _number(_field(rec, "high", cols["high"])),
                _number(_field(rec, "low", cols["low"])),
                _number(_field(rec, "close", cols["close"])),
                vix_close=_number(_field(rec, "vix_close", cols["vix_close"])),
                source=source,
            )
            count += 1
    return count


VIX_COLUMNS = {"day": "day", "vix_close": "close"}


def import_nse_vix(store: TelemetryStore, path: str | Path, columns: dict | None = None) -> tuple[int, int]:
    """Closing VIX per day from a separate CSV, written into the daily bars already stored for those
    days. Returns (bars updated, days with no stored bar)."""
    cols = {**VIX_COLUMNS, **(columns or {})}
    updated = missing = 0
    with open(path, newline="", encoding="utf-8-sig") as fh:
        for rec in csv.DictReader(fh):
            rec = _clean(rec)
            day = _field(rec, "day", cols["day"])
            if day is None:
                raise ValueError(f"no {cols['day']!r} column in {path}")
            value = _number(_field(rec, "vix_close", cols["vix_close"]))
            if not finite(value):
                continue
            if store.set_vix_close(parse_day(day), value):
                updated += 1
            else:
                missing += 1
    return updated, missing


def import_nse_chain(store: TelemetryStore, path: str | Path, columns: dict | None = None,
                           kind_values: dict | None = None, source: str = "nse") -> int:
    """Import end-of-day chain rows, one stored snapshot per day, stamped at market close.

    `kind_values` maps the file's own upper/lower codes to "U" / "L". When the file has no spot
    column, the day's close from daily_bars is used.
    """
    cols = {**CHAIN_COLUMNS, **(columns or {})}
    kinds = {str(k).strip().casefold(): Kind.parse(v) for k, v in (kind_values or {"U": "U", "L": "L"}).items()}
    by_day: dict[date, list[ChainRow]] = {}
    spots: dict[date, float] = {}
    with open(path, newline="", encoding="utf-8-sig") as fh:
        for rec in csv.DictReader(fh):
            rec = _clean(rec)
            raw_kind = str(rec.get(cols["kind"], "")).strip().casefold()
            if raw_kind not in kinds:
                continue
            day = parse_day(rec[cols["day"]])
            row = ChainRow(
                expiry=parse_day(rec[cols["expiry"]]),
                strike=float(rec[cols["strike"]]),
                kind=kinds[raw_kind],
                ltp=as_float(rec.get(cols["ltp"])),
                volume=as_float(rec.get(cols["volume"])),
                oi=as_float(rec.get(cols["oi"])),
            )
            for name in OPTIONAL_CHAIN_FIELDS:
                if name in cols:
                    setattr(row, name, as_float(rec.get(cols[name])))
            by_day.setdefault(day, []).append(row)
            spot = as_float(rec.get(cols["spot"])) if cols.get("spot") else math.nan
            if finite(spot):
                spots.setdefault(day, spot)
    bars = {b["day"]: b for b in store.daily_bars()}
    for day, rows in sorted(by_day.items()):
        spot = spots.get(day, _num(bars.get(day.isoformat(), {}).get("close")))
        frame = ChainFrame(ts=session_bounds(day, store.cfg)[1], spot=spot, rows=rows, source=source)
        store.save_frame(frame, kind="import")
    return len(by_day)
