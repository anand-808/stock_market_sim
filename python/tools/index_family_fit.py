"""Fit, book and review the one-model-for-every-index study (called by tools/run_index_family.py).

Three models are fitted walk-forward by year (2021 to 2026; a year is predicted by models that only saw trades closed
before it), all with the same LightGBM settings on the result in R after quoted costs:
  alone    the index's own trades only: how the 21 Dec run trained each index;
  shared   every index's trades together, each index weighing the same;
  tuned    the shared model plus a correction for the index: a ridge on its own trades of the last 250 days before the
           year, scored by a shared model that had not seen them. Strong shrinkage: with little evidence it stays shared.
Beside them stand the trades held to settlement, scored by the index-move forecast (optionselling/index_density.py)
in the same three versions and by India VIX alone.
The book is the same for all: at 15:20 the best strategy above a bar, one position at a time, at most 2% of
Rs 2.5 lakh at risk and margin within capital. The bar is chosen on the choosing period only.
"""
from __future__ import annotations

import json
import math
import time
from datetime import date, timedelta
from pathlib import Path

import numpy as np
import pandas as pd

from optionselling import index_family as fam
from optionselling import reviewer
from optionselling.trade_lab import LGB_REG
from optionselling.underlyings import ALL, NOT_TRADED

CAPITAL, RISK_SHARE = 250_000.0, 0.02
YEARS = range(2021, 2027)
BARS = (0.0, 0.1, 0.2, 0.3, 0.5)
MODELS = ("alone", "shared", "tuned")
# the periods of the 21 Dec run (tools/run_profiles.py), and a longer look: one position at a time cannot make the
# reviewer's 100 test trades in four months
PERIODS = {"21 Dec periods": (("2025-01-01", "2026-08-07"), ("2026-08-10", "2026-12-11")),
           "long test": (("2021-01-01", "2023-12-31"), ("2024-01-01", "2026-12-11"))}
MIN_ROWS = 1000
SEEDS = (7, 11, 13, 17, 19)
RIDGE = 300.0
TARGET = "r_quoted"


def load(out: Path) -> pd.DataFrame:
    df = pd.concat([pd.read_parquet(p) for p in sorted(out.glob("cases_*.parquet"))], ignore_index=True)
    df = df[df["index"].isin(list(fam.FAMILY))]          # a file of an earlier run on an index since left out
    return df[np.isfinite(df[TARGET]) & (df["risk"] > 0)].sort_values(["day", "index", "contract", "key"]).reset_index(drop=True)


def _y(df, target=TARGET):
    return np.clip(df[target].to_numpy(float), -3.0, 6.0)


def _weights(df) -> np.ndarray:
    """Each index (and contract) counts the same in the shared model, however many trades it has."""
    g = df["index"] + df["contract"]
    n = g.map(g.value_counts()).to_numpy(float)
    return len(df) / (g.nunique() * n)


def _boost(tr, va, al, y, seed=7, weights=True):
    import lightgbm as lgb
    p = dict(LGB_REG, seed=seed)
    cols = list(fam.FEATURES)

    def ds(d):
        return lgb.Dataset(d[cols].astype(float), label=y[d.index], weight=_weights(d) if weights else None)
    m = lgb.train(p, ds(tr), num_boost_round=1500, valid_sets=[ds(va)], callbacks=[lgb.early_stopping(60, verbose=False)])
    rounds = max(20, m.best_iteration or 20)
    return m, lgb.train(p, ds(al), num_boost_round=rounds), rounds


def _tune(own: pd.DataFrame, base: np.ndarray, y: np.ndarray):
    """The index's correction to the shared score: level, slope and one offset a strategy, shrunk towards none."""
    def X(d, b):
        k = np.stack([(d["key"] == s).to_numpy(float) for s in fam.KEYS], axis=1)
        return np.column_stack([np.ones(len(d)), b, k])
    A = X(own, base)
    pen = np.diag([RIDGE / 4] + [RIDGE * max(float(np.var(base)), 1e-4)] + [RIDGE] * len(fam.KEYS))
    w = np.linalg.solve(A.T @ A + pen, A.T @ (y - base))
    return lambda d, b: b + X(d, b) @ w, w


def split(df, start: date):
    ended = df["expiry"] < start.isoformat()
    cut = (start - timedelta(days=250)).isoformat()
    return df[ended & (df["expiry"] < cut)], df[ended & (df["day"] >= cut)], df[ended]


def walk_forward(df: pd.DataFrame, target=TARGET, models=MODELS, years=YEARS, seed=7, say=print) -> pd.DataFrame:
    y = _y(df, target)
    out = {f"p_{m}": np.full(len(df), np.nan) for m in models}
    cols = list(fam.FEATURES)
    for yr in years:
        start = date(yr, 1, 1)
        tr, va, al = split(df, start)
        test = df[df["day"].str[:4] == str(yr)]
        note = []
        if "shared" in models or "tuned" in models:
            inner, final, rounds = _boost(tr, va, al, y, seed)
            base = final.predict(test[cols].astype(float))
            note.append(f"shared {len(al):,} rows, {rounds} rounds")
            if "shared" in models:
                out["p_shared"][test.index] = base
            if "tuned" in models:
                held = pd.Series(inner.predict(va[cols].astype(float)), index=va.index)
                for key, d in test.groupby("index"):
                    own = va[va["index"] == key]
                    b = base[test.index.get_indexer(d.index)]
                    if len(own) >= 200:
                        f, _ = _tune(own, held[own.index].to_numpy(), y[own.index])
                        b = f(d, b)
                    out["p_tuned"][d.index] = b
        if "alone" in models:
            for key, d in test.groupby("index"):
                a, b, c = (x[x["index"] == key] for x in (tr, va, al))
                if len(a) < MIN_ROWS or not len(b):
                    note.append(f"{key} alone: too little history")
                    continue
                _, m, _ = _boost(a, b, c, y, seed, weights=False)
                out["p_alone"][d.index] = m.predict(d[cols].astype(float))
        say(f"  {yr}: {'; '.join(note)}", flush=True)
    return df.assign(**out)


def fit(out: Path, quick: bool = False) -> None:
    t0 = time.time()
    df = load(out)
    print(f"{len(df):,} trades, {df.groupby(['index', 'contract']).size().to_dict()}", flush=True)
    years = range(2026, 2027) if quick else YEARS
    pred = walk_forward(df, years=years)
    # the same models with other seeds, and on shuffled labels, for the reviewer
    for s in SEEDS[1:2] if quick else SEEDS[1:]:
        pred[f"p_tuned_s{s}"] = walk_forward(df, models=("tuned",), years=years, seed=s, say=lambda *a, **k: None)["p_tuned"]
    pred.to_parquet(out / "predicted.parquet")
    print(f"fitted in {time.time() - t0:.0f}s", flush=True)


# ---- the book ----------------------------------------------------------------------------------------------

def book(d: pd.DataFrame, col: str, bar: float, cost: str = "costs_quoted", keys=None) -> list[dict]:
    """One index's trades: d holds only that index and the contract it trades."""
    d = d[np.isfinite(d[col])]
    if keys is not None:
        d = d[d["key"].isin(keys)]
    d = d[(d["risk"] <= RISK_SHARE * CAPITAL) & (d["capital"] <= CAPITAL)]
    if d.empty:
        return []
    best = d.loc[d.groupby("day")[col].idxmax()]
    trades, free = [], ""
    for r in best[best[col] > bar].sort_values("day").to_dict("records"):
        if r["day"] < free:                   # one at a time; the last one is closed by 15:20 of its exit day
            continue
        lots = int(min(RISK_SHARE * CAPITAL // r["risk"], CAPITAL // r["capital"]))
        legs = json.loads(r["legs_json"])
        t = {"day": r["day"], "exit_day": r["exit_day"], "net": lots * (r["gross"] - r[cost]), "costs": lots * r[cost],
             "slippage": lots * r["spread_rs"], "margin": lots * r["capital"], "reason": r["exit"], "key": r["key"],
             "r": (r["gross"] - r[cost]) / r["risk"], "pred": r[col], "qty": lots * abs(legs[0]["q"]), "held": r["held"],
             "signal_ts": f"{r['day']} 15:20", "entry_ts": f"{r['day']} 15:21", "overnight": True, "lots": lots}
        if r["exit"] in ("target", "expiry"):
            t["exit_ts"] = f"{r['exit_day']} 15:21"
        if math.isfinite(r["max_loss"]):
            t["max_loss"] = lots * r["max_loss"]
        trades.append(t)
        free = r["exit_day"]
    return trades


def stats(tr: list[dict], lo: str, hi: str) -> dict:
    t = [x for x in tr if lo <= x["day"] <= hi]
    if not t:
        return {"n": 0, "net": 0, "won": None, "fall": 0, "avg_r": None}
    net = np.array([x["net"] for x in t])
    return {"n": len(t), "net": round(float(net.sum())), "won": round(100 * float((net > 0).mean()), 1),
            "fall": round(reviewer.deepest_fall(net)), "avg_r": round(float(np.mean([x["r"] for x in t])), 3)}


def pick_bar(d, col, choose, cost="costs_quoted") -> tuple[float, dict]:
    nets = {b: stats(book(d, col, b, cost), *choose)["net"] for b in BARS}
    traded = {b: n for b, n in nets.items() if stats(book(d, col, b, cost), *choose)["n"] >= 10} or nets
    return max(traded, key=traded.get), nets


def ic(d: pd.DataFrame, col: str) -> tuple[float | None, int]:
    """How well the score orders a day's strategies: the mean daily rank correlation with the result, and its days."""
    x = d[np.isfinite(d[col])]
    if x.empty:
        return None, 0
    g = x.groupby("day")
    n = g[col].transform("size")
    x = x[n >= 5]
    if x.empty:
        return None, 0
    a, b = x.groupby("day")[col].rank(), x.groupby("day")[TARGET].rank()
    a, b = a - a.groupby(x["day"]).transform("mean"), b - b.groupby(x["day"]).transform("mean")
    num = (a * b).groupby(x["day"]).sum()
    den = np.sqrt((a * a).groupby(x["day"]).sum() * (b * b).groupby(x["day"]).sum())
    c = (num / den).replace([np.inf, -np.inf], np.nan).dropna()
    return (round(float(c.mean()), 4), len(c)) if len(c) else (None, 0)


def lagged(d: pd.DataFrame, col: str) -> pd.DataFrame:
    """Yesterday's scores for today's trades: a score that used tomorrow's news would get better, not worse."""
    days = sorted(d["day"].unique())
    nxt = dict(zip(days, days[1:]))
    s = d[["day", "key", col]].assign(day=d["day"].map(nxt)).rename(columns={col: "p_lag"}).dropna()
    return d.merge(s, on=["day", "key"], how="left")


def luck(d, col, bar, choose, test, runs=100, seed=5) -> list[float]:
    """The same book when the day's scores are dealt to its strategies at random (the best bar each time)."""
    rng = np.random.default_rng(seed)
    lo, hi = choose[0], test[1]
    d = d[(d["day"] >= lo) & (d["day"] <= hi) & np.isfinite(d[col])].copy()
    out = []
    for _ in range(runs):
        d["p_rand"] = d.iloc[np.lexsort((rng.random(len(d)), d["day"].to_numpy()))][col].to_numpy() \
            if d["day"].is_monotonic_increasing else rng.permutation(d[col].to_numpy())
        out.append(stats(book(d, "p_rand", bar), lo, hi)["net"])
    return out


def review_one(d, key, model, choose, test, label, seeds) -> tuple[dict, dict]:
    col = f"p_{model}"
    bar, near = pick_bar(d, col, choose)
    tr = [t for t in book(d, col, bar) if choose[0] <= t["day"] <= test[1]]
    lo, hi = choose[0], test[1]
    i = BARS.index(bar)
    ev = {"settings_tuned": 1, "tries": len(BARS)}
    if tr:
        total = stats(tr, lo, hi)["net"]
        ev["nearby"] = {"base": total, "results": [stats(book(d, col, b), lo, hi)["net"] for b in BARS[max(i - 1, 0):i + 2] if b != bar]}
        ev["shuffled"] = {"base": total, "results": luck(d, col, bar, choose, test)}
        ev["shifted"] = {"base": total, "shifted": stats(book(lagged(d, col), "p_lag", bar), lo, hi)["net"]}
        if model == "tuned" and seeds:
            ev["seeds"] = {"base": total, "results": [total] + [stats(book(d, c, bar), lo, hi)["net"] for c in seeds]}
    real = bool(d["real"].all())
    res = {"name": f"{ALL[key].name}, {model} model, {label}", "capital": CAPITAL, "acceptable_fall": 0.10 * CAPITAL,
           "acceptable_fall_note": "stand-in: the desk's pause at a fall of 10% of the Rs 2.5 lakh capital",
           "periods": {"choose": list(choose), "test": list(test)}, "trades": tr, "evidence": ev,
           "notes": ["prices: " + ("real closing chains" if real else "stand-in prices from the option estimator, so a pass here "
                                   "would still need the real chains"),
                     "costs: charges and the live half spread of 22 Dec 2026 on every leg, both ways"]}
    rv = reviewer.review(res) if tr else {"verdict": "no trades", "checks": []}
    return rv, {"bar": bar, "choose": stats(tr, *choose), "test": stats(tr, *test), "all": stats(tr, lo, hi),
                "verdict": rv["verdict"], "failed": [c["name"] for c in rv["checks"] if c["status"] == "fail"],
                "missing": [c["name"] for c in rv["checks"] if c["status"] == "missing"], "real": real}


def section(d: pd.DataFrame, key: str, models, seeds, folder: Path, tag: str) -> dict:
    both = d[np.logical_and.reduce([np.isfinite(d[f"p_{m}"]) for m in models])]
    out = {"sessions": int(d["day"].nunique()), "real": bool(d["real"].all()),
           "every_trade_r": {"lab costs": round(float(d["r"].mean()), 3), "quoted costs": round(float(d["r_quoted"].mean()), 3)},
           "cost_share_of_risk": round(float((d["costs_quoted"] / d["risk"]).mean()), 3),
           "quoted_over_lab_costs": round(float(d["costs_quoted"].mean() / d["costs"].mean()), 1), "models": {}}
    lab = PERIODS["21 Dec periods"]
    for m in models:
        rank, n = ic(both, f"p_{m}")
        e = out["models"][m] = {"rank_corr": rank, "rank_days": n}
        for label, (choose, test) in PERIODS.items():
            rv, e[label] = review_one(d, key, m, choose, test, label, seeds)
            if rv.get("checks"):
                reviewer.write(rv, folder / "reviews" / f"{key}_{tag}_{m}_{'long' if label.startswith('long') else 'dec21'}")
        bar, _ = pick_bar(d, f"p_{m}", lab[0], "costs")
        tr = book(d, f"p_{m}", bar, "costs")
        e["lab costs"] = {"choose": stats(tr, *lab[0]), "test": stats(tr, *lab[1])}
    return out


def family_review(parts: dict[str, pd.DataFrame], col: str, dest: Path, tag: str) -> dict:
    """Every tradeable index's book judged as one strategy: a monthly option gives an index about a dozen trades a year,
    so on its own none can make the reviewer's 100 test trades."""
    choose, test = PERIODS["long test"]
    trades, bars = [], {}
    for key, d in parts.items():
        bars[key], _ = pick_bar(d, col, choose)
        trades += book(d, col, bars[key])
    tr = sorted((t for t in trades if choose[0] <= t["day"] <= test[1]), key=lambda t: t["day"])
    if not tr:
        return {"verdict": "no trades"}
    rv = reviewer.review({"name": f"index family, {tag}", "capital": CAPITAL, "acceptable_fall": 0.10 * CAPITAL * len(parts),
                          "acceptable_fall_note": f"10% of Rs 2.5 lakh for each of {len(parts)} indices",
                          "periods": {"choose": list(choose), "test": list(test)}, "trades": tr,
                          "evidence": {"settings_tuned": len(parts), "tries": len(parts) * len(BARS)},
                          "notes": ["one book an index, added up: " + ", ".join(parts)]})
    reviewer.write(rv, dest / f"family_{tag}")
    return {"bars": bars, "choose": stats(tr, *choose), "test": stats(tr, *test), "verdict": rv["verdict"],
            "failed": [c["name"] for c in rv["checks"] if c["status"] == "fail"]}


def moves_table() -> dict:
    """The size of the index's move, forecast against what followed: real prices only."""
    from optionselling import index_density as den
    from optionselling.trained import history_bars
    panel = pd.concat([den.panel(k, history_bars(u.history_csv)) for k, u in ALL.items()], ignore_index=True)
    pred, _ = den.walk_forward(panel, YEARS)
    return {"2021-24": den.score(pred[pred["day"] < "2025"]).round(4).to_dict("index"),
            "2025-26": den.score(pred[pred["day"] >= "2025"]).round(4).to_dict("index")}


def one_report(job) -> tuple[str, str, dict]:
    path, key, tag = job
    if tag == "managed":
        d = pd.read_parquet(path)
        d = d[(d["index"] == key) & (d["contract"] == fam.FAMILY[key].trade)]
        models, seeds = MODELS, [c for c in d.columns if c.startswith("p_tuned_s")]
    else:
        d, models, seeds = pd.read_parquet(path), ("alone", "shared", "tuned", "vix"), []
    d = d[(d["day"] >= "2021-01-01") & (d["day"] <= "2026-12-11")].reset_index(drop=True)
    return key, tag, section(d, key, models, seeds, path.parent, tag)


def report(out: Path, dest: Path, workers: int = 4) -> dict:
    from concurrent.futures import ProcessPoolExecutor
    dest.mkdir(parents=True, exist_ok=True)
    (out / "reviews").mkdir(exist_ok=True)      # each version's full review; the summary goes to dest
    keys = [k for k in ("sensex", "finnifty", "midcpnifty", "nifty", "banknifty") if (out / f"settle_{k}.parquet").exists()]
    jobs = [(out / "predicted.parquet", k, "managed") for k in keys] + \
           [(out / f"settle_{k}.parquet", k, "settled") for k in keys]
    res: dict = {k: {"contract": fam.FAMILY[k].trade} for k in keys}
    with ProcessPoolExecutor(workers) as ex:
        for key, tag, r in ex.map(one_report, jobs):
            res[key][tag] = r
    pred = pd.read_parquet(out / "predicted.parquet")
    new = [k for k in ("sensex", "finnifty", "midcpnifty") if k in keys]
    res["family"] = {
        "managed": family_review({k: pred[(pred["index"] == k) & (pred["contract"] == fam.FAMILY[k].trade)] for k in new},
                                 "p_tuned", dest, "managed"),
        "settled": family_review({k: pd.read_parquet(out / f"settle_{k}.parquet") for k in new}, "p_tuned", dest, "settled")}
    res["moves"] = moves_table()
    (dest / "results.json").write_text(json.dumps(res, indent=1) + "\n", encoding="utf-8")
    text = summary(res)
    (dest / "summary.md").write_text(text, encoding="utf-8")
    print(text)
    return res


def summary(res: dict) -> str:
    rs = reviewer.rs
    before = json.loads((Path(__file__).resolve().parent.parent / "reports" / "index_family" / "dec21.json").read_text())
    lines = ["# One model for the index family against the 21 Dec run", "",
             "Test period 10 Aug to 11 Dec 2026, chosen on 1 Jan 2025 to 7 Aug 2026, Rs 2.5 lakh an index, 2% at risk a trade.",
             "Lab costs are what the 21 Dec run booked; quoted costs add the live bid-ask spread of 22 Dec 2026 on every leg.", ""]
    for key, r in res.items():
        if key in ("family", "moves"):
            continue
        u = ALL[key]
        lines += [f"## {u.name}", ""]
        lines += ["| version | trades (test) | net (test) | net (choosing) | net 2024 to 2026 | reviewer |", "|---|---|---|---|---|---|"]
        for n, b in (before.get(key) or {}).items():
            lines.append(f"| 21 Dec, {n} | {b['test_n']} | {rs(b['test_net'])} | {rs(b['choose_net']) if b['choose_net'] is not None else ''} | | {b['verdict']} |")
        for tag, name in (("managed", "managed trades"), ("settled", "held to settlement")):
            for m, e in r[tag]["models"].items():
                a, b = e["21 Dec periods"], e["long test"]
                lines.append(f"| {name}, {m} | {a['test']['n']} | {rs(a['test']['net'])} | {rs(a['choose']['net'])} | "
                             f"{rs(b['test']['net'])} ({b['test']['n']} trades) | {a['verdict']} / {b['verdict']} |")
        m, s = r["managed"], r["settled"]
        lines += ["", f"Prices: {'real closing chains' if m['real'] else 'stand-in, from the option estimator'}. Costs take "
                  f"{m['cost_share_of_risk']:.0%} of the risk of a managed trade ({m['quoted_over_lab_costs']} times what the lab "
                  f"books) and {s['cost_share_of_risk']:.0%} of one held to settlement. The average trade makes "
                  f"{m['every_trade_r']['quoted costs']:+.2f}R managed and {s['every_trade_r']['quoted costs']:+.2f}R settled.", ""]
    for key, why in NOT_TRADED.items():
        lines += [f"## {ALL[key].name}", "", f"Left out of trading: {why}. Every 21 Dec profile failed the reviewer too.", ""]
    f = res["family"]
    lines += ["## Sensex, Fin Nifty and Midcap Select as one book", ""]
    for tag, e in f.items():
        lines.append(f"- {tag}: {e['verdict']}" + (f", 2024 to 2026 {rs(e['test']['net'])} on {e['test']['n']} trades; failed: "
                                                     f"{', '.join(e['failed'])}" if "test" in e else ""))
    lines += ["", "## Size of the move, forecast from real prices (loss, lower is better)", "",
              "| index | years | own history | shared | tuned | India VIX |", "|---|---|---|---|---|---|"]
    for years, t in res["moves"].items():
        for key, x in t.items():
            lines.append(f"| {ALL[key].name} | {years} | {x['alone']:.3f} | {x['shared']:.3f} | {x['tuned']:.3f} | {x['vix']:.3f} |")
    return "\n".join(lines) + "\n"
