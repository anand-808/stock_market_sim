"""Data logger watchdog: alert when no snapshot has been written for too long in market hours.

A silent data logger is the costliest failure, because intraday history that was not captured can
never be rebuilt. The watchdog runs as its own process (`optionselling watchdog`), separate from the
logger, so a logger that hangs or dies is still noticed. It only reads the database.

During a trading session (operating day, not a holiday in the events calendar, after a grace period
from the open, before the close) it looks at the newest session snapshot. If none is newer than
`max_silence_minutes`, it sends a Telegram message in the "feed" category, repeated at most every
`repeat_minutes` while the silence lasts, and one more message when snapshots resume.
"""

from __future__ import annotations

import logging
import sqlite3
import threading
from dataclasses import dataclass
from datetime import date, datetime, timedelta
from pathlib import Path

from .clock import is_operating_day, localize, market_zone, now_local, session_bounds
from .config import DEFAULT, Settings
from .telemetry import SESSION_KINDS

log = logging.getLogger(__name__)

ALERT_KEY = "watchdog:silent"


@dataclass(frozen=True)
class WatchdogRules:
    max_silence_minutes: float = 10.0       # alert when the newest snapshot is older than this
    grace_after_open_minutes: float = 10.0  # no alert in the first minutes of the session
    repeat_minutes: float = 30.0            # repeat the alert this often while it lasts


@dataclass(frozen=True)
class Health:
    ok: bool
    in_session: bool
    reason: str
    last_capture: datetime | None = None
    silence_minutes: float | None = None


def _read(db_path: str | Path) -> tuple[int | None, set[date]]:
    """Newest session snapshot (epoch seconds) and the holidays, read-only."""
    uri = Path(db_path).resolve().as_uri() + "?mode=ro"
    conn = sqlite3.connect(uri, uri=True)
    try:
        marks = ",".join("?" for _ in SESSION_KINDS)
        newest = conn.execute(f"SELECT MAX(ts) FROM snapshots WHERE kind IN ({marks})", SESSION_KINDS).fetchone()[0]
        try:
            rows = conn.execute("SELECT day FROM events WHERE category = 'holiday'").fetchall()
        except sqlite3.OperationalError:
            rows = []
        return newest, {date.fromisoformat(r[0]) for r in rows}
    finally:
        conn.close()


def check(db_path: str | Path, now: datetime | None = None, cfg: Settings = DEFAULT,
          rules: WatchdogRules = WatchdogRules()) -> Health:
    now = localize(now, cfg) if now is not None else now_local(cfg)
    problem = None
    newest, holidays = None, set()
    if not Path(db_path).exists():
        problem = f"database {db_path} does not exist"
    else:
        try:
            newest, holidays = _read(db_path)
        except sqlite3.Error as err:
            problem = f"cannot read {db_path}: {err}"
    last = datetime.fromtimestamp(newest, market_zone(cfg)) if newest is not None else None

    if not is_operating_day(now.date(), holidays):
        return Health(True, False, "not a trading day", last)
    open_, close = session_bounds(now.date(), cfg)
    if now < open_ + timedelta(minutes=rules.grace_after_open_minutes) or now > close:
        return Health(True, False, "outside market hours", last)
    if problem is not None:
        return Health(False, True, problem)

    since = max(last, open_) if last is not None else open_
    silence = (now - since).total_seconds() / 60.0
    if silence <= rules.max_silence_minutes:
        return Health(True, True, "snapshots are arriving", last, silence)
    when = f"the last one was at {last:%Y-%m-%d %H:%M}" if last is not None else "there are none yet"
    if last is not None and last < open_:
        when = f"none since the open (the last one was at {last:%Y-%m-%d %H:%M})"
    return Health(False, True, f"no snapshot for {silence:.0f} min; {when}", last, silence)


class Watchdog:
    """Checks one database and alerts through a Notifier (or only logs, with notifier=None)."""

    def __init__(self, db_path: str | Path, cfg: Settings = DEFAULT, rules: WatchdogRules = WatchdogRules(),
                 notifier=None):
        self.db_path = db_path
        self.cfg = cfg
        self.rules = rules
        self.notifier = notifier
        self.alerting = False
        self.episodes = 0   # silent spells so far; each gets its own alert key

    def _send(self, text: str, key: str, cooldown: float) -> None:
        if self.notifier is not None:
            self.notifier.notify("feed", text, key=key, cooldown=cooldown)

    def tick(self, now: datetime | None = None) -> Health:
        health = check(self.db_path, now, self.cfg, self.rules)
        if not health.ok:
            log.warning("data logger watchdog: %s", health.reason)
            if not self.alerting:
                self.episodes += 1
            self._send(f"Data logger silent: {health.reason}. Intraday history is being lost; check the logger.",
                       f"{ALERT_KEY}:{self.episodes}", self.rules.repeat_minutes * 60)
            self.alerting = True
        elif self.alerting and health.in_session:
            log.info("data logger watchdog: snapshots resumed")
            self._send("Data logger is writing snapshots again.", f"watchdog:resumed:{self.episodes}", 0)
            self.alerting = False
        elif not health.in_session:
            self.alerting = False
        return health

    def run(self, every_seconds: float = 60.0, stop: threading.Event | None = None) -> None:
        stop = stop or threading.Event()
        while not stop.is_set():
            try:
                self.tick()
            except Exception:  # never let one bad check stop the watchdog
                log.exception("watchdog check failed")
            stop.wait(every_seconds)
