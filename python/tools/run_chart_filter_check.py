"""Why the chart model failed the reviewer as a trade filter, and whether a fix passes (Dec 21 2026).

    python tools/run_chart_filter_check.py --data <chart folder> [--out reports/chart_filter_check]

Runs on the Nifty, Bank Nifty and India VIX daily bars alone (the repo's own history is enough:
`market_data.import_repo` fills a folder from it), so it runs without the laptop's 267-market folder and without
PyTorch:

  1. The pretrained chart model as the desk runs it (trained/algo_models/chart.npz, numpy): its two books
     rebuilt, to check this data reproduces the Dec 20 run closely enough to reason about.
  2. Why each book failed: the trend book's trade and the skipped days; the short_vol book's two failed checks
     (bootstrap and look-ahead) and how much of each is noise.
  3. The fix tried (fixed before any result was read, see FIX below): the short_vol filter scored by the plan's
     bar, LightGBM on the index alone, which can be retrained here as often as the reviewer's evidence needs
     (5 seeds, the same search on 20 shuffled labels, every seed again with inputs one bar older). The reviewer is
     run unchanged. Its test years (2025-26) were already printed on Dec 20 for this model, so a pass here is
     marked as needing fresh days before it can be trusted.

Nothing here touches the desk, the profiles or any trade.
"""
from __future__ import annotations

import argparse
import json
import sys
import time
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parent))

from optionselling import chart_live as cl  # noqa: E402
from optionselling import chart_model as cm  # noqa: E402
from optionselling import market_data as md  # noqa: E402
from optionselling import reviewer  # noqa: E402
import run_chart_model as rcm  # noqa: E402

ROOT = Path(__file__).resolve().parents[1]
INDEXES = rcm.INDEXES
NPZ = {"nifty": ROOT / "optionselling/trained/algo_models/chart.npz",
       "banknifty": ROOT / "optionselling/trained/banknifty/algo_models/chart.npz"}
LGB_TARGETS = {"up5", "dn5", "long_stop", "short_stop"}   # the only outputs the two books read
ACCEPTABLE = [15_000.0, "Anand's daily loss limit, Rs 15,000 (21 Dec 2026; Rs 10,000 once live orders start)"]
FIX = "lightgbm, index alone (the plan's bar), short_vol book"


def log(m: str) -> None:
    print(time.strftime("%H:%M:%S"), m, flush=True)


def load(data: Path, shift: int = 0) -> cm.Dataset:
    rows = {r["key"]: r for r in md.read_markets(data)}
    markets = {k: (rows[k], md.clean_daily(md.read_bars(data, k))) for k in INDEXES}
    vix = md.clean_daily(md.read_bars(data, "india_vix"))["close"]
    return cm.build(markets, {"india_vix": vix}, shift_inputs=shift)


def npz_seeds(path: Path) -> list[dict]:
    with np.load(path) as z:
        arrays = {k: z[k] for k in z.files}
    seeds = sorted({k.split("_", 1)[0] for k in arrays})
    return [{k.split("_", 1)[1]: v for k, v in arrays.items() if k.startswith(s + "_")} for s in seeds]


class Split:
    def __init__(self, ds: cm.Dataset):
        dev = cm.Splits().develop(ds)
        self.ds = ds
        self.fit = dev & (ds.day <= np.datetime64(rcm.FIT_END))
        self.val = dev & rcm.mask_days(ds, *rcm.VALID)
        self.ev = ds.take((ds.day >= np.datetime64(rcm.PERIODS["choose 2024"][0])) & np.isin(ds.market, INDEXES))
        self.clim = {k: cm.climatology(ds.y[dev & (ds.market == k)]) for k in INDEXES}
        self.credit = rcm.range_credit(ds, dev)

    def lgbm(self, seed: int, shuffle: np.random.Generator | None = None) -> np.ndarray:
        out = np.zeros((len(self.ev), cm.N_OUT))
        for k in INDEXES:
            tk, vk = self.ds.take(self.fit & (self.ds.market == k)), self.ds.take(self.val & (self.ds.market == k))
            if shuffle is not None:
                tk.y = tk.y[shuffle.permutation(len(tk.y))]
                vk.y = vk.y[shuffle.permutation(len(vk.y))]
            m = cm.fit_lgbm(tk, vk, seed=seed, targets=LGB_TARGETS)
            e = self.ev.market == k
            out[e] = cm.predict_lgbm(m, self.ev.take(e), self.clim[k])
        return out


def block_bootstrap(trades: list[dict], runs: int = 10_000, block: int = 5, seed: int = 7) -> dict:
    """The reviewer's bootstrap with 5-day blocks: the book holds 5 sessions, so neighbouring skips share days."""
    trades = sorted(trades, key=lambda t: t["day"])
    nets = np.array([t["net"] for t in trades])
    days = np.array(sorted(np.datetime64(t["day"]) for t in trades))
    years = max(float((days[-1] - days[0]).astype(int)) / 365.25, 1 / 12)
    per_year = max(int(round(len(nets) / years)), 1)
    rng = np.random.default_rng(seed)
    nb = int(np.ceil(per_year / block))
    starts = rng.integers(0, len(nets) - block + 1, size=(runs, nb))
    idx = (starts[:, :, None] + np.arange(block)[None, None, :]).reshape(runs, -1)[:, :per_year]
    s = nets[idx]
    eq = np.concatenate([np.zeros((runs, 1)), np.cumsum(s, axis=1)], axis=1)
    falls = (eq - np.maximum.accumulate(eq, axis=1)).min(axis=1)
    return {"fall_5": float(np.percentile(falls, 5)), "fall_median": float(np.percentile(falls, 50)),
            "lose_share": float((s.sum(axis=1) < 0).mean())}


def worst_day(ev: cm.Dataset, bk: dict, skip: np.ndarray) -> dict:
    """The kept book's worst single entry day on 2025-26 (both indexes together), against a daily loss limit."""
    m = rcm.mask_days(ev, *rcm.TEST) & bk["ok"]
    out = {}
    for name, keep in (("no filter", m), ("filter", m & ~skip)):
        days, inv = np.unique(ev.day[keep], return_inverse=True)
        tot = np.bincount(inv, weights=bk["net"][keep])
        i = int(np.argmin(tot))
        out[name] = {"day": str(days[i]), "net": float(tot[i]), "days_below_minus_15k": int((tot < -15_000).sum())}
    return out


def review_book(sp: Split, bk: dict, main: np.ndarray, seed_preds, shuffled_preds, shifted_base, shifted_preds,
                name: str, tries: int) -> tuple[dict, dict]:
    ev = sp.ev
    f = rcm.filter_result(ev, bk, main)
    share = f["share"]
    seed_f = [rcm.filter_result(ev, bk, p) for p in seed_preds]
    shuffled = [rcm.filter_result(ev, bk, p)["test_lift"] for p in shuffled_preds]
    sc = bk["score"](main)
    nearby = [rcm.lift(ev, bk, rcm.skipped(ev, sc, rcm.thresholds(ev, sc, bk, s)), rcm.TEST)
              for s in rcm.SKIP_SHARES if s != share and abs(s - share) < 0.11]
    chosen_m = rcm.mask_days(ev, *rcm.PERIODS["choose 2024"]) & bk["ok"]
    test_m = rcm.mask_days(ev, *rcm.TEST) & bk["ok"]
    trades = [{"day": str(ev.day[i]), "net": float(bk["excess"][i]), "market": str(ev.market[i])}
              for i in np.flatnonzero((chosen_m | test_m) & f["skip"])]
    # look-ahead, the run's own protocol: seed 0 as built against seed 0 with inputs one bar older, same share
    ev1, bk1 = shifted_base
    sh0 = rcm.filter_result(ev1, bk1, shifted_preds[0], share=seed_f[0]["share"])["test_lift"]
    paired = [{"as built": seed_f[i]["test_lift"],
               "one bar older": rcm.filter_result(ev1, bk1, p, share=seed_f[i]["share"])["test_lift"]}
              for i, p in enumerate(shifted_preds)]
    result = {
        "name": name, "capital": rcm.CAPITAL, "acceptable_fall": ACCEPTABLE[0],
        "acceptable_fall_note": ACCEPTABLE[1],
        "periods": {"choose": list(rcm.PERIODS["choose 2024"]), "test": list(rcm.TEST)},
        "trades": trades,
        "evidence": {
            "settings_tuned": 1, "tries": tries,
            "seeds": {"results": [x["test_lift"] for x in seed_f], "base": f["test_lift"],
                      "note": "each seed's own model; the chosen model averages all of them"},
            "shuffled": {"base": f["test_lift"], "results": shuffled},
            "shifted": {"base": seed_f[0]["test_lift"], "shifted": sh0},
            "nearby": {"base": f["test_lift"], "results": nearby},
        },
        "notes": ["Each 'trade' is a day the filter skipped; its result is what skipping it saved beyond a random "
                  "skip, so the total is the money the model added beyond simply trading less.",
                  "Repo data only (Nifty, Bank Nifty, India VIX); no index volume.",
                  "A proxy on the index itself (no option legs): the fill checks do not apply to skipped trades."],
    }
    rv = reviewer.review(result)
    extra = {"share": share, "lift": f["lift"], "test_lift": f["test_lift"],
             "baselines_test": rcm.book_baselines(ev, bk, f["skip"]),
             "seed_lifts": [x["test_lift"] for x in seed_f], "shuffled": shuffled, "nearby": nearby,
             "look_ahead_paired": paired, "block_bootstrap": block_bootstrap(trades),
             "worst_day_kept_test": worst_day(ev, bk, f["skip"])}
    return rv, extra


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--data", type=Path, required=True)
    ap.add_argument("--out", type=Path, default=ROOT / "reports/chart_filter_check")
    ap.add_argument("--seeds", type=int, default=5)
    ap.add_argument("--shuffles", type=int, default=20)
    ap.add_argument("--acceptable-fall", type=float, default=ACCEPTABLE[0])
    a = ap.parse_args(argv)
    ACCEPTABLE[0] = a.acceptable_fall
    t0 = time.time()
    sp, sp1 = Split(load(a.data)), Split(load(a.data, shift=1))
    ev, ev1 = sp.ev, sp1.ev
    log(f"evaluation rows {len(ev)} (one bar older: {len(ev1)}); credit {sp.credit}")
    books = {"trend": (rcm.trend_book(ev), rcm.trend_book(ev1)),
             "short_vol": (rcm.short_vol_book(ev, sp.credit), rcm.short_vol_book(ev1, sp1.credit))}

    # 1. the pretrained model as the desk runs it
    w = {k: npz_seeds(NPZ[k]) for k in INDEXES}
    pre_seed = []
    for s in range(len(w["nifty"])):
        p = np.zeros((len(ev), cm.N_OUT))
        for k in INDEXES:
            m = ev.market == k
            p[m] = cl.predict([w[k][s]], ev.seq[m], ev.x[m])
        pre_seed.append(p)
    pre = rcm.average(pre_seed)
    rep = json.loads((ROOT / "reports/chart_model/chart_model.json").read_text())
    repro = {}
    for name, (bk, _) in books.items():
        f = rcm.filter_result(ev, bk, pre, share=rep["books"][name]["filter"][rcm.MAIN]["skip share"])
        repro[name] = {"here": f["lift"] | {"test": f["test_lift"]},
                       "dec 20 run": rep["books"][name]["filter"][rcm.MAIN]["lift"]
                       | {"test": rep["books"][name]["filter"][rcm.MAIN]["test lift"]}}
        log(f"pretrained {name}: test {f['test_lift']:,.0f} (Dec 20 run {repro[name]['dec 20 run']['test']:,.0f})")

    # 2. the trend book's trade itself, and what the skips were
    diag = {}
    for name, (bk, _) in books.items():
        tm = rcm.mask_days(ev, *rcm.TEST) & bk["ok"]
        ch = rcm.mask_days(ev, *rcm.PERIODS["choose 2024"]) & bk["ok"]
        diag[name] = {"avg trade test": float(bk["net"][tm].mean()), "avg trade 2024": float(bk["net"][ch].mean()),
                      "trades test": int(tm.sum())}
    tb = books["trend"][0]
    tm = rcm.mask_days(ev, *rcm.TEST) & tb["ok"]
    stop_rate = np.where(tb["side"] > 0, ev.y[:, len(cm.QUANT_TARGETS) + cm.PROB_TARGETS.index("long_stop")],
                         ev.y[:, len(cm.QUANT_TARGETS) + cm.PROB_TARGETS.index("short_stop")])
    sc = tb["score"](pre)
    ok = tm & np.isfinite(stop_rate)
    diag["trend"]["corr predicted vs real stop, test"] = float(np.corrcoef(sc[ok], stop_rate[ok])[0, 1])
    diag["trend"]["corr predicted stop vs trade result, test"] = float(np.corrcoef(sc[ok], tb["net"][ok])[0, 1])
    diag["trend"]["stop rate test"] = float(stop_rate[ok].mean())

    # 3. the fix: LightGBM on the index alone, the short_vol book, with all of the reviewer's evidence
    log(f"LightGBM: {a.seeds} seeds, as built and one bar older")
    lg = [sp.lgbm(s) for s in range(a.seeds)]
    lg1 = [sp1.lgbm(s) for s in range(a.seeds)]
    log(f"LightGBM: {a.shuffles} shuffled-label runs")
    rng = np.random.default_rng(5)
    lg_sh = [sp.lgbm(1000 + i, shuffle=rng) for i in range(a.shuffles)]
    out, reviews = {}, {}
    for name, (bk, bk1) in books.items():
        rv, extra = review_book(sp, bk, rcm.average(lg), lg, lg_sh, (ev1, bk1), lg1,
                                f"LightGBM index-alone filter on the {name} book: the skipped trades",
                                tries=len(rcm.SKIP_SHARES))
        out[name] = {"verdict": rv["verdict"], **extra}
        reviews[name] = rv
        a.out.mkdir(parents=True, exist_ok=True)
        reviewer.write(rv, a.out / f"lightgbm_{name}_review")
        log(f"LightGBM {name}: test {extra['test_lift']:,.0f}, reviewer {rv['verdict']}")
    # the pretrained model's look-ahead noise can't be rerun here (needs the encoder retrained on the laptop's
    # folder); LightGBM's paired seeds show how noisy one seed's comparison is for each book.
    summary = {"made": time.strftime("%Y-%m-%d"), "seconds": round(time.time() - t0),
               "data": str(a.data), "fix": FIX, "pretrained reproduced": repro, "books": diag, "lightgbm": out}
    (a.out / "chart_filter_check.json").write_text(json.dumps(summary, indent=1, default=float))
    log(f"done in {summary['seconds']} s")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
