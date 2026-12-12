"""Phase 4 lab: every candidate trade since 2018 in every instrument and exit, and the trade model's predictions.

    python tools/run_trade_lab.py simulate     # candidates and outcomes -> data/lab/trade_lab/{cands,outcomes}.parquet
    python tools/run_trade_lab.py fit          # LightGBM and network predictions for the validation and test periods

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
import numpy as np  # noqa: E402
import pandas as pd  # noqa: E402

from optionselling import trade_lab as tl  # noqa: E402
from optionselling.strategy_lab import load_lab  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "data" / "lab" / "trade_lab"
FIRST = date(2018, 1, 1)
VALID = (date(2025, 1, 1), date(2026, 8, 7))
TEST = (date(2026, 8, 10), date(2026, 12, 11))


def main(stage: str) -> None:
    t0 = time.time()
    OUT.mkdir(parents=True, exist_ok=True)
    lab = load_lab()
    mkt = lab.mkt
    print(f"lab loaded {time.time() - t0:.0f}s", flush=True)
    if stage == "simulate":
        stops = tl.walk_forward_stops(ROOT / "data" / "lab")
        cands = tl.candidates(mkt, FIRST, TEST[1], stops)
        print(f"candidates {len(cands):,}: {cands.groupby('style').size().to_dict()}", flush=True)
        out = tl.simulate(mkt, lab.real_setup, cands)
        cands.to_parquet(OUT / "cands.parquet")
        out["expiry"] = out["expiry"].astype(str)
        out.to_parquet(OUT / "outcomes.parquet")
        print(f"outcomes {len(out):,} {time.time() - t0:.0f}s", flush=True)
    elif stage == "fit":
        cands = pd.read_parquet(OUT / "cands.parquet")
        out = pd.read_parquet(OUT / "outcomes.parquet")
        inputs = pd.read_parquet(ROOT / "data" / "model" / "inputs_full.parquet")
        assert len(inputs) == len(mkt.f) and inputs.index[0] == mkt.f.index[0], "inputs do not match the panel"
        X = tl.design(out, cands, inputs, mkt)
        ts = pd.Series(mkt.ts[cands.loc[out["cand"].to_numpy(), "i"].to_numpy()])
        day = ts.dt.date.to_numpy()
        y = out["r"].to_numpy(dtype=float)
        ok = np.isfinite(y)
        X, y, ts, day, out = X[ok].reset_index(drop=True), y[ok], ts[ok].reset_index(drop=True), day[ok], \
            out[ok].reset_index(drop=True)
        report = {}
        for name, (lo, hi), train_end in (("valid", VALID, VALID[0]), ("test", TEST, TEST[0])):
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
        out[out["period"].notna()].to_parquet(OUT / "predicted.parquet")
        (OUT / "fit.json").write_text(json.dumps(report, indent=1, default=str), encoding="utf-8")
        print(f"done {time.time() - t0:.0f}s", flush=True)


if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else "simulate")
