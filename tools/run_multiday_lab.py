"""Phase 4.6: build the multi-day strategy cases and the walk-forward trade model.

  python tools/run_multiday_lab.py simulate   # every registered strategy at every close since March 2019
  python tools/run_multiday_lab.py fit        # LightGBM + MLP, walk-forward by year (2021 to 2026)
"""

from __future__ import annotations

import sys
import time
from dataclasses import replace
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

import pandas as pd  # noqa: E402

from optionselling.config import DEFAULT  # noqa: E402

from optionselling import multiday_lab as ml  # noqa: E402

OUT = ROOT / "data" / "lab" / "multiday"
CFG = replace(DEFAULT, unit_multiple=65)      # Nifty's lot now (the lab's rupees use it for every year)
CHAINS = Path.home() / "Downloads" / "optionselling_training_data" / "premium"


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
        df = ml.load_chains([CHAINS / "nifty_fo_eod_2015_2023.csv", CHAINS / "nifty_fo_eod.csv"])
        print(f"chains: {len(df):,} rows, {df['day'].nunique()} sessions {time.time() - t0:.0f}s", flush=True)
        frames = ml._frames(df, {b["day"]: b for b in bars})
        del df
        print(f"frames {len(frames)} {time.time() - t0:.0f}s", flush=True)
        cases = ml.simulate(bars, frames, events(), cfg=CFG)
        cases.to_parquet(OUT / "cases.parquet")
        print(f"cases: {len(cases):,} over {cases['day'].nunique()} sessions {time.time() - t0:.0f}s", flush=True)
        print(cases.groupby("family")[["r", "r_pess", "r_exp"]].mean().round(3), flush=True)
    elif stage == "fit":
        cases = pd.read_parquet(OUT / "cases.parquet")
        pred = ml.walk_forward(cases)
        pred.to_parquet(OUT / "predicted.parquet")
        pd.Series({str(k): v for k, v in pred.attrs["importance"].items()}).to_json(OUT / "importance.json")
        print(f"fit done {time.time() - t0:.0f}s", flush=True)


if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else "simulate")
