"""The tape the trade-management labs run on: Nifty in five-minute bars with India VIX at each bar's start and end.

    python tools/build_manage_tape.py --out nifty_5m.npz                      from the minute store (nifty_1m, vix_5m)
    python tools/build_manage_tape.py --out nifty_5m.npz --kite DIR           from saved Kite historical answers (JSON)

--kite reads every *.json and *.txt of a folder that holds {"data": [{date, open, high, low, close}, ...]}: five-minute
Nifty bars, and India VIX in any bar size. Short sessions are kept out later, by manage_lab.Tape.
"""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

import numpy as np  # noqa: E402
import pandas as pd  # noqa: E402

PRICES = ["open", "high", "low", "close"]


def tape_of(nifty: pd.DataFrame, vix: list[pd.DataFrame]) -> dict:
    """`nifty`: five-minute bars with a `ts` column (bar starts, IST). `vix`: frames of any bar size."""
    n = nifty.drop_duplicates("ts").sort_values("ts")
    at = n.ts.dt.hour * 60 + n.ts.dt.minute
    n = n[(at >= 555) & (at < 930)]
    size = n.groupby(n.ts.dt.normalize()).ts.transform("size")
    n = n[size >= 70].reset_index(drop=True)
    points = []                                                 # a bar's open is known at its start, its close at its end
    for v in vix:
        step = v.ts.sort_values().diff().mode()[0]
        points += [pd.DataFrame({"t": v.ts, "v": v.open}), pd.DataFrame({"t": v.ts + step, "v": v.close})]
    p = pd.concat(points).sort_values("t", kind="stable").drop_duplicates("t", keep="last")
    p = p[p.v > 5]

    def known(t):
        i = np.searchsorted(p.t.to_numpy(), t.to_numpy(), side="right") - 1
        return np.where(i >= 0, p.v.to_numpy()[np.maximum(i, 0)], np.nan)
    out = {"ts": n.ts.to_numpy().astype("datetime64[m]"), **{c: n[c].to_numpy(float) for c in PRICES}}
    return out | {"vix": known(n.ts + pd.Timedelta(minutes=5)), "vix_o": known(n.ts)}


def from_kite(folder: Path) -> tuple[pd.DataFrame, list[pd.DataFrame]]:
    nifty, vix = [], []
    for f in sorted(folder.rglob("*")):
        if f.suffix not in (".json", ".txt"):
            continue
        try:
            rows = json.loads(f.read_text(encoding="utf-8"))["data"]
            d = pd.DataFrame(rows)
            d["ts"] = pd.to_datetime(d["date"], utc=True).dt.tz_convert("Asia/Kolkata").dt.tz_localize(None)
            (vix if d.close.median() < 150 else nifty).append(d[["ts", *PRICES]])
        except (ValueError, KeyError, TypeError, AttributeError):
            print("not bars, left out:", f.name)
    return pd.concat(nifty), vix


def from_store() -> tuple[pd.DataFrame, list[pd.DataFrame]]:
    from optionselling.minute_store import MinuteStore
    s = MinuteStore()
    n = s.load("nifty_1m", start="2015-01-01")
    b = n.groupby(n.index.floor("5min")).agg(open=("open", "first"), high=("high", "max"), low=("low", "min"), close=("close", "last"))
    return b.rename_axis("ts").reset_index(), [s.load("vix_5m").reset_index()[["ts", *PRICES]]]


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--out", required=True)
    ap.add_argument("--kite")
    ap.add_argument("--start", default="2019-02-01", help="the option estimator's Nifty weeklies start here")
    a = ap.parse_args()
    nifty, vix = from_kite(Path(a.kite)) if a.kite else from_store()
    z = tape_of(nifty[nifty.ts >= a.start], vix)
    np.savez_compressed(a.out, **z)
    d = np.unique(z["ts"].astype("datetime64[D]"))
    print(f"{len(d)} sessions, {d[0]} to {d[-1]}, {np.isnan(z['vix']).sum()} bars with no VIX -> {a.out}")


if __name__ == "__main__":
    main()
