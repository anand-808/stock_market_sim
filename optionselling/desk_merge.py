"""Move paper trades from one desk to another (the phone app's desk into the laptop's).

The laptop desk is the one place trades live. A desk that kept its own trades (the in-browser phone
app) exports them with `export_bundle`, and the laptop adds them with `import_bundle`:

* the trade history from the database: sim_trades, sim_trade_changes and their sim_journal rows;
* the positions themselves (open ones keep being marked and managed by the laptop's exit rules),
  from the running desk and from sessions an older version of the app set aside.

Imported trades get a prefix ("P-R0001"), so they never clash with the laptop's own ids, and a
trade already imported is skipped: importing the same file twice changes nothing.
"""

from __future__ import annotations

import base64
import json
import sqlite3
import tempfile
from datetime import datetime
from pathlib import Path

from .session_store import code_fingerprint, load_sim, sim_to_bytes

FORMAT = "optionselling-desk-export"
VERSION = 1
SIM_TABLES = ("sim_trades", "sim_trade_changes", "sim_journal")
TRADE_COLUMNS = ("trade_id", "opened_ts", "opened_local", "strategy", "legs", "entry_premium", "sl", "target",
                 "market_state", "status", "closed_ts", "closed_local", "exit_reason", "exit_value", "gd",
                 "exit_state")
CHANGE_COLUMNS = ("trade_id", "ts", "ts_local", "field", "old_value", "new_value", "reason", "market_state")
JOURNAL_COLUMNS = ("ts", "ts_local", "trade_id", "action", "detail")
MAX_IMPORT_BYTES = 20_000_000


def _b64(data: bytes) -> str:
    return base64.b64encode(data).decode("ascii")


def _db_bytes(conn: sqlite3.Connection) -> bytes:
    """A small SQLite file with only the paper-trade tables of conn."""
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "trades.db"
        out = sqlite3.connect(path)
        try:
            for table, cols in (("sim_trades", TRADE_COLUMNS), ("sim_trade_changes", CHANGE_COLUMNS),
                                ("sim_journal", JOURNAL_COLUMNS)):
                out.execute(f"CREATE TABLE {table} ({', '.join(cols)})")
                try:
                    rows = conn.execute(f"SELECT {', '.join(cols)} FROM {table}").fetchall()
                except sqlite3.OperationalError:
                    rows = []
                out.executemany(f"INSERT INTO {table} VALUES ({', '.join('?' * len(cols))})", [tuple(r) for r in rows])
            out.commit()
        finally:
            out.close()
        return path.read_bytes()


def session_files(state) -> list[Path]:
    """Saved and set-aside session files next to the desk's session (or its database)."""
    base = getattr(state, "session_path", None)
    folder = Path(base).parent if base else (Path(state.db_path).parent if str(state.db_path) != ":memory:" else None)
    if folder is None or not folder.exists():
        return []
    return sorted(p for p in folder.iterdir()
                  if p.is_file() and "session.pickle" in p.name and not p.name.endswith(".tmp"))


def export_bundle(state, source: str = "desk") -> dict:
    """Everything needed to rebuild this desk's paper trades on another desk."""
    sims = []
    with state.lock:
        if state.sim is not None:
            sims.append({"name": "running", "data": _b64(sim_to_bytes(state.sim))})
        conn = state.sim.store.conn if state.sim is not None and state.sim.store is not None else None
        db = _db_bytes(conn) if conn is not None else b""
    for path in session_files(state):
        sims.append({"name": path.name, "data": _b64(path.read_bytes())})
    open_n = sum(1 for p in state.sim.positions.values() if p.status == "open") if state.sim else 0
    return {"format": FORMAT, "version": VERSION, "source": source, "code": code_fingerprint(),
            "exported_at": datetime.now().isoformat(timespec="seconds"), "db": _b64(db), "sims": sims,
            "summary": {"positions": len(state.sim.positions) if state.sim else 0, "open": open_n}}


def _decode(bundle: dict) -> tuple[bytes, list[tuple[str, bytes]]]:
    if not isinstance(bundle, dict) or bundle.get("format") != FORMAT:
        raise ValueError("not a desk export file")
    if int(bundle.get("version", 0)) > VERSION:
        raise ValueError("this export was made by a newer version of the desk; update the laptop first")
    try:
        db = base64.b64decode(bundle.get("db") or "")
        sims = [(str(s.get("name", "?")), base64.b64decode(s["data"])) for s in bundle.get("sims") or []]
    except (ValueError, KeyError, TypeError) as err:
        raise ValueError(f"the export file is damaged: {err}") from None
    return db, sims


def import_bundle(state, bundle: dict, prefix: str = "P-") -> dict:
    """Add another desk's paper trades to this one. Returns what was added and skipped."""
    prefix = str(prefix or "P-")
    db, sims = _decode(bundle)
    if state.sim is None or state.sim.store is None:
        raise ValueError("this desk has no trade store to import into")
    store = state.sim.store
    report = {"trades_added": 0, "trades_skipped": 0, "positions_added": 0, "open_added": 0,
              "positions_skipped": 0, "unreadable": [], "prefix": prefix}

    # 1. Trade history from the other desk's database.
    imported_ids: set[str] = set()
    if db:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "other.db"
            path.write_bytes(db)
            other = sqlite3.connect(path)
            try:
                trades = other.execute(f"SELECT {', '.join(TRADE_COLUMNS)} FROM sim_trades").fetchall()
                changes = other.execute(f"SELECT {', '.join(CHANGE_COLUMNS)} FROM sim_trade_changes").fetchall()
                journal = other.execute(f"SELECT {', '.join(JOURNAL_COLUMNS)} FROM sim_journal "
                                        "WHERE trade_id IS NOT NULL").fetchall()
            except sqlite3.DatabaseError as err:
                raise ValueError(f"the export's trade history cannot be read: {err}") from None
            finally:
                other.close()
        with state.lock, store.conn:
            for row in trades:
                new_id = prefix + str(row[0])
                if store.has_sim_trade(new_id):
                    report["trades_skipped"] += 1
                    continue
                store.conn.execute(f"INSERT INTO sim_trades ({', '.join(TRADE_COLUMNS)}) VALUES "
                                   f"({', '.join('?' * len(TRADE_COLUMNS))})", (new_id, *row[1:]))
                imported_ids.add(str(row[0]))
                report["trades_added"] += 1
            store.conn.executemany(
                f"INSERT INTO sim_trade_changes ({', '.join(CHANGE_COLUMNS)}) VALUES ({', '.join('?' * len(CHANGE_COLUMNS))})",
                [(prefix + str(r[0]), *r[1:]) for r in changes if str(r[0]) in imported_ids])
            store.conn.executemany(
                f"INSERT INTO sim_journal ({', '.join(JOURNAL_COLUMNS)}) VALUES ({', '.join('?' * len(JOURNAL_COLUMNS))})",
                [(*r[:2], prefix + str(r[2]), *r[3:]) for r in journal if str(r[2]) in imported_ids])

    # 2. The positions, so open ones are marked and managed here from now on.
    seen: set[tuple[str, str]] = set()
    with state.lock:
        for name, data in sims:
            try:
                other_sim = load_sim(data)
            except Exception as err:   # an export from code too different to read
                report["unreadable"].append(f"{name}: {type(err).__name__}: {err}")
                continue
            if other_sim is None:
                continue
            for old_id, pos in getattr(other_sim, "positions", {}).items():
                key = (str(old_id), pos.opened_at.isoformat())
                if key in seen:
                    continue
                seen.add(key)
                new_id = prefix + str(old_id)
                mine = state.sim.positions.get(new_id)
                if mine is not None:
                    if mine.opened_at == pos.opened_at:
                        report["positions_skipped"] += 1
                        continue
                    new_id = f"{new_id}-{pos.opened_at:%m%d%H%M}"   # a different trade that reused the id
                    if new_id in state.sim.positions:
                        report["positions_skipped"] += 1
                        continue
                pos.trade_id = new_id
                state.sim.positions[new_id] = pos
                for rec in getattr(other_sim, "actions", []):
                    if rec.get("trade_id") == old_id:
                        state.sim.actions.append(dict(rec, trade_id=new_id))
                report["positions_added"] += 1
                report["open_added"] += pos.status == "open"
        state.sim.actions.sort(key=lambda r: r.get("ts") or "")
        state.dirty = True
    return report


def bundle_from_json(text: str | bytes) -> dict:
    if len(text) > MAX_IMPORT_BYTES:
        raise ValueError("export file too large")
    try:
        return json.loads(text)
    except json.JSONDecodeError as err:
        raise ValueError(f"not a desk export file ({err})") from None
