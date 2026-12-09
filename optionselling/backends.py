"""Storage backends.

The only module that imports the SQLite and Parquet libraries; everything else goes
through these helpers.
"""
from __future__ import annotations

import sqlite3
from pathlib import Path

PARQUET_SUFFIX = ".parquet"


def open_sqlite(path: str | Path, shared: bool = False) -> sqlite3.Connection:
    """shared=True lets one connection serve several threads (callers serialise access)."""
    memory = str(path) == ":memory:"
    if not memory:
        Path(path).parent.mkdir(parents=True, exist_ok=True)
    conn = sqlite3.connect(str(path), check_same_thread=not shared)
    conn.row_factory = sqlite3.Row
    if not memory:
        conn.execute("PRAGMA journal_mode=WAL")
    conn.execute("PRAGMA foreign_keys=ON")
    return conn


def parquet_available() -> bool:
    try:
        import pandas  # noqa: F401
        import pyarrow  # noqa: F401
    except ImportError:
        return False
    return True


def write_parquet(records: list[dict], path: str | Path) -> Path:
    import pandas as pd

    out_path = Path(path)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    pd.DataFrame.from_records(records).to_parquet(out_path, index=False)
    return out_path


def read_parquet(path: str | Path) -> list[dict]:
    import pandas as pd

    return pd.read_parquet(path).to_dict("records")
