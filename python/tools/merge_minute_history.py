"""Merge broker minute-candle files (Kite's historical JSON) into the minute store (Parquet, one file per series).

    python tools/merge_minute_history.py FILE_OR_DIR [...] [--store data/minute]
    python tools/merge_minute_history.py kite_pull/sensex --series sensex_1m [--since 2019-01-01]

Each input is a JSON response {"data": [{"date", "open", "high", "low", "close", "volume"}, ...]}; a directory
means every *.txt / *.json file in it. Which series a file holds is told by its price level (Nifty 50 is in the
thousands, India VIX under 100) and its bar spacing (1 or 5 minutes), so the files can be given in any order and
mixed. Every index above 3,000 reads as Nifty, so other indices (Sensex, Fin Nifty, Midcap Select, Next 50, Bank
Nifty) need --series to name the series. Rows already in the store are kept; a bar present in both is taken from the newer file. Files that are not
candle responses are skipped.
"""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

import pandas as pd  # noqa: E402

from optionselling.minute_store import DEFAULT_STORE, MinuteStore, classify_series  # noqa: E402


def _files(paths: list[str]) -> list[Path]:
    out: list[Path] = []
    for p in map(Path, paths):
        if p.is_dir():
            out += sorted(q for q in p.iterdir() if q.suffix in (".txt", ".json"))
        elif p.exists():
            out.append(p)
    return out


def _frame(path: Path) -> pd.DataFrame | None:
    try:
        payload = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    rows = payload.get("data") if isinstance(payload, dict) else None
    if not isinstance(rows, list) or not rows or not isinstance(rows[0], dict) or "open" not in rows[0]:
        return None
    df = pd.DataFrame(rows)
    if "date" not in df:
        return None
    df["ts"] = pd.to_datetime(df["date"], utc=True).dt.tz_convert("Asia/Kolkata").dt.tz_localize(None)
    cols = ["ts", "open", "high", "low", "close"] + (["volume"] if "volume" in df else [])
    return df[cols]


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("inputs", nargs="+")
    ap.add_argument("--store", default=str(DEFAULT_STORE))
    ap.add_argument("--series", help="the series every input holds (e.g. finnifty_1m), instead of telling it by price")
    ap.add_argument("--since", help="drop bars before this day (YYYY-MM-DD)")
    args = ap.parse_args()
    store = MinuteStore(Path(args.store))
    batches: dict[str, list[pd.DataFrame]] = {}
    skipped = 0
    for path in _files(args.inputs):
        df = _frame(path)
        if df is None or df.empty:
            skipped += 1
            continue
        if args.since:
            df = df[df["ts"] >= pd.Timestamp(args.since)]
            if df.empty:
                skipped += 1
                continue
        series = args.series or classify_series(df)
        if series is None:
            print(f"skip {path.name}: could not tell which series it is")
            skipped += 1
            continue
        df["_mtime"] = path.stat().st_mtime
        batches.setdefault(series, []).append(df)
    for series, frames in sorted(batches.items()):
        new = pd.concat(frames).sort_values(["ts", "_mtime"]).drop_duplicates("ts", keep="last").drop(columns="_mtime")
        report = store.merge(series, new)
        print(f"{series}: {report}")
    if skipped:
        print(f"{skipped} file(s) were not candle responses and were skipped")


if __name__ == "__main__":
    main()
