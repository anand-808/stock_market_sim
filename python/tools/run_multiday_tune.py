"""Can the multi-day model be trained to beat the one the desk runs?  Candidates are chosen on 2021-25 only (walk-forward by
year); 2026 is predicted once, for the chosen one.

  python tools/run_multiday_tune.py search            # every candidate, 2021-25 -> data/lab/multiday/tune.parquet
  python tools/run_multiday_tune.py table             # their scores
  python tools/run_multiday_tune.py final "NAME|NAME" [--fits]  # fresh seeds, 2021-26, against the live recipe -> multiday_tune.json
  python tools/run_multiday_tune.py live              # the books with the desk's rules, and the desk's model (multiday_v2)
  python tools/run_multiday_tune.py export [--seeds]  # the multiday_v2 books' trades for the strategy reviewer
                                                      #   (after live; --seeds refits the ten networks to book each one)

Scores use the live exits and the live sizing (2% of Rs 2.5 lakh, whole lots; a pick whose lot risks more is skipped). Every
candidate trades as often as the live model does at its bars 0 and 0.25: the bar is the prediction cleared by the same share of
entry points in 2021-25.
"""

from __future__ import annotations

import json
import math
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / "tools"))

import numpy as np  # noqa: E402
import pandas as pd  # noqa: E402

from optionselling import multiday_lab as ml  # noqa: E402
from run_multiday_retrain import PERIODS, SEEDS  # noqa: E402

LAB = ROOT / "data" / "lab"
OUT = LAB / "multiday"
FRESH = (101, 103, 107, 109, 113, 127, 131, 137, 139, 149)
LIMIT = 5000.0
RECENT = ("rec_key20", "rec_key60", "rec_fam20", "rec_all10", "rec_all40")

# name: target(s), one-hot strategy, recent results as inputs, sample weights, network, clip
BASE = {"y": ("r_pess",), "onehot": False, "recent": False, "weight": "", "hidden": (128, 64), "drop": 0.2, "clip": (-3.0, 6.0),
        "demean": False}
CANDS = {
    "live recipe": {},
    "live exits": {"y": ("r_live",)},
    "onehot": {"onehot": True},
    "onehot, live exits": {"onehot": True, "y": ("r_live",)},
    "recent": {"recent": True},
    "onehot + recent": {"onehot": True, "recent": True},
    "onehot + recent, live exits": {"onehot": True, "recent": True, "y": ("r_live",)},
    "affordable": {"weight": "afford"},
    "onehot, affordable": {"onehot": True, "weight": "afford"},
    "onehot, affordable, live exits": {"onehot": True, "weight": "afford", "y": ("r_live",)},
    "several exits": {"y": ("r_live", "r_pess", "r_close", "r_exp")},
    "onehot, several exits": {"onehot": True, "y": ("r_live", "r_pess", "r_close", "r_exp")},
    "onehot, several exits, affordable": {"onehot": True, "weight": "afford", "y": ("r_live", "r_pess", "r_close", "r_exp")},
    "onehot, newer years count more": {"onehot": True, "weight": "recent"},
    "onehot, small network": {"onehot": True, "hidden": (48, 24), "drop": 0.3},
    "onehot, big network": {"onehot": True, "hidden": (256, 128, 64), "drop": 0.35},
    "onehot, big losses count": {"onehot": True, "clip": (-8.0, 6.0)},
    "onehot, ranks in the minute": {"onehot": True, "demean": True},
    "LightGBM": {"lgbm": True},
    "LightGBM, live exits": {"lgbm": True, "y": ("r_live",)},
    "LightGBM, recent, affordable": {"lgbm": True, "recent": True, "weight": "afford"},
}


def load() -> pd.DataFrame:
    df = pd.read_parquet(OUT / "live_exits.parquet")
    df = df[np.isfinite(df["r_live"])].reset_index(drop=True)
    days = np.array(sorted(df["day"].unique()))
    # what each strategy earned lately: only trades already closed before the day count
    k = np.searchsorted(days, df["exit_day_live"].to_numpy(), "right")        # usable from the session after the exit
    at = np.searchsorted(days, df["day"].to_numpy())
    y = np.clip(df["r_live"].to_numpy(), -3, 6)

    def recent(group: np.ndarray, n: int) -> np.ndarray:
        s, c = (np.zeros((group.max() + 1, len(days) + 2)) for _ in range(2))
        np.add.at(s, (group, k), y)
        np.add.at(c, (group, k), 1.0)
        s, c = s.cumsum(1), c.cumsum(1)
        lo = np.maximum(at - n, 0)
        cnt = c[group, at] - c[group, lo]
        return np.where(cnt >= 5, (s[group, at] - s[group, lo]) / np.maximum(cnt, 1), 0.0)
    key, fam, one = df["key_code"].to_numpy(int), pd.factorize(df["family"])[0], np.zeros(len(df), int)
    for name, g, n in (("rec_key20", key, 20), ("rec_key60", key, 60), ("rec_fam20", fam, 20), ("rec_all10", one, 10), ("rec_all40", one, 40)):
        df[name] = recent(g, n)
    return df


def net_fit(X, K, Y, w, tr, va, al, cf, seed):
    """Like trade_lab._mlp (early stop on the last 250 days, refit on all), with a strategy code, several targets and weights."""
    import torch
    from torch import nn
    torch.manual_seed(seed)
    dev = "cuda" if torch.cuda.is_available() else "cpu"
    nk = int(K.max()) + 1 if cf["onehot"] else 0
    T = {n: torch.from_numpy(a.astype(np.float32)).to(dev) for n, a in (("X", X), ("Y", Y), ("w", w))}
    code = torch.from_numpy(K.astype(np.int64)).to(dev)
    loss_of = nn.HuberLoss(delta=1.5, reduction="none")

    def fit(rows, epochs, val=None):
        rows = torch.from_numpy(np.flatnonzero(rows)).to(dev)
        x = T["X"][rows]
        mu, sd = torch.nanmean(x, 0), torch.sqrt(torch.nanmean((x - torch.nanmean(x, 0)) ** 2, 0)) + 1e-9

        def inp(i):
            z = torch.nan_to_num((T["X"][i] - mu) / sd).clamp(-8, 8)
            return torch.cat([z, nn.functional.one_hot(code[i], nk).float()], 1) if nk else z
        layers, n = [], X.shape[1] + nk
        for h in cf["hidden"]:
            layers += [nn.Linear(n, h), nn.ReLU(), nn.Dropout(cf["drop"])]
            n = h
        net = nn.Sequential(*layers, nn.Linear(n, Y.shape[1])).to(dev)
        opt = torch.optim.AdamW(net.parameters(), lr=1e-3, weight_decay=1e-4)
        best, best_ep = math.inf, 0
        for ep in range(epochs):
            net.train()
            perm = rows[torch.randperm(len(rows), device=dev)]
            for k in range(0, len(perm), 4096):
                i = perm[k:k + 4096]
                opt.zero_grad()
                (loss_of(net(inp(i)), T["Y"][i]).mean(1) * T["w"][i]).mean().backward()
                opt.step()
            if val is not None:
                net.eval()
                with torch.no_grad():
                    i = torch.from_numpy(np.flatnonzero(val)).to(dev)
                    v = float((loss_of(net(inp(i)), T["Y"][i]).mean(1) * T["w"][i]).mean())
                if v < best - 1e-5:
                    best, best_ep = v, ep + 1
                elif ep + 1 - best_ep >= 4:
                    break
        net.eval()
        net.scale = (mu.double().cpu().numpy(), sd.double().cpu().numpy())        # for the export
        return net, inp, best_ep
    eps = fit(tr, 40, va)[2]
    net, inp, _ = fit(al, max(eps, 2))

    def predict(mask):
        i = torch.from_numpy(np.flatnonzero(mask)).to(dev)
        with torch.no_grad():
            return np.concatenate([net(inp(j))[:, 0].cpu().numpy() for j in i.split(65536)])
    predict.net = net
    return predict, eps


def predict(df, name, years, seeds) -> dict[int, np.ndarray]:
    """{seed: walk-forward predictions} of one candidate; a year's fit sees only trades that ended before it."""
    cf = BASE | CANDS[name]
    cols = list(ml.FEATURES) + (list(RECENT) if cf["recent"] else [])
    if cf["onehot"]:
        cols.remove("key_code")
    X = df[cols].astype(float).to_numpy(np.float32)
    K = df["key_code"].to_numpy(int)
    Y = np.clip(df[list(cf["y"])].to_numpy(float), *cf["clip"])
    if cf["demean"]:
        Y = Y - df.groupby(["day", "slot"])[list(cf["y"])].transform(lambda s: s.clip(*cf["clip"]).mean()).to_numpy()
    Y = np.nan_to_num(Y)
    d, e = pd.to_datetime(df["day"]), pd.to_datetime(df["expiry"])
    out = {s: np.full(len(df), np.nan) for s in seeds}
    for year in years:
        start = pd.Timestamp(year, 1, 1)
        cut = start - pd.Timedelta(days=250)
        al = (e < start).to_numpy()
        tr, va, te = al & (d < cut).to_numpy() & (e < cut).to_numpy(), al & (d >= cut).to_numpy(), (d.dt.year == year).to_numpy()
        w = np.ones(len(df))
        if cf["weight"] == "afford":
            w = np.where(df["risk"] <= LIMIT, 1.0, 0.2)
        elif cf["weight"] == "recent":
            w = 0.5 ** ((start - d).dt.days.to_numpy() / 730.0).clip(0, 5)
        w = w / w[al].mean()
        for s in seeds:
            if cf.get("lgbm"):
                import lightgbm as lgb
                pr = {"objective": "huber", "alpha": 1.5, "learning_rate": 0.03, "num_leaves": 31, "min_data_in_leaf": 400,
                      "feature_fraction": 0.6, "bagging_fraction": 0.7, "bagging_freq": 1, "lambda_l2": 5.0, "verbose": -1, "seed": s}
                tv = lgb.Dataset(X[tr], Y[tr, 0], weight=w[tr])
                m = lgb.train(pr, tv, 600, valid_sets=[lgb.Dataset(X[va], Y[va, 0], weight=w[va], reference=tv)],
                              callbacks=[lgb.early_stopping(50, verbose=False)])
                m = lgb.train(pr, lgb.Dataset(X[al], Y[al, 0], weight=w[al]), max(m.best_iteration, 20))
                out[s][te] = m.predict(X[te])
            else:
                out[s][te] = net_fit(X, K, Y, w, tr, va, al, cf, s)[0](te)
    return out


def picks(df, p, afford) -> pd.DataFrame:
    """The best strategy at every entry point, with the rupees a 2% position made (no trade when one lot is too big)."""
    d = df.assign(p=p)
    d = d[np.isfinite(d["p"]) & ((d["risk"] <= LIMIT) if afford else True)]
    b = d.loc[d.groupby(["day", "slot"])["p"].idxmax()].copy()
    lots = np.minimum(LIMIT // b["risk"], 250_000 // b["capital"].clip(lower=1))
    b["rs"] = lots * (b["gross_live"] - b["costs"])
    b["ok"] = lots >= 1
    return b


def score(df, p, afford, shares) -> dict:
    """Rupees per entry point taken, every signal counted, at the live model's two trading frequencies, and the one-position book."""
    b = picks(df, p, afford)
    sel = b["day"] < "2026"
    out = {}
    for tag, q in shares.items():
        bar = float(b.loc[sel, "p"].quantile(1 - q))
        t = b[sel & (b["p"] > bar) & b["ok"]]
        d = df.assign(p=p)
        if afford:
            d = d[d["risk"] <= LIMIT]
        bk = ml.run_book(d[d["day"] < "2026"], "p", bar, variant="_live")
        eq = np.cumsum([x["net"] for x in bk])
        out[tag] = {"bar": bar, "signals": len(t), "per_signal": float(t["rs"].mean()), "all_signals": float(t["rs"].sum()),
                    "book_n": len(bk), "book": float(eq[-1]) if len(bk) else 0.0,
                    "dd": float((eq - np.maximum.accumulate(np.r_[0.0, eq])[1:]).min()) if len(bk) else 0.0,
                    "worst": float(min((x["net"] for x in bk), default=0.0))}
    x = df["day"].lt("2026") & np.isfinite(p)
    out["rank"] = float(pd.Series(p[x]).corr(df.loc[x, "r_live"].reset_index(drop=True), method="spearman"))
    g = pd.DataFrame({"p": p, "r": df["r_live"], "d": df["day"], "s": df["slot"]})[x].groupby(["d", "s"]).rank()
    out["rank_in_minute"] = float(np.corrcoef(g["p"] - g["p"].mean(), g["r"] - g["r"].mean())[0, 1])
    return out


def shares_of(df, p) -> dict:
    b = picks(df, p, False)
    b = b[b["day"] < "2026"]
    return {"0R": float((b["p"] > 0).mean()), "0.25R": float((b["p"] > 0.25).mean())}


def search() -> None:
    t0, df = time.time(), load()
    df = df[df["day"] < "2026"].reset_index(drop=True)           # 2026 stays out of the search
    keep = df[["day", "slot", "key"]].copy()
    for name in CANDS:
        p = predict(df, name, range(2021, 2026), SEEDS)
        for s, v in p.items():
            keep[f"{name}|{s}"] = v.astype(np.float32)
        print(f"{name}: {time.time() - t0:.0f}s", flush=True)
        keep.to_parquet(OUT / "tune.parquet")


def table() -> None:
    df = load()
    df = df[df["day"] < "2026"].reset_index(drop=True)
    t = pd.read_parquet(OUT / "tune.parquet")
    names = [n for n in CANDS if f"{n}|{SEEDS[0]}" in t]
    mean = {n: t[[f"{n}|{s}" for s in SEEDS]].mean(axis=1).to_numpy() for n in names}
    z = {n: v / np.nanstd(v) for n, v in mean.items()}
    for a, b in (("live recipe", "live exits"), ("live recipe", "LightGBM"), ("onehot", "onehot, live exits"), ("onehot", "LightGBM"),
                 ("onehot, affordable", "LightGBM"), ("onehot, several exits", "LightGBM, live exits")):
        if a in z and b in z:
            mean[f"blend: {a} + {b}"] = (z[a] + z[b]) / 2
    sh = shares_of(df, mean["live recipe"])
    print("share of entry points taken", sh)
    print(f"{'':52s}{'rank':>6s}{'in min':>7s} | bar like 0R: signals, Rs each, book, fall, worst | bar like 0.25R")
    for n, p in mean.items():
        for af in (False, True):
            o = score(df, p, af, sh)
            print(f"{n + (' [only what fits]' if af else ''):52s}{o['rank']:6.3f}{o['rank_in_minute']:7.3f} | " + " | ".join(
                f"{v['signals']:4d} {v['per_signal']:6.0f} {v['book']:9,.0f} {v['dd']:8,.0f} {v['worst']:8,.0f}" for v in (o["0R"], o["0.25R"])),
                flush=True)


def final(names: list[str], afford: bool) -> None:
    """The live recipe against the chosen one on fresh seeds. Bars come from 2021-25; 2026 is only read here."""
    df = load()
    res, mean, each = {}, {}, {}
    for n in ["live recipe", *names]:
        got = predict(df, n, range(2021, 2027), FRESH)
        each[n], mean[n] = got, np.mean(list(got.values()), axis=0)
    if len(names) > 1:
        sel = df["day"].lt("2026").to_numpy() & np.isfinite(mean[names[0]])
        blend = "blend: " + " + ".join(names)
        sd = {n: mean[n][sel].std() for n in names}
        mean[blend] = sum(mean[n] / sd[n] for n in names) / len(names)
        each[blend] = {s: sum(each[n][s] / sd[n] for n in names) / len(names) for s in FRESH}
        chosen = blend
    else:
        chosen = names[0]
    sh = shares_of(df, mean["live recipe"])
    rows = {}
    for label, n, af in (("live model", "live recipe", False), ("live model, only what fits", "live recipe", True),
                         ("new model", chosen, afford)):
        for tag, q in sh.items():
            b = picks(df, mean[n], af)
            bar = float(b.loc[b["day"] < "2026", "p"].quantile(1 - q))
            t = b[(b["p"] > bar) & b["ok"]]
            rows[label, tag] = t
            o = res.setdefault(f"{label}, like {tag}", {"bar": bar})
            for per, (lo, hi) in PERIODS.items():
                d = df if not af else df[df["risk"] <= LIMIT]

                def book(p, bar_):
                    return ml.run_book(d.assign(p=p[d.index])[d["day"].between(lo, hi)], "p", bar_, variant="_live")
                bk = book(mean[n], bar)
                eq = np.cumsum([x["net"] for x in bk]) if bk else np.zeros(1)
                solo = [sum(x["net"] for x in book(v, float(picks(df, v, af).query("day < '2026'")["p"].quantile(1 - q)))) for v in each[n].values()]
                x = t[t["day"].between(lo, hi)]
                o[per] = {"signals": len(x), "per_signal": float(x["rs"].mean()), "n": len(bk), "net": float(eq[-1]),
                          "won": float(np.mean([y["net"] > 0 for y in bk]) * 100) if bk else 0.0,
                          "dd": float((eq - np.maximum.accumulate(np.r_[0.0, eq])[1:]).min()),
                          "worst": float(min((y["net"] for y in bk), default=0.0)),
                          "each_network": [round(v) for v in solo]}
            print(f"{label + ', like ' + tag:38s}" + " | ".join(
                f"{k}: {v['signals']:4d} at {v['per_signal']:6.0f}; book n {v['n']:3d} {v['net']:9,.0f} won {v['won']:3.0f}% fall {v['dd']:8,.0f} "
                f"worst {v['worst']:8,.0f}; alone median {np.median(v['each_network']):9,.0f}" for k, v in o.items() if k != "bar"), flush=True)
    rng = np.random.default_rng(1)
    for base in ("live model", "live model, only what fits"):
        for tag in sh:
            for per, (lo, hi) in (PERIODS | {"2026": ("2026-01-01", "2026-12-11")}).items():
                a, b = (rows[k] for k in ((base, tag), ("new model", tag)))
                days = sorted(x for x in df["day"].unique() if lo <= x <= hi)
                w = pd.Series(days).str[:7].astype("category").cat.codes.to_numpy()          # whole months resampled
                g = [x.groupby("day")["rs"].agg(["sum", "count"]).reindex(days).fillna(0.0).to_numpy() for x in (a, b)]
                m = [np.array([y[w == k].sum(0) for k in range(w.max() + 1)]) for y in g]
                bs = []
                for _ in range(4000):
                    i = rng.integers(0, len(m[0]), len(m[0]))
                    u, v = m[0][i].sum(0), m[1][i].sum(0)
                    bs.append(v[0] / max(v[1], 1) - u[0] / max(u[1], 1))
                lo_, hi_ = np.percentile(bs, [2.5, 97.5])
                res.setdefault("new minus old, Rs a signal", {})[f"{base}, {tag}, {per}"] = [float(np.mean(bs)), lo_, hi_, float(np.mean(np.array(bs) > 0))]
                print(f"new minus {base}, like {tag}, {per}: Rs {np.mean(bs):6.0f} a signal (95% {lo_:6.0f} to {hi_:6.0f}), better in {np.mean(np.array(bs) > 0):.0%}")
    (LAB / "multiday_tune.json").write_text(json.dumps(res, indent=1, default=float), encoding="utf-8")


LIVE = "several exits"
LIVE_BAR = 0.31                    # trades as often as the first model did above 0.25R


def live() -> None:
    """The books as the desk runs them, first model against the second, and the second one exported (multiday_v2)."""
    df = load()
    for tag, name in (("first", "live recipe"), ("second", LIVE)):
        got = predict(df, name, range(2021, 2027), FRESH)
        df[f"p_{tag}"] = np.mean(list(got.values()), axis=0)
    df[["day", "slot", "key", "risk", "r_live", "p_first", "p_second"]].to_parquet(OUT / "predicted_v2.parquet")
    one = df["legs_json"].map(lambda x: len(json.loads(x)) == 1 and json.loads(x)[0]["s"])
    hedged = np.isfinite(df["max_loss"])
    fits = df["risk"] <= LIMIT
    for book, rows, old_bar, new_bar in (("Profiles 2 and 4", fits | True, 0.25, LIVE_BAR), ("Profile 5 multi-day", fits | True, 0.0, 0.0),
                                         ("Profile 3 (hedged only)", hedged, 0.0, 0.0)):
        for tag, bar in (("first", old_bar), ("second", new_bar)):
            d = df[rows & (fits if tag == "second" else True)]
            out = []
            for per, (lo, hi) in PERIODS.items():
                t = ml.run_book(d[d["day"].between(lo, hi)], f"p_{tag}", bar, variant="_live")
                net = np.array([x["net"] for x in t]) if t else np.zeros(1)
                eq = np.cumsum(net)
                out.append(f"{per}: n {len(t):3d} net {eq[-1]:9,.0f} fall {(eq - np.maximum.accumulate(np.r_[0.0, eq])[1:]).min():8,.0f} worst {net.min():8,.0f}")
            print(f"{book:24s} {tag:6s} bar {bar}: " + " | ".join(out), flush=True)
    print("single sold / bought cases:", int((one == -1).sum()), int((one == 1).sum()))
    # the desk's model: the same recipe on every case that has ended
    from optionselling import live_models as lm
    end = pd.Timestamp(2026, 12, 12)
    cf = BASE | CANDS[LIVE]
    X = df[list(ml.FEATURES)].astype(float).to_numpy(np.float32)
    Y = np.nan_to_num(np.clip(df[list(cf["y"])].to_numpy(float), *cf["clip"]))
    d, e = pd.to_datetime(df["day"]), pd.to_datetime(df["expiry"])
    al, cut = (e < end).to_numpy(), end - pd.Timedelta(days=250)
    tr, va = al & (d < cut).to_numpy() & (e < cut).to_numpy(), al & (d >= cut).to_numpy()
    arrays, eps, refs = {}, [], []
    sample = np.zeros(len(df), bool)
    sample[np.random.default_rng(1).choice(len(df), 5000, replace=False)] = True
    for j, s in enumerate(FRESH):
        f, n = net_fit(X, df["key_code"].to_numpy(int), Y, np.ones(len(df)), tr, va, al, cf, s)
        eps.append(n)
        refs.append(f(sample))
        mean, std = f.net.scale
        assert std.min() > 1e-6, "a constant input"
        lin = [m for m in f.net if m.__class__.__name__ == "Linear"]
        arrays |= {f"{j}_mean": mean, f"{j}_std": std}
        for i, m in enumerate(lin):
            w, b = (x.detach().cpu().numpy().astype(np.float64) for x in (m.weight, m.bias))
            if i == len(lin) - 1:
                w, b = w[:1], b[:1]                   # the first output: the result under the live exits
            arrays |= {f"{j}_w{i}": w, f"{j}_b{i}": b}
    np.savez_compressed(lm.FOLDER / "multiday_v2.npz", **arrays)
    meta = {"model": "multi-day strategy network, second version: learns the result under four kinds of exit, 10 seeds averaged",
            "trained_until": "2026-12-12", "rows": int(al.sum()), "keys": ml.KEYS, "kind": "mlp", "features": list(ml.FEATURES),
            "seeds": len(FRESH)}
    (lm.FOLDER / "multiday_v2.json").write_text(json.dumps(meta, indent=1), encoding="utf-8")
    diff = np.abs(lm.load("multiday_v2").predict(X[sample]) - np.mean(refs, axis=0))
    print(f"exported multiday_v2: {al.sum():,} rows, epochs {eps}, numpy vs PyTorch max diff {diff.max():.2e}", flush=True)
    assert diff.max() < 1e-3


def export(seeds: bool = False) -> None:
    """The second model's books (as `live` books them, from predicted_v2.parquet) in the strategy reviewer's format,
    to data/lab/multiday/review_trades.json; then: python tools/review_result.py multiday-v2 --trades <that file>."""
    from optionselling.underlyings import get as underlying
    df = load()
    pred = pd.read_parquet(OUT / "predicted_v2.parquet")
    assert len(pred) == len(df) and (pred["key"].to_numpy() == df["key"].to_numpy()).all(), "run `live` first"
    df["p_second"] = pred["p_second"].to_numpy()
    fits, hedged = df["risk"] <= LIMIT, np.isfinite(df["max_loss"])
    lot = underlying().lot
    last = PERIODS["test"][1]

    def reviewed(t: dict) -> dict:
        legs = [{"q": int(g["s"]) * t["lots"] * lot, "k": g["k"], "x": g["x"], "in": g["in"], "out": g["out"]}
                for g in t["legs"]]
        return {"day": str(t["day"]), "exit_day": str(t["exit_day"]), "net": float(t["net"]), "costs": float(t["costs"]),
                "legs": legs, "qty": t["lots"] * lot, "reason": t["exit"], "entry_ts": str(t["entry_ts"]).replace(" ", "T"),
                "overnight": t["held"] > 0, "margin": float(t["margin"]), "max_loss": t["max_loss"], "lots": t["lots"],
                "key": t["key"]}

    books = {"Profiles 2 and 4": (fits, LIVE_BAR), "Profile 5": (fits, 0.0), "Profile 3 (hedged only)": (fits & hedged, 0.0)}
    out = {"exported": time.strftime("%Y-%m-%d %H:%M"), "model": "multiday_v2", "books": {}, "seeds": {}}
    for name, (rows, bar) in books.items():
        d = df[rows & df["day"].between("2021-01-01", last)]
        out["books"][name] = {"bar": bar, "trades": [reviewed(t) for t in ml.run_book(d, "p_second", bar, variant="_live")]}
    if seeds:
        got = predict(df, LIVE, range(2021, 2027), FRESH)
        for name, (rows, bar) in books.items():
            res = []
            for s, p in got.items():
                d = df.assign(p_seed=p)[rows & df["day"].between("2021-01-01", "2025-12-31")]
                res.append(float(sum(t["net"] for t in ml.run_book(d, "p_seed", bar, variant="_live"))))
            out["seeds"][name] = res
    path = OUT / "review_trades.json"
    path.write_text(json.dumps(out, default=float), encoding="utf-8")
    print(f"wrote {path}: " + ", ".join(f"{k} {len(v['trades'])} trades" for k, v in out["books"].items()))


if __name__ == "__main__":
    if sys.argv[1] == "final":
        final(sys.argv[2].split("|"), "--fits" in sys.argv)
    elif sys.argv[1] == "export":
        export("--seeds" in sys.argv)
    else:
        {"search": search, "table": table, "live": live}[sys.argv[1]]()
