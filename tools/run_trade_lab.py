"""Phase 4 lab: every candidate trade since 2018 in every instrument and exit, and the trade model's predictions.

    python tools/run_trade_lab.py simulate     # candidates and outcomes -> data/lab/trade_lab/{cands,outcomes}.parquet
    python tools/run_trade_lab.py fit          # LightGBM and network predictions for the validation and test periods
    python tools/run_trade_lab.py years        # the same, walk-forward for each of 2021-2024 (predicted_years.parquet)

Validation: models fitted on data before 2025 predict 2025-01-01 to 2026-08-07; the thresholds are chosen there.
Test: models fitted on data before 2026-08-10 predict 10 Aug to 11 Dec 2026, which nothing above has seen.
"""
from __future__ import annotations

import json
import sys
import time
from datetime import date
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from optionselling.underlyings import ACTIVE as _UNDERLYING  # noqa: E402

LAB_DIR = _UNDERLYING.lab_dir   # data/lab for Nifty, data/lab/banknifty for Bank Nifty
MODEL_DIR = _UNDERLYING.model_dir
import numpy as np  # noqa: E402
import pandas as pd  # noqa: E402

from optionselling import trade_lab as tl  # noqa: E402
from optionselling.strategy_lab import load_lab  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
OUT = LAB_DIR / "trade_lab"
FIRST = date(2018, 1, 1)
VALID = (date(2025, 1, 1), date(2026, 8, 7))
TEST = (date(2026, 8, 10), date(2026, 12, 11))
YEARS = (2021, 2022, 2023, 2024)        # walk-forward years before the validation period (each fitted on the years before)


def main(stage: str) -> None:
    t0 = time.time()
    OUT.mkdir(parents=True, exist_ok=True)
    lab = load_lab()
    mkt = lab.mkt
    print(f"lab loaded {time.time() - t0:.0f}s", flush=True)
    if stage in ("simulate", "simulate_px"):     # simulate_px: the same, written beside (with the option-price exits)
        stops = tl.walk_forward_stops(LAB_DIR)
        cands = tl.candidates(mkt, FIRST, TEST[1], stops)
        print(f"candidates {len(cands):,}: {cands.groupby('style').size().to_dict()}", flush=True)
        out = tl.simulate(mkt, lab.real_setup, cands)
        if stage == "simulate":
            cands.to_parquet(OUT / "cands.parquet")
        out["expiry"] = out["expiry"].astype(str)
        out.to_parquet(OUT / ("outcomes.parquet" if stage == "simulate" else "outcomes_px.parquet"))
        print(f"outcomes {len(out):,} {time.time() - t0:.0f}s", flush=True)
    elif stage == "final":                   # the live desk's model: fitted on everything, exported for numpy
        from optionselling import live_models as lm
        cands = pd.read_parquet(OUT / "cands.parquet")
        out = pd.read_parquet(OUT / "outcomes.parquet")
        inputs = pd.read_parquet(MODEL_DIR / "inputs_full.parquet")
        X = tl.design(out, cands, inputs, mkt)
        ts = pd.Series(mkt.ts[cands.loc[out["cand"].to_numpy(), "i"].to_numpy()])
        y = out["r"].to_numpy(dtype=float)
        ok = np.isfinite(y)
        X, y, ts = X[ok].reset_index(drop=True), y[ok], ts[ok].reset_index(drop=True)
        train_end = date(2026, 12, 12)
        fit = tl.fit_final(X, y, ts, train_end, 365, lgbm=True)
        stops = {k: v.get(max(v)) for k, v in tl.walk_forward_stops(LAB_DIR).items()}
        model = lm.export_tree(fit["lgbm"], list(X.columns), "intraday", {
            "model": "trade lab LightGBM (p_lgbm)", "trained_until": str(train_end), "rows": int(len(X)),
            "rounds": fit["rounds"], "stops": stops})
        sample = X.sample(min(5000, len(X)), random_state=1)
        diff = np.abs(model.predict(sample.to_numpy()) - fit["lgbm"].predict(sample))
        print(f"intraday exported: {model.meta['trees']} trees, numpy vs LightGBM max diff {diff.max():.2e}", flush=True)
        assert diff.max() < 1e-6
    elif stage in ("fit", "years", "fit_oi", "years_oi"):
        with_oi = stage.endswith("_oi")
        stage = stage.removesuffix("_oi")
        cands = pd.read_parquet(OUT / "cands.parquet")
        out = pd.read_parquet(OUT / "outcomes.parquet")
        inputs = pd.read_parquet(MODEL_DIR / "inputs_full.parquet")
        assert len(inputs) == len(mkt.f) and inputs.index[0] == mkt.f.index[0], "inputs do not match the panel"
        X = tl.design(out, cands, inputs, mkt)
        ts = pd.Series(mkt.ts[cands.loc[out["cand"].to_numpy(), "i"].to_numpy()])
        if with_oi:                          # open interest: the previous session's, the session's own from 15:15
            from optionselling import oi_features as oif
            oi = pd.read_parquet(LAB_DIR / "oi_features.parquet")
            lag = ((ts.dt.hour * 60 + ts.dt.minute) < 15 * 60 + 15).astype(int).to_numpy()
            X = pd.concat([X, oif.attach(ts.dt.date, oi, lag).astype("float32")], axis=1)
        day = ts.dt.date.to_numpy()
        y = out["r"].to_numpy(dtype=float)
        ok = np.isfinite(y)
        X, y, ts, day, out = X[ok].reset_index(drop=True), y[ok], ts[ok].reset_index(drop=True), day[ok], \
            out[ok].reset_index(drop=True)
        report = {}
        periods = (("valid", VALID, VALID[0]), ("test", TEST, TEST[0])) if stage == "fit" else \
            tuple((str(y), (date(y, 1, 1), date(y, 12, 31)), date(y, 1, 1)) for y in YEARS)
        for name, (lo, hi), train_end in periods:
            mask = (day >= lo) & (day <= hi)
            pr = tl.fit_predict(X, y, ts, train_end, 365, mask)
            for kind in ("lgbm", "dl"):
                col = f"p_{kind}"
                if col not in out:
                    out[col] = np.nan
                out.loc[mask, col] = pr[kind]
            out.loc[mask, "period"] = name
            report[name] = {"importance": pr["importance"]}
            print(f"{name}: fitted {time.time() - t0:.0f}s", flush=True)
        out["day"] = day
        sfx = "_oi" if with_oi else ""
        name = ("predicted" if stage == "fit" else "predicted_years") + sfx + ".parquet"
        out[out["period"].notna()].to_parquet(OUT / name)
        (OUT / (("fit" if stage == "fit" else "fit_years") + sfx + ".json")).write_text(json.dumps(report, indent=1, default=str),
                                                                             encoding="utf-8")
        print(f"done {time.time() - t0:.0f}s", flush=True)


if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else "simulate")
