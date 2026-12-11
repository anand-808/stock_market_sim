"""Save and restore the desk's in-memory session (synthetic market, paper trades, SimLab).

Used by the laptop server (so a restart carries on where it stopped) and by the in-browser
phone build (so a page reload does). The file is written and read only by this program, on
this machine; it is a pickle, so never point it at a file from anywhere else.

Things that cannot or must not be saved are written as references and swapped back for the
running desk's own objects on restore: locks, the SQLite store, a live broker feed, the Groww
client (which holds credentials), the Telegram notifier and the simulator's listeners (its
hooks to Telegram).

A file saved by a different version of the code is carried over too, so a deploy or an update does not
wipe the simulation: attributes the newer code added are filled in (dataclass defaults, or the value a
fresh desk starts with), then `check` must run on the restored desk. Only when loading or the check fails
is the file set aside (<name>.set-aside-<time>, kept for export) and the desk starts fresh.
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
from dataclasses import MISSING, fields, is_dataclass
from datetime import datetime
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


def _pickler_class(listeners):
    locks, Store, Conn, LiveFeed, Trader, Notifier = _live_types()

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

    return SessionPickler


def save_session(state, path, attrs=SESSION_ATTRS, extra_files=()) -> bool:
    SessionPickler = _pickler_class(getattr(getattr(state, "sim", None), "listeners", None))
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


def _ours(obj) -> bool:
    return type(obj).__module__.startswith("optionselling") and hasattr(obj, "__dict__") and not isinstance(obj, type)


def backfill(value, fresh=None, _seen=None) -> None:
    """Give objects from an older session the attributes newer code expects: a dataclass's missing fields get
    their defaults, and an object of the same type as `fresh` gets fresh's attributes it lacks; recursively."""
    seen = set() if _seen is None else _seen
    if id(value) in seen:
        return
    seen.add(id(value))
    if isinstance(value, dict):
        for v in list(value.values()):
            backfill(v, None, seen)
        return
    if isinstance(value, (list, tuple, set, frozenset)):
        for v in list(value):
            backfill(v, None, seen)
        return
    if not _ours(value):
        return
    have = value.__dict__
    # object.__setattr__: a frozen dataclass (Settings) refuses setattr, and a field added to it in newer code
    # must still be filled in, or the whole session is set aside.
    if is_dataclass(value):
        for f in fields(value):
            if f.name not in have:
                if f.default is not MISSING:
                    object.__setattr__(value, f.name, f.default)
                elif f.default_factory is not MISSING:
                    object.__setattr__(value, f.name, f.default_factory())
    twin = fresh.__dict__ if fresh is not None and type(fresh) is type(value) else {}
    for k, v in twin.items():
        if k not in have:
            object.__setattr__(value, k, v)
    for k, v in list(have.items()):
        backfill(v, twin.get(k), seen)


def restore_session(state, path, attrs=SESSION_ATTRS, extra_files=(), check=None) -> bool:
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

    before = {a: getattr(state, a) for a in attrs if hasattr(state, a)}
    try:
        data = SessionUnpickler(io.BytesIO(source.read_bytes())).load()
        if not isinstance(data, dict) or not isinstance(data.get("attrs"), dict):
            raise pickle.UnpicklingError("not a desk session")
        same_code = data.get("code") == code_fingerprint(extra_files)
        with state.lock:
            for name, value in data["attrs"].items():
                if name in attrs:
                    if not same_code:
                        backfill(value, before.get(name))
                    setattr(state, name, value)
        if check is not None:
            check(state)
        if not same_code:
            print("[desk] saved session was from an older version of the code; carried it over", flush=True)
        return True
    except Exception as err:
        with state.lock:      # back to the fresh desk, untouched by the half-restored session
            for name, value in before.items():
                setattr(state, name, value)
        kept = set_aside(source)
        print(f"[desk] saved session could not be used ({type(err).__name__}: {err}); starting fresh "
              f"(kept as {kept.name if kept else 'nothing'})", flush=True)
        return False


SET_ASIDE_MARK = ".set-aside-"
KEEP_SET_ASIDE = 20


def set_aside(source: Path) -> Path | None:
    """Rename a session file the desk cannot use to <name>.set-aside-<time>, keeping the newest few."""
    try:
        stamp = datetime.now().strftime("%Y%m%d-%H%M%S")
        target = source.with_name(f"{source.name}{SET_ASIDE_MARK}{stamp}")
        source.replace(target)
        old = sorted(source.parent.glob(f"{source.name}{SET_ASIDE_MARK}*"))
        for extra in old[:-KEEP_SET_ASIDE]:
            extra.unlink()
        return target
    except OSError:
        return None


def sim_to_bytes(sim) -> bytes:
    """Pickle one Simulator (its positions and journal) the way sessions are saved."""
    buf = io.BytesIO()
    _pickler_class(getattr(sim, "listeners", None))(buf, protocol=pickle.HIGHEST_PROTOCOL).dump(
        {"code": code_fingerprint(), "sim": sim})
    return buf.getvalue()


def load_sim(data: bytes):
    """The Simulator in a saved session or in sim_to_bytes output, whatever code version saved it
    (the classes must still fit). Live connections come back as None. None when there is none."""
    makers = {"lock": threading.Lock, "RLock": threading.RLock, "Condition": threading.Condition,
              "Event": threading.Event}

    class Loose(pickle.Unpickler):
        def persistent_load(self, pid):
            kind = pid[0]
            if kind == "lock":
                return makers.get(pid[1], threading.RLock)()
            if kind == "count":
                return itertools.count(pid[1], pid[2])
            if kind == "listeners":
                return []
            return None

    payload = Loose(io.BytesIO(data)).load()
    if not isinstance(payload, dict):
        return None
    if "sim" in payload:
        return payload["sim"]
    return (payload.get("attrs") or {}).get("sim")
