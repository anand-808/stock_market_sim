"""Stops and targets on the option prices instead of Nifty's level: the same trades each model chose (intraday and
BTST directional trades), only the exit changed. Needs run_btst_lab.py simulate_px and run_trade_lab.py simulate_px
(outcomes_px.parquet).  Writes data/lab/px_exit.json.

    python tools/run_px_exit_test.py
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

import pandas as pd  # noqa: E402

from run_breakeven_test import KEYS, counts, summary, swap  # noqa: E402

LAB = LAB_DIR
TEST = ("2026-08-10", "2026-12-11")
TAGS = {"": "Nifty level (as now)", "pxR": "Option level, target R x risk",
        "px80": "Option level, target capped at 80% of the most it can make",
        "px50": "Option level, target capped at 50% of the most it can make",
        "hy30": "Nifty stop, take profit at 30% of the most it can make",
        "hy50": "Nifty stop, take profit at 50% of the most it can make",
        "hy70": "Nifty stop, take profit at 70% of the most it can make"}


def with_px(pred: pd.DataFrame, folder: Path) -> pd.DataFrame:
    out = pd.read_parquet(folder / "outcomes_px.parquet")
    px = [c for c in out.columns if "_bepx" in c or "_behy" in c]
    for d in (pred, out):
        d["tshare"] = d["tshare"].fillna(-1.0)
    pred = pred.merge(out[KEYS + px], on=KEYS, how="left", validate="one_to_one")
    directional = pred["instrument"].isin(["buy", "sell", "debit_spread", "credit_spread"])
    for tag in ("pxR", "px80", "px50", "hy30", "hy50", "hy70"):       # the 15:20 condor / butterfly already exit on its P and L
        for c in ("reason", "gross", "costs", "net", "exit_i", "spot_out", "out0", "out1", "out2", "out3"):
            pred.loc[~directional, f"{c}_be{tag}"] = pred.loc[~directional, c]
    assert pred["net_bepx50"].notna().all(), "outcomes_px do not match the predictions"
    return pred


def btst() -> dict:
    import run_btst_lab as bt
    rep = json.loads((LAB / "btst" / "report.json").read_text(encoding="utf-8"))
    df = with_px(pd.read_parquet(LAB / "btst" / "predicted.parquet"), LAB / "btst")
    df["p_mean"] = (df["p_lgbm"] + df["p_dl"]) / 2
    df["day"] = df["day"].astype(str)
    col = rep["col"]
    res = {}
    for tag, label in TAGS.items():
        tr = bt.book(swap(df, tag), col, 0.0)
        row = {"label": label}
        for per, (lo, hi) in {"2020-25": ("2020", "2025-12-31"), "2026 to 7 Aug": ("2026", "2026-08-07"),
                              "test": TEST}.items():
            x = [t for t in tr if lo <= str(t["row"].day) <= hi]
            row[per] = summary([t["net"] for t in x], [t["r"] for t in x])
            row[per]["exits"] = counts(t["row"].reason for t in x)
            for inst in ("sell", "buy"):
                y = [t for t in x if t["row"].instrument == inst]
                row[per][inst] = {"n": len(y), "net": round(sum(t["net"] for t in y))}
        res[tag] = row
        print(f"  btst {tag or 'nifty'}: " + " | ".join(f"{p} {row[p]['n']} tr {row[p]['net']:+,} (sell {row[p]['sell']['net']:+,}, buy "
                                                      f"{row[p]['buy']['net']:+,}) dd {row[p]['dd']:,}" for p in ("2020-25", "2026 to 7 Aug", "test")),
              flush=True)
    return res


def intraday() -> dict:
    from optionselling import trade_lab as tl
    from optionselling.algo_risk import RiskLimits
    from optionselling.strategy_lab import load_lab
    from test_report import load_events
    lab = load_lab()
    folder = LAB / "trade_lab"
    cands = pd.read_parquet(folder / "cands.parquet")
    pred = pd.concat([pd.read_parquet(folder / "predicted_years.parquet"), pd.read_parquet(folder / "predicted.parquet")],
                     ignore_index=True)
    pred = with_px(pred, folder)
    pred["day"] = pd.to_datetime(pred["day"]).dt.date.astype(str)
    events = load_events(date(2020, 12, 1), date(2026, 12, 11))
    limits, free = RiskLimits(), RiskLimits(**tl.FREE_LIMITS)
    charges = lab.real_setup.charges
    periods = {"2021-24": ("2021", "2024-12-31"), "2025 to 7 Aug 26": ("2025", "2026-08-07"), "test": TEST}
    res = {}
    for name, lim, bar, take_all in (("free", free, -1e9, True), ("limits_0R", limits, 0.0, False)):
        res[name] = {}
        for tag, label in TAGS.items():
            row = {"label": label}
            for per, (lo, hi) in periods.items():
                d = swap(pred[(pred["day"] >= lo) & (pred["day"] <= hi)], tag)
                if take_all:
                    d = d[d["rr"] >= limits.min_reward_risk - 1e-9]
                taken, _ = tl.run_book(tl.best_variants(d, "p_lgbm"), cands, lab.mkt, lim, events,
                                       {"intraday": bar, "overnight": bar}, "p_lgbm", charges, take_all=take_all)
                row[per] = summary([t["book_net"] for t in taken], [t["book_net"] / t["risk_rs"] for t in taken])
                row[per]["exits"] = counts(t["reason"] for t in taken)
            res[name][tag] = row
            print(f"  intraday {name} {tag or 'nifty'}: " + " | ".join(f"{p} {row[p]['n']} tr {row[p]['net']:+,}"
                                                                      for p in periods), flush=True)
    return res


def main() -> None:
    res = {"tags": TAGS, "btst": btst(), "intraday": intraday() if "btst" not in sys.argv else {}}
    (LAB / "px_exit.json").write_text(json.dumps(res, default=str), encoding="utf-8")


if __name__ == "__main__":
    main()
