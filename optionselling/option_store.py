"""Recorded 1-minute candles of Nifty option contracts, for backtests on real prices.

Source: INDstocks keeps 1-minute candles of expired Nifty options (every weekly expiry since 3 April 2025).
`tools/fetch_expired_options.py` runs on the server (where the broker token is) and writes one gzip CSV per
trading day: the nearest two expiries, every strike within 750 points of that day's range, calls and puts.
`merge` turns those files into monthly Parquet files under data/options_1m (or OPTIONSELLING_OPTION_STORE):

    day, ts (IST, naive, bar start), expiry, strike, is_call, open, high, low, close, volume

`day_book(day)` loads one day as a dict keyed (expiry, strike, is_call) -> DataFrame indexed by ts, which is
what the backtester's price source asks for. A minute with no trade has no candle; the price source carries
the last price forward.
"""
from __future__ import annotations

import gzip
import os
from dataclasses import dataclass, field
from datetime import date
from pathlib import Path

import pandas as pd

DEFAULT_STORE = Path(os.environ.get("OPTIONSELLING_OPTION_STORE",
                                    Path(__file__).resolve().parent.parent / "data" / "options_1m"))
COLUMNS = ["day", "ts", "expiry", "strike", "is_call", "open", "high", "low", "close", "volume"]
IST_OFFSET = pd.Timedelta(hours=5, minutes=30)


def read_day_file(path: Path | str) -> pd.DataFrame:
    """One day file written on the server (expiry, strike, kind U/L, ts epoch seconds, OHLC, volume)."""
    with gzip.open(path, "rt") as fh:
        df = pd.read_csv(fh)
    if df.empty:
        return pd.DataFrame(columns=COLUMNS)
    df["ts"] = pd.to_datetime(df["ts"], unit="s") + IST_OFFSET
    df["day"] = df["ts"].dt.normalize()
    df["expiry"] = pd.to_datetime(df["expiry"])
    df["is_call"] = df["kind"].astype(str).str.upper().eq("U")
    for col in ("strike", "open", "high", "low", "close", "volume"):
        df[col] = pd.to_numeric(df[col], errors="coerce")
    df = df.dropna(subset=["close"])
    df = df[(df["close"] > 0) & (df["ts"].dt.time >= pd.Timestamp("09:15").time())
            & (df["ts"].dt.time <= pd.Timestamp("15:30").time())]
    return df[COLUMNS]


@dataclass
class OptionStore:
    root: Path = DEFAULT_STORE
    _days: dict = field(default_factory=dict, repr=False)

    def months(self) -> list[str]:
        root = Path(self.root)
        return sorted(p.stem for p in root.glob("*.parquet")) if root.exists() else []

    def merge(self, files: list[Path]) -> str:
        """Add day files to the monthly Parquet files (a day already stored is replaced)."""
        frames = [read_day_file(f) for f in sorted(files)]
        frames = [f for f in frames if not f.empty]
        if not frames:
            return "nothing to add"
        new = pd.concat(frames, ignore_index=True)
        new["month"] = new["day"].dt.strftime("%Y-%m")
        Path(self.root).mkdir(parents=True, exist_ok=True)
        added = 0
        for month, part in new.groupby("month"):
            path = Path(self.root) / f"{month}.parquet"
            part = part.drop(columns="month")
            if path.exists():
                old = pd.read_parquet(path)
                old = old[~old["day"].isin(part["day"].unique())]
                part = pd.concat([old, part], ignore_index=True)
            part = part.drop_duplicates(["ts", "expiry", "strike", "is_call"], keep="last")
            part = part.sort_values(["day", "expiry", "strike", "is_call", "ts"]).reset_index(drop=True)
            tmp = path.with_suffix(".tmp")
            part.to_parquet(tmp, index=False)
            os.replace(tmp, path)
            added += len(part)
        days = new["day"].nunique()
        return f"{days} days, {len(new):,} candles merged; store now {len(self.months())} months under {self.root}"

    def days(self) -> list[date]:
        out: set[date] = set()
        for month in self.months():
            d = pd.read_parquet(Path(self.root) / f"{month}.parquet", columns=["day"])["day"].unique()
            out.update(pd.Timestamp(x).date() for x in d)
        return sorted(out)

    def day_book(self, day: date) -> dict[tuple[date, float, bool], pd.DataFrame]:
        """All stored contracts of one day: (expiry, strike, is_call) -> candles indexed by ts."""
        if day in self._days:
            return self._days[day]
        path = Path(self.root) / f"{day:%Y-%m}.parquet"
        book: dict = {}
        if path.exists():
            df = pd.read_parquet(path, filters=[("day", "==", pd.Timestamp(day))])
            for (exp, k, call), g in df.groupby(["expiry", "strike", "is_call"], sort=False):
                book[(pd.Timestamp(exp).date(), float(k), bool(call))] = g.set_index("ts")[
                    ["open", "high", "low", "close", "volume"]]
        if len(self._days) > 8:
            self._days.pop(next(iter(self._days)))
        self._days[day] = book
        return book
