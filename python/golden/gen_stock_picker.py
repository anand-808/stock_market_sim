"""Golden data for the desk's stock options picker (rust quant::stock_picker): measures, filters, movement,
version 0 scores, a scan and the standard trade's labels on seeded synthetic daily bars.

Run from the repo root: python3 -I python/golden/gen_stock_picker.py [out.json]
"""
import json
import sys
from dataclasses import asdict
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "python"))

import numpy as np  # noqa: E402
import pandas as pd  # noqa: E402

from optionselling import stock_picker as sp  # noqa: E402


def bars(seed, n=90, price=500.0, vol=1e6, jump_atr=0.0, vol_mult=1.0):
    rng = np.random.default_rng(seed)
    days = pd.bdate_range("2026-06-01", periods=n).strftime("%Y-%m-%d")
    c = price * np.exp(np.cumsum(rng.normal(0, 0.01, n)))
    o = np.r_[price, c[:-1]] * (1 + rng.normal(0, 0.003, n))
    h = np.maximum(o, c) * (1 + np.abs(rng.normal(0, 0.005, n)))
    lo = np.minimum(o, c) * (1 - np.abs(rng.normal(0, 0.005, n)))
    v = np.round(vol * (1 + rng.normal(0, 0.15, n)).clip(0.4))
    df = pd.DataFrame({"day": days, "open": o, "high": h, "low": lo, "close": c, "volume": v})
    if jump_atr:
        m = sp.measures(df.iloc[:-1])
        prev = c[-2]
        close = prev + jump_atr * m.atr
        op = prev + 0.1 * np.sign(jump_atr) * m.atr
        df.loc[n - 1, ["open", "close", "high", "low"]] = [op, close, max(op, close) + 0.05 * m.atr, min(op, close) - 0.05 * m.atr]
        df.loc[n - 1, "volume"] = round(float(df["volume"].iloc[-21:-1].mean()) * vol_mult)
    return df


cases = {
    "quiet": bars(1),
    "up_break": bars(2, jump_atr=2.6, vol_mult=3.5),
    "down_break": bars(3, jump_atr=-2.2, vol_mult=2.5),
    "small_up": bars(4, jump_atr=1.1, vol_mult=1.6),
    "penny": bars(5, price=25.0, vol=1e8, jump_atr=2.0, vol_mult=3.0),
    "thin": bars(6, vol=2e4, jump_atr=2.0, vol_mult=3.0),
    "short": bars(7, n=40),
}


def bar_rows(df):
    return [[r.day, r.open, r.high, r.low, r.close, r.volume] for r in df.itertuples()]


out = {"settings": asdict(sp.DEFAULT), "cases": {}, "labels": []}
for name, df in cases.items():
    m = sp.measures(df)
    entry = {"bars": bar_rows(df), "measures": asdict(m) if m else None}
    if m:
        entry["filtered"] = sp.filter_reasons(m)
        entry["moving"] = sp.movement_reasons(m)
        entry["signal"] = asdict(sp.score_v0(m))
    out["cases"][name] = entry
res = sp.scan(cases)
out["scan"] = {"scanned": res["scanned"], "filtered": res["filtered"], "moving": res["moving"],
               "short_history": res["short_history"], "picks": [r.symbol for r in res["picks"]]}

# labels of the standard trade on one long series, at several decision bars and both directions
long = bars(11, n=160)
arr = sp._arrays(long)
for t in range(60, 150, 7):
    m = sp.measures_at(arr, t)
    for d in (1, -1):
        out["labels"].append({"t": t, "direction": d, "atr": m.atr, "r": sp.standard_trade_r(long, t, d, m.atr)})
out["label_bars"] = bar_rows(long)

path = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "rust" / "golden" / "data" / "stock_picker.json"
path.write_text(json.dumps(out))
print(f"wrote {path}: {len(out['cases'])} cases, {len(out['labels'])} labels, picks {out['scan']['picks']}")
