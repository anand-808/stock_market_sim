"""Step 3: pretrain the shared chart model and test it against simple baselines and the strategy reviewer.

    python tools/run_chart_model.py --data ~/Downloads/optionselling_training_data/chart

What it does, in order:
  1. Loads every chart market in the data folder (tools/fetch_chart_data.py fills it) and builds one dataset:
     60 daily bars of each market plus scale-free summary inputs, and the risk and trade targets for the next
     1-5 sessions (chart_model.py).
  2. Splits by date: develop up to 2023 (fit to 2021, early stopping on 2022-23), choose on 2024, then 2025 (the
     hold-out) and 2026 (seen before, a confirmation) are read once at the end.
  3. Fits the bars to beat, per index (Nifty, Bank Nifty): climatology (the past rates), LightGBM on that index
     alone (the plan's bar), LightGBM on every market, and the same network trained on that index alone.
  4. Pretrains the chart encoder on every market (5 seeds), then fine-tunes only the heads on each index.
  5. Scores every model on every period: skill = 1 - loss / climatology loss over the risk targets.
  6. Uses the predictions as a filter on two books, each traded on both indexes every day, skipping the days the
     model rates worst. The skip share is chosen on 2024; 2025-26 are the test. A filter earns only what its skips
     save beyond as many random skips, so simply trading less earns nothing.
       trend:     the standard trade (enter at the close in the 20-day trend's direction, stop 1 sigma, target
                  2 sigma, out after 5 sessions), skipping the highest predicted stop chance. This is the
                  trade manager's use: it needs direction, which no model here predicts.
       short_vol: an option seller's range (strikes 2 daily sigmas away, hurt by the farthest close of the next
                  5 sessions beyond them), skipping the widest predicted 5-day range. This is the risk brain's
                  use. Added after the trend result was seen; it has no setting of its own beyond the skip share.
  7. Writes the evidence the reviewer asks for (seeds, the same search on shuffled labels, inputs one bar later,
     nearby skip shares, chosen period against later) and runs the reviewer on each book's skipped trades.

Outputs: <out>/chart_model.md and .json and one review per book, <out>/chart_filter_<book>_review.md and .json.
With --export, the pretrained weights as .npz files.
"""
from __future__ import annotations

import argparse
import json
import sys
import time
from datetime import date
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from optionselling import chart_model as cm  # noqa: E402
from optionselling import chart_net as cn  # noqa: E402
from optionselling import market_data as md  # noqa: E402
from optionselling import reviewer  # noqa: E402

INDEXES = ("nifty", "banknifty")
FIT_END = "2021-12-21"           # develop rows up to here fit the models
VALID = ("2022-01-01", "2023-12-21")  # develop rows here stop the training early
RS_PER_R = 2_500.0               # rupees a trade risks at its stop, or a short range loses per sigma past a strike
COST = 100.0                     # rupees a trade, both sides (a proxy: there are no option legs here)
STRIKE = 2.0                     # the short range's strikes, in daily sigmas from the close
CAPITAL = 250_000.0
ACCEPTABLE_FALL = 25_000.0       # the stand-in from step 1 (the 10% pause), until Anand sets one
SKIP_SHARES = (0.1, 0.2, 0.3, 0.4, 0.5, 0.6)
TEST = ("2025-01-01", "2026-12-31")
PERIODS = {"choose 2024": cm.Splits().choose, "hold-out 2025": cm.Splits().holdout, "seen 2026": cm.Splits().seen}
MAIN = "pretrained + index heads"


def log(msg: str) -> None:
    print(time.strftime("%H:%M:%S"), msg, flush=True)


def mask_days(ds: cm.Dataset, a: str, b: str) -> np.ndarray:
    return (ds.day >= np.datetime64(a)) & (ds.day <= np.datetime64(b))


def load(data: Path, shift_inputs: int = 0) -> cm.Dataset:
    markets = md.load_daily(data)
    vols = {}
    for row in md.read_markets(data):
        if row["kind"] == "vol":
            v = md.clean_daily(md.read_bars(data, row["key"]))
            if len(v):
                vols[row["key"]] = v["close"]
    return cm.build(markets, vols, shift_inputs=shift_inputs)


def average(preds: list[np.ndarray]) -> np.ndarray:
    return cm._sort_quantiles(np.mean(preds, axis=0))


# ---- the books -----------------------------------------------------------------------------------------------------

PROB0 = len(cm.QUANT_TARGETS) * len(cm.QUANTILES)
NQ = len(cm.QUANTILES)


def _excess(ev: cm.Dataset, net: np.ndarray, ok: np.ndarray) -> np.ndarray:
    """What skipping each trade saves beyond a random skip: minus its result, plus the average trade of the same
    index and year (what a random skip saves on average). Summed over the skips: the model's own value."""
    mean = np.zeros(len(net))
    year = ev.day.astype("datetime64[Y]")
    for k in np.unique(ev.market):
        for y in np.unique(year):
            m = (ev.market == k) & (year == y) & ok
            if m.any():
                mean[m] = net[m].mean()
    return -(net - mean)


def trend_book(ev: cm.Dataset) -> dict:
    """The standard trade every day: side from the 20-day move, R from the path; the score is the predicted
    chance of its stop."""
    trend = ev.x[:, ev.x_cols.index("x_ret20")]
    side = np.where(np.nan_to_num(trend) >= 0, 1, -1)
    r = np.where(side > 0, ev.r["long"], ev.r["short"])
    col = np.where(side > 0, PROB0 + cm.PROB_TARGETS.index("long_stop"), PROB0 + cm.PROB_TARGETS.index("short_stop"))
    ok = np.isfinite(r)
    net = r * RS_PER_R - COST
    return {"name": "trend", "side": side, "r": r, "net": net, "excess": _excess(ev, net, ok), "ok": ok,
            "score": lambda pred: pred[np.arange(len(pred)), col]}


def short_vol_book(ev: cm.Dataset, credit: dict[str, float]) -> dict:
    """A short range every day: strikes STRIKE daily sigmas from the close, losing RS_PER_R a sigma that the
    farthest close of the next 5 sessions goes past a strike. Its credit is the index's average loss on the develop
    years (a fair price: no edge), so the book's own total is near minus costs and only the filter can add.
    The score is the widest predicted 5-day close: the larger of the 95% best close and minus the 5% worst."""
    up = ev.y[:, cm.QUANT_TARGETS.index("up5")]
    dn = ev.y[:, cm.QUANT_TARGETS.index("dn5")]
    ok = np.isfinite(up) & np.isfinite(dn)
    loss = np.maximum(0.0, np.maximum(np.nan_to_num(up), -np.nan_to_num(dn)) - STRIKE)
    cr = np.array([credit[k] for k in ev.market])
    net = (cr - loss) * RS_PER_R - COST
    iu, idn = cm.QUANT_TARGETS.index("up5") * NQ + NQ - 1, cm.QUANT_TARGETS.index("dn5") * NQ
    return {"name": "short_vol", "side": np.zeros(len(ev), int), "r": cr - loss, "net": net,
            "excess": _excess(ev, net, ok), "ok": ok,
            "score": lambda pred: np.maximum(pred[:, iu], -pred[:, idn])}


def range_credit(ds: cm.Dataset, mask: np.ndarray) -> dict[str, float]:
    out = {}
    up = ds.y[:, cm.QUANT_TARGETS.index("up5")]
    dn = ds.y[:, cm.QUANT_TARGETS.index("dn5")]
    for k in INDEXES:
        m = mask & (ds.market == k) & np.isfinite(up) & np.isfinite(dn)
        out[k] = float(np.maximum(0.0, np.maximum(up[m], -dn[m]) - STRIKE).mean())
    return out


# ---- the filter ------------------------------------------------------------------------------------------------------

def thresholds(ev: cm.Dataset, score: np.ndarray, bk: dict, share: float) -> dict[str, float]:
    """Per index: the score above which the chosen share of 2024's trades is skipped (fixed from then on)."""
    out = {}
    ch = mask_days(ev, *PERIODS["choose 2024"]) & bk["ok"]
    for k in INDEXES:
        s = score[ch & (ev.market == k)]
        out[k] = float(np.quantile(s, 1 - share)) if len(s) else float("inf")
    return out


def skipped(ev: cm.Dataset, score: np.ndarray, th: dict[str, float]) -> np.ndarray:
    return score > np.array([th.get(k, np.inf) for k in ev.market])


def lift(ev, bk, skip, period) -> float:
    """Rupees the skips saved in the period beyond what as many random skips save."""
    m = mask_days(ev, *period) & bk["ok"] & skip
    return float(bk["excess"][m].sum())


def filter_result(ev, bk, pred, share: float | None = None) -> dict:
    """The skip share that saved the most in 2024 (or the one given), and what it saves in every period."""
    sc = bk["score"](pred)
    if share is None:
        vals = {s: lift(ev, bk, skipped(ev, sc, thresholds(ev, sc, bk, s)), PERIODS["choose 2024"])
                for s in SKIP_SHARES}
        share = max(vals, key=vals.get)
    th = thresholds(ev, sc, bk, share)
    sk = skipped(ev, sc, th)
    return {"share": share, "thresholds": th, "skip": sk,
            "lift": {p: lift(ev, bk, sk, d) for p, d in PERIODS.items()}, "test_lift": lift(ev, bk, sk, TEST)}


def book_baselines(ev, bk, skip) -> dict:
    """The test period's whole book against the plan's baselines: no filter, random skips at the same rate, half
    size every day."""
    tm = mask_days(ev, *TEST) & bk["ok"]
    nets = bk["net"][tm]
    rate = float(skip[tm].mean())
    rng = np.random.default_rng(11)
    rand = [float(nets[rng.random(len(nets)) >= rate].sum()) for _ in range(1000)]
    kept = bk["net"][tm & ~skip]
    return {"skip rate": rate,
            "totals": {"no filter": float(nets.sum()), "random skips, same rate": float(np.mean(rand)),
                       "random skips, 95th percentile": float(np.percentile(rand, 95)),
                       "half size every day": float(nets.sum()) / 2, "chart model filter": float(kept.sum())},
            "falls": {"no filter": reviewer.deepest_fall(nets), "half size every day": reviewer.deepest_fall(nets / 2),
                      "chart model filter": reviewer.deepest_fall(kept)}}


# ---- main --------------------------------------------------------------------------------------------------------------

def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--data", type=Path, default=Path.home() / "Downloads/optionselling_training_data/chart")
    ap.add_argument("--out", type=Path, default=Path(__file__).resolve().parents[1] / "reports/chart_model")
    ap.add_argument("--seeds", type=int, default=5)
    ap.add_argument("--scratch-seeds", type=int, default=3)
    ap.add_argument("--shuffles", type=int, default=20)
    ap.add_argument("--epochs", type=int, default=40)
    ap.add_argument("--export", type=Path, default=None, help="folder for the pretrained weights (.npz)")
    a = ap.parse_args(argv)
    t0 = time.time()
    cfg = cn.NetConfig(epochs=a.epochs)
    sp = cm.Splits()

    log(f"loading {a.data}")
    ds = load(a.data)
    markets = sorted(set(ds.market))
    dev = sp.develop(ds)
    fit = dev & (ds.day <= np.datetime64(FIT_END))
    val = dev & mask_days(ds, *VALID)
    later = ds.day >= np.datetime64(PERIODS["choose 2024"][0])
    ev = ds.take(later & np.isin(ds.market, INDEXES))
    log(f"{len(ds)} rows from {len(markets)} markets; fit {fit.sum()}, valid {val.sum()}, evaluation {len(ev)}")

    def per_index(fn, e=None) -> np.ndarray:
        e = ev if e is None else e
        out = np.zeros((len(e), cm.N_OUT))
        for k in INDEXES:
            m = e.market == k
            out[m] = fn(k, e.take(m))
        return out

    def finetune(base, d, fit_m, val_m, seed, shuffle_rng=None):
        """Index heads on a pretrained encoder. With shuffle_rng: the placebo, fresh heads fitted to the index's
        labels shuffled across days (fit and early-stopping rows both), so they can only learn noise."""
        hs = {}
        for k in INDEXES:
            tk, vk = d.take(fit_m & (d.market == k)), d.take(val_m & (d.market == k))
            if shuffle_rng is not None:
                tk.y = tk.y[shuffle_rng.permutation(len(tk.y))]
                vk.y = vk.y[shuffle_rng.permutation(len(vk.y))]
            hs[k] = cn.finetune_heads(base, tk, vk, seed=seed, cfg=cfg, fresh_head=shuffle_rng is not None)
        return hs

    preds: dict[str, np.ndarray] = {}
    clim = {k: cm.climatology(ds.y[dev & (ds.market == k)]) for k in INDEXES}
    ev_clim = np.stack([clim[k] for k in ev.market])
    preds["climatology"] = ev_clim

    log("LightGBM, each index alone")
    lg_idx = {k: cm.fit_lgbm(ds.take(fit & (ds.market == k)), ds.take(val & (ds.market == k))) for k in INDEXES}
    preds["lightgbm, index alone"] = per_index(lambda k, e: cm.predict_lgbm(lg_idx[k], e, clim[k]))
    log("LightGBM, every market")
    lg_all = cm.fit_lgbm(ds.take(fit), ds.take(val))
    preds["lightgbm, every market"] = per_index(lambda k, e: cm.predict_lgbm(lg_all, e, clim[k]))

    log(f"network trained on each index alone, {a.scratch_seeds} seeds")
    scratch = []
    for s in range(a.scratch_seeds):
        nets = {k: cn.pretrain(ds.take(fit & (ds.market == k)), ds.take(val & (ds.market == k)), seed=100 + s, cfg=cfg)
                for k in INDEXES}
        scratch.append(per_index(lambda k, e: nets[k].predict(e)))
    preds["network, index alone"] = average(scratch)

    log(f"pretraining the chart encoder on {len(markets)} markets, {a.seeds} seeds")
    bases, heads, seed_preds, base_preds = [], [], [], []
    for s in range(a.seeds):
        b = cn.pretrain(ds.take(fit), ds.take(val), seed=s, cfg=cfg)
        hs = finetune(b, ds, fit, val, seed=s)
        bases.append(b)
        heads.append(hs)
        seed_preds.append(per_index(lambda k, e: hs[k].predict(e)))
        base_preds.append(b.predict(ev))
        log(f"  seed {s}: valid loss {b.valid_loss:.4f} (climatology 1.0)")
    preds["pretrained, no fine-tune"] = average(base_preds)
    preds[MAIN] = average(seed_preds)

    log(f"evidence: {a.shuffles} heads fitted to shuffled labels")
    rng = np.random.default_rng(5)
    shuffled_preds = []
    for i in range(a.shuffles):
        hs = finetune(bases[i % len(bases)], ds, fit, val, seed=1000 + i, shuffle_rng=rng)
        shuffled_preds.append(per_index(lambda k, e: hs[k].predict(e)))
    log("evidence: inputs one bar later (seed 0 retrained)")
    ds1 = load(a.data, shift_inputs=1)
    dev1 = sp.develop(ds1)
    fit1, val1 = dev1 & (ds1.day <= np.datetime64(FIT_END)), dev1 & mask_days(ds1, *VALID)
    ev1 = ds1.take((ds1.day >= np.datetime64(PERIODS["choose 2024"][0])) & np.isin(ds1.market, INDEXES))
    b1 = cn.pretrain(ds1.take(fit1), ds1.take(val1), seed=0, cfg=cfg)
    h1 = finetune(b1, ds1, fit1, val1, seed=0)
    p1 = per_index(lambda k, e: h1[k].predict(e), ev1)

    # ---- skill -------------------------------------------------------------------------------------------------
    table: dict[str, dict] = {}
    for name, p in preds.items():
        table[name] = {}
        for pname, per in PERIODS.items():
            for k in INDEXES + ("both",):
                m = mask_days(ev, *per) & (np.ones(len(ev), bool) if k == "both" else ev.market == k)
                if m.any():
                    table[name][f"{pname}|{k}"] = cm.skill(cm.target_losses(ev.y[m], p[m]),
                                                           cm.target_losses(ev.y[m], ev_clim[m]))
    tm = mask_days(ev, *TEST)
    cover = {name: cm.coverage(ev.y[tm], p[tm]) for name, p in preds.items()}
    m1 = mask_days(ev1, *TEST)
    clim1 = np.stack([clim[k] for k in ev1.market])
    shifted_skill = cm.skill(cm.target_losses(ev1.y[m1], p1[m1]), cm.target_losses(ev1.y[m1], clim1[m1]))["mean"]
    seed0_skill = cm.skill(cm.target_losses(ev.y[tm], seed_preds[0][tm]), cm.target_losses(ev.y[tm], ev_clim[tm]))["mean"]

    # ---- the books, the evidence and the reviews -------------------------------------------------------------------
    credit = range_credit(ds, dev)
    a.out.mkdir(parents=True, exist_ok=True)
    books_out, reviews = {}, {}
    for make in (trend_book, lambda e: short_vol_book(e, credit)):
        bk = make(ev)
        name = bk["name"]
        log(f"book {name}")
        filters = {n: filter_result(ev, bk, p) for n, p in preds.items() if n != "climatology"}
        main_f = filters[MAIN]
        share = main_f["share"]
        seed_lifts = [filter_result(ev, bk, p)["test_lift"] for p in seed_preds]
        shuffled = [filter_result(ev, bk, p)["test_lift"] for p in shuffled_preds]
        seed0 = filter_result(ev, bk, seed_preds[0])
        shifted = filter_result(ev1, make(ev1), p1, share=seed0["share"])["test_lift"]
        sc = bk["score"](preds[MAIN])
        nearby = [lift(ev, bk, skipped(ev, sc, thresholds(ev, sc, bk, s)), TEST)
                  for s in SKIP_SHARES if s != share and abs(s - share) < 0.11]
        chosen_m = mask_days(ev, *PERIODS["choose 2024"]) & bk["ok"]
        test_m = mask_days(ev, *TEST) & bk["ok"]
        trades = [{"day": str(ev.day[i]), "net": float(bk["excess"][i]), "market": str(ev.market[i]),
                   "side": int(bk["side"][i]), "r": float(bk["r"][i])}
                  for i in np.flatnonzero((chosen_m | test_m) & main_f["skip"])]
        result = {
            "name": f"chart model filter on the {name} book: the skipped trades",
            "capital": CAPITAL, "acceptable_fall": ACCEPTABLE_FALL,
            "acceptable_fall_note": "stand-in from step 1 (the 10% pause of 2.5 lakh) until Anand sets it",
            "periods": {"choose": list(PERIODS["choose 2024"]), "test": list(TEST)},
            "trades": trades,
            "evidence": {
                "settings_tuned": 1, "tries": len(SKIP_SHARES),
                "seeds": {"results": seed_lifts, "base": main_f["test_lift"],
                          "note": "each seed's own model; the chosen model averages all of them"},
                "shuffled": {"base": main_f["test_lift"], "results": shuffled},
                "shifted": {"base": seed0["test_lift"], "shifted": shifted},
                "nearby": {"base": main_f["test_lift"], "results": nearby},
            },
            "notes": ["Each 'trade' is a day the filter skipped; its result is what skipping it saved beyond a "
                      "random skip (minus the trade's result, plus that index's average trade that year), so the "
                      "total is the money the model added beyond simply trading less.",
                      "The book is traded every day and held up to 5 sessions, so trades overlap; the bootstrap "
                      "treats them as independent and is optimistic.",
                      "A proxy on the index itself (no option legs): the fill checks do not apply to skipped trades."],
        }
        rv = reviewer.review(result)
        reviewer.write(rv, a.out / f"chart_filter_{name}_review")
        reviews[name] = rv
        books_out[name] = {
            "filter": {n: {"skip share": f["share"], "lift": f["lift"], "test lift": f["test_lift"]}
                       for n, f in filters.items()},
            "baselines_test": book_baselines(ev, bk, main_f["skip"]),
            "evidence": {"seed_lifts": seed_lifts, "shuffled_lifts": shuffled, "shifted_lift": shifted,
                         "seed0_lift": seed0["test_lift"], "nearby": nearby},
            "review": rv["verdict"],
        }

    if a.export:
        a.export.mkdir(parents=True, exist_ok=True)
        for s, b in enumerate(bases):
            cn.export_numpy(b, a.export / f"chart_encoder_seed{s}.npz")
            for k in INDEXES:
                cn.export_numpy(heads[s][k], a.export / f"chart_{k}_heads_seed{s}.npz")

    summary = {
        "made": date.today().isoformat(), "seconds": round(time.time() - t0),
        "data": {"folder": str(a.data), "markets": {k: int((ds.market == k).sum()) for k in markets},
                 "rows": len(ds), "first": str(ds.day.min()), "last": str(ds.day.max())},
        "splits": {"fit": f"to {FIT_END}", "early stopping": f"{VALID[0]} to {VALID[1]}",
                   **{k: f"{v[0]} to {v[1]}" for k, v in PERIODS.items()}},
        "valid_loss": {"pretrained seeds": [b.valid_loss for b in bases], "climatology": 1.0},
        "skill": table, "coverage_5_95_test": cover,
        "look_ahead_skill_test": {"as built, seed 0": seed0_skill, "inputs one bar later, seed 0": shifted_skill},
        "short_vol_credit_sigmas": credit,
        "books": books_out,
    }
    (a.out / "chart_model.json").write_text(json.dumps(summary, indent=1, default=float))
    (a.out / "chart_model.md").write_text(report(summary, reviews))
    log(f"done in {summary['seconds']} s; reviewer: " + ", ".join(f"{n} {r['verdict']}" for n, r in reviews.items()))
    return 0


BOOK_TEXT = {
    "trend": ("the standard trade in the 20-day trend's direction (stop 1 sigma, target 2 sigma, out after 5 "
              "sessions), skipping the days with the highest predicted chance of its stop. The trade manager's use: "
              "it needs the direction, which no model here predicts."),
    "short_vol": (f"an option seller's range, strikes {STRIKE:g} daily sigmas from the close, losing a stop's worth "
                  "for every sigma the farthest close of the next 5 sessions goes past a strike; skipping the days "
                  "with the widest predicted 5-day range. The risk brain's use. Added after the trend result was "
                  "seen; it adds no setting beyond the skip share."),
}


def report(s: dict, reviews: dict) -> str:
    rs = reviewer.rs
    L = ["# Step 3: the shared chart model", "",
         f"Made {s['made']} from `{s['data']['folder']}`: {s['data']['rows']:,} rows, {s['data']['first']} to "
         f"{s['data']['last']}.", "",
         "Markets and rows: " + ", ".join(f"{k} {v:,}" for k, v in s["data"]["markets"].items()) + ".", "",
         "Splits: " + "; ".join(f"{k} {v}" for k, v in s["splits"].items()) + ".", "",
         "Pretraining loss on 2022-23, every market (climatology 1.0): "
         + ", ".join(f"{v:.3f}" for v in s["valid_loss"]["pretrained seeds"]) + ".", "",
         "## Against the bar", ""]
    bar = "lightgbm, index alone"
    for pname in PERIODS:
        m, g = s["skill"][MAIN][f"{pname}|both"]["mean"], s["skill"][bar][f"{pname}|both"]["mean"]
        L.append(f"- Forecast skill, {pname}: {MAIN} {m:+.3f}, {bar} {g:+.3f}: "
                 + ("beats it." if m > g else "does not beat it."))
    for name, b in s["books"].items():
        m, g = b["filter"][MAIN]["test lift"], b["filter"][bar]["test lift"]
        verdict = ("both lose to random skips." if m <= 0 and g <= 0 else "beats it." if m > g else "does not beat it.")
        L.append(f"- As a filter on the {name} book, test 2025-26: {rs(m)} against {rs(g)}: {verdict}"
                 f" Reviewer: {reviews[name]['verdict']}.")
    L += ["",
         "## Skill against climatology", "",
         "Skill is 1 minus the model's loss over climatology's loss, averaged over the risk targets (gap, next "
         "day's low and high, 5-day low and high, worst and best 5-day close, a 2-sigma day, tail losses and stops "
         "of the standard trade). Above 0 beats the past rates; the bar to beat is LightGBM on the index alone.", ""]
    cols = [f"{p}|{k}" for p in PERIODS for k in INDEXES + ("both",)]
    L.append("| model | " + " | ".join(c.replace("|", " ") for c in cols) + " |")
    L.append("|---" * (len(cols) + 1) + "|")
    for name, row in s["skill"].items():
        if name == "climatology":
            continue
        L.append(f"| {name} | " + " | ".join(f"{row[c]['mean']:+.3f}" if c in row else "" for c in cols) + " |")
    cov = s["coverage_5_95_test"][MAIN]
    la = s["look_ahead_skill_test"]
    L += ["", f"5-95% bands on 2025-26 ({MAIN}; 90% is right): "
          + ", ".join(f"{k} {v:.0%}" for k, v in cov.items()) + ".", "",
          f"Look-ahead check on skill (seed 0, 2025-26): as built {la['as built, seed 0']:+.3f}, inputs one bar "
          f"later {la['inputs one bar later, seed 0']:+.3f}.", ""]
    for name, b in s["books"].items():
        L += [f"## The {name} book", "",
              f"Every day on each index: {BOOK_TEXT[name]} {rs(RS_PER_R)} a stop's worth, {rs(COST)} costs a trade. "
              "The skip share is chosen on 2024. Savings are what the skips saved beyond as many random skips.", "",
              "| model | skip share | choose 2024 | hold-out 2025 | seen 2026 | test 2025-26 |",
              "|---|---|---|---|---|---|"]
        for n, f in b["filter"].items():
            L.append(f"| {n} | {f['skip share']:.0%} | " + " | ".join(rs(f["lift"][p]) for p in PERIODS)
                     + f" | {rs(f['test lift'])} |")
        bl = b["baselines_test"]
        L += ["", f"Test 2025-26, the whole book against the plan's baselines (the model skips {bl['skip rate']:.0%}):",
              ""]
        for k, v in bl["totals"].items():
            fall = bl["falls"].get(k)
            L.append(f"- {k}: {rs(v)}" + (f", deepest fall {rs(fall)}" if fall is not None else ""))
        ev = b["evidence"]
        L += ["", "Reviewer evidence:", "",
              "- Seeds (test savings): " + ", ".join(rs(x) for x in ev["seed_lifts"]),
              f"- Shuffled labels (fresh index heads on the pretrained encoder, so this tests the heads and not "
              f"the encoder, which learned from real labels), {len(ev['shuffled_lifts'])} runs: median "
              f"{rs(float(np.median(ev['shuffled_lifts'])))}, 95th percentile "
              f"{rs(float(np.percentile(ev['shuffled_lifts'], 95)))}",
              f"- Inputs one bar later (seed 0): {rs(ev['shifted_lift'])} against {rs(ev['seed0_lift'])} as built",
              "- Nearby skip shares: " + ", ".join(rs(x) for x in ev["nearby"]), "",
              f"### Reviewer: {reviews[name]['verdict']}", ""]
        for c in reviews[name]["checks"]:
            if c["status"] != "missing" or c["group"] == "overfitting":
                L.append(f"- {c['name']} ({c['status']}): {c['detail']}")
        L += ["- The 8 fill checks are not run: skipped trades have no fills.", ""]
    return "\n".join(L) + "\n"


if __name__ == "__main__":
    raise SystemExit(main())
