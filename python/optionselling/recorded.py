"""Reads what the recorders and the prediction log saved, for training and fine-tuning (see RECORDERS.md).

    from optionselling import recorded
    p = recorded.predictions("data/recorder", model="multiday", target="signal_r")   # one row a prediction, with its error
    x = recorded.inputs(p)                                                            # what went in, as columns
    q = recorded.quotes("data/recorder", "2026-12-23")                                # a day of stock option quotes

The folder is `<the desk's database folder>/recorder`, copied from the server. Nothing here writes to it, but for
`log`, which writes predictions as lines for `optionselling-rs record log --file ...`.
"""
from __future__ import annotations

import json
import math
import sqlite3
from pathlib import Path

import pandas as pd


def _open(path: Path) -> sqlite3.Connection:
    if not path.is_file():
        raise FileNotFoundError(f"{path}: nothing recorded there")
    return sqlite3.connect(f"file:{path}?mode=ro", uri=True)


def predictions(folder: str | Path, *, scored: bool = True, **match: str) -> pd.DataFrame:
    """The prediction log, oldest first. `match`: model, instrument, target, source, version, label, kind."""
    where = ["status = 'scored'"] if scored else ["1"]
    known = {"model", "instrument", "target", "source", "version", "label", "kind"}
    for k in match:
        if k not in known:
            raise ValueError(f"no column {k!r} to match; there are {sorted(known)}")
        where.append(f"{k} = ?")
    con = _open(Path(folder) / "predictions.db")
    try:
        df = pd.read_sql(f"SELECT * FROM predictions WHERE {' AND '.join(where)} ORDER BY day, id", con, params=list(match.values()))
    finally:
        con.close()
    df["day"] = pd.to_datetime(df["day"])
    return df.drop(columns="work")


def inputs(df: pd.DataFrame) -> pd.DataFrame:
    """The `extra` of each prediction (its inputs and circumstances) as columns, on the same index."""
    return pd.DataFrame([json.loads(t) if isinstance(t, str) else {} for t in df["extra"]], index=df.index)


def table(folder: str | Path, name: str, symbol: str | None = None) -> pd.DataFrame:
    """A table of the recorders: quote_days, stock_days, flow_days, participant_oi, cues, ban_list, results_dates."""
    if name not in {"quote_days", "stock_days", "flow_days", "participant_oi", "cues", "ban_days", "ban_list", "results_dates", "job_runs"}:
        raise ValueError(f"no table {name!r}")
    con = _open(Path(folder) / "recorder.db")
    try:
        if symbol is None:
            return pd.read_sql(f"SELECT * FROM {name}", con)
        return pd.read_sql(f"SELECT * FROM {name} WHERE symbol = ? ORDER BY day", con, params=[symbol])
    finally:
        con.close()


def quotes(folder: str | Path, day: str) -> pd.DataFrame:
    """One day's readings of the F&O stocks' near-the-money options, every five minutes."""
    base = Path(folder) / "quotes" / f"quotes-{day}.csv"
    path = base if base.is_file() else base.with_suffix(".csv.gz")
    df = pd.read_csv(path, parse_dates=["expiry"])
    df["time"] = pd.to_datetime(day + " " + df["time"])
    return df


NEEDED = ("day", "made_at", "model", "instrument", "target")


def log(path: str | Path, rows: list[dict]) -> int:
    """Writes predictions made outside the desk to `path`, one JSON object a line, checked as the desk will check them.

    A row needs day, made_at, model, instrument, target and value (a class: label). A chance is 0 to 1. For the
    targets scored from daily prices (move_pct, max_up_pct, max_down_pct, up_chance, down_chance, touch_up_chance,
    touch_down_chance) give `sessions`, and for the chances `level` in percent."""
    out = []
    for i, r in enumerate(rows, 1):
        missing = [k for k in NEEDED if not r.get(k)]
        if missing:
            raise ValueError(f"row {i}: no {', '.join(missing)}")
        r = {k: (None if isinstance(v, float) and not math.isfinite(v) else v) for k, v in r.items()}
        kind = r.get("kind", "number")
        if kind == "class" and not r.get("label"):
            raise ValueError(f"row {i}: a class needs a label")
        if kind != "class" and r.get("value") is None:
            raise ValueError(f"row {i}: no value")
        if kind == "chance" and not 0 <= r["value"] <= 1:
            raise ValueError(f"row {i}: a chance of {r['value']} is not between 0 and 1")
        out.append(json.dumps(r))
    Path(path).write_text("\n".join(out) + "\n")
    return len(out)
