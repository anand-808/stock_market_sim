"""Stop moved to cost: the same trades each model chose, exited with the stop moved to cost (the position's P and L
back to 0) once the trade is 0.5, 1 or 1.5 R in profit. The ratio is chosen per model on the years before 2026.

Needs the outcomes with the stop-to-cost columns: run_trade_lab.py simulate, run_btst_lab.py simulate+fit,
run_multiday_lab.py simulate+fit first.  Writes data/lab/breakeven.json (read by reports/algo_test_2026/make_data.py).
"""

from __future__ import annotations

import json
import sys
from datetime import date
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
from optionselling.underlyings import ACTIVE as _UNDERLYING  # noqa: E402

LAB_DIR = _UNDERLYING.lab_dir   # data/lab for Nifty, data/lab/banknifty for Bank Nifty
sys.path.insert(0, str(ROOT / "tools"))

import numpy as np  # noqa: E402
import pandas as pd  # noqa: E402

LAB = LAB_DIR
WINDOW = ("2026-08-10", "2026-12-11")
TAGS = {"": "No move (as tested)", "05": "Move to cost at +0.5R", "10": "Move to cost at +1R", "15": "Move to cost at +1.5R"}
KEYS = ["cand", "instrument", "target_r", "trail", "tshare"]


def summary(nets, rs) -> dict:
    if not len(nets):
        return {"n": 0, "net": 0, "won": 0.0, "avg_r": 0.0, "worst_r": 0.0, "dd": 0}
    nets = np.asarray(nets, float)
    eq = np.cumsum(nets)
    dd = float(np.min(eq - np.maximum.accumulate(np.concatenate([[0.0], eq]))[1:]))
    return {"n": int(len(nets)), "net": round(float(nets.sum())), "won": round(float(np.mean(nets > 0) * 100), 1),
            "avg_r": round(float(np.mean(rs)), 3), "worst_r": round(float(np.min(rs)), 2), "dd": round(dd)}


def swap(df: pd.DataFrame, tag: str) -> pd.DataFrame:
    """The stop-to-cost exit columns in place of the plain ones."""
    if not tag:
        return df
    d = df.copy()
    for c in ("reason", "gross", "costs", "net", "exit_i", "spot_out", "out0", "out1", "out2", "out3"):
        d[c] = d[f"{c}_be{tag}"]
    d["r"] = d["net"] / d["risk"]
    return d


def counts(reasons) -> dict:
    reasons = list(reasons)
    return pd.Series(reasons).value_counts().to_dict() if reasons else {}


def trade_lab_rows() -> dict:
    """The intraday trade lab: the free run (every signal) and your limits at a 0R bar; LightGBM picks, as reported."""
    from optionselling import trade_lab as tl
    from optionselling.algo_risk import RiskLimits
    from optionselling.strategy_lab import load_lab
    from test_report import load_events

    lab = load_lab()
    mkt = lab.mkt
    folder = LAB / "trade_lab"
    cands = pd.read_parquet(folder / "cands.parquet")
    pred = pd.read_parquet(folder / "predicted.parquet")
    out = pd.read_parquet(folder / "outcomes.parquet")
    be = [c for c in out.columns if "_be" in c]
    for d in (pred, out):
        d["tshare"] = d["tshare"].fillna(-1.0)
    pred = pred.drop(columns=[c for c in be if c in pred]).merge(out[KEYS + be], on=KEYS, how="left", validate="one_to_one")
    assert pred["net_be10"].notna().all(), "outcomes do not match the predictions"
    events = load_events(date(2025, 1, 1), date(2026, 12, 11))
    limits, free = RiskLimits(), RiskLimits(**tl.FREE_LIMITS)
    charges = lab.real_setup.charges
    col = "p_lgbm"
    periods = {"sel": pred[pred["period"] == "valid"], "test": pred[pred["period"] == "test"]}
    books = {"free": ("Free run, every signal", free, -1e9, True), "zero": ("Your limits, bar at 0R", limits, 0.0, False)}
    res = {}
    for name, (label, lim, bar, take_all) in books.items():
        rows = []
        for tag, tlabel in TAGS.items():
            row = {"tag": tag, "label": tlabel}
            for per, d in periods.items():
                d = swap(d, tag)
                if take_all:
                    d = d[d["rr"] >= limits.min_reward_risk - 1e-9]
                taken, _ = tl.run_book(tl.best_variants(d, col), cands, mkt, lim, events,
                                       {"intraday": bar, "overnight": bar}, col, charges, take_all=take_all)
                row[per] = summary([t["book_net"] for t in taken], [t["book_net"] / t["risk_rs"] for t in taken])
                row[per]["exits"] = counts(t["reason"] for t in taken)
            rows.append(row)
            print(f"  trade lab {name} {tag or '-'}: {row['sel']['net']:,} | test {row['test']['net']:,}", flush=True)
        res[name] = {"label": label, "rows": rows}
    return res


def btst_rows() -> dict:
    import run_btst_lab as bt
    rep = json.loads((LAB / "btst" / "report.json").read_text(encoding="utf-8"))
    df = pd.read_parquet(LAB / "btst" / "predicted.parquet")
    df["p_mean"] = (df["p_lgbm"] + df["p_dl"]) / 2
    df["day"] = df["day"].astype(str)
    col, bar = rep["col"], rep["bar"]
    books = {"main": ("BTST model", dict(col=col, bar=bar)), "forced": ("BTST every day", dict(col=col, forced=True)),
             "buy": ("BTST, option buying every day", dict(col=col, forced=True, inst=["buy"]))}
    res = {}
    for name, (label, kw) in books.items():
        rows = []
        for tag, tlabel in TAGS.items():
            tr = bt.book(swap(df, tag), **kw)
            row = {"tag": tag, "label": tlabel}
            for per, (lo, hi) in {"sel": ("2020", "2025-12-31"), "test": ("2026", "2026-12-31"), "window": WINDOW}.items():
                x = [t for t in tr if lo <= str(t["row"].day) <= hi]
                row[per] = summary([t["net"] for t in x], [t["r"] for t in x])
                row[per]["exits"] = counts(t["row"].reason for t in x)
            rows.append(row)
            print(f"  btst {name} {tag or '-'}: {row['sel']['net']:,} | 2026 {row['test']['net']:,}", flush=True)
        res[name] = {"label": label, "rows": rows}
    return res


def multiday_rows() -> dict:
    from optionselling import multiday_lab as ml
    rep = json.loads((LAB / "test_report.json").read_text(encoding="utf-8"))["multiday"]
    df = pd.read_parquet(LAB / "multiday" / "predicted.parquet")
    df = df[np.isfinite(df["p_lgbm"])]
    col, bar = rep["col"], rep["bar"]
    books = {"main": ("Multi-day model", dict(col=col, bar=bar)),
             "buy": ("Multi-day, buying strategies only", dict(col=col, bar=bar, family="buying"))}
    res = {}
    for name, (label, kw) in books.items():
        rows = []
        for tag, tlabel in TAGS.items():
            tr = ml.run_book(df, variant="_pess" if not tag else f"_be{tag}", **kw)   # every version, whatever the default
            row = {"tag": tag, "label": tlabel}
            for per, (lo, hi) in {"sel": ("2021", "2025-12-31"), "test": ("2026", "2026-12-31"), "window": WINDOW}.items():
                x = [t for t in tr if lo <= t["day"] <= hi]
                row[per] = summary([t["net"] for t in x], [t["r"] for t in x])
                row[per]["exits"] = counts(t["exit"] for t in x)
            rows.append(row)
            print(f"  multi-day {name} {tag or '-'}: {row['sel']['net']:,} | 2026 {row['test']['net']:,}", flush=True)
        res[name] = {"label": label, "rows": rows}
    return res


def main() -> None:
    models = [
        {"model": "Intraday trade model", "sel": "Jan 2025 – 7 Aug 2026", "test": "10 Aug – 11 Dec 2026",
         "books": trade_lab_rows(), "choose_on": "free"},
        {"model": "BTST model", "sel": "2020 – 2025", "test": "2026", "books": btst_rows(), "choose_on": "main"},
        {"model": "Multi-day model", "sel": "2021 – 2025", "test": "2026", "books": multiday_rows(), "choose_on": "main"},
    ]
    for m in models:
        rows = m["books"][m["choose_on"]]["rows"]
        m["chosen"] = max(rows, key=lambda r: r["sel"]["net"])["tag"]
        print(f"{m['model']}: chosen {TAGS[m['chosen']]}", flush=True)
    (LAB / "breakeven.json").write_text(json.dumps({"models": models, "tags": TAGS}, default=str), encoding="utf-8")


if __name__ == "__main__":
    main()
