"""Fit the stock models on everything up to today and write them as the desk reads them.

    python tools/export_stock_models.py --chart-dir ~/Downloads/optionselling_training_data/chart --cache data/lab/stocks

Needs tools/train_stock_forecaster.py's cache (panel, candidates). Writes trained/stocks/:
  forecast_<head>.npz/.json   the forecaster's five heads (LightGBM trees), with the usual breakout rate as `base`
  picker_rank.npz/.json       the picker's learned ranking
and rust/golden/data/stock_forecaster.json: made-up candles with the inputs, forecasts, lists, ranking and roll-up Python
gets from them, which the Rust port must match.
"""
from __future__ import annotations

import argparse
import json
import sys
from datetime import date
from pathlib import Path

import numpy as np
import pandas as pd

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from optionselling import index_rollup as ru  # noqa: E402
from optionselling import live_models as lm  # noqa: E402
from optionselling import market_data as md  # noqa: E402
from optionselling import picker_rank as pr  # noqa: E402
from optionselling import stock_forecaster as sf  # noqa: E402

DEST = sf.STOCKS
GOLD = ROOT.parent / "rust" / "golden" / "data" / "stock_forecaster.json"


def export(cache: Path, thin: int = 2) -> None:
    p = pd.read_parquet(cache / "panel.parquet")
    feats = sf.inputs(p)
    days = np.sort(p["day"].unique())
    pos = p["day"].map(pd.Series(np.arange(len(days)), index=days))
    tr = p[(pos % thin == 0) & p["y_up"].notna()]
    models = sf.fit(tr, feats)
    recent = p[p["day"] >= p["day"].max() - pd.DateOffset(years=5)]
    base = {"p_up": float(recent["y_up"].mean()), "p_dn": float(recent["y_dn"].mean())}
    info = {"made": date.today().isoformat(), "trained_to": str(tr["day"].max().date()), "rows": len(tr),
            "stocks": int(tr["symbol"].nunique()), "big_normal_days": sf.BIG, "horizon_sessions": sf.HORIZON}
    for h, m in models.items():
        lm.export_tree(m, feats, f"forecast_{h}", {**info, "head": h, "sigmoid": h.startswith("p_"), "base": base.get(h)}, DEST)
    c = pd.read_parquet(cache / "candidates.parquet")
    c = c[c["r"].notna()]
    lm.export_tree(pr.fit(c, pr.features()), pr.features(), "picker_rank",
                   {**info, "head": "picker_rank", "rows": len(c), "trained_to": str(c["day"].max().date())}, DEST)


def made_up(seed: int, days: pd.DatetimeIndex, price: float, vol: float, volume: float) -> pd.DataFrame:
    rng = np.random.default_rng(seed)
    n = len(days)
    r = rng.normal(0.0004, vol, n)
    v = volume * np.exp(rng.normal(0, 0.35, n))
    for i in rng.choice(np.arange(100, n), 5, replace=False):       # results-like days
        r[i], v[i] = rng.choice([-1, 1]) * 4.5 * vol, volume * 4
    c = price * np.exp(np.cumsum(r))
    o = np.r_[price, c[:-1]] * np.exp(rng.normal(0, vol / 4, n))
    h, lo = np.maximum(o, c) * np.exp(rng.uniform(0, vol / 2, n)), np.minimum(o, c) * np.exp(-rng.uniform(0, vol / 2, n))
    d = pd.DataFrame({"open": o, "high": h, "low": lo, "close": c, "volume": v}, index=days)
    return pd.DataFrame({k: d[k].map(lambda x: float(f"{x:.7g}")) for k in d}, index=days)


def golden(seed: int = 11) -> None:
    days = pd.bdate_range(end="2026-12-18", periods=460, name="day")
    names = ["HDFCBANK", "ICICIBANK", "SBIN", "AXISBANK", "KOTAKBANK", "INFY", "TCS", "WIPRO", "HCLTECH", "LT", "RELIANCE", "NEWCO"]
    stocks = {s: made_up(i + seed, days, 200 + 150 * i, 0.012 + 0.001 * i, 2e6 + 1e6 * i) for i, s in enumerate(names)}
    stocks["NEWCO"] = stocks["NEWCO"].iloc[-150:]                    # listed five months ago
    k = stocks["LT"].index[200]                                      # a 1:2 split left in the prices
    stocks["LT"].loc[:k, ["open", "high", "low", "close"]] *= 2
    stocks["LT"].loc[:k, "volume"] /= 2
    stocks["WIPRO"] = stocks["WIPRO"].drop(stocks["WIPRO"].index[[300, 455]])     # two missing sessions
    nifty = made_up(5, days, 24000, 0.008, 1e6).drop(days[[310]])
    vix = pd.Series([float(f"{x:.5g}") for x in 14 + np.cumsum(np.random.default_rng(6).normal(0, 0.3, len(days))).clip(-4, 8)], index=days)
    vix = vix.drop(days[[454, 459]])
    p = sf.panel({s: sf.join_breaks(d) for s, d in stocks.items()}, nifty, vix)
    p = p[p["day"] == days[-1]].reset_index(drop=True)
    feats = sf.inputs(p)
    heads = {}
    for h in sf.HEADS:
        m = lm.load(f"forecast_{h}", DEST)
        x = m.predict(p[m.features].to_numpy(np.float32).astype(np.float64))
        heads[h] = 1 / (1 + np.exp(-x)) if h.startswith("p_") else x
        base = m.meta.get("base")
        if base:
            p[f"base_{h[2:]}"] = base
    p = p.assign(**heads)
    fo = set(names) - {"HCLTECH", "TCS"}
    c = pr.candidates(p.assign(r_up=0.0, r_dn=0.0, cost_r=sf.COST * p["close"] / p["atr"]))
    rk = lm.load("picker_rank", DEST)
    c["score"] = rk.predict(c[rk.features].to_numpy(np.float32).astype(np.float64)) if len(c) else []
    best = pr.top(c, c["score"], 99)
    w = pd.DataFrame([{s: 1.0 + i for i, s in enumerate(names)}], index=[days[-1]])
    w = w / w.sum(axis=1).iloc[0]
    roll = ru.columns(p, w).iloc[0]
    num = lambda x: None if not np.isfinite(x) else float(x)  # noqa: E731
    p = p.copy()
    two = sf.lists(p, fo)
    if min(len(two["up"]), len(two["down"]), len(best) // 2) < 2:       # made-up days with too little to compare
        return golden(seed + 100)
    out = {
        "stocks": {s: [[t.date().isoformat(), *map(float, r)] for t, r in zip(d.index, d.to_numpy())] for s, d in stocks.items()},
        "nifty": [[t.date().isoformat(), float(x)] for t, x in nifty["close"].items()],
        "vix": [[t.date().isoformat(), float(x)] for t, x in vix.items()],
        "inputs": {r["symbol"]: {f: num(r[f]) for f in feats} for _, r in p.iterrows()},
        "forecasts": {r["symbol"]: {h: float(r[h]) for h in sf.HEADS} for _, r in p.iterrows()},
        "no_fo": ["HCLTECH", "TCS"], "lists": two,
        "rank": [{"symbol": r["symbol"], "side": int(r["side"]), "score": float(r["score"])} for _, r in best.iterrows()],
        "weights": {s: float(w.iloc[0][s]) for s in names}, "rollup": {k[3:]: float(v) for k, v in roll.items() if k != "ru_results"},
    }
    GOLD.write_text(json.dumps(out))
    print(f"golden: {len(p)} stocks, {len(out['lists']['up'])} up, {len(out['lists']['down'])} down, {len(best)} ranked")


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--chart-dir", type=Path, default=md.DEFAULT_DIR)
    ap.add_argument("--cache", type=Path, default=ROOT / "data" / "lab" / "stocks")
    ap.add_argument("--golden-only", action="store_true")
    a = ap.parse_args(argv)
    if not a.golden_only:
        export(a.cache)
    golden()
    for f in sorted(DEST.glob("*.npz")):
        print(f"{f.name}: {f.stat().st_size / 1e6:.2f} MB")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
