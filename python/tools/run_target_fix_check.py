"""Before and after the target fix of 29 Dec 2026, on the past test's own cases of one index.

Four strategies earn more the further the index falls: bull put ladder, put backspread, synthetic short, risk reversal. When
they take in premium, their target was half of what they make with the index at zero. Now it is half the credit, as for the
strategies that earn more the further the index rises. This walks the looks where one of them was the model's first choice,
minute by minute, with the old levels, the new ones, and with the next choice in its place.

  python tools/run_target_fix_check.py        # OPTIONSELLING_UNDERLYING picks the index; prints only, writes nothing
"""

from __future__ import annotations

import json
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / "tools"))

import numpy as np  # noqa: E402
import pandas as pd  # noqa: E402

import run_multiday_exit_test as walks  # noqa: E402
from optionselling import multiday_lab as ml  # noqa: E402
from optionselling.underlyings import ACTIVE as U  # noqa: E402

KEYS = ("bull_put_ladder", "put_ratio_backspread", "synthetic_short", "risk_reversal")
CAPITAL_AT_RISK = 5_000.0                       # 2% of a book's Rs 2,50,000
PERIODS = {"2021-25": ("2021-01-01", "2025-12-31"), "2026": ("2026-01-01", "2026-12-31")}
SAMPLE = 1500                                   # cases of each strategy walked whether picked or not


def new_levels(premium: float) -> tuple[float, float]:
    """(risk, target) in rupees a lot: half the credit, never under the smallest stop."""
    loss = max(0.25 * premium, ml.MIN_RISK_POINTS * U.lot)
    return loss, 2.0 * loss


def lots(risk) -> int:
    return max(int(CAPITAL_AT_RISK // risk), 1)


def load() -> tuple[pd.DataFrame, str]:
    folder = U.lab_dir / "multiday"
    for name, col in (("predicted_v2.parquet", "p_second"), ("predicted.parquet", "p_mean")):
        if (folder / name).exists():
            df = pd.read_parquet(folder / name)
            if col == "p_mean" and col not in df:
                df[col] = (df["p_lgbm"] + df["p_dl"]) / 2
            return df[np.isfinite(df[col]) & (df["day"] >= "2021-01-01")].reset_index(drop=True), col
    raise SystemExit(f"no predicted parquet in {folder}")


def main() -> None:
    t0 = time.time()
    walks.MULT = U.lot
    df, col = load()
    df["premium"] = df["prem_risk"] * df["risk"]
    df["row"] = df.index
    df["broken"] = df["key"].isin(KEYS) & (df["premium"] > 0)
    print(f"## {U.key}: {len(df):,} cases, {df['day'].min()} to {df['day'].max()}, score {col}; with the wrong target "
          f"{int(df['broken'].sum()):,} {df[df['broken']]['key'].value_counts().to_dict()}", flush=True)
    print("other cases with a target over ten times the premium:",
          int((~df["broken"] & (df["target"] > 10 * df["premium"].abs() + 100 * U.lot)).sum()))
    from optionselling.strategy_lab import load_lab
    lab = load_lab(start="2020-12-01", with_recorded=False)
    at = {d: (int(a), int(b)) for d, a, b in zip(lab.mkt.days, lab.mkt.starts, lab.mkt.ends)}
    print(f"lab {time.time() - t0:.0f}s", flush=True)

    def result(r, risk, target):
        """(rupees a lot after costs, why it closed) under the live exits with these levels, None without prices."""
        if r.Index not in seen:
            seen[r.Index] = walks.walk(r, lab, at)
        w = seen[r.Index]
        if w is None:
            return None
        got = walks.leave(w, r._replace(risk=risk, target=target), True, True)
        return max(got[0], r.max_loss) - r.costs, got[1]

    seen: dict = {}
    pool = df[df["risk"] <= CAPITAL_AT_RISK] if U.is_nifty else df     # Nifty's book asks for a lot within 2% first
    for name, d in (("the book's own choice", pool), ("every strategy", df)):
        if name == "every strategy" and not U.is_nifty:
            continue
        order = d.sort_values(["day", "slot", col], ascending=[True, True, False])
        first = order.groupby(["day", "slot"]).head(1)
        sound = order[~order["broken"]].groupby(["day", "slot"]).head(1).set_index(["day", "slot"])
        for bar in (0.0, 0.25):
            taken = first[first[col] > bar]
            for p, (lo, hi) in PERIODS.items():
                x = taken[taken["day"].between(lo, hi)]
                b = x[x["broken"]]
                print(f"# {name} | bar {bar} | {p}: {len(x)} trades, {len(b)} with the wrong target {b['key'].value_counts().to_dict()}", flush=True)
                rows = []
                for r in b.itertuples():
                    risk, target = new_levels(r.premium)
                    old, new = result(r, r.risk, r.target), result(r, risk, target)
                    if old is None or new is None:
                        continue
                    row = {"old": lots(r.risk) * old[0], "new1": lots(r.risk) * new[0], "new": lots(risk) * new[0],
                           "r": new[0] / risk, "why_old": old[1], "why": new[1], "lots": lots(risk), "next": np.nan, "next_r": np.nan}
                    if (r.day, r.slot) in sound.index:
                        n = next(df.loc[[int(sound.loc[(r.day, r.slot), "row"])]].itertuples())
                        alt = result(n, n.risk, n.target) if getattr(n, col) > bar else (0.0, "none")
                        if alt is not None:
                            row["next"], row["next_r"] = lots(n.risk) * alt[0], alt[0] / n.risk
                    rows.append(row)
                if rows:
                    t = pd.DataFrame(rows)
                    print(f"  priced {len(t)} | Rs in all: old levels, 1 lot {t['old'].sum():,.0f} | new levels, same lots {t['new1'].sum():,.0f}"
                          f" | new levels, lots by the new stop {t['new'].sum():,.0f} | the next choice instead {t['next'].sum():,.0f}")
                    print(f"  mean R {t['r'].mean():.3f}, next choice {t['next_r'].mean():.3f}; worst Rs: old {t['old'].min():,.0f}, new {t['new'].min():,.0f}, next {t['next'].min():,.0f}")
                    print(f"  lots {t['lots'].value_counts().to_dict()}; closed by, old {t['why_old'].value_counts().to_dict()}, new {t['why'].value_counts().to_dict()}", flush=True)
                seen.clear()
    print("# every case with the wrong target, picked or not (a sample): mean R with the new levels, and how it closed")
    for k in KEYS:
        for p, (lo, hi) in PERIODS.items():
            x = df[df["broken"] & (df["key"] == k) & df["day"].between(lo, hi)]
            x = x.sample(min(SAMPLE, len(x)), random_state=1)
            got = []
            for r in x.itertuples():
                risk, target = new_levels(r.premium)
                a = result(r, risk, target)
                if a is not None:
                    got.append((a[0] / risk, a[1], getattr(r, col)))
                seen.clear()
            if got:
                t = pd.DataFrame(got, columns=["r", "why", "p"])
                print(f"  {k} {p}: {len(t)} cases, mean R {t['r'].mean():.3f}, model's score {t['p'].mean():.3f}, {t['why'].value_counts().to_dict()}", flush=True)
    print(f"done {time.time() - t0:.0f}s")


if __name__ == "__main__":
    main()
