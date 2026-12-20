"""Fit the option estimator (ATM IV and smile tables) and the chain surfaces for the active underlying.

    $env:OPTIONSELLING_UNDERLYING = "banknifty"
    python tools/fit_option_estimator.py <fo_eod.csv> [<fo_eod_older.csv> ...] [--holdout 2026-01-01]

Fits on every closing chain before --holdout, scores the held-out days (model alone, and anchored on the
previous close's surface, the way the backtester prices), then refits on everything and writes
trained/<underlying>/option_estimator.json (with the validation) and the surfaces Parquet the labs read.
"""
from __future__ import annotations

import argparse
import sys
from datetime import date
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

import pandas as pd  # noqa: E402

from optionselling.option_estimator import (ChainSurfaces, TradingClock, calibrate, load_eod_chain,  # noqa: E402
                                            validate, validate_anchored)
from optionselling.underlyings import ACTIVE  # noqa: E402


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("eod", nargs="+")
    ap.add_argument("--holdout", default="2026-01-01")
    args = ap.parse_args()
    clock = TradingClock.from_store()
    eod = pd.concat([load_eod_chain(p, ACTIVE.history_csv, clock) for p in args.eod], ignore_index=True)
    eod = eod.drop_duplicates(["day", "expiry", "strike", "kind"]).reset_index(drop=True)
    print(f"{ACTIVE.name}: {len(eod):,} option rows, {eod['day'].nunique()} days "
          f"{eod['day'].min().date()} .. {eod['day'].max().date()}", flush=True)
    hold = date.fromisoformat(args.holdout)
    est_h, _ = calibrate(eod, until=hold)
    surf_h = ChainSurfaces.build(est_h, eod, clock=clock)
    v_model = validate(est_h, eod, since=hold)
    v_anch = validate_anchored(surf_h, eod, since=hold)
    print("held-out model only:", v_model, flush=True)
    print("held-out anchored:", v_anch, flush=True)
    est, otm = calibrate(eod)
    est.trained_on = {**est.trained_on, "days": int(eod["day"].nunique()), "from": str(eod["day"].min().date()),
                      "to": str(eod["day"].max().date()), "chains": int(eod[["day", "expiry"]].drop_duplicates().shape[0]),
                      "otm_rows": int(len(otm)), "underlying": ACTIVE.key}
    est.validation = {f"held_out_{hold.year}": {"model_only": v_model, "anchored": v_anch}}
    path = ACTIVE.trained_dir / "option_estimator.json"
    est.save(path)
    surf = ChainSurfaces.build(est, eod, clock=clock)
    ACTIVE.surfaces.parent.mkdir(parents=True, exist_ok=True)
    surf.save(ACTIVE.surfaces)
    print(f"saved {path} and {ACTIVE.surfaces} ({len(surf.surfaces)} surfaces)")


if __name__ == "__main__":
    main()
