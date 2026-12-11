"""The minute store: intraday candles of Nifty 50 and India VIX on disk, as Parquet files read with DuckDB.

One file per series under the store folder (default `data/minute`, or the OPTIONSELLING_MINUTE_STORE
environment variable): `nifty_1m.parquet`, `vix_5m.parquet` and so on. Columns: ts (IST wall clock, naive),
open, high, low, close and volume (0 for an index). A bar is labelled by its start minute, as brokers do:
the 09:15 bar covers 09:15:00 to 09:15:59.

* `tools/merge_minute_history.py` fills it from Kite's historical JSON (Nifty 1-minute bars from January 2015).
* `MinuteStore.load` reads a date range; DuckDB is used when installed (it reads only the rows asked for),
  otherwise pandas with pyarrow.
* `resample` builds 3, 5, 15 or 60-minute bars anchored at the 09:15 open, and `daily` the day bars, so every
  timeframe the indicators use comes from the same minute data.
* `coverage` tells, per day, how many bars there are, so short days (Muhurat sessions, feed gaps) can be left out.
"""
from __future__ import annotations

import os
from dataclasses import dataclass
from datetime import date, datetime, time
from pathlib import Path

import numpy as np
import pandas as pd

DEFAULT_STORE = Path(os.environ.get("OPTIONSELLING_MINUTE_STORE",
                                    Path(__file__).resolve().parent.parent / "data" / "minute"))
SESSION_OPEN = time(9, 15)
SESSION_CLOSE = time(15, 30)
FULL_DAY_BARS = 375            # 09:15 to 15:29, one bar a minute
COLUMNS = ("open", "high", "low", "close", "volume")

# Price levels that tell the series apart (medians of a file's closes).
_LEVELS = {"nifty": (3_000.0, 100_000.0), "vix": (5.0, 150.0)}


def classify_series(df: pd.DataFrame) -> str | None:
    """'nifty_1m', 'vix_5m' and so on from a frame's price level and bar spacing; None when unclear."""
    if df.empty:
        return None
    level = float(np.nanmedian(df["close"].to_numpy(dtype=float)))
    name = next((n for n, (lo, hi) in _LEVELS.items() if lo <= level <= hi), None)
    if name is None:
        return None
    ts = pd.to_datetime(df["ts"]).sort_values()
    steps = ts.diff().dropna()
    steps = steps[steps < pd.Timedelta(hours=1)]
    if steps.empty:
        return None
    minutes = int(round(steps.dt.total_seconds().mode().iloc[0] / 60))
    return f"{name}_{minutes}m" if minutes in (1, 3, 5, 10, 15, 30, 60) else None


@dataclass
class MinuteStore:
    root: Path = DEFAULT_STORE

    def path(self, series: str) -> Path:
        return Path(self.root) / f"{series}.parquet"

    def series(self) -> list[str]:
        return sorted(p.stem for p in Path(self.root).glob("*.parquet")) if Path(self.root).exists() else []

    # ---- writing ----------------------------------------------------------------------------

    def merge(self, series: str, new: pd.DataFrame) -> str:
        """Add bars to a series (a bar already stored is replaced by the new one). Returns a short report."""
        new = _clean(new)
        path = self.path(series)
        old = pd.read_parquet(path) if path.exists() else None
        before = 0 if old is None else len(old)
        merged = new if old is None else pd.concat([_clean(old), new])
        merged = merged.drop_duplicates("ts", keep="last").sort_values("ts").reset_index(drop=True)
        path.parent.mkdir(parents=True, exist_ok=True)
        tmp = path.with_suffix(".tmp")
        merged.to_parquet(tmp, index=False)
        os.replace(tmp, path)
        days = merged["ts"].dt.normalize().nunique()
        return (f"{len(merged):,} bars ({len(merged) - before:+,}), {days:,} days, "
                f"{merged['ts'].iloc[0]:%Y-%m-%d} to {merged['ts'].iloc[-1]:%Y-%m-%d} -> {path}")

    # ---- reading ----------------------------------------------------------------------------

    def load(self, series: str, start: date | datetime | str | None = None,
             end: date | datetime | str | None = None) -> pd.DataFrame:
        """Bars of a series between start and end (dates are inclusive), indexed by ts."""
        path = self.path(series)
        if not path.exists():
            raise FileNotFoundError(f"no minute data for {series} at {path}; run tools/merge_minute_history.py")
        lo = _bound(start, low=True)
        hi = _bound(end, low=False)
        df = _read_duckdb(path, lo, hi)
        if df is None:
            df = pd.read_parquet(path)
            if lo is not None:
                df = df[df["ts"] >= lo]
            if hi is not None:
                df = df[df["ts"] < hi]
        df = df.sort_values("ts").set_index("ts")
        return df[[c for c in COLUMNS if c in df.columns]]

    def coverage(self, series: str) -> pd.DataFrame:
        """Bars per day, first and last bar time, and whether the day is a full session."""
        df = self.load(series).reset_index()
        g = df.groupby(df["ts"].dt.date)["ts"]
        out = pd.DataFrame({"bars": g.size(), "first": g.min().dt.time, "last": g.max().dt.time})
        step = int(series.rsplit("_", 1)[-1].rstrip("m") or 1)
        out["full"] = out["bars"] >= (FULL_DAY_BARS // step) * 0.97
        out.index.name = "day"
        return out


def _clean(df: pd.DataFrame) -> pd.DataFrame:
    df = df.copy()
    df["ts"] = pd.to_datetime(df["ts"])
    if getattr(df["ts"].dt, "tz", None) is not None:
        df["ts"] = df["ts"].dt.tz_convert("Asia/Kolkata").dt.tz_localize(None)
    for c in COLUMNS:
        if c not in df:
            df[c] = 0.0
        df[c] = pd.to_numeric(df[c], errors="coerce").astype("float64")
    df = df[(df[["open", "high", "low", "close"]] > 0).all(axis=1)]
    return df[["ts", *COLUMNS]]


def _bound(value, low: bool):
    if value is None:
        return None
    if isinstance(value, str):
        value = pd.Timestamp(value)
    if isinstance(value, datetime) or isinstance(value, pd.Timestamp):
        ts = pd.Timestamp(value)
        if ts.tzinfo is not None:
            ts = ts.tz_convert("Asia/Kolkata").tz_localize(None)
        if not low and ts == ts.normalize():
            ts = ts + pd.Timedelta(days=1)       # a bare date as the end means the whole day
        return ts
    ts = pd.Timestamp(value)
    return ts if low else ts + pd.Timedelta(days=1)


def _read_duckdb(path: Path, lo, hi) -> pd.DataFrame | None:
    try:
        import duckdb
    except ImportError:
        return None
    where, params = [], []
    if lo is not None:
        where.append("ts >= ?"); params.append(lo.to_pydatetime())
    if hi is not None:
        where.append("ts < ?"); params.append(hi.to_pydatetime())
    sql = f"SELECT * FROM read_parquet('{path.as_posix()}')" + (" WHERE " + " AND ".join(where) if where else "")
    with duckdb.connect() as con:
        return con.execute(sql, params).df()


# ---- timeframes -----------------------------------------------------------------------------

def resample(df: pd.DataFrame, minutes: int) -> pd.DataFrame:
    """Bars of `minutes` anchored at the 09:15 open of each day (09:15, 09:20, ... for 5 minutes).

    A bar is labelled by its start, and only the minutes the source holds go into it (a short last bar
    stays short rather than being invented)."""
    if minutes <= 1:
        return df.copy()
    idx = df.index
    day = idx.normalize()
    since_open = (idx - day - pd.Timedelta(hours=9, minutes=15)) // pd.Timedelta(minutes=1)
    label = day + pd.Timedelta(hours=9, minutes=15) + pd.to_timedelta((since_open // minutes) * minutes, unit="m")
    g = df.groupby(label)
    out = pd.DataFrame({"open": g["open"].first(), "high": g["high"].max(), "low": g["low"].min(),
                        "close": g["close"].last()})
    if "volume" in df:
        out["volume"] = g["volume"].sum()
    out.index.name = "ts"
    return out


def daily(df: pd.DataFrame) -> pd.DataFrame:
    """Day bars (open, high, low, close, volume) from intraday bars, indexed by the date."""
    g = df.groupby(df.index.date)
    out = pd.DataFrame({"open": g["open"].first(), "high": g["high"].max(), "low": g["low"].min(),
                        "close": g["close"].last()})
    if "volume" in df:
        out["volume"] = g["volume"].sum()
    out.index = pd.to_datetime(out.index)
    out.index.name = "day"
    return out


def full_days(store: MinuteStore, series: str) -> set[date]:
    cov = store.coverage(series)
    return set(cov.index[cov["full"]])


def session_days(store: MinuteStore, series: str = "nifty_1m") -> set[date]:
    """Regular trading days: weekday sessions that opened by 10:00, short ones included (a day with a gap in
    the data, or the 24 Feb 2021 outage, still counts). Muhurat sessions (evening or afternoon only) and
    Saturday drills do not: no expiry falls on them and they add almost no time to an option's life."""
    cov = store.coverage(series)
    keep = [d for d, first in zip(cov.index, cov["first"]) if d.weekday() < 5 and first <= time(10, 0)]
    return set(keep)
