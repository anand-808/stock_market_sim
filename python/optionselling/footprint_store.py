"""Read the footprint bars the Rust desk records, for training.

The desk appends every closed one-minute footprint bar to ``<data>/footprint/footprint-YYYY-MM-DD.jsonl``
(one JSON object a line) and gzips earlier days to ``.jsonl.gz``. Each record has:

    code, symbol, t (bar start, ISO with offset), o, h, l, c,
    vol, buy, sell, delta, cum_delta (running delta for the day),
    poc, va_high, va_low, imb_buy, imb_sell (diagonal 3:1 imbalances),
    stacks ([side, high, low] runs of 3+ imbalances), unfinished_high, unfinished_low,
    levels ([price, sell volume, buy volume] for every traded price, low to high)

Only the standard library is needed; ``bars_frame`` returns a pandas DataFrame when pandas is installed.
"""

from __future__ import annotations

import gzip
import json
import re
from pathlib import Path
from typing import Iterable, Iterator

DAY_FILE = re.compile(r"^footprint-(\d{4}-\d{2}-\d{2})\.jsonl(\.gz)?$")


def day_files(folder: str | Path) -> list[tuple[str, Path]]:
    """(day, path) for every recorded day in ``folder``, oldest first. A day with both a plain and a gzipped
    file (recorded in two goes, not yet joined) lists both."""
    out = []
    for p in Path(folder).iterdir():
        m = DAY_FILE.match(p.name)
        if m:
            out.append((m.group(1), p))
    return sorted(out, key=lambda x: (x[0], x[1].suffix == ".jsonl"))


def read_file(path: str | Path) -> Iterator[dict]:
    """The records of one file; a half-written last line (the desk stopped mid-write) is skipped."""
    path = Path(path)
    opener = gzip.open if path.suffix == ".gz" else open
    with opener(path, "rt", encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            if not line:
                continue
            try:
                yield json.loads(line)
            except json.JSONDecodeError:
                continue


def read_days(folder: str | Path, codes: Iterable[str] | None = None,
              start: str | None = None, end: str | None = None) -> Iterator[dict]:
    """Every record from ``start`` to ``end`` (ISO days, both included), optionally for some codes only."""
    keep = set(codes) if codes else None
    for day, path in day_files(folder):
        if (start and day < start) or (end and day > end):
            continue
        for rec in read_file(path):
            if keep is None or rec.get("code") in keep:
                yield rec


def bars_frame(folder: str | Path, codes: Iterable[str] | None = None,
               start: str | None = None, end: str | None = None, with_levels: bool = False):
    """The records as a pandas DataFrame indexed by (code, t), one row a bar. ``levels`` and ``stacks`` are
    left out unless ``with_levels``."""
    import pandas as pd

    rows = []
    for rec in read_days(folder, codes, start, end):
        if not with_levels:
            rec = {k: v for k, v in rec.items() if k not in ("levels", "stacks")}
        rows.append(rec)
    df = pd.DataFrame(rows)
    if df.empty:
        return df
    df["t"] = pd.to_datetime(df["t"])
    return df.drop_duplicates(["code", "t"], keep="last").set_index(["code", "t"]).sort_index()
