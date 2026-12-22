"""The stock algo's models and book tests (python/optionselling/stock_algo.py says how a trade is priced).

    python tools/train_stock_algo.py tables --work data/lab/stock_algo --chart-dir ~/Downloads/optionselling_training_data/chart
    python tools/train_stock_algo.py walk    --work ... --model multiday [--seed 1]     # a model for each year from the years before
    python tools/train_stock_algo.py strict  --work ... --chart-dir ...                 # the same with only what is known at the order
    python tools/train_stock_algo.py books   --work ...                                 # the books on that, the reviewer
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
LAST_BIT = 0.04             # 15:15 to 15:30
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

def picks(work, d, m, insts=None, seed=0, preds=None, tag=""):
    """Each signal's best trade by the model that had not seen its year."""
    meta, _, v = load(work, m, tag)
    v["pred"] = np.load(work / f"pred_{m}_{seed}{tag}.npy") if preds is None else preds(len(v))
    v = v[np.isfinite(np.load(work / f"pred_{m}_{seed}{tag}.npy"))]
    if insts is not None:
        v = v[v["inst"].isin(insts)]
    at = meta.iloc[v["e"].to_numpy()]
    v = v.assign(**{k: at[k].to_numpy() for k in ("i", "j", "slot", "side")}, fill=at["p"].to_numpy(), model=m)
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


def cheaper(work, b, tag="_87"):
    out = []
    for m, g in b.groupby("model"):
        w = load(work, m, tag)[2][["e", "inst", "target_r", "r", "risk_rs"]]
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


def of(work, d, parts, seed=0, preds=None, tag=""):
    x = pd.concat([picks(work, d, m, insts, seed, preds, tag) for m, insts in parts])
    return x.sort_values(["i", "slot", "pred"], ascending=[True, True, False]).reset_index(drop=True)


def clock(share) -> str:
    """The time at which this share of a session is gone."""
    m = 555 + int(round(float(share) * 375))
    return f"{m // 60:02d}:{m % 60:02d}"


def for_reviewer(b, d) -> list[dict]:
    """The stricter test's trades as the reviewer wants them: when each was filled, its most possible loss, and for one that
    left at a stop after a night, its stop and that morning's open, both as its result in rupees a lot."""
    out = []
    for m, g in b.groupby("model"):
        i, j, side, slot, p, inst, held, why = (g[k].to_numpy() for k in ("i", "j", "side", "slot", "fill", "inst", "held", "why"))
        nd, atr, eod = d.b["nd"][i, j], d.b["atr"][i, j], slot == 1
        iv0 = sa.atm_iv(nd, np.where(eod, d.vix[i], d.vix_prev[i]))
        t = sa.left_for(m, d.exp, i) + 1.0 - slot
        qty, start = d.lot_value[j] / p, np.where(eod, LAST_BIT, 1 - slot)
        since = held - start                       # sessions from the entry day's close to the exit
        k = np.where(why == 0, np.ceil(since - 1e-4), np.floor(since + 1e-4) + 1).clip(0).astype(int)
        if m == "btst_am":
            k[:] = 1
        k = np.where((held < start - 1e-6) | (m == "intraday"), 0, k)
        q = np.minimum(i + k, len(d.days) - 1)
        gross, costs = g["gross_r"].to_numpy(float) * g["risk_rs"].to_numpy(float), (g["gross_r"] - g["r"]).to_numpy(float) * g["risk_rs"].to_numpy(float)
        names, most, stop, at_open = sa.NEUTRALS if m == "neutral" else sa.INSTRUMENTS, np.full(len(g), np.inf), np.zeros(len(g)), np.zeros(len(g))
        for a in np.unique(inst):
            z = np.flatnonzero(inst == a)
            legs = sa.legs_of(names[a], side[z], p[z], atr[z], iv0[z], t[z])
            prem = sa.value(legs, p[z], t[z], iv0[z])
            if names[a] in ("buy", "debit_spread"):
                most[z] = prem * qty[z]
            elif names[a] in ("credit_spread", "iron_condor", "iron_butterfly"):
                most[z] = (np.abs(legs[-1][1] - legs[0 if len(legs) == 2 else 1][1]) + prem) * qty[z]
            tt, iv1 = t[z] - (start[z] + np.maximum(k[z] - 1, 0)), sa.atm_iv(nd[z], d.vix[q[z]])
            at_open[z] = (sa.value(legs, np.nan_to_num(d.o[q[z], j[z]], nan=1.0), tt, iv1) - prem) * qty[z]
            if m in ("multiday", "neutral"):
                stop[z] = np.where(g["gross_r"].to_numpy()[z] > -0.5, 0.0, -g["risk_rs"].to_numpy(float)[z])        # to cost after 1.5R
            else:
                stop[z] = (sa.value(legs, p[z] - side[z] * sa.STOP_ATR[m] * atr[z], tt, iv1) - prem) * qty[z]
        for n in range(len(g)):
            come = clock(slot[n]) if not eod[n] else "15:15"
            before = clock(slot[n] - 1 / 375) if not eod[n] else "15:14"
            gone = "09:15" if m == "btst_am" else "15:15" if why[n] == 0 else "15:22" if k[n] == 0 and eod[n] else clock(min(1, slot[n] + held[n] if k[n] == 0 else max(0.0, since[n] - k[n] + 1)))
            day, last = str(d.days[i[n]].date()), str(d.days[q[n]].date())
            out.append({"day": day, "exit_day": last, "net": gross[n] - costs[n], "costs": costs[n] * 0.45, "slippage": costs[n] * 0.55, "margin": float(g["margin_rs"].iloc[n]),
                        "signal_ts": f"{day}T{before}", "entry_ts": f"{day}T{come}", "exit_ts": f"{last}T{min(gone, '15:27')}", "overnight": bool(k[n] > 0), "reason": ("time", "stop", "target")[int(why[n])],
                        "max_loss": most[n] if np.isfinite(most[n]) else None, "side": 1, "stop": stop[n], "open": at_open[n], "spot_out": gross[n], "gap_tolerance": 1.0})
    return sorted(out, key=lambda t: t["entry_ts"])


def one_book(work: Path, name: str, parts) -> dict:
    """The book on the stricter test (hourly prices since 2024), beside the first test on the same years and on all years."""
    d, most = take(work / "data.pkl"), MOST_OPEN.get(name, 0)
    since = "2025-01-01" if name == "Intraday" else str(d.days[take(work / "hr.pkl")[0]].date())
    recent = lambda x: x[x["day"] >= since].reset_index(drop=True)
    first = book(of(work, d, parts), most_open=most)
    same = facts(book(recent(of(work, d, parts)), most_open=most))
    x = of(work, d, parts, tag="_strict")
    b = book(x, most_open=most)
    rng = np.random.default_rng(1)
    by_luck = [facts(book(of(work, d, parts, preds=lambda n: rng.random(n).astype(np.float32), tag="_strict"), most_open=most))["total"] for _ in range(3)]
    seeds = [facts(book(of(work, d, parts, s, tag="_strict"), most_open=most))["total"] for s in (1, 2)]
    late = facts(book(of(work, d, parts, tag="_late"), most_open=most))
    f = facts(b)
    near = {f"bar {q}": facts(book(x, q, most_open=most))["total"] for q in (0.05, 0.15)} | {f"{n} a day": facts(book(x, BAR, n, most))["total"] for n in (1, 5)}
    half = pd.Timestamp("2026-01-01") if name == "Intraday" else pd.Timestamp("2025-01-01")
    rv = reviewer.review({
        "name": f"Stock algo, {name}", "capital": None, "acceptable_fall": 25000, "acceptable_fall_note": "the biggest fall accepted on stock trades",
        "periods": {"choose": [str(b["day"].min().date()), str((half - pd.Timedelta(days=1)).date())], "test": [str(half.date()), str(b["day"].max().date())]},
        "trades": for_reviewer(b, d),
        "evidence": {"settings_tuned": 2, "tries": 12, "nearby": {"base": f["total"], "results": list(near.values())}, "shuffled": {"base": f["total"], "results": by_luck},
                     "seeds": {"base": f["total"], "results": [f["total"], *seeds]}, "shifted": {"base": f["total"], "shifted": late["total"]}},
        "notes": ["Every input stops at 15:15, or at the hour, and the order is filled at the next price. Hourly prices exist since January 2024 only.",
                  "Option prices are estimates (Black-76 with a volatility fitted on real quotes); one lot a trade.", "Today's F&O stocks only: those that left the list are missing."]})
    reviewer.write(rv, REPORTS / f"{name.lower().replace(' ', '_').replace('-', '_')}_review")
    by_model = {m: facts(g) for m, g in b.groupby("model")} if len(parts) > 1 else {}
    names = lambda s: [c["name"] for c in rv["checks"] if c["status"] == s]
    return {**f, "by_model": by_model, "first_test_same_years": same, "first_test_all_years": facts(first), "filled_one_bar_late": late,
            "options_13pct_cheaper": facts(cheaper(work, b, "_strict_87")), "chosen_at_random": by_luck, "other_seeds": seeds, "nearby": near,
            "reviewer": rv["verdict"], "checks": len(rv["checks"]), "failed": names("fail"), "warned": names("warn"), "not_checked": names("missing")}


def books(work: Path):
    from concurrent.futures import ProcessPoolExecutor
    REPORTS.mkdir(parents=True, exist_ok=True)
    made = {}
    with ProcessPoolExecutor(3) as pool:
        for name, f in [(name, pool.submit(one_book, work, name, parts)) for name, parts in BOOKS]:
            made[name] = f.result()
            print(name, json.dumps({k: made[name][k] for k in ("trades", "rs_a_trade", "deepest_fall", "worst_trade", "years", "reviewer", "failed", "warned", "not_checked", "other_seeds", "chosen_at_random")}), flush=True)
    (REPORTS / "books.json").write_text(json.dumps(made, indent=1), encoding="utf-8")


# ---- the stricter test: only what is known when the order goes in ----------------------------------------------------------------
#
# The tables above look at a stock on its close and trade at that close (in the session: on an hour's close, at that close).
# Here the inputs end at 15:15 (or at the hour) and the order is filled at the next price: the open of the bar after. Volume is
# the hours' so far, scaled by what the 20 sessions before say of the rest; VIX is the last close. A trade held to its last
# session goes at 15:15. "late" fills one bar later still: the session's close, or the next hour's open. From January 2024.

def quarter_past_three(d, bars, chart: Path):
    i0, H, N = bars
    full = lambda x: np.vstack([np.full((i0, x.shape[1]), np.nan), x])
    known = np.isfinite(H[:, :, :, :6]).all(axis=(0, 3))
    pick = lambda x, y: np.where(np.isfinite(full(x)), full(x), y)          # a day without hours keeps its daily candle
    last = tuple(pick(np.where(known, a, np.nan), b) for a, b in ((H[1, :, :, :6].max(2), d.h), (H[2, :, :, :6].min(2), d.lo), (H[3, :, :, 5], d.c)))
    vol = np.full(d.v.shape, np.nan)
    files = {p.stem[3:].lower(): p for p in (chart / "bars" / "hourly").glob("fo_*.csv")} if chart else {}
    for j, s in enumerate(d.syms):
        if s.lower() in files:
            g = pd.read_csv(files[s.lower()])
            t = pd.to_datetime(g["ts"], utc=True).dt.tz_convert("Asia/Kolkata").dt.tz_localize(None)
            ok = (t.dt.minute == 15) & (t.dt.hour >= 10) & (t.dt.hour <= 14)          # the first hour's volume is not in the files
            so_far = g["volume"][ok].groupby(t.dt.normalize()[ok]).sum().reindex(d.days).to_numpy(float)
            share = pd.Series(d.v[:, j] / np.where(so_far > 0, so_far, np.nan)).rolling(20, min_periods=10).median().shift(1)
            vol[:, j] = so_far * share.to_numpy()
    return last, vol


def strict_tables(work: Path, chart: Path, mult: float, late: bool) -> dict:
    d = take(work / "data.pkl")
    bars = i0, H, N = take(work / "hr.pkl")
    last, vol = quarter_past_three(d, bars, chart)
    out = {}
    i, j = grid(d, str(d.days[i0].date()))
    ok = np.isfinite(H[:, i - i0, j, :]).all(axis=(0, 2)) & np.isfinite(N[3, i - i0, 5])
    i, j = i[ok], j[ok]
    x = lambda q, k: H[q, i - i0, j, k]
    o, hi, lo, p = x(0, 0), H[1, i - i0, j, :6].max(1), H[2, i - i0, j, :6].min(1), x(3, 5)
    s = sa.signals({k: v[i, j] for k, v in d.b.items()}, o, p, d.r_up[i, j], d.r_dn[i, j])
    on = (s["breakout"] != 0) | (s["move"] != 0) | (s["gap"] != 0)
    a, z = (lambda q: q[on]), np.zeros(int(on.sum()))
    fill = d.c[i, j] if late else x(0, 6)
    rest = None if late else (a(x(0, 6)), a(np.fmax(x(1, 6), d.c[i, j])), a(np.fmin(x(2, 6), d.c[i, j])), a(d.c[i, j]), z, z + LAST_BIT)
    for style in ("btst", "btst_am", "multiday", "neutral"):
        out[f"eod_{style}"] = sa.table(d, style, i[on], j[on], np.ones(len(z)), a(o), a(hi), a(lo), a(p), a(N[3, i - i0, 5]), {k: v[on] for k, v in s.items()}, rest, mult,
                                       eod=True, asof={"fill": a(fill), "vol": vol[i[on], j[on]], "last": last})
    for style in ("intraday", "multiday", "neutral"):
        parts = []
        for k, ii, jj, o1, h1, l1, p1, npx, sg in events(d, i0, H, N):
            q0 = k + late                    # the bar the order is filled in
            if style == "intraday" and q0 > 5:
                continue
            n, slot, fill = len(ii), np.full(len(ii), k * HOUR), H[0, ii, jj, q0]
            if style == "intraday":
                first = [(*[H[c, ii, jj, q] for c in range(4)], np.full(n, (q - q0) * HOUR), np.full(n, (q - q0 + 1) * HOUR)) for q in range(q0, 6)]
            else:
                c1 = d.c[ii + i0, jj]
                first = (fill, np.fmax(H[1, ii, jj, q0:].max(1), c1), np.fmin(H[2, ii, jj, q0:].min(1), c1), c1, np.zeros(n), 1 - slot)
            parts.append(sa.table(d, style, ii + i0, jj, slot, o1, h1, l1, p1, npx, sg, first, mult, asof={"fill": fill, "last": last}))
        out[f"hr_{style}"] = join(parts)
    return out


def strict_model(work: Path, m: str, seed: int):
    """The walk-forward models again (they are not kept by `walk`), on the stricter inputs of the years they had not seen."""
    import lightgbm as lgb
    d = take(work / "data.pkl")
    meta, X, v = load(work, m)
    i, keep = meta["i"].to_numpy()[v["e"]], thinned(v, m, np.random.default_rng(seed))
    new = {t: load(work, m, t) for t in ("_strict", "_late", "_strict_87")}
    got = {t: np.full(len(w[2]), np.nan, np.float32) for t, w in new.items()}
    cuts = ["2025-01-01", "2025-07-01", "2026-01-01", "2026-07-01", "2027-01-01"] if m == "intraday" else [f"{y}-01-01" for y in range(2024, 2028)]
    for a, b in zip(cuts[:-1], cuts[1:]):
        i0, i1 = d.days.searchsorted(pd.Timestamp(a)), d.days.searchsorted(pd.Timestamp(b))
        f = work / f"tree_{m}_{seed}_{a}.txt"
        if f.exists():
            g = lgb.Booster(model_file=str(f))
        else:
            tr = np.flatnonzero((i < i0 - 8) & keep)
            g = fit(X, v, tr, np.exp(-(i0 - i[tr]) / 1500), m, seed, 1)
            g.save_model(str(f))
        for t, (me, x, w) in new.items():
            at = me["i"].to_numpy()[w["e"]]
            for k in np.array_split(np.flatnonzero((at >= i0) & (at < i1)), 8):
                if len(k):
                    got[t][k] = g.predict(sa.matrix(x, w.iloc[k], m == "neutral"), num_threads=1)
    for t, y in got.items():
        np.save(work / f"pred_{m}_{seed}{t}.npy", y)
    return m, seed


def strict(work: Path, chart: Path):
    from concurrent.futures import ProcessPoolExecutor
    made = [("_strict", 1.0, False), ("_late", 1.0, True), ("_strict_87", CHEAP, False)]
    with ProcessPoolExecutor(3) as pool:
        for (tag, _, _), t in zip(made, pool.map(strict_tables, [work] * 3, [chart] * 3, [m[1] for m in made], [m[2] for m in made])):
            for f, x in t.items():
                put(x, work / f"{f}{tag}.pkl")
            print("tables", tag, flush=True)
    with ProcessPoolExecutor(4) as pool:
        for r in [pool.submit(strict_model, work, m, s) for s in (0, 1, 2) for m in MODELS]:
            print(*r.result(), flush=True)


# ---- the trade manager ---------------------------------------------------------------------------------------------------------

def states(d, b, meta, strict=None):
    """One row for each trade and close it is still open at: the manager's inputs, and what leaving there makes. `strict`:
    it looks at 15:15 (high, low, price, Nifty; VIX of the last close) and leaves at the next price."""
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
        hi, lo, nif, vix, out_at = d.h[q, j], d.lo[q, j], d.nc[q], d.vix[q], s
        if strict:
            (hi, lo, s), nif, vix, out_at = (a[q, j] for a in strict["last"]), strict["nifty"][q], d.vix_prev[q], strict["fill"][q, j]
        ok = (at > 0) & (i + k < len(d.days)) & np.isfinite(s) & np.isfinite(out_at) & (held > at + (LAST_BIT if strict else 0) + 1e-6)
        iv1, g, c = sa.atm_iv(nd, d.vix[q]), np.full(n, np.nan), np.full(n, np.nan)
        left_g = np.full(n, np.nan)
        for a, name in enumerate(sa.INSTRUMENTS):
            z = np.flatnonzero(inst == a)
            if len(z):
                legs = sa.legs_of(name, side[z], p[z], atr[z], iv0[z], t[z])
                g[z] = sa.value(legs, s[z], t[z] - at[z], iv1[z]) - sa.value(legs, p[z], t[z], iv0[z])
                c[z] = sa.costs(legs, p[z], t[z], iv0[z], out_at[z], t[z] - at[z], iv1[z], qty[z], np.False_)
                left_g[z] = sa.value(legs, out_at[z], t[z] - at[z], iv1[z]) - sa.value(legs, p[z], t[z], iv0[z])
        r = g / risk
        best, worst = np.where(ok, np.fmax(best, r), best), np.where(ok, np.fmin(worst, r), worst)
        before = np.maximum(q - 1, 0)
        x = sa.manager_inputs(r, best, worst, at, left - k, side, s, p, atr, d.c[before, j], hi, lo, d.b["h20"][q, j], d.b["l20"][q, j], nd,
                              np.log(nif / d.nc[before]) / d.m["nd"][q], vix, vx, b["risk_pct"].to_numpy(), b["pred"].to_numpy(), inst)
        z = np.flatnonzero(ok)
        out.append(pd.DataFrame(x[z], columns=sa.MANAGER).assign(n=z, k=at[z], i=q[z], r_exit=(left_g - c)[z] / risk[z], r_plan=b["r"].to_numpy()[z]))
    return pd.concat(out, ignore_index=True)


def fit_manager(s, seed=0):
    import lightgbm as lgb
    return lgb.train(dict(M_TREES, seed=seed, num_threads=4), lgb.Dataset(s[list(sa.MANAGER)].to_numpy(np.float32), np.clip((s["r_plan"] - s["r_exit"]).to_numpy(), -3, 3)), 200)


def manager(work: Path):
    d = take(work / "data.pkl")
    meta = load(work, "multiday")[0]
    x = picks(work, d, "multiday")
    A = states(d, x[x["pred"] >= 0].reset_index(drop=True), meta)
    i0, H, N = take(work / "hr.pkl")
    last = quarter_past_three(d, (i0, H, N), None)[0]
    pad = lambda a: np.concatenate([np.full((i0, *a.shape[1:]), np.nan), a])
    seen = {"last": last, "fill": np.where(np.isfinite(pad(H[0, :, :, 6])), pad(H[0, :, :, 6]), d.c), "nifty": np.where(np.isfinite(pad(N[3, :, 5])), pad(N[3, :, 5]), d.nc)}
    b = book(picks(work, d, "multiday", tag="_strict"))
    B = states(d, b, load(work, "multiday", "_strict")[0], seen)
    B["p"] = np.nan
    for y in (2024, 2025, 2026):
        a0, a1 = (d.days.searchsorted(pd.Timestamp(f"{k}-01-01")) for k in (y, y + 1))
        te = (B["i"] >= a0) & (B["i"] < a1)
        B.loc[te, "p"] = fit_manager(A[A["i"] < a0 - 8]).predict(B.loc[te, list(sa.MANAGER)].to_numpy(np.float32))
    made = {"todays_exits": facts(b)}
    for leave in (0.05, 0.1, LEAVE, 0.2, 0.3):
        first = B[B["p"] < -leave].sort_values("k").drop_duplicates("n")
        r = b["r"].to_numpy().copy()
        r[first["n"].to_numpy()] = first["r_exit"].to_numpy()
        made[f"leaves_under_-{leave}"] = {**facts(b.assign(r=r)), "left_early": round(len(first) / len(b), 3)}
    REPORTS.mkdir(parents=True, exist_ok=True)
    (REPORTS / "manager.json").write_text(json.dumps(made, indent=1), encoding="utf-8")
    print(json.dumps({k: {q: v.get(q) for q in ("trades", "rs_a_trade", "deepest_fall", "worst_trade", "left_early")} for k, v in made.items()}, indent=0))
    return A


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
    a.add_argument("what", choices=("tables", "walk", "strict", "books", "manager", "export", "golden"))
    a.add_argument("--work", type=Path, default=ROOT / "data" / "lab" / "stock_algo")
    a.add_argument("--chart-dir", type=Path)
    a.add_argument("--model", choices=MODELS)
    a.add_argument("--seed", type=int, default=0)
    o = a.parse_args()
    if o.what == "tables":
        tables(o.work, o.chart_dir)
    elif o.what == "walk":
        walk(o.work, o.model, o.seed)
    elif o.what == "strict":
        strict(o.work, o.chart_dir)
    elif o.what == "golden":
        golden()
    else:
        {"books": books, "manager": manager, "export": export}[o.what](o.work)
