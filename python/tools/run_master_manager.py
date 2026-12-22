"""Train and test the master trade manager (point 15 of the 22 Dec 2026 plan). Everything is walk-forward by year.

    python tools/run_master_manager.py world  --chart DIR --tape T --out DIR     stage 1 on every market's daily bars
    python tools/run_master_manager.py rows   --tape T --out DIR                 checks of the replayed sold trades
    python tools/run_master_manager.py heads  --tape T --out DIR                 stage 2, with and without stage 1
    python tools/run_master_manager.py policy --tape T --trades FILE --out DIR   thresholds on earlier years, then the books
    python tools/run_master_manager.py choose --tape T --trades FILE --out DIR   one line an action, then all together
    python tools/run_master_manager.py export --tape T --out DIR                 the model on every year, for the desk

DIR for --chart is the chart data folder (bars/daily/*.csv, tools/fetch_chart_data.py). Every step reads what the one
before wrote to --out. `--rows N` caps the training rows of a model (the laptop can use all of them: --rows 0).
"""
from __future__ import annotations

import argparse
import json
import sys
import time
from datetime import date
from multiprocessing import Pool
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

import numpy as np  # noqa: E402

from optionselling import manage_lab as mg  # noqa: E402
from optionselling import master_manager as mm  # noqa: E402
from optionselling.trained import history_bars  # noqa: E402

YEARS = range(2020, 2027)               # scored years; 2019 only trains
_G: dict = {}


def auc(y, p) -> float:
    y, p = np.asarray(y, bool), np.asarray(p, float)
    n1, n0 = y.sum(), (~y).sum()
    if not n1 or not n0:
        return float("nan")
    _, inv, cnt = np.unique(p, return_inverse=True, return_counts=True)
    rank = (np.cumsum(cnt) - (cnt - 1) / 2.0)[inv]
    return float((rank[y].sum() - n1 * (n1 + 1) / 2) / (n1 * n0))


def pick(n: int, cap: int, seed: int) -> np.ndarray:
    return np.arange(n) if not cap or n <= cap else np.sort(np.random.default_rng(seed).choice(n, cap, replace=False))


# ---- stage 1 ---------------------------------------------------------------------------------------------

def _csv(f: Path):
    rows = [x.split(",") for x in f.read_text(encoding="utf-8").split("\n")[1:] if x]
    d = np.array([r[0][:10] for r in rows], dtype="datetime64[D]")
    v = np.array([[float(x) if x else np.nan for x in r[1:5]] for r in rows])
    ok = np.isfinite(v).all(1) & (v > 0).all(1) & (v[:, 1] >= v[:, 2])
    return d[ok], v[ok]


def _world_fit(a):
    y, j, cap = a
    X, Y, D = _G["X"], _G["Y"], _G["D"]
    tr = np.flatnonzero((D < np.datetime64(f"{y}-01-01") - np.timedelta64(8, "D")) & np.isfinite(Y[:, j]))
    tr = tr[pick(len(tr), cap, y * 10 + j)]
    return y, j, mm.trees(seed=j, n=_G["trees"]).fit(X[tr], Y[tr, j])


def nifty_world(tape):
    """The world model's inputs for each session of the tape, from Nifty's official daily bars."""
    b = history_bars()
    d = np.array([x["day"] for x in b], dtype="datetime64[D]")
    X = mm.world_inputs(*(np.array([x[k] for x in b], float) for k in ("open", "high", "low", "close")))
    Y = mm.world_labels(*(np.array([x[k] for x in b], float) for k in ("high", "low", "close")))
    i = np.searchsorted(d, np.array(tape.days, dtype="datetime64[D]"))
    ok = (i < len(d)) & (d[np.minimum(i, len(d) - 1)] == np.array(tape.days, dtype="datetime64[D]"))
    out_x, out_y = np.full((len(tape.days), X.shape[1]), np.nan), np.full((len(tape.days), 4), np.nan)
    out_x[ok], out_y[ok] = X[i[ok]], Y[i[ok]]
    return out_x, out_y


def world(a) -> None:
    t0 = time.time()
    xs, ys, ds, names = [], [], [], []
    for f in sorted((Path(a.chart) / "bars" / "daily").glob("*.csv")):
        if f.stem in ("vix", "vxn", "india_vix", "indiavix") or "vix" in f.stem:
            continue
        d, v = _csv(f)
        X, Y = mm.world_inputs(*v.T), mm.world_labels(v[:, 1], v[:, 2], v[:, 3])
        ok = np.isfinite(X).sum(1) >= X.shape[1] - 2
        ok &= (v[:, 1] > v[:, 2])
        xs.append(X[ok].astype(np.float32)), ys.append(Y[ok].astype(np.float32)), ds.append(d[ok]), names.append(f.stem)
    _G.update(X=np.concatenate(xs), Y=np.concatenate(ys), D=np.concatenate(ds), trees=a.trees)
    print(f"{len(names)} markets, {len(_G['X']):,} days, {time.time() - t0:.0f}s", flush=True)
    tape = mg.Tape.load(a.tape)
    nx, ny = nifty_world(tape)
    yr = np.array([d.year for d in tape.days])
    pred = np.full((len(tape.days), 4), np.nan)
    years = [2019, *YEARS, 2027]
    with Pool(a.workers) as pool:
        got = pool.map(_world_fit, [(y, j, a.rows) for y in years for j in range(4)], chunksize=1)
    rep, final = {}, []
    W = _G["D"].astype("datetime64[Y]").astype(int) + 1970
    for y, j, m in got:
        if y == 2027:
            final.append(m)
            continue
        at = yr == y
        pred[at, j] = m.predict(nx[at])
        te = np.flatnonzero((W == y) & np.isfinite(_G["Y"][:, j]))
        te = te[pick(len(te), 40_000, 1)]
        rep.setdefault(mm.WORLD_LABELS[j], {})[y] = round(auc(_G["Y"][te, j], m.predict(_G["X"][te])), 3)
    base = nx[:, mm.WORLD_FEATURES.index("range5")]
    for j, k in enumerate(mm.WORLD_LABELS):
        ok = np.isfinite(ny[:, j]) & np.isfinite(pred[:, j]) & np.isfinite(base)
        rep[k]["nifty 2019-26"] = round(auc(ny[ok, j], pred[ok, j]), 3)
        rep[k]["nifty, recent range alone"] = round(auc(ny[ok, j], base[ok]), 3)
        print(k, rep[k], flush=True)
    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    np.save(out / "world_pred.npy", pred)
    (out / "world.json").write_text(json.dumps({"markets": len(names), "days": int(len(_G["X"])), "auc": rep,
                                                "final": [m.to_dict() for m in final]}), encoding="utf-8")
    print(f"done {time.time() - t0:.0f}s")


# ---- stage 2 ---------------------------------------------------------------------------------------------

def _init(tape, out):
    _G.update(tape=mg.Tape.load(tape), pr=mg.Pricer(), gaps=mg.Gaps(history_bars()), world=np.load(Path(out) / "world_pred.npy"))


def _rows(spec):
    try:
        t = mg.Trade(spec, _G["tape"], _G["pr"], _G["gaps"])
    except ValueError:
        return None
    rec = mm.Recorder(_G["world"])
    res = t.run(rec)
    if not rec.rows:
        return None
    ks = [k for k, _ in rec.rows]
    return (np.array([x for _, x in rec.rows], np.float32), mm.labels(res, ks, t.risk),
            np.full(len(ks), np.datetime64(spec.day)), np.full(len(ks), np.datetime64(spec.expiry)),
            np.array([k % mg.BARS == mg.NIGHT and not t.last_night(k) for k in ks]))


def rows(a) -> None:
    t0 = time.time()
    tape = mg.Tape.load(a.tape)
    specs = mg.replay_specs(tape, mg.Pricer())
    with Pool(a.workers, _init, (a.tape, a.out)) as pool:
        got = pool.map(_rows, specs, chunksize=16)
    keep = [(n, g) for n, g in enumerate(got) if g is not None]
    np.savez_compressed(Path(a.out) / "rows.npz", trade=np.concatenate([np.full(len(g[0]), n) for n, g in keep]),
                        **{k: np.concatenate([g[i] for _, g in keep]) for i, k in enumerate(("X", "Y", "day", "expiry", "night"))})
    Y = np.concatenate([g[1] for _, g in keep])
    print(f"{len(keep)} of {len(specs)} trades, {len(Y):,} checks, share {Y.mean(0).round(4)}, {time.time() - t0:.0f}s")


def _head(a):
    y, j, cap, cols, tag = a
    z = _G["z"]
    tr = np.flatnonzero(z["expiry"] < np.datetime64(f"{y}-01-01"))
    tr = tr[pick(len(tr), cap, y * 10 + j)]
    X = z["X"][tr].astype(float)
    if cols is not None:
        X[:, cols] = np.nan
    return y, j, tag, mm.head_trees(j, len(X)).fit(X, z["Y"][tr, j])


def heads(a) -> None:
    t0 = time.time()
    z = dict(np.load(Path(a.out) / "rows.npz"))
    _G.update(z=z)
    yr = z["day"].astype("datetime64[Y]").astype(int) + 1970
    w = [mm.FEATURES.index(f"w_{k}") for k in mm.WORLD_LABELS]
    # the world model's chances made the trade heads worse on 2020-24, so the kept models never see them
    jobs = [(y, j, a.rows, w, "kept") for y in (*YEARS, 2027) for j in range(3)]
    jobs += [(y, j, a.rows, None, "with world") for y in YEARS for j in range(3)]
    with Pool(a.workers) as pool:
        got = pool.map(_head, jobs, chunksize=1)
    pred = {t: np.full((len(yr), 3), np.nan) for t in ("kept", "with world")}
    keep = {}
    for y, j, tag, m in got:
        if tag == "kept":
            keep[f"{y}_{j}"] = m.to_dict()
        if y == 2027:
            continue
        at = yr == y
        X = z["X"][at].astype(float)
        if tag == "kept":
            X[:, w] = np.nan
        pred[tag][at, j] = m.predict(X)
    rep = {}
    simple = {"tail": z["X"][:, mm.FEATURES.index("night_tail")], "stop": -z["X"][:, mm.FEATURES.index("to_stop")],
              "goal": -z["X"][:, mm.FEATURES.index("to_goal")]}
    for j, h in enumerate(mm.HEADS):
        rep[h] = {}
        for y in YEARS:
            at = yr == y
            rep[h][y] = {t: round(auc(z["Y"][at, j], pred[t][at, j]), 3) for t in pred} | {
                "one input": round(auc(z["Y"][at, j], simple[h][at]), 3), "share": round(float(z["Y"][at, j].mean()), 4)}
        ok = np.isfinite(pred["kept"][:, j])
        rep[h]["all years"] = {t: round(auc(z["Y"][ok, j], pred[t][ok, j]), 3) for t in pred} | {
            "one input": round(auc(z["Y"][ok, j], simple[h][ok]), 3)}
        q = np.quantile(pred["kept"][ok, j], np.linspace(0, 1, 11))
        b = np.clip(np.searchsorted(q, pred["kept"][ok, j], side="right") - 1, 0, 9)
        rep[h]["said against happened, by tenth"] = [[round(float(pred["kept"][ok, j][b == i].mean()), 3),
                                                      round(float(z["Y"][ok, j][b == i].mean()), 3)] for i in range(10) if (b == i).any()]
        print(h, json.dumps(rep[h]), flush=True)
    (Path(a.out) / "heads.json").write_text(json.dumps({"checks": int(len(yr)), "auc": rep, "models": keep}), encoding="utf-8")
    print(f"done {time.time() - t0:.0f}s")

# ---- the policy ------------------------------------------------------------------------------------------

BOOKS = ("Profile 5", "Profiles 2 and 4")


def _load_heads(out: Path) -> dict:
    from optionselling.premium_model import StagedTrees
    m = json.loads((out / "heads.json").read_text(encoding="utf-8"))["models"]
    return {int(y): [StagedTrees.from_dict(m[f"{y}_{j}"]) for j in range(3)] for y in {k.split("_")[0] for k in m}}


class Cached:
    """The policy on chances worked out beforehand for the trade as today's exits run it: what the desk's watch-only
    version sees, since nothing it says changes the trade."""

    def __init__(self, p: dict, rules: dict):
        self.p, self.rules, self.lag = p, rules, int(rules.get("lag", 0))

    def __call__(self, t, k, pnl):
        got = self.p.get(k - self.lag)
        if got is None:
            return None
        return mm.decide(got, self.rules, pnl / t.risk, t.floor / t.risk, t.goal / t.risk, t.risk,
                         k % mg.BARS == mg.NIGHT and not t.last_night(k))


def _policy(a):
    spec, settings, models = a
    try:
        t = mg.Trade(spec, _G["tape"], _G["pr"], _G["gaps"])
    except ValueError:
        return None
    rec = mm.Recorder(_G["world"])
    base = t.run(rec)
    p = {}
    if rec.rows:
        X = np.array([x for _, x in rec.rows])
        P = np.stack([m.predict(X) for m in _G["heads"][min(max(spec.day.year, 2020), 2026)]], axis=1)
        p = {k: P[i] for i, (k, _) in enumerate(rec.rows)}
    out = {"day": spec.day.isoformat(), "key": spec.key, "slot": spec.slot, "lots": spec.lots, "kind": t.kind, "risk": t.risk,
           "margin": spec.margin, "entry_tail": round(t.entry_tail(), 3), "recorded": spec.recorded.get("net"),
           "first": [round(float(v), 4) for v in p[min(p)]] if p else None}

    def keep(r):
        return [round(r["net"], 1), round(r["charges"], 1), round(r["slippage"], 1), r["reason"], r["exit_day"], r["bar"],
                len(r["actions"]), len(r["refused"]), round(r["mae"], 1)]
    out["today"] = keep(base)
    for name, rules in settings.items():
        out[name] = keep(t.run(Cached(p, rules))) if p else out["today"]
    return out


def settings_of() -> dict:
    return {f"{g} {json.dumps(r)[1:-1]}": r for g, rs in mm.GRID.items() for r in rs}


def _init2(tape, out):
    _init(tape, out)
    _G["heads"] = _load_heads(Path(out))


def _run_policy(a, st: dict, prefix: str, every: int) -> None:
    t0 = time.time()
    tape = mg.Tape.load(a.tape)
    days = {d for i, d in enumerate(tape.days) if i % every == 0}
    jobs = {"replays": [s for s in mg.replay_specs(tape, mg.Pricer(), start=date(2020, 1, 1)) if s.day in days]}
    if a.trades:
        jobs |= {n: mg.book_specs(a.trades, tape, n) for n in BOOKS}
    with Pool(a.workers, _init2, (a.tape, a.out)) as pool:
        for n, specs in jobs.items():
            got = [r for r in pool.map(_policy, [(s, st, None) for s in specs], chunksize=8) if r]
            f = Path(a.out) / f"{prefix}_{n.lower().replace(' ', '_')}.json"
            f.write_text(json.dumps(got), encoding="utf-8")
            print(f"{n}: {len(got)} trades, {time.time() - t0:.0f}s", flush=True)


def policy(a) -> None:
    """Every line on the replays (every `--every`-th session) and on the books, with walk-forward chances."""
    _run_policy(a, settings_of(), "policy", a.every)


def choose(a) -> None:
    """One line for each action from entries to 2024: the one with the clearest gain on the replays (t by week) among those
    that did not lower the result a trade on any book; an action with no such line stays off. Then all of them together,
    on every session, with the lines one step either side and the same decisions taken one bar late."""
    from run_manage_review import NAMES, block_t, table
    books = {n: table(json.loads((Path(a.out) / f"policy_{n}.json").read_text(encoding="utf-8"))) for n in NAMES}
    rules, near = {}, {}
    for group, lines in mm.GRID.items():
        best = (0.0, None)
        for i, r in enumerate(lines):
            name = f"{group} {json.dumps(r)[1:-1]}"
            d = {n: (t["net"][name] - t["net"]["today"])[t["year"] <= 2024] / t["risk"][t["year"] <= 2024] for n, t in books.items()}
            t = block_t(d["replays"], books["replays"]["day"][books["replays"]["year"] <= 2024])
            if all(x.sum() >= 0 for x in d.values()) and t > best[0]:
                best = (t, i)
        if best[1] is not None:
            rules |= lines[best[1]]
            near |= {k: [r[k] for j in (best[1] - 1, best[1] + 1) if 0 <= j < len(lines) for r in [lines[j]]] for k in lines[0]}
        print(group, "off" if best[1] is None else f"{lines[best[1]]} (t {best[0]:.2f})")
    (Path(a.out) / "chosen.json").write_text(json.dumps(rules), encoding="utf-8")
    st = {"master": rules, "late: master": rules | {"lag": 1}}
    st |= {f"near {k} {v}": rules | {k: v} for k, vs in near.items() for v in vs}
    st |= {f"only {k}": {k: v} for k, v in rules.items()}
    _run_policy(a, st, "chosen", 1)


def export(a) -> None:
    from optionselling.premium_model import StagedTrees
    out = Path(a.out)
    w = json.loads((out / "world.json").read_text(encoding="utf-8"))
    h = json.loads((out / "heads.json").read_text(encoding="utf-8"))
    rules = json.loads((out / "chosen.json").read_text(encoding="utf-8")) if (out / "chosen.json").exists() else {}
    tape = mg.Tape.load(a.tape)
    path = Path(a.to) if a.to else ROOT / "optionselling" / "trained" / "algo_models" / "master_manager.txt"
    W, H = [StagedTrees.from_dict(m) for m in w["final"]], [StagedTrees.from_dict(h["models"][f"2027_{j}"]) for j in range(3)]
    mm.save_text(path, W, H, rules, f"{tape.days[-1]}, {w['markets']} markets, {h['checks']} checks")
    print(path, f"{path.stat().st_size / 1024:.0f} KB")
    if a.golden:
        golden(Path(a.golden), tape, W, H)


# lines low enough that every action shows up in the checks; not the rules in use
TRY = {"tail_exit": 0.08, "tail_night": 0.04, "stop_tighten": 0.03, "goal_nearer": 0.6, "goal_run": 0.7}


def golden(path: Path, tape, W, H) -> None:
    """Checks for the Rust desk (rust/crates/master/src/tests.rs): the raw state, the inputs, the chances and the action."""
    pr, gaps, b = mg.Pricer(), mg.Gaps(history_bars()), history_bars()
    d = np.array([x["day"] for x in b], dtype="datetime64[D]")
    ohlc = np.array([[x[k] for k in ("open", "high", "low", "close")] for x in b], float)
    WX = mm.world_inputs(*ohlc.T)
    e = pr.est
    out = ["est " + " ".join(map(repr, [e.carry, mg.RATE, tape.clock.o])), "edges " + " ".join(map(repr, map(float, e.dte_edges))),
           "a " + " ".join(map(repr, e.atm_a)), "b " + " ".join(map(repr, e.atm_b)), "groups " + " ".join(map(repr, map(float, e.smile_groups))),
           "grid " + " ".join(map(repr, map(float, e.x_grid))), *("smile " + " ".join(map(repr, s)) for s in e.smile)]
    out.append("try " + " ".join(map(repr, TRY.values())))
    specs = [s for s in mg.replay_specs(tape, pr, start=date(2025, 1, 1)) if tape.at[s.day] % 37 == 5][:24]
    n = 0

    def num(x):
        return " ".join(repr(float(v)) for v in np.ravel(x))
    for s in specs:
        try:
            t = mg.Trade(s, tape, pr, gaps)
        except ValueError:
            continue

        def look(t, k, pnl):
            nonlocal n
            if (k % 23 == 11 or k % mg.BARS == mg.NIGHT) and k % mg.BARS != mg.LAST and n < 40:
                dd, i = t.first + k // mg.BARS, t.slice.start + k
                j = int(np.searchsorted(d, np.datetime64(tape.days[dd - 1])))
                world = np.array([m.predict(WX[j:j + 1])[0] for m in W])
                x = mm.inputs(t, k, pnl, world)
                p = np.array([m.predict(x[None])[0] for m in H])
                left = t.n_days - 1 - k // mg.BARS
                nxt = tape.days[dd + 1] if dd + 1 < len(tape.days) else tape.days[dd]
                night = k % mg.BARS == mg.NIGHT and left > 0
                act = mm.decide(p, TRY, pnl / t.risk, t.floor / t.risk, t.goal / t.risk, t.risk, night)
                brk = (nxt - tape.days[dd]).days > 1
                out.extend([
                    f"case {tape.days[dd]} {k}", "days " + num(ohlc[j - 69:j + 1]),
                    "bars " + num(np.stack([tape.h[i - 80:i + 1], tape.l[i - 80:i + 1], tape.c[i - 80:i + 1]], axis=1)),
                    "state " + num([k % mg.BARS, tape.o[i - k % mg.BARS], tape.dc[dd - 1], tape.datr[dd - 1], tape.vix[i],
                                    tape.vix_o[i - k % mg.BARS], t.v0, left, brk, t.tau[k, 3], pnl, t.best, t.worst, t.risk,
                                    t.floor, t.goal, k // mg.BARS + (s.slot >= mg.BARS), t.kind == "sold", night]),
                    "legs " + num([[g.q, g.call, g.strike, g.scale] for g in t.legs]),
                    "gaps " + " ".join(f"{v:.9g}" for v in gaps.draw(tape.days[dd], float(tape.vix[i]), brk)),
                    "world_x " + num(WX[j]), "world " + num(world), "x " + num(x), "p " + num(p),
                    f"act {act.kind if act else 'hold'} {float(act.level) if act and np.isfinite(act.level) else 0.0!r}"])
                n += 1
            return None
        t.run(look)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("\n".join(out) + "\n", encoding="utf-8")
    print(path, n, "cases", f"{path.stat().st_size / 1024:.0f} KB")


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("job", choices=("world", "rows", "heads", "policy", "choose", "export"))
    ap.add_argument("--tape", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--chart")
    ap.add_argument("--trades")
    ap.add_argument("--rows", type=int, default=60_000)
    ap.add_argument("--trees", type=int, default=120)
    ap.add_argument("--workers", type=int, default=4)
    ap.add_argument("--every", type=int, default=2, help="policy: replay every n-th session")
    ap.add_argument("--golden", help="export: also write checks for the Rust desk here")
    ap.add_argument("--to", help="export: where to write the desk's model")
    a = ap.parse_args()
    globals()[a.job](a)


if __name__ == "__main__":
    np.seterr(all="ignore")
    main()
