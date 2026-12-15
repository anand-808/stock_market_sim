"""When should a multi-day position take its profit?  The same trades the model chose (walk-forward, 2021 on), walked
minute by minute on the anchored option estimator; only the exit changes:

  close    the profit target looked at only at the 15:28 close (what the live desk did until 15 Dec 2026)
  day      profit target and stop both looked at every minute; the time exit only when neither was reached
  day_re1  day, and out as soon as every option of the position is worth Rs 1 or less

  python tools/run_multiday_exit_test.py      # needs run_multiday_lab.py simulate + fit -> data/lab/multiday_exit.json
"""

from __future__ import annotations

import json
import sys
import time
from datetime import date
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

import numpy as np  # noqa: E402
import pandas as pd  # noqa: E402

from optionselling import multiday_lab as ml  # noqa: E402

LAB = ROOT / "data" / "lab"
MULT, CLOSE_MIN, BE = 65, 373, 1.5          # 373 = 15:28, minutes after 09:15
RE1 = 1.0
MODES = {"close": (False, False), "day": (True, False), "day_re1": (True, True)}
PERIODS = {"2021-25": ("2021-01-01", "2025-12-31"), "2026 to 7 Aug": ("2026-01-01", "2026-08-07"),
           "test": ("2026-08-10", "2026-12-11")}


def walk(r, lab, at) -> dict | None:
    """The position's P and L and dearest option at each minute from the entry to the expiry's close."""
    m, surf = lab.mkt, lab.setup.prices.surfaces
    legs = json.loads(r.legs_json)
    expiry = date.fromisoformat(r.expiry)
    d0 = date.fromisoformat(r.day)
    out = []
    for d in [x for x in at if d0 <= x <= expiry]:
        a, b = at[d]
        if d == d0:
            if r.slot == "close":
                continue
            i = a + int(np.searchsorted(m.minute[a:b], r.slot_min))
            sl = slice(i, b)
        else:
            sl = slice(a, b)
        pl, top = 0.0, 0.0
        for g in legs:
            px = np.asarray(surf.price_path(d, expiry, m.ts[sl], m.c[sl], m.vix[sl], g["x"], g["k"] == "CE"), float)
            if not np.isfinite(px).all():
                px = pd.Series(px).ffill().bfill().to_numpy()
            if not len(px) or not np.isfinite(px).all():
                return None
            entry = px[0] if d == d0 else g["in"]       # on the entry day only the change counts (as the lab)
            pl = pl + g["s"] * MULT * (px - entry)
            top = np.maximum(top, px)
        skip = 1 if d == d0 else 0
        out.append((d, m.minute[sl][skip:], pl[skip:], top[skip:]))
    return {"days": out, "expiry": expiry} if out else None


def leave(w: dict, r, all_day: bool, re1: bool):
    armed = False
    for d, mins, pl, top in w["days"]:
        floor = 0.0 if armed else -r.risk
        at_close = mins >= CLOSE_MIN
        stop = pl <= floor
        tgt = (pl >= r.target) & (np.ones(len(pl), bool) if all_day else at_close & (d < w["expiry"]))
        done = (top <= RE1) if re1 else np.zeros(len(pl), bool)
        end = at_close & (d >= w["expiry"])
        hit = np.flatnonzero(stop | tgt | done | end)
        if len(hit):
            k = hit[0]
            why = "stop" if stop[k] else "target" if tgt[k] else "one_rupee" if done[k] else "expiry"
            if why == "stop":
                return pl[k] - ml.STOP_SLIP * r.risk, "breakeven" if armed else "stop", d
            return pl[k], why, d
        k = np.flatnonzero(at_close)
        if len(k) and pl[k[0]] >= BE * r.risk:
            armed = True
    d, _, pl, _ = w["days"][-1]
    return pl[-1], "expiry", d


def main() -> None:
    from optionselling.strategy_lab import load_lab
    t0 = time.time()
    col = json.loads((LAB / "test_report.json").read_text(encoding="utf-8"))["multiday"]["col"]
    df = pd.read_parquet(LAB / "multiday" / "predicted.parquet")
    df = df[np.isfinite(df[col]) & np.isfinite(df["p_lgbm"]) & (df["day"] >= "2021-01-01")]
    lab = load_lab(start="2020-12-01", with_recorded=False)
    at = {d: (int(a), int(b)) for d, a, b in zip(lab.mkt.days, lab.mkt.starts, lab.mkt.ends)}
    print(f"loaded {time.time() - t0:.0f}s", flush=True)
    res = {}
    for name, d, bar in (("all, bar 0.25 (Profiles 2 and 4)", df, 0.25), ("all, bar 0 (Profile 5)", df, 0.0),
                         ("hedged, bar 0 (Profile 3)", df[np.isfinite(df["max_loss"])], 0.0)):
        best = d.loc[d.groupby(["day", "slot"])[col].idxmax()]
        best = best[best[col] > bar].copy()
        walks = [walk(r, lab, at) for r in best.itertuples()]
        ok = np.array([w is not None for w in walks])
        best, walks = best[ok].copy(), [w for w in walks if w]
        res[name] = {"cases": int(ok.sum()), "unpriced": int((~ok).sum())}
        for tag, (all_day, re1) in MODES.items():
            got = [leave(w, r, all_day, re1) for w, r in zip(walks, best.itertuples())]
            best[f"gross_{tag}"] = [g[0] for g in got]
            best[f"exit_{tag}"] = [g[1] for g in got]
            best[f"exit_day_{tag}"] = [g[2].isoformat() for g in got]
            best[f"held_{tag}"] = 0
            tr = ml.run_book(best, col, bar, variant=f"_{tag}")
            res[name][tag] = {}
            for p, (lo, hi) in PERIODS.items():
                x = [t for t in tr if lo <= t["day"] <= hi]
                s = ml.summary(x)
                s["exits"] = dict(pd.Series([t["exit"] for t in x]).value_counts()) if x else {}
                res[name][tag][p] = s
                print(f"{name:34s} {tag:8s} {p:14s} n {s['n']:4d} net {s['net']:10,.0f} won {s['won']:3.0f}% "
                      f"dd {s['dd']:9,.0f} worst {s['worst_r']:.1f}R {s['exits']}", flush=True)
            same = {p: float(((best[f"gross_{tag}"] - best["costs"]) / best["risk"])[best["day"].between(lo, hi)].mean())
                    for p, (lo, hi) in PERIODS.items()}
            res[name][tag]["every_signal_avg_r"] = same
            print(f"{'':34s} {tag:8s} every signal, average R: { {k: round(v, 3) for k, v in same.items()} }", flush=True)
    (LAB / "multiday_exit.json").write_text(json.dumps(res, default=lambda o: o.item(), indent=1), encoding="utf-8")
    print(f"done {time.time() - t0:.0f}s")


if __name__ == "__main__":
    main()
