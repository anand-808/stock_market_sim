"""BTST v2 lab: enter between 15:00 and 15:30, exit the next session by 09:30 (optionselling/btst_v2.py has the
rules and what the model reads). Candidates at 15:00, 15:15 and 15:25 in both directions, simulated in every
instrument (buy, sell, debit spread, credit spread), target 2/3/4x the stop (0.5 daily ATR on Nifty), trailing or
not; recorded option candles where they exist, else the estimator; slippage and charges per leg. A trade model
(LightGBM + network) is fitted walk-forward by year (2020 to 2026) on the first BTST model's inputs plus the v2
readings; the book takes the best choice each day (one BTST a day).

  python tools/run_btst_v2_lab.py simulate   # candidates and every outcome      -> data/lab/btst_v2/*.parquet
  python tools/run_btst_v2_lab.py refeatures # the readings rebuilt for the same candidates (after a reading's fix)
  python tools/run_btst_v2_lab.py ideas      # each idea alone on Nifty's next-morning move (no options, fast)
  python tools/run_btst_v2_lab.py fit        # walk-forward predictions
  python tools/run_btst_v2_lab.py report     # -> data/lab/btst_v2/report.json, with the first BTST model beside it
  python tools/run_btst_v2_lab.py final      # the live model: fitted on everything, exported for numpy

Another index: set OPTIONSELLING_UNDERLYING (banknifty, ...); its files go to data/lab/<index>/btst_v2 and the model to
its own algo_models folder. Results: BTST_V2_RESULTS.md.
"""

from __future__ import annotations

import json
import sys
import time
from datetime import date
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from optionselling.underlyings import ACTIVE as _UNDERLYING  # noqa: E402

LAB_DIR = _UNDERLYING.lab_dir   # data/lab for Nifty, data/lab/banknifty for Bank Nifty
MODEL_DIR = _UNDERLYING.model_dir

import numpy as np  # noqa: E402
import pandas as pd  # noqa: E402

from optionselling import btst_v2 as v2  # noqa: E402
from optionselling import trade_lab as tl  # noqa: E402
from optionselling.strategy_lab import load_lab  # noqa: E402
from optionselling.trained import global_daily, history_events  # noqa: E402

sys.path.insert(0, str(ROOT / "tools"))
import run_btst_lab as v1  # noqa: E402  (the book, summaries and cards are the same as the first BTST model's)

OUT = LAB_DIR / "btst_v2"
V1 = LAB_DIR / "btst"
FIRST, END = date(2018, 1, 1), date(2026, 12, 11)
WINDOW = v1.WINDOW
YEARS = range(2020, 2027)
BASE = ["i", "rule", "side", "style", "stop_atr", "atr"]


def first_slot(df: pd.DataFrame, col: str, bar: float = 0.0, forced: bool = False, inst=None) -> pd.DataFrame:
    """The row the live book would take each day: slots in time order, the first whose best choice clears the bar
    (forced: the first slot's best), so a later slot is never known when an earlier one is passed over."""
    d = df if inst is None else df[df["instrument"].isin(inst)]
    if col == "p_mean" and "p_mean" not in d:   # predicted.parquet keeps the two models; the report may pick their average
        d = d.assign(p_mean=(d["p_lgbm"] + d["p_dl"]) / 2)
    d = d[np.isfinite(d[col])]
    best = d.loc[d.groupby(["day", "slot"])[col].idxmax()].sort_values(["day", "slot"])
    ok = best if forced else best[best[col] > bar]
    return ok.groupby("day", sort=False).head(1)


def book(df: pd.DataFrame, col: str, bar: float = 0.0, forced: bool = False, inst=None, cost_mult: float = 1.0):
    return v1.book(first_slot(df, col, bar, forced, inst), col, bar, forced=forced, cost_mult=cost_mult)


def candidates(mkt, start: date, end: date) -> pd.DataFrame:
    """Both directions at each entry slot of every session that has a next one, with the v2 readings."""
    b = v2.Bars.from_market(mkt)
    world = v2.World(global_daily(), history_events())
    rows = []
    for k, d in enumerate(mkt.days[:-1]):
        if not (start <= d <= end):
            continue
        nd = mkt.days[k + 1]
        for slot in v2.SLOTS:
            i = mkt.first_at_or_after(k, slot)
            if mkt.minute[i] < slot.hour * 60 + slot.minute - (9 * 60 + 15) or i + 1 >= mkt.ends[k]:
                continue
            try:
                f = v2.features_at(b, int(i), nd, world, float(mkt.vix[i]))
            except ValueError:
                continue
            move = float(mkt.c[i] / mkt.o[mkt.starts[k]] - 1)
            for side in (1, -1):
                rows.append({"i": int(i), "rule": "btst_v2", "side": side, "style": "btst_am", "stop_atr": v2.STOP_ATR,
                             "atr": f["atr"], "slot": slot.strftime("%H:%M"), "day_move": move,
                             **{k_: f[k_] for k_ in v2.FEATURES}, **v2.sided(f, side)})
    return pd.DataFrame(rows)


def design(out: pd.DataFrame, cands: pd.DataFrame, inputs: pd.DataFrame, mkt) -> pd.DataFrame:
    X = tl.design(out, cands, inputs, mkt)
    ci = cands.loc[out["cand"].to_numpy()]
    X["day_move"] = ci["day_move"].to_numpy(dtype="float32")
    for k in v2.FEATURES + v2.SIDED_OUT:
        X[f"v2_{k}"] = np.nan_to_num(ci[k].to_numpy(dtype="float32"))
    for s in v2.SLOTS:
        X[f"slot_{s:%H%M}"] = (ci["slot"].to_numpy() == s.strftime("%H:%M")).astype("float32")
    return X


def next_morning(mkt, cands: pd.DataFrame) -> pd.DataFrame:
    """Per candidate: Nifty from entry to 09:30 the next session, in daily ATRs (for the ideas table)."""
    one = cands[cands["side"] == 1].copy()
    k = mkt.day_id[one["i"].to_numpy()]
    exit_i = np.array([mkt.first_at_or_after(int(d) + 1, v2.EXIT_BY) for d in k])
    one["move"] = (mkt.c[exit_i] - mkt.c[one["i"].to_numpy()]) / one["atr"].to_numpy()
    one["day"] = [str(mkt.days[int(d)]) for d in k]
    return one


def ideas(nm: pd.DataFrame) -> list[dict]:
    """Each idea on its own: the side it points to and what Nifty did by 09:30 the next session."""
    nm = nm[nm["slot"] == "15:25"]
    room_up = (nm["z_res_dist"] >= 0.5) | (nm["z_res_str"] < 2)
    room_dn = (nm["z_sup_dist"] >= 0.5) | (nm["z_sup_str"] < 2)
    near_sup = (nm["z_sup_dist"] <= v2.CRITICAL_ATR) & (nm["z_sup_str"] >= 2)
    near_res = (nm["z_res_dist"] <= v2.CRITICAL_ATR) & (nm["z_res_str"] >= 2)
    hour = np.sign(nm["lh_ret"])
    tests = {
        "Follow the last 60 minutes": (hour, None),
        "Follow the last hourly candle (exchange grid)": (np.sign(nm["hc_dir"]), None),
        "Follow the last hour, not in a crisis": (hour, nm["crisis"] == 0),
        "Follow the last hour in a crisis": (hour, nm["crisis"] > 0),
        "Follow the last hour with room to the next zone": (hour, np.where(hour > 0, room_up, room_dn)),
        "Follow the last hour into a held zone within 0.5 ATR": (hour, ~np.where(hour > 0, room_up, room_dn)),
        "Turn after 3+ sessions the same way": (nm["rev_signal"], nm["rev_signal"] != 0),
        "Turn after 3+ sessions, over a weekend (into Monday)": (nm["rev_signal"], (nm["rev_signal"] != 0) & (nm["next_monday"] > 0)),
        "Bounce off a held support (long) / resistance (short)": (np.where(near_sup, 1, np.where(near_res, -1, 0)), near_sup ^ near_res),
        "4-hour Fibonacci 50-61.8 zone, with the swing": (nm["f4_dir"], nm["f4_golden"] > 0),
        "Daily Fibonacci 50-61.8 zone, with the swing": (nm["fd_dir"], nm["fd_golden"] > 0),
        "Follow the last US session": (np.sign(nm["us_ret1"]), nm["has_global"] > 0),
        "Follow Nikkei today": (np.sign(nm["nk_ret1"]), nm["nk_ret1"] != 0),
        "The plain v2 rule book": (nm.apply(lambda r: v2.rule_side(r.to_dict()), axis=1), None),
    }
    out = []
    for label, (side, when) in tests.items():
        side = pd.Series(np.asarray(side, float), index=nm.index)
        mask = side != 0
        if when is not None:
            mask &= pd.Series(np.asarray(when, bool), index=nm.index)
        g = nm[mask]
        s = side[mask]
        res = {"idea": label}
        for part, sel in (("2018-2025", g["day"] < "2026-01-01"), ("2026", g["day"] >= "2026-01-01")):
            mv = (g["move"] * s)[sel]
            res[part] = {"n": int(len(mv)), "right_pct": round(100 * float((mv > 0).mean()), 1) if len(mv) else None,
                         "avg_atr": round(float(mv.mean()), 3) if len(mv) else None}
        out.append(res)
    ev = nm.assign(abs_move=nm["move"].abs())
    out.append({"idea": "Size of the next-morning move (ATRs): event overnight vs none",
                "event": round(float(ev.loc[ev["ev_overnight"] >= 3, "abs_move"].mean()), 3),
                "none": round(float(ev.loc[ev["ev_overnight"] < 3, "abs_move"].mean()), 3)})
    return out


def main(stage: str) -> None:
    t0 = time.time()
    OUT.mkdir(parents=True, exist_ok=True)
    lab = load_lab()
    mkt = lab.mkt
    print(f"lab loaded {time.time() - t0:.0f}s", flush=True)
    if stage == "simulate":
        cands = candidates(mkt, FIRST, END)
        cands.to_parquet(OUT / "cands.parquet")
        print(f"candidates {len(cands):,} on {cands['i'].map(lambda i: mkt.day_id[i]).nunique():,} sessions "
              f"{time.time() - t0:.0f}s", flush=True)
        out = tl.simulate(mkt, lab.real_setup or lab.setup, cands[BASE])
        out["expiry"] = out["expiry"].astype(str)
        out.to_parquet(OUT / "outcomes.parquet")
        print(f"outcomes {len(out):,} {time.time() - t0:.0f}s", flush=True)
        print(out.groupby("instrument")["r"].mean().round(3).to_dict(), flush=True)
    elif stage == "refeatures":         # the readings rebuilt for the same candidates (the outcomes stay valid)
        old = pd.read_parquet(OUT / "cands.parquet")
        new = candidates(mkt, FIRST, END)
        key = ["i", "side", "slot", "style", "stop_atr"]
        assert len(new) == len(old) and (new[key].to_numpy() == old[key].to_numpy()).all(), "candidates differ"
        new.to_parquet(OUT / "cands.parquet")
        print(f"readings rebuilt for {len(new):,} candidates; events overnight on "
              f"{int((new['ev_overnight'] > 0).sum() / 2):,}", flush=True)
    elif stage == "ideas":
        p = OUT / "cands.parquet"
        cands = pd.read_parquet(p) if p.exists() else candidates(mkt, FIRST, END)
        rows = ideas(next_morning(mkt, cands))
        (OUT / "ideas.json").write_text(json.dumps(rows, indent=1), encoding="utf-8")
        for r in rows:
            print(r, flush=True)
    elif stage == "fit":
        cands = pd.read_parquet(OUT / "cands.parquet")
        out = pd.read_parquet(OUT / "outcomes.parquet")
        inputs = pd.read_parquet(MODEL_DIR / "inputs_full.parquet")
        X = design(out, cands, inputs, mkt)
        ts = pd.Series(mkt.ts[cands.loc[out["cand"].to_numpy(), "i"].to_numpy()])
        y = out["r"].to_numpy(dtype=float)
        ok = np.isfinite(y)
        X, y, ts, out = X[ok].reset_index(drop=True), y[ok], ts[ok].reset_index(drop=True), out[ok].reset_index(drop=True)
        years = ts.dt.year.to_numpy()
        out["p_lgbm"], out["p_dl"] = np.nan, np.nan
        imp = {}
        for yr in YEARS:
            mask = years == yr
            if not mask.any():
                continue
            pr = tl.fit_predict(X, y, ts, date(yr, 1, 1), 365, mask)
            out.loc[mask, "p_lgbm"], out.loc[mask, "p_dl"] = pr["lgbm"], pr["dl"]
            imp[yr] = pr["importance"]
        out["day"] = ts.dt.date.to_numpy()
        out = out.join(cands[["side", "day_move", "slot"] + v2.FEATURES], on="cand")
        out[np.isfinite(out["p_lgbm"])].to_parquet(OUT / "predicted.parquet")
        (OUT / "importance.json").write_text(json.dumps({str(k): v for k, v in imp.items()}, default=str), encoding="utf-8")
        print(f"fit done {time.time() - t0:.0f}s", flush=True)
    elif stage == "report":
        df = pd.read_parquet(OUT / "predicted.parquet")
        df["p_mean"] = (df["p_lgbm"] + df["p_dl"]) / 2
        df["day"] = df["day"].astype(str)
        sel = df[df["day"] < "2026-01-01"]
        choices = []
        for col, label in (("p_lgbm", "LightGBM"), ("p_dl", "DL"), ("p_mean", "average of both")):
            for bar in v1.BARS:
                choices.append({"col": col, "label": label, "bar": bar, **v1.summary(book(sel, col, bar))})
        best = max(choices, key=lambda c: c["net"])
        col, bar = best["col"], best["bar"]
        df["p_random"] = np.random.default_rng(5).random(len(df))
        plain = lambda g, s: g[(g["side"] == s) & (g["instrument"] == "buy") & (g["target_r"] == 2.0) & ~g["trail"]  # noqa: E731
                                & (g["slot"] == "15:25")].head(1)

        def follow_hour(g):
            return plain(g, 1 if g["lh_ret"].iloc[0] >= 0 else -1)

        def rules(g):
            r = g[g["slot"] == "15:25"]
            s = v2.rule_side(r.iloc[0].to_dict()) if len(r) else 0
            return plain(g, s) if s else g.iloc[0:0]
        runs = {
            "main": ("BTST v2 model (best choice when it expects a profit)", dict(col=col, bar=bar)),
            "forced": ("BTST v2 model forced to trade every day", dict(col=col, forced=True)),
            "buy": ("BTST v2 model, option buying only", dict(col=col, bar=bar, inst=["buy"])),
            "sell": ("BTST v2 model, option selling only", dict(col=col, bar=bar, inst=["sell"])),
            "spreads": ("BTST v2 model, spreads only", dict(col=col, bar=bar, inst=["debit_spread", "credit_spread"])),
            "cost2": ("Stress: costs and slippage doubled", dict(col=col, bar=bar, cost_mult=2.0)),
            "rules": ("The plain v2 rule book (no model): buy an option at 15:25", dict(col=None, pick=rules)),
            "hour": ("Baseline: buy toward the last hour at 15:25", dict(col=None, pick=follow_hour)),
            "random": ("Baseline: a random choice every day", dict(col="p_random", forced=True)),
        }
        table, books = [], {}
        for key, (label, kw) in runs.items():
            tr = book(df, **kw) if "pick" not in kw else v1.book(df, **kw)
            books[key] = tr
            pick_ = lambda lo, hi: [t for t in tr if lo <= str(t["row"].day) <= hi]  # noqa: E731
            table.append({"key": key, "label": label, "sel": v1.summary(pick_("2020", "2025-12-31")),
                          "y2026": v1.summary(pick_("2026", "2026-12-31")),
                          "window": v1.summary(pick_(WINDOW[0].isoformat(), WINDOW[1].isoformat())),
                          "years": v1.per_year(tr)})
            print(f"  {key}: {table[-1]['sel']} | 2026 {table[-1]['y2026']}", flush=True)
        first = None
        if (V1 / "report.json").exists():
            r1 = json.loads((V1 / "report.json").read_text(encoding="utf-8"))
            first = next((t for t in r1["table"] if t["key"] == "main"), None)
        slots = df.groupby("slot")["r"].mean().round(3).to_dict()
        win = lambda tr: [v1.card(t, mkt) for t in tr if WINDOW[0].isoformat() <= str(t["row"].day) <= WINDOW[1].isoformat()]  # noqa: E731
        rep = {"model": best["label"], "col": col, "bar": bar, "choices": choices, "table": table,
               "first_btst_model": first, "slots": slots, "sessions": int(df["day"].nunique()), "cases": int(len(df)),
               "trades": win(books["main"]), "trades_rules": win(books["rules"])}
        p = OUT / "ideas.json"
        if p.exists():
            rep["ideas"] = json.loads(p.read_text(encoding="utf-8"))
        (OUT / "report.json").write_text(json.dumps(rep, default=str), encoding="utf-8")
        print(f"report written {time.time() - t0:.0f}s", flush=True)
    elif stage == "final":
        from optionselling import live_models as lm
        cands = pd.read_parquet(OUT / "cands.parquet")
        out = pd.read_parquet(OUT / "outcomes.parquet")
        inputs = pd.read_parquet(MODEL_DIR / "inputs_full.parquet")
        X = design(out, cands, inputs, mkt)
        ts = pd.Series(mkt.ts[cands.loc[out["cand"].to_numpy(), "i"].to_numpy()])
        y = out["r"].to_numpy(dtype=float)
        ok = np.isfinite(y)
        X, y, ts = X[ok].reset_index(drop=True), y[ok], ts[ok].reset_index(drop=True)
        train_end = date(2026, 12, 12)
        col = json.loads((OUT / "report.json").read_text(encoding="utf-8"))["col"]   # the model the test chose
        fit = tl.fit_final(X, y, ts, train_end, 365, lgbm=col in ("p_lgbm", "p_mean"),
                           dl_seeds=(7, 11, 13, 17, 19) if col in ("p_dl", "p_mean") else ())
        meta = {"trained_until": str(train_end), "rows": int(len(X)), "col": col,
                "slots": [s.strftime("%H:%M") for s in v2.SLOTS], "exit_by": v2.EXIT_BY.strftime("%H:%M")}
        sample = X.sample(min(5000, len(X)), random_state=1)
        refs, models = [], []
        if fit["lgbm"] is not None:            # LightGBM alone is saved as btst_v2; with the network, beside it
            name = "btst_v2" if col == "p_lgbm" else "btst_v2_tree"
            models.append(lm.export_tree(fit["lgbm"], list(X.columns), name, dict(meta, model="BTST v2 LightGBM")))
            refs.append(fit["lgbm"].predict(sample))
        if fit["dl"]:
            extra = {"average_with": "btst_v2_tree"} if col == "p_mean" else {}
            models.append(lm.export_mlp(fit["dl"], list(X.columns), "btst_v2",
                                        dict(meta, model="BTST v2 network, 5 seeds averaged", **extra)))
            refs.append(np.mean([p(sample.to_numpy(dtype=np.float32)) for p in fit["dl"]], axis=0))
        for m, ref in zip(models, refs):
            diff = np.abs(m.predict(sample.to_numpy(dtype=np.float32)) - ref)
            print(f"btst v2 {m.meta['model']} exported: numpy vs original max diff {diff.max():.2e}", flush=True)
            assert diff.max() < 1e-3

if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else "simulate")
