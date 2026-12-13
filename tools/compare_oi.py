"""Each model with and without the open interest inputs, out of sample: does it rank trades better, and does its
book make more? Writes data/lab/oi_compare.json.

    python tools/compare_oi.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
from optionselling.underlyings import ACTIVE as _UNDERLYING  # noqa: E402

LAB_DIR = _UNDERLYING.lab_dir   # data/lab for Nifty, data/lab/banknifty for Bank Nifty
sys.path.insert(0, str(ROOT / "tools"))

import numpy as np  # noqa: E402
import pandas as pd  # noqa: E402

LAB = LAB_DIR
TEST_FROM = "2026-08-10"


def ranks(best: pd.DataFrame, col: str, r: str) -> dict:
    """Per year: mean R of the top fifth by the prediction, and the rank correlation of prediction and R."""
    out = {}
    for y, g in best.groupby(best["day"].str[:4]):
        g = g[np.isfinite(g[col]) & np.isfinite(g[r])]
        if len(g) < 30:
            continue
        top = g[g[col] >= g[col].quantile(0.8)]
        out[y] = {"n": len(g), "top_r": round(float(top[r].mean()), 3), "top_win": round(float(100 * (top[r] > 0).mean()), 1),
                  "corr": round(float(g[col].rank().corr(g[r].rank())), 3)}
    return out


def by_year(trades, day_key, net_key) -> dict:
    t = pd.DataFrame(trades)
    if t.empty:
        return {}
    t["y"] = t[day_key].astype(str).str[:4]
    t.loc[t[day_key].astype(str) >= TEST_FROM, "y"] = "test"
    g = t.groupby("y")[net_key]
    return {k: {"n": int(g.size()[k]), "net": round(float(g.sum()[k]))} for k in g.size().index}


def main() -> None:
    res = {}
    # multi-day
    from optionselling import multiday_lab as ml
    col = json.loads((LAB / "test_report.json").read_text(encoding="utf-8"))["multiday"]["col"]
    res["multiday"] = {"col": col}
    for v in ("", "_oi"):
        df = pd.read_parquet(LAB / "multiday" / f"predicted{v}.parquet")
        df = df[np.isfinite(df[col])]
        df["rr"] = (df["gross" + ml.BOOK_VARIANT] - df["costs"]) / df["risk"]
        best = df.loc[df.groupby(["day", "slot"])[col].idxmax()]
        book = {b: by_year(ml.run_book(df, col, bar=b), "day", "net") for b in (0.0, 0.25, 0.5)}
        res["multiday"][v or "base"] = {"ranks": ranks(best, col, "rr"), "book": book}
    # BTST
    import run_btst_lab as bt
    col = json.loads((LAB / "btst" / "report.json").read_text(encoding="utf-8"))["col"]
    res["btst"] = {"col": col}
    for v in ("", "_oi", "_oi1"):
        f = LAB / "btst" / f"predicted{v}.parquet"
        if not f.exists():
            continue
        df = pd.read_parquet(f)
        df["day"] = df["day"].astype(str)
        if col == "p_mean" and "p_mean" not in df:
            df["p_mean"] = (df["p_lgbm"] + df["p_dl"]) / 2
        best = df.loc[df.groupby("day")[col].idxmax()]
        book = {b: by_year([{"day": str(t["row"].day), "net": t["net"]} for t in bt.book(df, col, b)], "day", "net")
                for b in (0.0, 0.1, 0.2)}
        res["btst"][v or "base"] = {"ranks": ranks(best, col, "r"), "book": book}
    # intraday (ranking only: the book needs the full lab)
    res["intraday"] = {}
    for v in ("", "_oi"):
        fs = [LAB / "trade_lab" / f"predicted_years{v}.parquet", LAB / "trade_lab" / f"predicted{v}.parquet"]
        if not all(f.exists() for f in fs):
            continue
        tp = pd.concat([pd.read_parquet(f) for f in fs], ignore_index=True)
        tp["day"] = pd.to_datetime(tp["day"]).dt.date.astype(str)
        best = tp.loc[tp.groupby("cand")["p_lgbm"].idxmax()]
        res["intraday"][v or "base"] = {"ranks": ranks(best, "p_lgbm", "r")}
    (LAB / "oi_compare.json").write_text(json.dumps(res, indent=1), encoding="utf-8")
    for m, d in res.items():
        print("==", m)
        for v, x in d.items():
            if v == "col":
                continue
            print(f"  {v:5s} top-fifth R by year:", {y: z["top_r"] for y, z in x["ranks"].items()})
            print(f"  {v:5s} rank corr by year:  ", {y: z["corr"] for y, z in x["ranks"].items()})
            for b, bk in x.get("book", {}).items():
                print(f"  {v:5s} book bar {b}:", {y: z["net"] for y, z in bk.items()},
                      "| before test", sum(z["net"] for y, z in bk.items() if y != "test"))


if __name__ == "__main__":
    main()
