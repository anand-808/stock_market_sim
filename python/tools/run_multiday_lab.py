"""Phase 4.6: build the multi-day strategy cases and the walk-forward trade model.

  python tools/run_multiday_lab.py simulate   # every registered strategy at 09:20, 11:00, 13:00 and the close since March 2019
  python tools/run_multiday_lab.py fit        # LightGBM + MLP, walk-forward by year (2021 to 2026)
"""

from __future__ import annotations

import sys
import time
from dataclasses import replace
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
from optionselling.underlyings import ACTIVE as _UNDERLYING  # noqa: E402

LAB_DIR = _UNDERLYING.lab_dir   # data/lab for Nifty, data/lab/banknifty for Bank Nifty

import pandas as pd  # noqa: E402

from optionselling.config import DEFAULT  # noqa: E402

from optionselling import multiday_lab as ml  # noqa: E402

OUT = LAB_DIR / "multiday"
CFG = replace(DEFAULT, unit_multiple=_UNDERLYING.lot)   # today's lot (Nifty 65, Bank Nifty 30) for every year
# Nifty: premium/; any other index: <key>/premium/ (banknifty/premium, finnifty/premium, ...; tools/build_new_indices.py)
CHAINS = Path(__import__("os").environ.get("OPTIONSELLING_CHAINS_DIR") or
              Path.home() / "Downloads" / "optionselling_training_data" /
              ("premium" if _UNDERLYING.is_nifty else f"{_UNDERLYING.key}/premium"))
FO = _UNDERLYING.fo_symbol.lower()   # nifty_fo_eod*.csv / banknifty_fo_eod*.csv


def events():
    ev = pd.read_csv(ROOT / "optionselling" / "trained" / "events_history.csv")

    class E:
        def __init__(self, d, imp):
            from datetime import date
            self.day, self.importance = date.fromisoformat(d), imp
    return [E(r.day, int(r.importance)) for r in ev.itertuples()]


def main(stage: str) -> None:
    from optionselling.trained import history_bars
    t0 = time.time()
    OUT.mkdir(parents=True, exist_ok=True)
    bars = history_bars()
    if stage == "simulate":
        files = [p for p in (CHAINS / f"{FO}_fo_eod_2015_2023.csv", CHAINS / f"{FO}_fo_eod.csv") if p.exists()]
        if not files:
            raise SystemExit(f"no {FO}_fo_eod*.csv in {CHAINS}")
        df = ml.load_chains(files)
        print(f"chains: {len(df):,} rows, {df['day'].nunique()} sessions {time.time() - t0:.0f}s", flush=True)
        frames = ml._frames(df, {b["day"]: b for b in bars})
        del df
        print(f"frames {len(frames)} {time.time() - t0:.0f}s", flush=True)
        from optionselling.strategy_lab import load_lab
        lab = load_lab(start="2019-01-01", with_recorded=False)
        print(f"minutes {len(lab.mkt.ts):,} {time.time() - t0:.0f}s", flush=True)
        minutes = ml.IntradayEntries(lab.mkt, lab.setup.prices.surfaces, CFG)
        cases = ml.simulate(bars, frames, events(), cfg=CFG, minutes=minutes)
        cases.to_parquet(OUT / "cases.parquet")
        print(f"cases: {len(cases):,} over {cases['day'].nunique()} sessions {time.time() - t0:.0f}s", flush=True)
        print(cases.groupby(["slot", "family"])[["r", "r_pess", "r_exp"]].mean().round(3), flush=True)
    elif stage == "fit":
        cases = pd.read_parquet(OUT / "cases.parquet")
        pred = ml.walk_forward(cases)
        pred.to_parquet(OUT / "predicted.parquet")
        pd.Series({str(k): v for k, v in pred.attrs["importance"].items()}).to_json(OUT / "importance.json")
        print(f"fit done {time.time() - t0:.0f}s", flush=True)
    elif stage == "final":                   # the live desk's model: fitted on everything, exported for numpy
        import numpy as np
        from datetime import date
        from optionselling import live_models as lm
        from optionselling.trade_lab import fit_final
        cases = pd.read_parquet(OUT / "cases.parquet")
        train_end = date(2026, 12, 12)
        cases = cases[pd.to_datetime(cases["expiry"]).dt.date < train_end].reset_index(drop=True)
        X = cases[list(ml.FEATURES)].astype(float)
        fit = fit_final(X, cases["r_pess"].to_numpy(), cases["day"], train_end, 250, lgbm=False,
                        dl_seeds=(7, 11, 13, 17, 19))
        model = lm.export_mlp(fit["dl"], list(ml.FEATURES), "multiday", {
            "model": "multi-day strategy network (p_dl), 5 seeds averaged", "trained_until": str(train_end),
            "rows": int(len(X)), "keys": ml.KEYS})
        sample = X.sample(min(5000, len(X)), random_state=1).to_numpy(dtype=np.float32)
        ref = np.mean([p(sample) for p in fit["dl"]], axis=0)
        diff = np.abs(model.predict(sample) - ref)
        print(f"multiday exported: numpy vs PyTorch max diff {diff.max():.2e}", flush=True)
        assert diff.max() < 1e-3
    elif stage == "fit_oi":                  # the same with the open interest features (optionselling/oi_features.py)
        from optionselling import oi_features as oif
        cases = pd.read_parquet(OUT / "cases.parquet")
        oi = pd.read_parquet(LAB_DIR / "oi_features.parquet")
        lag = (cases["slot"] != "close").astype(int).to_numpy()     # before the close: the previous session's OI
        add = oif.attach(cases["day"], oi, lag)
        add.index = cases.index
        cases = pd.concat([cases, add], axis=1)
        pred = ml.walk_forward(cases, extra=oif.OI_FEATURES)
        pred.to_parquet(OUT / "predicted_oi.parquet")
        pd.Series({str(k): v for k, v in pred.attrs["importance"].items()}).to_json(OUT / "importance_oi.json")
        print(f"fit_oi done {time.time() - t0:.0f}s", flush=True)


if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else "simulate")
