"""Save and restore the desk's in-memory session (synthetic market, paper trades, SimLab).

Used by the laptop server (so a restart carries on where it stopped) and by the in-browser
phone build (so a page reload does). The file is written and read only by this program, on
this machine; it is a pickle, so never point it at a file from anywhere else.

Things that cannot or must not be saved are written as references and swapped back for the
running desk's own objects on restore: locks, the SQLite store, a live broker feed, the Groww
client (which holds credentials), the Telegram notifier and the simulator's listeners (its
hooks to Telegram). A file saved by a different version of the code is ignored.
"""

from __future__ import annotations

import hashlib
import io
import itertools
import os
import pickle
import re
import sqlite3
import threading
from pathlib import Path

# The parts of DeskState that make up "where you were". Broker connections are not here: the
# desk reconnects those itself from its broker files.
SESSION_ATTRS = ("seed", "market", "clock", "feed", "prev", "frame", "day_spots", "daily_bars",
                 "sim", "sim_message", "simlab", "watched", "generator", "news", "overnight",
                 "autorun", "autorun_steps", "away_log", "away_seq")

_fingerprints: dict[tuple[str, ...], str] = {}


def code_fingerprint(extra_files=()) -> str:
    key = tuple(str(Path(f).resolve()) for f in extra_files)
    if key not in _fingerprints:
        h = hashlib.sha256()
        pkg = Path(__file__).resolve().parent
        for f in sorted(pkg.glob("*.py")) + [Path(f).resolve() for f in extra_files]:
            h.update(f.name.encode())
            h.update(f.read_bytes())
        _fingerprints[key] = h.hexdigest()[:16]
    return _fingerprints[key]


def _count_next(counter) -> tuple[int, int]:
    m = re.fullmatch(r"count\((-?\d+)(?:,\s*(-?\d+))?\)", repr(counter))
    if not m:
        raise TypeError("unexpected itertools.count")
    return int(m.group(1)), int(m.group(2) or 1)


def _live_types():
    from .feeds import _APIFeed
    from .groww import GrowwTrader
    from .notify import Notifier
    from .telemetry import TelemetryStore

    locks = (type(threading.Lock()), type(threading.RLock()), threading.Condition, threading.Event)
    return locks, TelemetryStore, sqlite3.Connection, _APIFeed, GrowwTrader, Notifier


def save_session(state, path, attrs=SESSION_ATTRS, extra_files=()) -> bool:
    locks, Store, Conn, LiveFeed, Trader, Notifier = _live_types()
    listeners = getattr(getattr(state, "sim", None), "listeners", None)

    class SessionPickler(pickle.Pickler):
        def persistent_id(self, obj):
            if listeners is not None and obj is listeners:
                return ("listeners",)
            if isinstance(obj, Notifier):
                return ("notifier",)
            if isinstance(obj, locks):
                return ("lock", type(obj).__name__)
            if isinstance(obj, itertools.count):
                return ("count",) + _count_next(obj)
            if isinstance(obj, (Store, Conn)):
                return ("store",)
            if isinstance(obj, LiveFeed):
                return ("live-feed",)
            if isinstance(obj, Trader):
                return ("groww",)
            return None

    try:
        buf = io.BytesIO()
        with state.lock:  # one consistent moment, not half a step
            values = {a: getattr(state, a) for a in attrs if hasattr(state, a)}
            SessionPickler(buf, protocol=pickle.HIGHEST_PROTOCOL).dump(
                {"code": code_fingerprint(extra_files), "attrs": values})
        target = Path(path)
        target.parent.mkdir(parents=True, exist_ok=True)
        tmp = target.with_suffix(".tmp")
        fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "wb") as fh:
            fh.write(buf.getvalue())
        tmp.replace(target)  # never leave a half-written file behind
        return True
    except Exception as err:  # saving is best effort; the desk itself keeps working
        print(f"[desk] could not save session: {type(err).__name__}: {err}", flush=True)
        return False


def restore_session(state, path, attrs=SESSION_ATTRS, extra_files=()) -> bool:
    source = Path(path)
    if not source.exists():
        return False
    fresh_store = state.sim.store if getattr(state, "sim", None) is not None else None
    fresh_listeners = getattr(getattr(state, "sim", None), "listeners", [])
    makers = {"lock": threading.Lock, "RLock": threading.RLock, "Condition": threading.Condition,
              "Event": threading.Event}

    class SessionUnpickler(pickle.Unpickler):
        def persistent_load(self, pid):
            kind = pid[0]
            if kind == "lock":
                return makers.get(pid[1], threading.RLock)()
            if kind == "count":
                return itertools.count(pid[1], pid[2])
            if kind == "store":
                return fresh_store
            if kind == "live-feed":
                return state.live_feed
            if kind == "groww":
                return state.groww_trader
            if kind == "listeners":
                return fresh_listeners
            if kind == "notifier":
                return getattr(state, "notifier", None)
            raise pickle.UnpicklingError(f"unknown reference {kind!r}")

    try:
        data = SessionUnpickler(io.BytesIO(source.read_bytes())).load()
        if not isinstance(data, dict) or data.get("code") != code_fingerprint(extra_files):
            source.unlink()  # saved by a different version of the app: start fresh
            print("[desk] saved session was from a different version of the code; starting fresh", flush=True)
            return False
        with state.lock:
            for name, value in data["attrs"].items():
                if name in attrs:
                    setattr(state, name, value)
        return True
    except Exception as err:
        print(f"[desk] saved session ignored: {type(err).__name__}: {err}", flush=True)
        try:
            source.unlink()
        except OSError:
            pass
        return False
