"""Test the breakout plan: which entry, stop, target and holding time to show beside a stock on the up and down lists.

    python tools/train_stock_forecaster.py --chart-dir CHART --cache CACHE --steps panel,forecast     # first, once
    python tools/run_breakout_plan.py --chart-dir CHART --cache CACHE

Steps (`--steps a,b` runs some of them; each keeps its result in --cache):
  tapes     the prices after every listed stock's evening: daily to 2023, hourly from 2024
  search    every plan on both lists. The choice is made on 2014-24 alone: the best result a trade after costs, the
            average of 2014-23 (daily prices) and 2024 (hourly), with at least 100 trades in 2024
  evidence  other seeds, inputs a day late, and the same search on random stocks (luck)
  review    the strategy reviewer on the chosen plan; reports/breakout_plan/
2025 and 2026 are only read for the plan that was chosen, and for the tables that say how all plans did there.
"""
from __future__ import annotations

import argparse
import json
import pickle
import sys
import time
from dataclasses import asdict
from multiprocessing import Pool
from pathlib import Path

import numpy as np
import pandas as pd

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from optionselling import breakout_plan as bp  # noqa: E402
from optionselling import reviewer  # noqa: E402
from optionselling import stock_forecaster as sf  # noqa: E402

OUT = ROOT / "reports" / "breakout_plan"
HOURLY = pd.Timestamp("2024-01-04")
PERIODS = {"2014-23": (2014, 2023), "2024": (2024, 2024), "2025": (2025, 2025), "2026": (2026, 2026), "2025-26": (2025, 2026)}
LISTS = {"top 10": (10, 0.0), "top 5": (5, 0.0), "top 10, 20% or more": (10, 0.20), "top 10, 25% or more": (10, 0.25)}
SHUFFLES, SEEDS = 20, 4
SIDES = {"up": 1, "dn": -1}


def family() -> list[bp.Plan]:
    """The plans with a price to enter at and a target: what the page is to show."""
    return [bp.Plan("break", tr, v, g, s, t, h) for tr in ("day", "high20") for v in (1, 3, 5) for g in (0.25, 0.5, 9.0)
            for s in (1.0, 1.5, 2.0) for t in (2.0, 3.0) for h in (3, 5, 10)]


def others() -> list[bp.Plan]:
    """For comparison: at the next open, on an hour's close past the level, on a dip; and without a target."""
    ex = [(s, t, h) for s in (1.0, 1.5, 2.0) for t in (2.0, 3.0, 0.0) for h in (3, 5, 10)]
    return [p for s, t, h in ex for p in ([bp.Plan("open", stop=s, target=t, hold=h)] + [bp.Plan("confirm", tr, v, 0.5, s, t, h) for tr in ("day", "high20") for v in (1, 3)]
            + [bp.Plan("dip", valid=v, stop=s, target=t, hold=h, dip=d) for v in (1, 3) for d in (0.5, 1.0)] + ([bp.Plan("break", "day", 1, 0.5, s, 0.0, h)] if t == 0 else []))]


class Run:
    def __init__(self, chart: Path, cache: Path):
        self.chart, self.cache = chart, cache
        self._st = self._hr = None

    def prices(self):
        if self._st is None:
            self._st = sf.load(self.chart)[0]
            self._hr = bp.hourly(self.chart, self._st)
        return self._st, self._hr

    def rows(self) -> pd.DataFrame:
        keep = ["day", "symbol", "close", "atr", "p_up", "p_dn"]
        p = pd.read_parquet(self.cache / "scored.parquet", columns=keep)
        return p[p["day"] >= "2014-01-01"].merge(bp.levels(self.prices()[0]), on=["day", "symbol"], how="left").reset_index(drop=True)

    def tapes(self, r: pd.DataFrame) -> dict[str, bp.Tape]:
        st, hr = self.prices()
        return {"d": bp.tape(r[r["day"] < "2024"], st, st), "h": bp.tape(r[r["day"] >= HOURLY], st, hr)}

    def put(self, name, v):
        (self.cache / f"plan_{name}.pkl").write_bytes(pickle.dumps(v))

    def get(self, name):
        return pickle.loads((self.cache / f"plan_{name}.pkl").read_bytes())


def cut(t: bp.Tape, m) -> bp.Tape:
    m = np.asarray(m)
    return bp.Tape(t.rows[m].reset_index(drop=True), t.o[m], t.h[m], t.l[m], t.c[m], t.s[m])


def listed(r: pd.DataFrame, side: str, k: int, least: float) -> pd.Series:
    p = f"p_{side}"
    return (r.groupby("day")[p].rank(ascending=False, method="first") <= k) & (r[p] >= least)


def played(tapes: dict[str, bp.Tape], side: int, p: bp.Plan, days: np.ndarray) -> pd.DataFrame:
    return pd.concat([bp.book(bp.replay(t, side, p), days) for t in tapes.values()], ignore_index=True)


def scores(x: pd.DataFrame, **kw) -> dict[str, dict]:
    y = x["day"].dt.year
    return {n: bp.score(x[y.between(a, b)], **kw) for n, (a, b) in PERIODS.items()}


def merit(s: dict) -> float:
    a, b = s["2014-23"], s["2024"]
    return (a["r"] + b["r"]) / 2 if b["trades"] >= 100 and a["trades"] else float("-inf")


_T: dict = {}


def _one(a):
    side, name, p = a
    return side, name, asdict(p), scores(played(_T["lists"][side, name], SIDES[side], p, _T["days"]))


def _luck(a):
    i, plans = a
    t, best = _T["luck"][i], None
    for p in plans:
        s = scores(played(t, 1, p, _T["days"]))
        if best is None or merit(s) > merit(best):
            best = s
    return best["2025-26"]["total_r"], best["2025-26"]["r"]


def search(r: Run) -> None:
    rows, lists = r.rows(), {}
    for side in SIDES:
        t = r.tapes(rows[listed(rows, side, 10, 0.0)])
        for name, (k, least) in LISTS.items():
            lists[side, name] = {e: cut(v, listed(v.rows, side, k, least)) for e, v in t.items()}
    _T.update(lists=lists, days=np.sort(rows["day"].unique()))
    jobs = [(s, n, p) for s in SIDES for n in LISTS for p in family() + others()]
    print(len(jobs), "plans and lists")
    with Pool() as pool:
        out = pool.map(_one, jobs, chunksize=16)
    r.put("search", out)
    r.put("lists", lists)


def chosen(r: Run, side: str = "up"):
    fam = {tuple(asdict(p).values()) for p in family()}
    c = [x for x in r.get("search") if x[0] == side and tuple(x[2].values()) in fam]
    return max(c, key=lambda x: merit(x[3]))


def evidence(r: Run, trainer) -> None:
    _, name, plan, _ = chosen(r)
    p, (k, least) = bp.Plan(**plan), LISTS[name]
    rows = r.rows()
    days = np.sort(rows["day"].unique())
    pan = pd.read_parquet(r.cache / "panel.parquet")
    feats, ev = sf.inputs(pan), {"seeds": [], "shifted": None}
    for tag in ["late"] + list(range(1, SEEDS + 1)):
        f = r.cache / f"plan_seed_{tag}.parquet"
        if not f.exists():
            src = trainer.late(pan, feats) if tag == "late" else pan
            q = sf.walk_forward(src, feats, 2024, 2026, ("p_up",), seed=0 if tag == "late" else tag, log=lambda m: None)
            q.join(src[["day", "symbol"]]).to_parquet(f)
        q = rows.drop(columns="p_up").merge(pd.read_parquet(f), on=["day", "symbol"])
        t = {"h": r.tapes(q[listed(q, "up", k, least)])["h"]}
        got = bp.score(played(t, 1, p, days).loc[lambda x: x["day"] >= "2025"])
        print(tag, got["trades"], round(got["r"], 3), flush=True)
        if tag == "late":
            ev["shifted"] = got["total_r"]
        else:
            ev["seeds"].append(got["total_r"])
    # luck: as many stocks each day as the list had, picked at random, and the same search over the plans
    n = listed(rows, "up", k, least).groupby(rows["day"]).sum()
    luck = []
    for i in range(SHUFFLES):
        u = pd.Series(np.random.default_rng(i).random(len(rows))).groupby(rows["day"]).rank()
        luck.append(r.tapes(rows[u <= rows["day"].map(n)]))
    _T.update(luck=luck, days=days)
    with Pool() as pool:
        ev["luck"] = pool.map(_luck, [(i, family()[::3]) for i in range(SHUFFLES)], chunksize=1)
    r.put("evidence", ev)


def review(r: Run) -> None:
    ev, res = r.get("evidence"), r.get("search")
    _, name, plan, s = chosen(r)
    p, days = bp.Plan(**plan), np.sort(r.rows()["day"].unique())
    x = played(r.get("lists")["up", name], 1, p, days)
    x = x[x["r"].notna() & (x["day"] >= "2024")].copy()
    rs = sf.RS_PER_R
    ref = pd.DataFrame([{"list": a[1], **a[2], "m": merit(a[3]), "r": a[3]["2025-26"].get("total_r", 0)} for a in res if a[0] == "up"])
    near = []
    for col, vals in (("valid", (1, 3, 5)), ("chase", (0.25, 0.5, 9.0)), ("stop", (1.0, 1.5, 2.0)), ("target", (2.0, 3.0)), ("hold", (3, 5, 10))):
        for v in vals:
            if abs(vals.index(v) - vals.index(plan[col])) == 1:
                q = {**plan, col: v}
                m = ref[(ref["list"] == name) & np.logical_and.reduce([ref[c] == q[c] for c in q])]
                near.append(float(m["r"].iloc[0]) * rs)
    base = s["2025-26"]["total_r"] * rs
    at = np.searchsorted(days, x["day"].to_numpy())
    trades = [{"day": d.date().isoformat(), "net": (g - c) * rs, "costs": c * rs, "slippage": c * rs / 2, "reason": st, "overnight": h > 1, "side": 1,
               "stop": -rs, "spot_out": g * rs, "open": g * rs if past else -rs + 1, "exit_day": str(days[min(i + w + h - 1, len(days) - 1)])[:10], "gap_tolerance": 1.0,
               "max_loss": None, "stale": False}
              for d, g, c, st, h, past, i, w in zip(x["day"], x["r"], x["cost_r"], x["status"], x["held"], x["past"], at, x["waited"])]
    for t in trades:
        t.pop("max_loss")
    rv = reviewer.review({
        "name": f"breakout plan, up list ({name})", "capital": 250_000.0, "acceptable_fall": 25_000.0,
        "acceptable_fall_note": "the owner's own figure for stock trades (22 Dec 2026)", "trades": trades,
        "periods": {"choose": ["2024-01-01", "2024-12-31"], "test": ["2025-01-01", "2026-12-31"]},
        "evidence": {"settings_tuned": 7, "tries": len(family()) * len(LISTS), "nearby": {"base": base, "results": near},
                     "shuffled": {"base": base, "results": [a * rs for a, _ in ev["luck"]]},
                     "seeds": {"results": [v * rs for v in ev["seeds"]] + [base], "base": base}, "shifted": {"base": base, "shifted": ev["shifted"] * rs}},
        "notes": [f"Rs {rs:,.0f} lost at the stop on every trade. Prices are the stock's own, hourly bars; no option prices.",
                  "Chosen on 2014-24. The forecasts of 2025-26 had been looked at before with other trades (STOCK_MODELS.md), so those years are not wholly fresh."]})
    OUT.mkdir(parents=True, exist_ok=True)
    reviewer.write(rv, OUT / "plan_review")
    lists = r.get("lists")
    bands = {}
    for side, sg in SIDES.items():
        t = lists[side, "top 10"]
        for nm, (a, b) in {"25% or more": (0.25, 9), "20 to 25%": (0.20, 0.25), "15 to 20%": (0.15, 0.20), "under 15%": (0, 0.15)}.items():
            m = {e: cut(v, v.rows[f"p_{side}"].between(a, b, inclusive="left")) for e, v in t.items()}
            bands[f"{side} {nm}"] = scores(played(m, sg, p, days))
    share = {f"{side}, {n}": {k: float(np.mean([a[3][k].get("r", 0) > 0 for a in res if a[0] == side and a[1] == n])) for k in PERIODS} for side in SIDES for n in LISTS}
    w = x[x["day"] >= "2025"]
    net = w["pct"] - sf.COST * 100
    book = scores(played(lists["up", name], 1, p, days), cost=2.5)
    best_down = chosen(r, "dn")
    (OUT / "summary.json").write_text(json.dumps({
        "chosen": {"list": name, "plan": plan, "scores": s, "scores_costs_0.25%": book, "won_pct": float(net[net > 0].mean()), "lost_pct": float(net[net <= 0].mean()),
                   "stop_pct": float((p.stop * w["atr"] / w["entry"]).median() * 100), "target_pct": float((p.target * w["atr"] / w["entry"]).median() * 100),
                   "days_with_a_trade": int(w["day"].nunique()), "sessions": int((days >= np.datetime64("2025-01-01")).sum())},
        "by_confidence": bands, "share_of_plans_that_made_money": share,
        "best_down_on_2014_24": {"list": best_down[1], "plan": best_down[2], "scores": best_down[3]},
        "luck": {"best_of_random_lists_r": [b for _, b in ev["luck"]]}, "verdict": rv["verdict"],
        "failed": [c["name"] for c in rv["checks"] if c["status"] == "fail"]}, indent=1, default=float) + "\n")
    print((OUT / "plan_review.md").read_text())


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--chart-dir", type=Path, required=True)
    ap.add_argument("--cache", type=Path, required=True)
    ap.add_argument("--steps", default="search,evidence,review")
    a = ap.parse_args()
    sys.path.insert(0, str(ROOT / "tools"))
    import train_stock_forecaster as trainer
    r = Run(a.chart_dir, a.cache)
    for step in a.steps.split(","):
        t = time.time()
        evidence(r, trainer) if step == "evidence" else {"search": search, "review": review}[step](r)
        print(f"{step}: {time.time() - t:.0f} s", flush=True)


if __name__ == "__main__":
    main()
