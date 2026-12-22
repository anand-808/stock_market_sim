"""The stock algo's models and book tests (python/optionselling/stock_algo.py says how a trade is priced).

    python tools/train_stock_algo.py tables --work data/lab/stock_algo --chart-dir ~/Downloads/optionselling_training_data/chart
    python tools/train_stock_algo.py walk    --work ... --model multiday [--seed 1]     # a model for each year from the years before
    python tools/train_stock_algo.py books   --work ...                                 # the books on those unseen years, the reviewer
    python tools/train_stock_algo.py export  --work ...                                 # fit on everything, trained/stocks/algo_*.npz, golden

`tables` needs in --work: forecasts.pkl (day, symbol, p_up, p_dn: tools/train_stock_forecaster.py's walk-forward forecasts) and
lots.csv (sym, value: rupees one lot is worth). Daily candles from 2014, hourly from January 2024.

A stock's signals are looked at from 10:15 (the hourly bars' first close) and at the close. Entries at the 9:15 price are not
tested: the gap that is the signal is known only once that price is gone.
"""
from __future__ import annotations

import argparse
import json
import pickle
import sys
import warnings
from datetime import date
from pathlib import Path

import numpy as np
import pandas as pd

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
warnings.filterwarnings("ignore")

from optionselling import live_models as lm  # noqa: E402
from optionselling import reviewer  # noqa: E402
from optionselling import stock_algo as sa  # noqa: E402

STOCKS = ROOT / "optionselling" / "trained" / "stocks"
GOLD = ROOT.parent / "rust" / "golden" / "data" / "stock_algo.json"
REPORTS = ROOT / "reports" / "stock_algo"
MODELS = ("intraday", "btst", "btst_am", "multiday", "neutral")
SOURCES = {"intraday": ["hr_intraday"], "btst": ["eod_btst"], "btst_am": ["eod_btst_am"], "multiday": ["hr_multiday", "eod_multiday"],
           "neutral": ["hr_neutral", "eod_neutral"]}
BAR, PER_DAY, LEAVE = 0.10, 3, 0.15
CHEAP = 0.87                # the harder case for a seller: options 13% cheaper
HOUR = 1 / 6.25             # an hourly bar's share of a session
LONG_STRADDLE = sa.NEUTRALS.index("long_straddle")       # priced for study only: its result rests on the estimate alone
TREES = dict(objective="huber", alpha=2.0, learning_rate=0.05, num_leaves=31, min_data_in_leaf=600, feature_fraction=0.5, bagging_fraction=0.5,
             bagging_freq=1, lambda_l2=20, max_bin=127, verbose=-1, metric="none")
M_TREES = dict(TREES, num_leaves=15, min_data_in_leaf=400, feature_fraction=0.6, bagging_fraction=0.6)


def put(x, p: Path):
    with open(p, "wb") as f:
        pickle.dump(x, f)


def take(p: Path):
    with open(p, "rb") as f:
        return pickle.load(f)


# ---- tables ----------------------------------------------------------------------------------------------------------------

def grid(d, first):
    i0 = d.days.searchsorted(pd.Timestamp(first))
    i, j = (x.ravel() for x in np.meshgrid(np.arange(i0, len(d.days)), np.arange(len(d.syms)), indexing="ij"))
    ok = d.usable(i, j) & np.isfinite(d.c[i, j]) & np.isfinite(d.p_up[i, j])
    return i[ok], j[ok]


def at_close(d, style, mult):
    i, j = grid(d, "2014-01-01")
    s = sa.signals({k: v[i, j] for k, v in d.b.items()}, d.o[i, j], d.c[i, j], d.r_up[i, j], d.r_dn[i, j])
    on = (s["breakout"] != 0) | (s["move"] != 0) | (s["gap"] != 0)
    i, j, s = i[on], j[on], {k: v[on] for k, v in s.items()}
    return sa.table(d, style, i, j, np.ones(len(i)), d.o[i, j], d.h[i, j], d.lo[i, j], d.c[i, j], d.nc[i], s, None, mult, eod=True)


def hourly(d, chart: Path):
    """The hourly bars beside the daily ones: 6 a session (9:15 to 14:15), and the quarter hour from 15:15."""
    i0 = d.days.searchsorted(pd.Timestamp("2024-01-04"))
    n = len(d.days) - i0
    out = np.full((4, n, len(d.syms), 7), np.nan)

    def one(p):
        g = pd.read_csv(p)
        t = pd.to_datetime(g["ts"], utc=True).dt.tz_convert("Asia/Kolkata").dt.tz_localize(None)
        k = (t.dt.hour - 9).to_numpy()
        ok = (t.dt.minute == 15).to_numpy() & (k >= 0) & (k <= 6)
        i = d.days.get_indexer(t.dt.normalize()) - i0
        ok &= i >= 0
        a = np.full((4, n, 7), np.nan)
        for q, c in enumerate(("open", "high", "low", "close")):
            a[q, i[ok], k[ok]] = g[c].to_numpy(float)[ok]
        return a

    files = {p.stem[3:].lower(): p for p in (chart / "bars" / "hourly").glob("fo_*.csv")}
    for j, s in enumerate(d.syms):
        if s.lower() in files:
            a = one(files[s.lower()])
            r = d.o[i0:, j] / a[0, :, 0]                # a split the hourly file does not know
            out[:, :, j, :] = a * np.where(np.abs(r - 1) > 0.05, r, 1.0)[None, :, None]
    return i0, out, one(chart / "bars" / "hourly" / "nifty.csv")


def events(d, i0, H, N):
    """At 10:15, 11:15, ... 14:15: the stocks with a signal that was not there an hour before."""
    ii, jj = (x.ravel() for x in np.meshgrid(np.arange(H.shape[1]), np.arange(len(d.syms)), indexing="ij"))
    i = ii + i0
    ok = d.usable(i, jj) & np.isfinite(H[:, ii, jj, :]).all(axis=(0, 2)) & np.isfinite(d.p_up[i, jj]) & np.isfinite(N[3, ii, :]).all(axis=1)
    ii, jj = ii[ok], jj[ok]
    i = ii + i0
    b = {k: v[i, jj] for k, v in d.b.items()}
    seen = {k: np.zeros(len(i), bool) for k in sa.SIGNALS}
    for k in range(1, 6):
        o, p = H[0, ii, jj, 0], H[3, ii, jj, k - 1]
        s = sa.signals(b, o, p, d.r_up[i, jj], d.r_dn[i, jj])
        new = np.zeros(len(i), bool)
        for q in sa.SIGNALS:
            new |= (s[q] != 0) & ~seen[q]
            seen[q] |= s[q] != 0
        z = np.flatnonzero(new)
        yield k, ii[z], jj[z], o[z], H[1, ii, jj, :k].max(1)[z], H[2, ii, jj, :k].min(1)[z], p[z], N[3, ii, k - 1][z], {q: v[z] for q, v in s.items()}


def join(parts):
    m, X, v, n = [], [], [], 0
    for a, b, c in parts:
        c = c.copy()
        c["e"] += n
        n += len(a)
        m.append(a), X.append(b), v.append(c)
    return pd.concat(m, ignore_index=True), np.vstack(X), pd.concat(v, ignore_index=True)


def in_session(d, style, mult, bars):
    i0, H, N = bars
    parts = []
    for k, ii, jj, o, hi, lo, p, npx, s in events(d, i0, H, N):
        i, slot = ii + i0, np.full(len(ii), k * HOUR)
        if style == "intraday":
            first = [(*[H[c, ii, jj, q] for c in range(4)], np.full(len(ii), (q - k) * HOUR), np.full(len(ii), (q - k + 1) * HOUR)) for q in range(k, 6)]
        else:
            first = (p, np.fmax(H[1, ii, jj, k:].max(1), d.c[i, jj]), np.fmin(H[2, ii, jj, k:].min(1), d.c[i, jj]), d.c[i, jj], np.zeros(len(ii)), 1 - slot)
        parts.append(sa.table(d, style, i, jj, slot, o, hi, lo, p, npx, s, first, mult))
    return join(parts)


def tables(work: Path, chart: Path):
    d = sa.Data(chart, pd.read_pickle(work / "forecasts.pkl"), pd.read_csv(work / "lots.csv"))
    put(d, work / "data.pkl")
    bars = hourly(d, chart)
    for mult, tag in ((1.0, ""), (CHEAP, "_87")):
        for style in ("btst", "btst_am", "multiday", "neutral"):
            put(at_close(d, style, mult), work / f"eod_{style}{tag}.pkl")
        for style in ("intraday", "multiday", "neutral"):
            put(in_session(d, style, mult, bars), work / f"hr_{style}{tag}.pkl")
        print("tables", tag or "as estimated", flush=True)


def load(work: Path, m: str, tag: str = ""):
    meta, X, v = join([take(work / f"{f}{tag}.pkl") for f in SOURCES[m]])
    if m == "neutral":
        v = v[v["inst"] != LONG_STRADDLE].reset_index(drop=True)
    return meta, X, v


# ---- the models --------------------------------------------------------------------------------------------------------------

def thinned(v, m, rng):
    """About three of a signal's trades: they share one outcome of the stock."""
    keep = rng.random(len(v)) < min(1, 3 / v.groupby("e").size().mean())
    return keep & (rng.random(len(v)) < 0.6) if m in ("multiday", "neutral") else keep


def fit(X, v, z, w, m, seed, threads=4):
    import lightgbm as lgb
    y = np.clip(v["r"].to_numpy()[z], -3, 6)
    return lgb.train(dict(TREES, seed=seed, num_threads=threads), lgb.Dataset(sa.matrix(X, v.iloc[z], m == "neutral"), y, weight=w), 250)


def walk(work: Path, m: str, seed: int = 0, threads: int = 1):
    d = take(work / "data.pkl")
    meta, X, v = load(work, m)
    i = meta["i"].to_numpy()[v["e"]]
    cuts = ["2025-01-01", "2025-07-01", "2026-01-01", "2026-07-01", "2027-01-01"] if m == "intraday" else [f"{y}-01-01" for y in range(2019, 2028)]
    keep, pred = thinned(v, m, np.random.default_rng(seed)), np.full(len(v), np.nan, np.float32)
    for a, b in zip(cuts[:-1], cuts[1:]):
        i0, i1 = d.days.searchsorted(pd.Timestamp(a)), d.days.searchsorted(pd.Timestamp(b))
        tr, te = np.flatnonzero((i < i0 - 8) & keep), np.flatnonzero((i >= i0) & (i < i1))
        g = fit(X, v, tr, np.exp(-(i0 - i[tr]) / 1500), m, seed, threads)
        for k in np.array_split(te, max(1, len(te) // 200_000)):
            pred[k] = g.predict(sa.matrix(X, v.iloc[k], m == "neutral"), num_threads=threads)
        print(m, seed, a, len(tr), round(float(np.corrcoef(pred[te], v["r"].to_numpy()[te])[0, 1]), 3), flush=True)
    np.save(work / f"pred_{m}_{seed}.npy", pred)


# ---- the books ---------------------------------------------------------------------------------------------------------------

def picks(work, d, m, insts=None, seed=0, preds=None):
    """Each signal's best trade by the model that had not seen its year."""
    meta, _, v = load(work, m)
    v["pred"] = np.load(work / f"pred_{m}_{seed}.npy") if preds is None else preds(len(v))
    v = v[np.isfinite(np.load(work / f"pred_{m}_{seed}.npy"))]
    if insts is not None:
        v = v[v["inst"].isin(insts)]
    at = meta.iloc[v["e"].to_numpy()]
    v = v.assign(**{k: at[k].to_numpy() for k in ("i", "j", "slot", "side")}, model=m)
    v["day"] = d.days[v["i"].to_numpy()]
    return v.loc[v.groupby(["i", "j", "slot"])["pred"].idxmax()].sort_values(["i", "slot", "pred"], ascending=[True, True, False]).reset_index(drop=True)


def book(x, bar=BAR, per_day=PER_DAY, most_open=0):
    """In time order: above the bar, one position a stock, at most `per_day` new ones and `most_open` multi-day ones."""
    x = x[x["pred"] >= bar]
    busy, day, keep, multi = {}, {}, np.zeros(len(x), bool), []
    for n, (i, j, s, h, m) in enumerate(zip(x["i"], x["j"], x["slot"], x["held"], x["model"].isin(("multiday", "neutral")))):
        if busy.get(j, -1) > i + s or (per_day and day.get(i, 0) >= per_day):
            continue
        if most_open and m:
            multi = [t for t in multi if t > i + s]
            if len(multi) >= most_open:
                continue
            multi.append(i + s + max(h, 0.01))
        keep[n], busy[j], day[i] = True, i + s + max(h, 0.01), day.get(i, 0) + 1
    return x[keep].reset_index(drop=True)


def cheaper(work, b):
    out = []
    for m, g in b.groupby("model"):
        w = load(work, m, "_87")[2][["e", "inst", "target_r", "r", "risk_rs"]]
        out.append(g.drop(columns=["r", "risk_rs"]).merge(w, on=["e", "inst", "target_r"]))
    return pd.concat(out).sort_values(["i", "slot"])


def facts(b) -> dict:
    rs = (b["r"] * b["risk_rs"]).to_numpy(float)
    daily = pd.Series(rs).groupby(b["day"].to_numpy()).sum()
    eq = daily.cumsum()
    year = pd.DataFrame({"y": b["day"].dt.year.to_numpy(), "rs": rs}).groupby("y")["rs"].agg(["size", "sum"])
    return {"trades": len(b), "rs_a_trade": round(float(rs.mean())), "r_a_trade": round(float(b["r"].mean()), 3), "won": round(float((rs > 0).mean()), 3),
            "total": round(float(rs.sum())), "deepest_fall": round(float((eq - eq.cummax().clip(lower=0)).min())), "worst_trade": round(float(rs.min())),
            "margin": round(float(b["margin_rs"].median())), "years": {int(y): [int(a["size"]), round(float(a["sum"]))] for y, a in year.iterrows()}}


BUY, SELL = [sa.INSTRUMENTS.index("buy")], [sa.INSTRUMENTS.index("sell")]
NAKED = [sa.NEUTRALS.index(k) for k in ("short_strangle", "short_straddle")]
BOOKS = [("Intraday", [("intraday", None)]), ("BTST", [("btst", None)]), ("BTST v2", [("btst_am", None)]), ("Multi-day", [("multiday", None), ("neutral", None)]),
         ("Naked selling", [("multiday", SELL), ("neutral", NAKED)]), ("Naked buying", [("multiday", BUY)]),
         ("Profile 6", [("intraday", None), ("btst", None), ("btst_am", None), ("multiday", None), ("neutral", None)])]
MOST_OPEN = {"Profile 6": 3}


def of(work, d, parts, seed=0, preds=None):
    x = pd.concat([picks(work, d, m, insts, seed, preds) for m, insts in parts])
    return x.sort_values(["i", "slot", "pred"], ascending=[True, True, False]).reset_index(drop=True)


def for_reviewer(b, d) -> list[dict]:
    rs, gross = b["r"] * b["risk_rs"], b["gross_r"] * b["risk_rs"]
    out = d.days[np.minimum(b["i"].to_numpy() + np.ceil(b["slot"].to_numpy() + b["held"].to_numpy() - 1e-6).clip(1).astype(int) - 1, len(d.days) - 1)]
    return [{"day": str(a.date()), "exit_day": str(e.date()), "net": float(n), "costs": float(c) * 0.45, "slippage": float(c) * 0.55, "margin": float(g)}
            for a, e, n, c, g in zip(b["day"], out, rs, gross - rs, b["margin_rs"])]


def one_book(work: Path, name: str, parts) -> dict:
    d = take(work / "data.pkl")
    rng, most = np.random.default_rng(1), MOST_OPEN.get(name, 0)
    x = of(work, d, parts)
    b = book(x, most_open=most)
    by_luck = [facts(book(of(work, d, parts, preds=lambda n: rng.random(n).astype(np.float32)), most_open=most))["total"] for _ in range(3)]
    seeds = [facts(book(of(work, d, parts, s), most_open=most))["total"] for s in (1, 2) if all((work / f"pred_{m}_{s}.npy").exists() for m, _ in parts)]
    f = facts(b)
    near = {f"bar {q}": facts(book(x, q, most_open=most))["total"] for q in (0.05, 0.15)} | {f"{n} a day": facts(book(x, BAR, n, most))["total"] for n in (1, 5)}
    half = pd.Timestamp("2026-01-01") if name == "Intraday" else pd.Timestamp("2025-01-01")
    rv = reviewer.review({
        "name": f"Stock algo, {name}", "capital": None, "acceptable_fall": 25000, "acceptable_fall_note": "the biggest fall accepted on stock trades",
        "periods": {"choose": [str(b["day"].min().date()), str((half - pd.Timedelta(days=1)).date())], "test": [str(half.date()), str(b["day"].max().date())]},
        "trades": for_reviewer(b, d),
        "evidence": {"settings_tuned": 2, "tries": 12, "nearby": {"base": f["total"], "results": list(near.values())}, "shuffled": {"base": f["total"], "results": by_luck},
                     "seeds": {"base": f["total"], "results": [f["total"], *seeds]} if seeds else {}},
        "notes": ["Option prices are estimates (Black-76 with a volatility fitted on real quotes); one lot a trade.", "Today's F&O stocks only: those that left the list are missing."]})
    reviewer.write(rv, REPORTS / f"{name.lower().replace(' ', '_').replace('-', '_')}_review")
    by_model = {m: facts(g) for m, g in b.groupby("model")} if len(parts) > 1 else {}
    since = {y: facts(b[b["day"] >= f"{y}-01-01"]) for y in (2025, 2026)}
    return {**f, "since": since, "by_model": by_model, "options_13pct_cheaper": facts(cheaper(work, b)), "chosen_at_random": by_luck, "other_seeds": seeds, "nearby": near,
            "no_limit_a_day": facts(book(x, BAR, None, most)), "reviewer": rv["verdict"], "failed": [c["name"] for c in rv["checks"] if c["status"] == "fail"]}


def books(work: Path):
    from concurrent.futures import ProcessPoolExecutor
    REPORTS.mkdir(parents=True, exist_ok=True)
    made = {}
    with ProcessPoolExecutor(3) as pool:
        for name, f in [(name, pool.submit(one_book, work, name, parts)) for name, parts in BOOKS]:
            made[name] = f.result()
            print(name, json.dumps({k: made[name][k] for k in ("trades", "rs_a_trade", "deepest_fall", "worst_trade", "years", "reviewer", "failed", "other_seeds", "chosen_at_random")}), flush=True)
    (REPORTS / "books.json").write_text(json.dumps(made, indent=1), encoding="utf-8")


# ---- the trade manager ---------------------------------------------------------------------------------------------------------

def states(d, b, meta):
    """One row for each trade and close it is still open at: the manager's inputs, and what leaving there makes."""
    m = meta.iloc[b["e"].to_numpy()]
    i, j, side, slot, p = (m[k].to_numpy() for k in ("i", "j", "side", "slot", "p"))
    n, inst = len(b), b["inst"].to_numpy()
    nd, atr = d.b["nd"][i, j], d.b["atr"][i, j]
    left = sa.left_for("multiday", d.exp, i).astype(float)
    t = left + 1 - slot
    vx = np.where(slot == 1, d.vix[i], d.vix_prev[i])
    iv0, qty = sa.atm_iv(nd, vx), d.lot_value[j] / p
    risk, held = b["risk_rs"].to_numpy() / qty, b["held"].to_numpy()
    best, worst, out = np.zeros(n), np.zeros(n), []
    for k in range(sa.HOLD):
        q = np.minimum(i + k, len(d.days) - 1)
        at, s = k + 1 - slot, d.c[q, j]
        ok = (at > 0) & (i + k < len(d.days)) & np.isfinite(s) & (held > at + 1e-6)
        iv1, g, c = sa.atm_iv(nd, d.vix[q]), np.full(n, np.nan), np.full(n, np.nan)
        for a, name in enumerate(sa.INSTRUMENTS):
            z = np.flatnonzero(inst == a)
            if len(z):
                legs = sa.legs_of(name, side[z], p[z], atr[z], iv0[z], t[z])
                g[z] = sa.value(legs, s[z], t[z] - at[z], iv1[z]) - sa.value(legs, p[z], t[z], iv0[z])
                c[z] = sa.costs(legs, p[z], t[z], iv0[z], s[z], t[z] - at[z], iv1[z], qty[z], np.False_)
        r = g / risk
        best, worst = np.where(ok, np.fmax(best, r), best), np.where(ok, np.fmin(worst, r), worst)
        before = np.maximum(q - 1, 0)
        x = sa.manager_inputs(r, best, worst, at, left - k, side, s, p, atr, d.c[before, j], d.h[q, j], d.lo[q, j], d.b["h20"][q, j], d.b["l20"][q, j], nd,
                              np.log(d.nc[q] / d.nc[before]) / d.m["nd"][q], d.vix[q], vx, b["risk_pct"].to_numpy(), b["pred"].to_numpy(), inst)
        z = np.flatnonzero(ok)
        out.append(pd.DataFrame(x[z], columns=sa.MANAGER).assign(n=z, k=at[z], i=q[z], r_exit=(g - c)[z] / risk[z], r_plan=b["r"].to_numpy()[z]))
    return pd.concat(out, ignore_index=True)


def fit_manager(s, seed=0):
    import lightgbm as lgb
    return lgb.train(dict(M_TREES, seed=seed, num_threads=4), lgb.Dataset(s[list(sa.MANAGER)].to_numpy(np.float32), np.clip((s["r_plan"] - s["r_exit"]).to_numpy(), -3, 3)), 200)


def manager(work: Path):
    d = take(work / "data.pkl")
    meta = load(work, "multiday")[0]
    x = picks(work, d, "multiday")
    b = book(x)
    A, B = states(d, x[x["pred"] >= 0].reset_index(drop=True), meta), states(d, b, meta)
    B["p"] = np.nan
    for y in range(2021, 2027):
        i0, i1 = (d.days.searchsorted(pd.Timestamp(f"{k}-01-01")) for k in (y, y + 1))
        te = (B["i"] >= i0) & (B["i"] < i1)
        B.loc[te, "p"] = fit_manager(A[A["i"] < i0 - 8]).predict(B.loc[te, list(sa.MANAGER)].to_numpy(np.float32))
    since = (b["day"] >= "2021-01-01").to_numpy()
    made = {"todays_exits": facts(b[since])}
    for leave in (0.05, 0.1, LEAVE, 0.2, 0.3):
        first = B[B["p"] < -leave].sort_values("k").drop_duplicates("n")
        r = b["r"].to_numpy().copy()
        r[first["n"].to_numpy()] = first["r_exit"].to_numpy()
        made[f"leaves_under_-{leave}"] = {**facts(b.assign(r=r)[since]), "left_early": round(len(first) / int(since.sum()), 3)}
    REPORTS.mkdir(parents=True, exist_ok=True)
    (REPORTS / "manager.json").write_text(json.dumps(made, indent=1), encoding="utf-8")
    print(json.dumps({k: {q: v.get(q) for q in ("trades", "rs_a_trade", "deepest_fall", "worst_trade", "left_early")} for k, v in made.items()}, indent=0))
    return A


# ---- what the desk reads -------------------------------------------------------------------------------------------------------

def export(work: Path):
    d = take(work / "data.pkl")
    info = {"made": date.today().isoformat(), "trained_to": str(d.days[-1].date()), "stocks": len(d.syms), "bar": BAR, "per_day": PER_DAY}
    for m in MODELS:
        _, X, v = load(work, m)
        meta = load(work, m)[0]
        z = np.flatnonzero(thinned(v, m, np.random.default_rng(0)))
        i = meta["i"].to_numpy()[v["e"]][z]
        g = fit(X, v, z, np.exp(-(len(d.days) - i) / 1500), m, 0)
        lm.export_tree(g, list(sa.DESIGN_N if m == "neutral" else sa.DESIGN), f"algo_{m}", {**info, "head": f"algo_{m}", "rows": len(z)}, STOCKS)
        print("exported", m, len(z), flush=True)
    s = manager(work)
    lm.export_tree(fit_manager(s), list(sa.MANAGER), "algo_manager", {**info, "head": "algo_manager", "rows": len(s), "leave": LEAVE}, STOCKS)
    golden()


def golden(seed: int = 7) -> None:
    """Made-up candles with the inputs, trades and forecasts Python gets from them, which the Rust port must match."""
    from tools.export_stock_models import made_up
    days = pd.bdate_range(end="2026-12-18", periods=460, name="day")
    stock, nifty = made_up(seed, days, 1400.0, 0.017, 4e6), made_up(5, days, 24000, 0.008, 1e6)
    # the inputs known before the session after the last candle
    b, m = ({k: float(v) for k, v in sa.before(pd.concat([x, x.tail(1).set_index(pd.DatetimeIndex([days[-1] + pd.Timedelta(days=3)]))])).iloc[-1].items()} for x in (stock, nifty))
    one = lambda x: np.array([float(x)])
    B, M = {k: one(v) for k, v in b.items()}, {k: one(v) for k, v in m.items()}
    trees = {k: lm.load(f"algo_{k}", STOCKS) for k in (*MODELS, "manager")}
    cases = []
    for n, (up, side, slot, style) in enumerate([(1.6, 1, 0.16, "intraday"), (1.2, -1, 1.0, "btst"), (-1.9, -1, 0.48, "multiday"), (-1.3, 1, 1.0, "btst_am"), (2.2, 1, 0.32, "neutral"), (0.9, 1, 1.0, "multiday")]):
        o, p = b["pc"] + 0.4 * up * b["atr"], b["pc"] + up * b["atr"]
        hi, lo, npx = max(o, p) + 0.1 * b["atr"], min(o, p) - 0.2 * b["atr"], m["pc"] * (1 + 0.004 * up)
        vix, vix5, left, vol = 13.4 + n, 12.8, 9.0 + n, (5.5e6 if slot == 1 else np.nan)
        sig = sa.signals(B, one(o), one(p), one(3 if up > 0 else 80), one(80 if up > 0 else 4))
        f = sa.features(B, M, one(o), one(hi), one(lo), one(p), None, one(npx), one(vix), one(vix5), one(0.21), one(0.13), one(2), one(slot), one(left), one(vol), one(side), sig)
        t, iv, qty = left + 1 - slot, sa.atm_iv(B["nd"], one(vix)), one(350)
        rows = []
        neutral = style == "neutral"
        for a, inst in enumerate(sa.NEUTRALS[:-1] if neutral else sa.INSTRUMENTS):
            legs, prem, risk, best = sa.levels(inst, one(side), one(p), B["atr"], sa.STOP_ATR[style] * B["atr"], one(t), iv, qty)
            v = pd.DataFrame({"e": [0], "inst": [a], "target_r": [2.0], "rr": [2.0], "prem_pct": 100 * np.abs(prem) / p, "risk_pct": 100 * risk / p})
            X = np.column_stack([np.asarray(f[k], float) for k in sa.FEATURES]).astype(np.float32)
            rows.append({"inst": inst, "legs": [[int(q), float(k[0]), bool(np.ravel(c)[0])] for q, k, c in legs], "prem": float(prem[0]), "risk": float(risk[0]),
                         "best": None if np.isinf(best[0]) else float(best[0]), "pred": float(trees[style].predict(sa.matrix(X, v, neutral))[0])})
        cases.append({"style": style, "side": side, "slot": slot, "o": o, "hi": hi, "lo": lo, "p": p, "nifty": npx, "vix": vix, "vix5": vix5, "left": left, "volume": None if slot < 1 else vol,
                      "rank_up": 3 if up > 0 else 80, "rank_dn": 80 if up > 0 else 4, "signals": {k: float(v[0]) for k, v in sig.items()},
                      "features": {k: None if not np.isfinite(np.ravel(f[k])[0]) else float(np.ravel(f[k])[0]) for k in sa.FEATURES}, "trades": rows})
    args = dict(r=0.6, best=0.9, worst=-0.3, at=1.5, left=8.0, side=1, s=1450.0, p=1420.0, atr=30.0, pc=1431.0, h=1462.0, lo=1425.0, h20=1448.0, l20=1300.0, nd=0.016,
                nifty=0.7, vix=14.1, vix0=13.2, risk_pct=1.4, pred=0.21, inst=0)
    x = sa.manager_inputs(*[one(v) if k != "inst" else np.array([v]) for k, v in args.items()])
    bars = lambda f: [[str(t.date()), *[float(v) for v in r]] for t, r in zip(f.index, f[["open", "high", "low", "close", "volume"]].to_numpy())]
    GOLD.write_text(json.dumps({"stock": bars(stock), "nifty": bars(nifty), "before": b, "nifty_before": {k: v for k, v in m.items() if np.isfinite(v)}, "cases": cases,
                                "manager": {"args": args, "x": x[0].tolist(), "left": float(trees["manager"].predict(x)[0])}}), encoding="utf-8")
    print("golden", GOLD, len(cases))


if __name__ == "__main__":
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    a.add_argument("what", choices=("tables", "walk", "books", "manager", "export", "golden"))
    a.add_argument("--work", type=Path, default=ROOT / "data" / "lab" / "stock_algo")
    a.add_argument("--chart-dir", type=Path)
    a.add_argument("--model", choices=MODELS)
    a.add_argument("--seed", type=int, default=0)
    o = a.parse_args()
    if o.what == "tables":
        tables(o.work, o.chart_dir)
    elif o.what == "walk":
        walk(o.work, o.model, o.seed)
    elif o.what == "golden":
        golden()
    else:
        {"books": books, "manager": manager, "export": export}[o.what](o.work)
