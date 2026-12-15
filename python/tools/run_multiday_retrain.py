"""The multi-day model retrained on the live exits of 15 Dec 2026, against the model the desk runs.

Live exits: profit target and stop on the position's P and L at every minute, out when every option is at Rs 1 or less, the
time exit at 15:27 on the expiry day, nothing after 15:28, stop moved to cost after a close at +1.5R.

  python tools/run_multiday_retrain.py outcomes   # every lab case walked minute by minute -> multiday/live_exits.parquet
  python tools/run_multiday_retrain.py fit        # both targets, five networks each, walk-forward 2021-26
  python tools/run_multiday_retrain.py report     # -> data/lab/multiday_retrain.json

Prices: the anchored estimator's minute path, pulled to each contract's real close by the end of each day (the entry day: moved
by a constant, as the lab does). Both models are booked on the same live-exit outcomes; only the choice of trade differs.
"""

from __future__ import annotations

import json
import sys
import time
from datetime import date
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / "tools"))

import numpy as np  # noqa: E402
import pandas as pd  # noqa: E402

from optionselling import multiday_lab as ml  # noqa: E402

LAB = ROOT / "data" / "lab"
OUT = LAB / "multiday"
MULT, TIME_EXIT, LAST, BE = 65, 372, 373, 1.5       # 15:27 and 15:28, minutes after 09:15
SEEDS = (7, 11, 13, 17, 19)
YEARS = range(2021, 2027)
PERIODS = {"2021-25": ("2021-01-01", "2025-12-31"), "2026 to 7 Aug": ("2026-01-01", "2026-08-07"),
           "test": ("2026-08-10", "2026-12-11")}


def leave(mins, at_expiry, pl, out_pl, top, risk, target, all_day: bool):
    """(gross, reason, index): the live rules, or (all_day False) the target looked at only at the close and no Rs 1 rule."""
    close = mins == TIME_EXIT
    end = at_expiry & (mins >= TIME_EXIT)
    ok = mins <= LAST
    tgt = ok & (pl >= target) & (True if all_day else close & ~at_expiry)
    done = ok & (top <= 1.0) if all_day else np.zeros(len(pl), bool)
    arm = np.flatnonzero(close & (pl >= BE * risk))
    floor = np.full(len(pl), -risk)
    if len(arm):
        floor[arm[0] + 1:] = 0.0
    stop = ok & (pl <= floor)
    hit = np.flatnonzero(stop | tgt | done | end)
    if not len(hit):
        return None
    k = hit[0]
    if stop[k]:
        return out_pl[k] - ml.STOP_SLIP * risk, "breakeven" if floor[k] == 0.0 else "stop", k
    return out_pl[k], "target" if tgt[k] else "one_rupee" if done[k] else "expiry", k


def outcomes() -> None:
    from run_multiday_lab import CHAINS

    from optionselling.strategy_lab import load_lab
    from optionselling.trained import history_bars
    t0 = time.time()
    df = pd.read_parquet(OUT / "cases.parquet")
    raw = ml.load_chains([CHAINS / "nifty_fo_eod_2015_2023.csv", CHAINS / "nifty_fo_eod.csv"])
    raw = raw[raw["instrument"] == "OPT"]
    real = {(d, e, float(k), str(c)): float(p) for d, e, k, c, p, n in
            zip(raw["day"], raw["expiry"], raw["strike"], raw["kind"], raw["close"], raw["contracts"]) if n > 0 and p > 0}
    print(f"{len(real):,} real closes {time.time() - t0:.0f}s; kinds {sorted(raw['kind'].dropna().unique())}", flush=True)
    del raw
    _ = history_bars
    lab = load_lab(start="2019-01-01", with_recorded=False)
    m, surf = lab.mkt, lab.setup.prices.surfaces
    at = {d: (int(a), int(b)) for d, a, b in zip(m.days, m.starts, m.ends)}
    days = sorted(at)
    print(f"lab {time.time() - t0:.0f}s", flush=True)
    n = len(df)
    cols = {c: np.full(n, np.nan) for c in ("gross_live", "gross_close")}
    text = {c: np.full(n, "", dtype=object) for c in ("exit_live", "exit_close", "exit_day_live", "exit_day_close")}
    day, slot, sm = df["day"].to_numpy(), df["slot"].to_numpy(), df["slot_min"].to_numpy()
    risk, target, ml_ = df["risk"].to_numpy(), df["target"].to_numpy(), df["max_loss"].to_numpy()
    legs_all = df["legs_json"].to_numpy()
    pulled = missing = 0
    for g_no, (exp_s, idx) in enumerate(df.groupby("expiry").indices.items()):
        expiry = date.fromisoformat(exp_s)
        first = date.fromisoformat(min(day[idx]))
        span = [d for d in days if first <= d <= expiry]
        if not span or span[-1] != expiry:
            continue
        seg, off = {}, 0
        for d in span:
            a, b = at[d]
            seg[d] = (off, off + b - a)
            off += b - a
        rows = np.concatenate([np.arange(*at[d]) for d in span])
        mins = m.minute[rows].astype(int)
        at_exp = np.concatenate([np.full(at[d][1] - at[d][0], d >= expiry) for d in span])
        labels = np.concatenate([np.full(at[d][1] - at[d][0], d.isoformat(), dtype=object) for d in span])
        raw_px, pull_px = {}, {}

        def price(x: float, kind: str):
            nonlocal pulled, missing
            key = (x, kind)
            if key not in raw_px:
                est, got = np.empty(off), np.empty(off)
                for d in span:
                    a, b = at[d]
                    s = slice(*seg[d])
                    p = np.asarray(surf.price_path(d, expiry, m.ts[a:b], m.c[a:b], m.vix[a:b], x, kind == "CE"), float)
                    est[s] = p
                    c = real.get((d.isoformat(), exp_s, x, kind)) if d < expiry else None
                    if c is None:
                        missing += d < expiry
                        got[s] = p
                    else:
                        pulled += 1
                        got[s] = np.maximum(p + (c - p[-1]) * (m.minute[a:b] + 1) / 375.0, 0.05)
                raw_px[key], pull_px[key] = est, got
            return raw_px[key], pull_px[key]

        for i in idx:
            d0 = date.fromisoformat(day[i])
            if d0 not in seg:                           # a special session (Diwali): no regular minutes
                continue
            lo, hi = seg[d0]
            if slot[i] == "close":
                start = hi
            else:
                start = lo + int(np.searchsorted(mins[lo:hi], int(sm[i])))
            if start >= off:
                continue
            pl = out_pl = top = 0.0
            for g in json.loads(legs_all[i]):
                est, got = price(float(g["x"]), g["k"])
                px = got[start:].copy()
                if slot[i] != "close":                  # the entry day: the estimate moved by a constant to the entry
                    px[:hi - start] = np.maximum(est[start:hi] + (g["in"] - est[start]), 0.05)
                q = g["s"] * MULT
                pl = pl + q * (px - g["in"])
                out_pl = out_pl + q * ((np.maximum(px, 1.0) if q < 0 else px) - g["in"])
                top = np.maximum(top, px)
            if not np.isfinite(pl).all():
                continue
            s = start + (slot[i] != "close")
            k0 = s - start
            for tag, all_day in (("live", True), ("close", False)):
                got = leave(mins[s:], at_exp[s:], pl[k0:], out_pl[k0:], top[k0:], risk[i], target[i], all_day)
                if got is None:
                    continue
                cols[f"gross_{tag}"][i] = max(got[0], ml_[i])
                text[f"exit_{tag}"][i] = got[1]
                text[f"exit_day_{tag}"][i] = labels[s + got[2]]
        if g_no % 50 == 0:
            print(f"  {exp_s}: {g_no} expiries {time.time() - t0:.0f}s", flush=True)
    for k, v in {**cols, **text}.items():
        df[k] = v
    for tag in ("live", "close"):
        df[f"r_{tag}"] = (df[f"gross_{tag}"] - df["costs"]) / df["risk"]
        df[f"held_{tag}"] = 0
    df.to_parquet(OUT / "live_exits.parquet")
    ok = np.isfinite(df["r_live"])
    print(f"{int(ok.sum()):,} of {n:,} cases priced; day-contracts pulled to a real close {pulled:,}, without one {missing:,}")
    print(df[ok].groupby("slot")[["r_pess", "r_be15", "r_close", "r_live"]].mean().round(3))
    print("correlation with the lab's own result (same rule, close-only target):",
          round(float(np.corrcoef(df.loc[ok, "r_be15"].clip(-3, 6), df.loc[ok, "r_close"].clip(-3, 6))[0, 1]), 3))
    print(df[ok]["exit_live"].value_counts().to_dict(), f"{time.time() - t0:.0f}s")


def fit() -> None:
    from optionselling.trade_lab import _mlp
    t0 = time.time()
    df = pd.read_parquet(OUT / "live_exits.parquet")
    df = df[np.isfinite(df["r_live"])].reset_index(drop=True)
    X = df[list(ml.FEATURES)].astype(float).to_numpy(dtype=np.float32)
    d, e = pd.to_datetime(df["day"]), pd.to_datetime(df["expiry"])
    for tag, y in (("old", "r_pess"), ("new", "r_live")):
        yc = np.clip(df[y].to_numpy(), -3.0, 6.0)
        for sd in SEEDS:
            p = np.full(len(df), np.nan)
            eps = []
            for year in YEARS:
                start = pd.Timestamp(year, 1, 1)
                al = (e < start).to_numpy()
                cut = start - pd.Timedelta(days=250)
                tr, va = al & (d < cut).to_numpy() & (e < cut).to_numpy(), al & (d >= cut).to_numpy()
                te = (d.dt.year == year).to_numpy()
                f, n = _mlp(X[tr], yc[tr], X[va], yc[va], X[al], yc[al], seed=sd)
                p[te] = f(X[te])
                eps.append(n)
            df[f"p_{tag}_{sd}"] = p
            print(f"{tag} seed {sd}: epochs {eps} {time.time() - t0:.0f}s", flush=True)
        df[f"p_{tag}"] = df[[f"p_{tag}_{s}" for s in SEEDS]].mean(axis=1)
    df.to_parquet(OUT / "predicted_live_exits.parquet")


def report() -> None:
    df = pd.read_parquet(OUT / "predicted_live_exits.parquet")
    df = df[np.isfinite(df["p_new"])]
    sets = {"every strategy": df, "hedged only": df[np.isfinite(df["max_loss"])]}
    res: dict = {}

    def one(d, col, bar, variant):
        out = {}
        tr = ml.run_book(d, col, bar, variant=variant)
        for p, (lo, hi) in PERIODS.items():
            x = [t for t in tr if lo <= t["day"] <= hi]
            s = ml.summary(x)
            s["years"] = {}
            for t in x:
                s["years"][t["day"][:4]] = s["years"].get(t["day"][:4], 0.0) + t["net"]
            out[p] = s
        return out

    def show(name, o):
        print(f"  {name:34s}" + " | ".join(f"{p}: n {s['n']:3d} net {s['net']:9,.0f} won {s['won']:3.0f}% dd {s['dd']:8,.0f}"
                                            for p, s in o.items()), flush=True)
    for sname, d in sets.items():
        for bar in (0.0, 0.1, 0.25):
            print(f"{sname}, bar {bar}")
            r = res.setdefault(f"{sname}, bar {bar}", {})
            r["old model, old exits"] = one(d, "p_old", bar, "_close")
            r["old model, live exits"] = one(d, "p_old", bar, "_live")
            r["new model, live exits"] = one(d, "p_new", bar, "_live")
            for k, o in r.items():
                show(k, o)
            for tag in ("old", "new"):
                each = [one(d, f"p_{tag}_{s}", bar, "_live") for s in SEEDS]
                r[f"{tag} by seed"] = {p: [round(o[p]["net"]) for o in each] for p in PERIODS}
                print(f"  {tag} model, each network alone:", r[f"{tag} by seed"], flush=True)
    for p, (lo, hi) in PERIODS.items():
        x = df[df["day"].between(lo, hi)]
        res.setdefault("rank correlation with the live-exit result", {})[p] = {
            t: round(float(x[f"p_{t}"].corr(x["r_live"], method="spearman")), 3) for t in ("old", "new")}
    print(res["rank correlation with the live-exit result"])
    (LAB / "multiday_retrain.json").write_text(json.dumps(res, default=float, indent=1), encoding="utf-8")


if __name__ == "__main__":
    {"outcomes": outcomes, "fit": fit, "report": report}[sys.argv[1]]()
