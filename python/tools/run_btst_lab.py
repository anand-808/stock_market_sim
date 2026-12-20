"""A BTST trade weighed every day: at 15:20 both directions (Nifty up and down) in every instrument (buy, sell, debit
spread, credit spread), target 2/3/4x the stop (0.5 daily ATR on Nifty), trailing or not, exit by 15:15 next session;
simulated on recorded option candles where they exist (else the estimator), with slippage and charges per leg.
A trade model (LightGBM + MLP) is fitted walk-forward by year (2020 to 2026); the book takes the best choice each day.

  python tools/run_btst_lab.py simulate
  python tools/run_btst_lab.py fit
  python tools/run_btst_lab.py report        # -> data/lab/btst/report.json (read by reports/algo_test_2026/make_data.py)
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

from optionselling import trade_lab as tl  # noqa: E402
from optionselling.strategy_lab import load_lab  # noqa: E402

OUT = LAB_DIR / "btst"
FIRST, END = date(2018, 1, 1), date(2026, 12, 11)
WINDOW = (date(2026, 8, 10), date(2026, 12, 11))
YEARS = range(2020, 2027)
CAPITAL, RISK_SHARE, LOT = 250_000.0, 0.02, _UNDERLYING.lot
BARS = (0.0, 0.1, 0.2, 0.3, 0.5)


def btst_candidates(mkt, start: date, end: date) -> pd.DataFrame:
    """Two candidates (up and down) at 15:20 on every session."""
    daily = tl.eod_daily(mkt)
    pos = {d: k for k, d in enumerate(mkt.days)}
    eod_m = (tl.EOD.hour * 60 + tl.EOD.minute) - (9 * 60 + 15)
    rows = []
    for d in daily.index:
        k = pos.get(d.date())
        if k is None or not (start <= d.date() <= end):
            continue
        i = mkt.first_at_or_after(k, tl.EOD)
        atr = float(daily.loc[d, "atr14_d"])
        if mkt.minute[i] < eod_m or i + 1 >= mkt.ends[k] or not np.isfinite(atr) or atr <= 0:
            continue
        move = float(mkt.c[i] / mkt.o[mkt.starts[k]] - 1)
        for side in (1, -1):
            rows.append((int(i), "btst_daily", side, "btst", tl.EOD_STOPS["btst"], atr, move))
    return pd.DataFrame(rows, columns=["i", "rule", "side", "style", "stop_atr", "atr", "day_move"])


def auc(y, p):
    y, p = np.asarray(y, bool), np.asarray(p, float)
    r = pd.Series(p).rank().to_numpy()
    n1, n0 = y.sum(), (~y).sum()
    return float((r[y].sum() - n1 * (n1 + 1) / 2) / (n1 * n0)) if n1 and n0 else float("nan")


def book(df: pd.DataFrame, col: str | None, bar: float = 0.0, forced: bool = False, inst=None, cost_mult: float = 1.0,
         pick=None) -> list[dict]:
    """One BTST a day (it exits before the next close): the best row by `col`, or the row `pick(day_frame)` chooses;
    taken when its prediction clears `bar` (always when forced); lots so the risk is at most 2% of capital."""
    d = df if inst is None else df[df["instrument"].isin(inst)]
    if pick is not None:
        # one frame per day, picked by hand: groupby.apply drops the grouping column in newer pandas
        picked = [pick(g) for _, g in d.groupby("day")]
        chosen = pd.concat(picked) if picked else d.iloc[:0]
    else:
        if col == "p_mean" and "p_mean" not in d:   # predicted files keep the two models; the report may pick their average
            d = d.assign(p_mean=(d["p_lgbm"] + d["p_dl"]) / 2)
        d = d[np.isfinite(d[col])]
        chosen = d.loc[d.groupby("day")[col].idxmax()]
    out = []
    for r in chosen.sort_values("day").itertuples(index=False):
        p = getattr(r, col) if col else np.nan
        if not forced and col and p <= bar:
            continue
        lots = int(RISK_SHARE * CAPITAL // r.risk) if r.risk > 0 else 0
        if lots < 1:
            continue
        lots = min(lots, int(CAPITAL // max(r.margin_lot, 1.0)))
        if lots < 1:
            continue
        net = lots * (r.gross - cost_mult * r.costs)
        out.append({"row": r, "lots": lots, "net": net, "r": net / (lots * r.risk), "pred": p})
    return out


def summary(tr) -> dict:
    if not tr:
        return {"n": 0, "net": 0.0, "won": 0.0, "avg_r": 0.0, "dd": 0.0}
    net = np.array([t["net"] for t in tr])
    eq = np.cumsum(net)
    dd = float(np.min(eq - np.maximum.accumulate(np.concatenate([[0.0], eq]))[1:]))
    return {"n": len(tr), "net": round(float(net.sum())), "won": round(float(np.mean(net > 0) * 100), 1),
            "avg_r": round(float(np.mean([t["r"] for t in tr])), 3), "dd": round(dd)}


def per_year(tr) -> dict:
    out = {}
    for t in tr:
        y = str(t["row"].day)[:4]
        a = out.setdefault(y, [0, 0.0, 0])
        a[0] += 1
        a[1] += t["net"]
        a[2] += t["net"] > 0
    return {y: {"n": a[0], "net": round(a[1]), "won": round(100 * a[2] / a[0], 1)} for y, a in sorted(out.items())}


def card(t, mkt) -> dict:
    r, lots = t["row"], t["lots"]
    legs = [{"leg": getattr(r, f"leg{j}"), "in": round(float(getattr(r, f"in{j}")), 2), "out": round(float(getattr(r, f"out{j}")), 2)}
            for j in range(4) if getattr(r, f"leg{j}")]
    ts = lambda i: str(pd.Timestamp(mkt.ts[int(i)]))[:16].replace(" ", "T")  # noqa: E731
    return {"day": str(r.day), "entry_ts": ts(r.entry_i), "exit_ts": ts(r.exit_i), "side": int(r.side),
            "instrument": r.instrument, "name": tl.NAMES[r.instrument], "legs": legs, "target_r": float(r.target_r),
            "trail": bool(r.trail), "reason": r.reason, "spot_in": round(float(r.spot_in), 1),
            "spot_out": round(float(r.spot_out), 1), "stop": round(float(r.stop), 1), "target": round(float(r.target), 1),
            "lots": lots, "qty": lots * LOT, "risk": round(lots * float(r.risk)), "costs": round(lots * float(r.costs)),
            "gross": round(lots * float(r.gross)), "net": round(t["net"]), "margin": round(lots * float(r.margin_lot)),
            "pred": round(float(t["pred"]), 2) if np.isfinite(t["pred"]) else None, "r": round(float(t["r"]), 2),
            "mfe": round(lots * float(r.mfe)), "mae": round(lots * float(r.mae)), "expiry": str(r.expiry),
            "real_share": round(float(r.real_share), 2), "day_move": round(100 * float(r.day_move), 2)}


def main(stage: str) -> None:
    t0 = time.time()
    OUT.mkdir(parents=True, exist_ok=True)
    lab = load_lab()
    mkt = lab.mkt
    print(f"lab loaded {time.time() - t0:.0f}s", flush=True)
    if stage in ("simulate", "simulate_px"):     # simulate_px: the same, written beside (with the option-price exits)
        cands = btst_candidates(mkt, FIRST, END)
        print(f"candidates {len(cands):,} on {len(cands) // 2:,} sessions", flush=True)
        out = tl.simulate(mkt, lab.real_setup, cands)
        if stage == "simulate":
            cands.to_parquet(OUT / "cands.parquet")
        out["expiry"] = out["expiry"].astype(str)
        out.to_parquet(OUT / ("outcomes.parquet" if stage == "simulate" else "outcomes_px.parquet"))
        print(f"outcomes {len(out):,} {time.time() - t0:.0f}s", flush=True)
        print(out.groupby("instrument")["r"].mean().round(3).to_dict(), flush=True)
    elif stage == "final":                   # the live desk's model: fitted on everything, exported for numpy
        from optionselling import live_models as lm
        cands = pd.read_parquet(OUT / "cands.parquet")
        out = pd.read_parquet(OUT / "outcomes.parquet")
        inputs = pd.read_parquet(MODEL_DIR / "inputs_full.parquet")
        X = tl.design(out, cands, inputs, mkt)
        X["day_move"] = cands.loc[out["cand"].to_numpy(), "day_move"].to_numpy(dtype="float32")
        ts = pd.Series(mkt.ts[cands.loc[out["cand"].to_numpy(), "i"].to_numpy()])
        y = out["r"].to_numpy(dtype=float)
        ok = np.isfinite(y)
        X, y, ts = X[ok].reset_index(drop=True), y[ok], ts[ok].reset_index(drop=True)
        train_end = date(2026, 12, 12)
        fit = tl.fit_final(X, y, ts, train_end, 365, lgbm=False, dl_seeds=(7, 11, 13, 17, 19))
        model = lm.export_mlp(fit["dl"], list(X.columns), "btst", {
            "model": "BTST network (p_dl), 5 seeds averaged", "trained_until": str(train_end), "rows": int(len(X))})
        sample = X.sample(min(5000, len(X)), random_state=1).to_numpy(dtype=np.float32)
        ref = np.mean([p(sample) for p in fit["dl"]], axis=0)
        diff = np.abs(model.predict(sample) - ref)
        print(f"btst exported: numpy vs PyTorch max diff {diff.max():.2e}", flush=True)
        assert diff.max() < 1e-3
    elif stage == "export_xy":               # this index's training rows, for another index's fine-tuning
        cands = pd.read_parquet(OUT / "cands.parquet")
        out = pd.read_parquet(OUT / "outcomes.parquet")
        X = tl.design(out, cands, pd.read_parquet(MODEL_DIR / "inputs_full.parquet"), mkt)
        X["day_move"] = cands.loc[out["cand"].to_numpy(), "day_move"].to_numpy(dtype="float32")
        X["y"] = out["r"].to_numpy(dtype=float)
        X["ts"] = mkt.ts[cands.loc[out["cand"].to_numpy(), "i"].to_numpy()]
        X[np.isfinite(X["y"])].reset_index(drop=True).to_parquet(OUT / "xy.parquet")
        print(f"xy written: {len(X):,} rows", flush=True)
    elif stage in ("fit", "fit_oi", "fit_oi1"):
        oi_lag = {"fit": None, "fit_oi": 0, "fit_oi1": 1}[stage]     # 15:20: the session's own OI (live) or the one before
        sfx = {"fit": "", "fit_oi": "_oi", "fit_oi1": "_oi1"}[stage]
        cands = pd.read_parquet(OUT / "cands.parquet")
        out = pd.read_parquet(OUT / "outcomes.parquet")
        inputs = pd.read_parquet(MODEL_DIR / "inputs_full.parquet")
        X = tl.design(out, cands, inputs, mkt)
        X["day_move"] = cands.loc[out["cand"].to_numpy(), "day_move"].to_numpy(dtype="float32")
        ts = pd.Series(mkt.ts[cands.loc[out["cand"].to_numpy(), "i"].to_numpy()])
        if oi_lag is not None:
            from optionselling import oi_features as oif
            oi = pd.read_parquet(LAB_DIR / "oi_features.parquet")
            X = pd.concat([X, oif.attach(ts.dt.date, oi, oi_lag).astype("float32")], axis=1)
        y = out["r"].to_numpy(dtype=float)
        ok = np.isfinite(y)
        X, y, ts, out = X[ok].reset_index(drop=True), y[ok], ts[ok].reset_index(drop=True), out[ok].reset_index(drop=True)
        day = ts.dt.date.to_numpy()
        years = ts.dt.year.to_numpy()
        out["p_lgbm"], out["p_dl"] = np.nan, np.nan
        pre = None                           # Bank Nifty: also a network pretrained on Nifty's rows (p_dl_ft)
        nifty_xy = ROOT / "data" / "lab" / "btst" / "xy.parquet"
        if not _UNDERLYING.is_nifty and oi_lag is None and nifty_xy.exists():
            n = pd.read_parquet(nifty_xy)
            pre = (n[list(X.columns)], n["y"].to_numpy(dtype=float), pd.Series(pd.to_datetime(n["ts"])))
            out["p_dl_ft"] = np.nan
        imp = {}
        for yr in YEARS:
            mask = years == yr
            if not mask.any():
                continue
            pr = tl.fit_predict(X, y, ts, date(yr, 1, 1), 365, mask, pretrain=pre)
            out.loc[mask, "p_lgbm"], out.loc[mask, "p_dl"] = pr["lgbm"], pr["dl"]
            if pre is not None:
                out.loc[mask, "p_dl_ft"] = pr["dl_ft"]
            imp[yr] = pr["importance"]
        out["day"] = day
        out = out.join(cands[["side", "day_move"]], on="cand")
        out[np.isfinite(out["p_lgbm"])].to_parquet(OUT / f"predicted{sfx}.parquet")
        (OUT / f"importance{sfx}.json").write_text(json.dumps({str(k): v for k, v in imp.items()}, default=str), encoding="utf-8")
        print(f"fit done {time.time() - t0:.0f}s", flush=True)
    elif stage == "report":
        df = pd.read_parquet(OUT / "predicted.parquet")
        df["p_mean"] = (df["p_lgbm"] + df["p_dl"]) / 2
        df["day"] = df["day"].astype(str)
        sel = df[df["day"] < "2026-01-01"]
        choices = []
        for col, label in (("p_lgbm", "LightGBM"), ("p_dl", "DL"), ("p_mean", "average of both")):
            for b in BARS:
                choices.append({"col": col, "label": label, "bar": b, **summary(book(sel, col, b))})
        best = max(choices, key=lambda c: c["net"])
        col, bar = best["col"], best["bar"]
        rng = np.random.default_rng(5)
        df["p_random"] = rng.random(len(df))
        plain = lambda side, inst: (lambda g: g[(g["side"] == side) & (g["instrument"] == inst) & (g["target_r"] == 2.0) & ~g["trail"]].head(1))  # noqa: E731

        def follow(g):
            s = 1 if g["day_move"].iloc[0] >= 0 else -1
            return g[(g["side"] == s) & (g["instrument"] == "buy") & (g["target_r"] == 2.0) & ~g["trail"]].head(1)
        runs = {
            "main": ("BTST model (best choice when it expects a profit)", dict(col=col, bar=bar)),
            "forced": ("BTST model forced to trade every day", dict(col=col, forced=True)),
            "buy": ("BTST model, option buying only", dict(col=col, bar=bar, inst=["buy"])),
            "buy_forced": ("BTST model, option buying only, every day", dict(col=col, forced=True, inst=["buy"])),
            "sell": ("BTST model, option selling only", dict(col=col, bar=bar, inst=["sell"])),
            "spreads": ("BTST model, spreads only", dict(col=col, bar=bar, inst=["debit_spread", "credit_spread"])),
            "cost2": ("Stress: costs and slippage doubled", dict(col=col, bar=bar, cost_mult=2.0)),
            "random": ("Baseline: a random choice every day", dict(col="p_random", forced=True)),
            "follow": ("Baseline: buy in the direction of the day's move", dict(col=None, pick=follow)),
            "call": ("Baseline: buy a call every day", dict(col=None, pick=plain(1, "buy"))),
            "put": ("Baseline: buy a put every day", dict(col=None, pick=plain(-1, "buy"))),
            "sellput": ("Baseline: sell a put every day", dict(col=None, pick=plain(1, "sell"))),
        }
        table, books = [], {}
        for key, (label, kw) in runs.items():
            tr = book(df, **kw)
            books[key] = tr
            pick_ = lambda lo, hi: [t for t in tr if lo <= str(t["row"].day) <= hi]  # noqa: E731
            table.append({"key": key, "label": label, "sel": summary(pick_("2020", "2025-12-31")),
                          "y2026": summary(pick_("2026", "2026-12-31")),
                          "window": summary(pick_(WINDOW[0].isoformat(), WINDOW[1].isoformat())), "years": per_year(tr)})
            print(f"  {key}: {table[-1]['sel']} | 2026 {table[-1]['y2026']}", flush=True)
        w = df[(df["day"] >= WINDOW[0].isoformat()) & (df["day"] <= WINDOW[1].isoformat())]
        errors = []
        for k, label in (("p_lgbm", "LightGBM"), ("p_dl", "DL")):
            top = w[k] >= w[k].quantile(0.9)
            errors.append({"model": f"BTST trade model ({label})", "what": "a BTST choice at 15:20 makes money by the next day",
                           "n": int(len(w)), "error_pct": round(100 * float((w.loc[top, "net"] <= 0).mean()), 1),
                           "error_kind": "wrong among its top-10% signals",
                           "baseline_error_pct": round(100 * float((w["net"] <= 0).mean()), 1), "baseline": "a random choice",
                           "auc": round(auc(w["net"] > 0, w[k]), 3),
                           "r_mae": round(float(np.mean(np.abs(np.clip(w["r"], -3, 6) - w[k]))), 2),
                           "note": "walk-forward: fitted on data before 1 Jan 2026"})
        inst = df.groupby(["instrument"])["r"].agg(["mean", "count"]).round(3).reset_index().to_dict("records")
        win = lambda tr: [card(t, mkt) for t in tr if WINDOW[0].isoformat() <= str(t["row"].day) <= WINDOW[1].isoformat()]  # noqa: E731
        rep = {"model": best["label"], "col": col, "bar": bar, "choices": choices, "table": table, "errors": errors,
               "instruments": inst, "sessions": int(df["day"].nunique()), "cases": int(len(df)),
               "trades": win(books["main"]), "trades_forced": win(books["forced"]), "trades_buy": win(books["buy_forced"])}
        (OUT / "report.json").write_text(json.dumps(rep, default=str), encoding="utf-8")
        print(f"report written {time.time() - t0:.0f}s", flush=True)


if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else "simulate")
