"""The exit guard: SL and target exits for live SimLab positions, in a process of its own.

The desk (web server) and the guard share the desk's SQLite file:

* The desk publishes the exit book on every beat: each open live position's legs, SL, target, trailing state
  and levels_version (SimulationSession.guard_book), plus its own heartbeat.
* The guard, every `beat` seconds during market hours, fetches the option chain from the broker the desk is
  connected to (the same private broker file), values each position at the legs' mid prices, trails the SL
  with the desk's rule (simlab.trail_levels) and, when the SL or target is hit, records an exit with the
  prices in exit_events. Its heartbeat lists the positions it priced and checked, with their version.
* The desk applies recorded exits on its next beat (SimulationSession.apply_guard_exit), and also after a
  restart, so an exit found while the desk is down, restarting or busy still happens at the price seen then.
  An exit is dropped if the trader changed that position after the guard's check (a newer levels_version).
* Only positions the guard checked in the last GUARD_FRESH_SECONDS at their current version are left to it.
  Anything else (no guard running, the broker token expired, a leg without a quote) the desk exits itself,
  as before. So a position is never unwatched, and never exited twice.

Paper only, like SimLab: nothing is sent to a broker.
"""
from __future__ import annotations

import json
import logging
import os
import signal
import sqlite3
import time
from datetime import date, datetime
from pathlib import Path

from .backends import open_sqlite
from .clock import is_operating_day, now_local, session_bounds
from .config import DEFAULT, Settings
from .model import Kind, finite
from .simlab import hit_note, level_hit, trail_levels

log = logging.getLogger(__name__)

GUARD = "exit_guard"
DESK = "desk"
GUARD_BEAT_SECONDS = 15.0
GUARD_FRESH_SECONDS = 45.0      # a guard check older than this no longer counts: the desk exits itself
DESK_FRESH_SECONDS = 60.0       # the desk is taken as down after this: the guard sends the alert itself

SCHEMA = """
CREATE TABLE IF NOT EXISTS exit_book (
    trade_id TEXT PRIMARY KEY,
    version INTEGER NOT NULL,
    payload TEXT NOT NULL,
    updated_ts TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS exit_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    trade_id TEXT NOT NULL,
    version INTEGER NOT NULL,
    payload TEXT NOT NULL,
    created_ts TEXT NOT NULL,
    applied_ts TEXT,
    outcome TEXT
);
CREATE INDEX IF NOT EXISTS exit_events_pending ON exit_events (applied_ts);
CREATE TABLE IF NOT EXISTS process_heartbeats (
    name TEXT PRIMARY KEY,
    ts TEXT NOT NULL,
    wall REAL NOT NULL,
    pid INTEGER,
    status TEXT,
    detail TEXT
);
"""


def connect(db_path: str | Path) -> sqlite3.Connection:
    conn = open_sqlite(db_path, shared=True)
    conn.execute("PRAGMA busy_timeout=5000")
    conn.executescript(SCHEMA)
    return conn


# ---- heartbeats ------------------------------------------------------------------------------------------

def beat(conn: sqlite3.Connection, name: str, status: str, detail: dict | None = None,
         now: datetime | None = None, wall: float | None = None) -> None:
    now = now or now_local()
    with conn:
        conn.execute("INSERT INTO process_heartbeats (name, ts, wall, pid, status, detail) VALUES (?, ?, ?, ?, ?, ?) "
                     "ON CONFLICT(name) DO UPDATE SET ts=excluded.ts, wall=excluded.wall, pid=excluded.pid, "
                     "status=excluded.status, detail=excluded.detail",
                     (name, now.isoformat(timespec="seconds"), time.time() if wall is None else wall, os.getpid(),
                      status, json.dumps(detail or {}, default=str)))


def heartbeat(conn: sqlite3.Connection, name: str) -> dict | None:
    row = conn.execute("SELECT * FROM process_heartbeats WHERE name = ?", (name,)).fetchone()
    if row is None:
        return None
    out = dict(row)
    out["detail"] = json.loads(out["detail"] or "{}")
    out["age"] = max(0.0, time.time() - float(out["wall"]))
    return out


def guard_watching(conn: sqlite3.Connection, fresh: float = GUARD_FRESH_SECONDS) -> dict[str, int]:
    """{trade_id: version} the guard priced and checked within `fresh` seconds; {} when it is not running."""
    hb = heartbeat(conn, GUARD)
    if hb is None or hb["age"] > fresh:
        return {}
    return {str(k): int(v) for k, v in (hb["detail"].get("watching") or {}).items()}


# ---- the book (desk -> guard) ------------------------------------------------------------------------------

def publish_book(conn: sqlite3.Connection, book: list[dict], now: datetime | None = None) -> bool:
    """Replace the exit book with `book` when it changed. Returns True when it was written."""
    now = now or now_local()
    want = {p["trade_id"]: json.dumps(p, sort_keys=True, default=str) for p in book}
    have = {r["trade_id"]: r["payload"] for r in conn.execute("SELECT trade_id, payload FROM exit_book")}
    if want == have:
        return False
    with conn:
        conn.execute("DELETE FROM exit_book")
        conn.executemany("INSERT INTO exit_book (trade_id, version, payload, updated_ts) VALUES (?, ?, ?, ?)",
                         [(t, json.loads(p)["version"], p, now.isoformat(timespec="seconds")) for t, p in want.items()])
    return True


def read_book(conn: sqlite3.Connection) -> list[dict]:
    return [json.loads(r["payload"]) for r in conn.execute("SELECT payload FROM exit_book ORDER BY trade_id")]


# ---- exit events (guard -> desk) ---------------------------------------------------------------------------

def record_exit(conn: sqlite3.Connection, event: dict, now: datetime | None = None) -> int:
    now = now or now_local()
    with conn:
        cur = conn.execute("INSERT INTO exit_events (trade_id, version, payload, created_ts) VALUES (?, ?, ?, ?)",
                           (event["trade_id"], int(event["version"]), json.dumps(event, default=str),
                            now.isoformat(timespec="seconds")))
    return int(cur.lastrowid)


def pending_exits(conn: sqlite3.Connection) -> list[dict]:
    rows = conn.execute("SELECT id, payload FROM exit_events WHERE applied_ts IS NULL ORDER BY id").fetchall()
    return [{**json.loads(r["payload"]), "event_id": r["id"]} for r in rows]


def mark_applied(conn: sqlite3.Connection, event_id: int, outcome: str, now: datetime | None = None) -> None:
    now = now or now_local()
    with conn:
        conn.execute("UPDATE exit_events SET applied_ts = ?, outcome = ? WHERE id = ?",
                     (now.isoformat(timespec="seconds"), outcome, event_id))


# ---- the guard --------------------------------------------------------------------------------------------

def value_position(pos: dict, frame) -> tuple[float | None, dict]:
    """(P and L, {leg_id: mid}) at the frame's mid prices; P and L None when an open leg has no usable quote."""
    prices = {}
    pnl = float(pos.get("realized_gd") or 0.0)
    for leg in pos["legs"]:
        row = frame.lookup(date.fromisoformat(leg["expiry"]), float(leg["strike"]), Kind.parse(leg["kind"]))
        mid = row.mid() if row is not None else float("nan")
        if not (finite(mid) and mid > 0):
            return None, {}
        prices[leg["leg_id"]] = round(float(mid), 2)
        pnl += int(leg["side"]) * int(leg["units"]) * int(pos["multiple"]) * (float(mid) - float(leg["entry"]))
    return pnl, prices


class ExitGuard:
    """One check per `run_once`; `run` loops. `feed_factory(broker, credentials=, cfg=)` builds the feed from the
    desk's broker file (re-read when the desk saves a new token)."""

    def __init__(self, db_path: str | Path, cfg: Settings = DEFAULT, feed_factory=None, broker_path=None,
                 notifier=None):
        from .feeds import create_broker_feed
        from .private_files import broker_file

        self.db_path = str(db_path)
        self.cfg = cfg
        self.conn = connect(db_path)
        self.feed_factory = feed_factory or create_broker_feed
        self.broker_path = Path(broker_path) if broker_path else broker_file(db_path, "broker")
        self.notifier = notifier
        self.feed = None
        self._broker_stamp = None
        self.peaks: dict[tuple[str, int], tuple[float, float]] = {}   # (trade, version) -> (peak, sl) seen here
        self.exited: set[tuple[str, int]] = set()
        self.last_status = ""

    def close(self) -> None:
        if self.feed is not None:
            try:
                self.feed.close()
            except Exception:
                pass
        self.conn.close()

    def _ensure_feed(self):
        path = self.broker_path
        stamp = path.stat().st_mtime if path is not None and path.exists() else None
        if self.feed is not None and stamp == self._broker_stamp:
            return self.feed
        if self.feed is not None:
            try:
                self.feed.close()
            except Exception:
                pass
            self.feed = None
        self._broker_stamp = stamp
        if stamp is None:
            return None
        saved = json.loads(path.read_text(encoding="utf-8"))
        broker, creds = saved.get("broker"), saved.get("credentials") or {}
        if not broker or not creds:
            return None
        kwargs = {}
        if saved.get("token_set_at"):
            kwargs["token_set_at"] = datetime.fromisoformat(saved["token_set_at"])
        try:
            self.feed = self.feed_factory(broker, credentials=creds, cfg=self.cfg, **kwargs)
        except TypeError:
            self.feed = self.feed_factory(broker, credentials=creds, cfg=self.cfg)
        return self.feed

    def _beat(self, now, status, watching=None, extra=None) -> None:
        beat(self.conn, GUARD, status, {"watching": watching or {}, **(extra or {})}, now)
        if status != self.last_status:
            log.info("exit guard: %s", status)
            self.last_status = status

    def run_once(self, now: datetime | None = None) -> dict:
        """Check every position in the book once. Returns {"status", "watching", "exits"}."""
        now = now or now_local(self.cfg)
        book = [p for p in read_book(self.conn) if p.get("legs")]
        open_dt, close_dt = session_bounds(now.date(), self.cfg)
        if not book:
            self._beat(now, "idle: no open live SimLab position")
            return {"status": "idle", "watching": {}, "exits": []}
        if not (is_operating_day(now.date()) and open_dt <= now <= close_dt):
            self._beat(now, "idle: market closed")
            return {"status": "closed", "watching": {}, "exits": []}
        try:
            feed = self._ensure_feed()
            if feed is None:
                self._beat(now, "no broker connected on the desk")
                return {"status": "no_feed", "watching": {}, "exits": []}
            if getattr(feed, "is_token_expired", None) and feed.is_token_expired():
                self._beat(now, "broker token expired: the desk checks exits itself")
                return {"status": "no_feed", "watching": {}, "exits": []}
            frame = feed.fetch_frame(now)
        except Exception as err:
            self._beat(now, f"price fetch failed ({type(err).__name__}): the desk checks exits itself")
            return {"status": "no_feed", "watching": {}, "exits": []}
        pending = {(e["trade_id"], int(e["version"])) for e in pending_exits(self.conn)}
        watching, exits, unpriced = {}, [], []
        for pos in book:
            key = (pos["trade_id"], int(pos["version"]))
            if key in self.exited or key in pending:
                watching[pos["trade_id"]] = key[1]     # exit recorded; the desk applies it
                continue
            pnl, prices = value_position(pos, frame)
            if pnl is None:
                unpriced.append(pos["trade_id"])       # left to the desk (it can price from its model)
                continue
            seen_peak, seen_sl = self.peaks.get(key, (pos["peak_gd"], pos["sl_gd"]))
            peak, sl, _ = trail_levels(pnl, max(seen_peak, pos["peak_gd"]), max(seen_sl, pos["sl_gd"]),
                                       pos["original_sl_gd"], pos["target_gd"], pos["trailing_sl"])
            self.peaks[key] = (peak, sl)
            watching[pos["trade_id"]] = key[1]
            hit = level_hit(pnl, sl, pos["target_gd"])
            if hit and pos.get("armed", True):
                event = {"trade_id": key[0], "version": key[1], "title": pos.get("title", ""), "hit": hit,
                         "note": hit_note(hit, sl, pos["target_gd"]), "pnl": round(pnl, 2), "sl_gd": sl,
                         "peak_gd": peak, "prices": prices, "spot": frame.spot if finite(frame.spot) else None,
                         "at": now.isoformat(timespec="seconds")}
                record_exit(self.conn, event, now)
                self.exited.add(key)
                exits.append(event)
                log.info("exit guard: %s %s at P and L %.0f (%s)", key[0], event["note"], pnl, prices)
        live = {k for k in self.peaks if k[0] in {p["trade_id"] for p in book}}
        self.peaks = {k: v for k, v in self.peaks.items() if k in live}
        status = f"watching {len(watching)} position(s)" + (f"; no quote for {', '.join(unpriced)}" if unpriced else "")
        self._beat(now, status, watching, {"unpriced": unpriced, "spot": frame.spot})
        if exits:
            self._alert_if_desk_down(exits)
        return {"status": "watching", "watching": watching, "exits": exits}

    def _alert_if_desk_down(self, exits: list[dict]) -> None:
        """The desk alerts when it applies an exit; when it is down, the guard says so itself."""
        if self.notifier is None:
            return
        desk = heartbeat(self.conn, DESK)
        if desk is not None and desk["age"] <= DESK_FRESH_SECONDS:
            return
        for e in exits:
            try:
                self.notifier.notify("trades", f"Exit guard: SimLab {e['trade_id']} ({e['title']}) {e['note']} at "
                                               f"P and L {e['pnl']:,.0f}. The desk is not running; it applies the "
                                               f"exit when it starts.")
            except Exception:
                log.exception("exit guard alert failed")

    def run(self, beat_seconds: float = GUARD_BEAT_SECONDS, stop=None) -> None:
        stop = stop or (lambda: False)
        while not stop():
            started = time.monotonic()
            try:
                self.run_once()
            except Exception:
                log.exception("exit guard check failed")
            remaining = beat_seconds - (time.monotonic() - started)
            while remaining > 0 and not stop():
                time.sleep(min(1.0, remaining))
                remaining -= 1.0


def main(db_path: str, beat_seconds: float = GUARD_BEAT_SECONDS, once: bool = False) -> int:
    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(levelname)s %(message)s")
    notifier = None
    try:
        from .notify import Notifier, load_telegram

        tg = load_telegram()
        if tg is not None:
            notifier = Notifier.from_config(tg)
    except Exception as err:
        log.info("exit guard: no Telegram alerts (%s)", err)
    guard = ExitGuard(db_path, notifier=notifier)
    stopping = {"now": False}

    def _stop(*_):
        stopping["now"] = True

    signal.signal(signal.SIGTERM, _stop)
    signal.signal(signal.SIGINT, _stop)
    log.info("exit guard on %s, a check every %.0f s during market hours", db_path, beat_seconds)
    try:
        if once:
            print(json.dumps(guard.run_once(), indent=2, default=str))
        else:
            guard.run(beat_seconds, stop=lambda: stopping["now"])
    finally:
        guard._beat(now_local(guard.cfg), "stopped")
        guard.close()
        if notifier is not None:
            notifier.close(timeout=3.0)
    return 0
