"""One trade model for the five traded indices, tuned for each (optionselling/index_family.py).

    python tools/run_index_family.py cases            # every index's trades, one process per index and contract
    python tools/run_index_family.py fit              # alone / shared / tuned models, walk-forward by year
    python tools/run_index_family.py report           # books, the strategy reviewer and the before-and-after table
    python tools/run_index_family.py all [--quick]    # the three in order

Real closing chains are used where <data-root>/<key>/premium/<key>_fo_eod.csv exists (Nifty: <data-root>/premium/
nifty_fo_eod*.csv), stand-in prices elsewhere, and each file says which. --stand-in ignores the chains, for a run that
can be compared with one from a machine without them. Writes data/lab/index_family/ and reports/index_family/.
Nothing here touches the live models, the broker or a server.
"""
from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import time
from dataclasses import replace
from datetime import date
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
import pandas as pd  # noqa: E402

OUT = ROOT / "data" / "lab" / "index_family"
HOME_DATA = Path.home() / "Downloads" / "optionselling_training_data"


def chain_files(key: str, root: Path) -> list[Path]:
    if key == "nifty":
        found = [root / "premium" / f"nifty_fo_eod{s}.csv" for s in ("_2015_2023", "")]
    else:
        found = [root / key / "premium" / f"{key}_fo_eod{s}.csv" for s in ("_2015_2023", "")]
        found += [root / "premium" / f"{key}_fo_eod{s}.csv" for s in ("_2015_2023", "")] if key == "banknifty" else []
    return [p for p in found if p.exists()]


def one_cases(a) -> None:
    """The child process: OPTIONSELLING_UNDERLYING is set, so ACTIVE is the index."""
    from optionselling import index_family as fam
    from optionselling import multiday_lab as ml
    from optionselling.config import DEFAULT
    from optionselling.minute_store import MinuteStore
    from optionselling.trained import history_bars
    from optionselling.underlyings import ACTIVE as U
    from optionselling.underlyings import ALL
    sys.path.insert(0, str(ROOT / "tools"))
    from run_multiday_lab import events
    t0 = time.time()
    store = MinuteStore()
    minutes = store.load(U.minute_series, start="2019-01-01") if store.path(U.minute_series).exists() else None
    bars = fam.bars_1520(history_bars(U.history_csv), minutes)
    days = [date.fromisoformat(b["day"]) for b in bars]
    est, src = fam.estimator()
    cfg = replace(DEFAULT, unit_multiple=U.lot)
    files = [] if a.stand_in else chain_files(U.key, a.data_root)
    if files:
        ml.NEAR_DAYS = 40
        prices = fam.RealChains(bars, days, est, cfg, ml.load_chains(files, fam.START))
    else:
        prices = fam.StandIn(bars, days, est, cfg)
    if a.contract == fam.FAMILY[U.key].trade:            # the trades that settle, on the contract it would trade
        from optionselling import index_density as den
        panel = pd.concat([den.panel(k, history_bars(u.history_csv)) for k, u in ALL.items()], ignore_index=True)
        first = max(2021, int(a.start[:4]))
        models = {y: den.fit(panel, f"{y}-01-01") for y in range(first, days[-1].year + 1)}
        st = fam.settled_cases(a.contract, prices, models, den.panel(U.key, bars), date(first, 1, 1))
        OUT.mkdir(parents=True, exist_ok=True)
        st.to_parquet(OUT / f"settle_{U.key}.parquet")
        print(f"{U.key} {a.contract}: {len(st):,} trades held to settlement", flush=True)
    df = fam.cases(a.contract, prices, events(), start=date.fromisoformat(a.start))
    OUT.mkdir(parents=True, exist_ok=True)
    df.attrs.clear()
    df.to_parquet(OUT / f"cases_{U.key}_{a.contract}.parquet")
    print(f"{U.key} {a.contract}: {len(df):,} trades on {df['day'].nunique() if len(df) else 0} sessions "
          f"{df['day'].min() if len(df) else ''} .. {df['day'].max() if len(df) else ''}, "
          f"{'real chains' if files else 'stand-in prices (' + src + ' estimator)'}, decided at "
          f"{'15:20' if minutes is not None else 'the close (no minute bars here)'}, {time.time() - t0:.0f}s", flush=True)


def run_cases(a) -> None:
    from optionselling.index_family import FAMILY
    jobs = [(k, c) for k, f in FAMILY.items() for c in f.contracts]
    if a.quick:
        jobs = [j for j in jobs if j[0] in ("nifty", "finnifty")]
    running, failed = [], []
    while jobs or running:
        while jobs and len(running) < a.workers:
            k, c = jobs.pop(0)
            env = {**os.environ, "OPTIONSELLING_UNDERLYING": k, "OMP_NUM_THREADS": "1", "OPENBLAS_NUM_THREADS": "1"}
            cmd = [sys.executable, __file__, "one", "--contract", c, "--start", a.start, "--data-root", str(a.data_root)]
            running.append((k, c, subprocess.Popen(cmd + (["--stand-in"] if a.stand_in else []) + (["--quick"] if a.quick else []), env=env, cwd=ROOT)))
        time.sleep(0.5)
        for r in [r for r in running if r[2].poll() is not None]:
            running.remove(r)
            if r[2].returncode:
                failed.append(f"{r[0]} {r[1]}")
    if failed:
        sys.exit(f"failed: {', '.join(failed)}")


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("stage", choices=("cases", "one", "fit", "report", "all"))
    ap.add_argument("--contract", default="near")
    ap.add_argument("--start", default="2019-03-01")
    ap.add_argument("--data-root", type=Path, default=HOME_DATA)
    ap.add_argument("--stand-in", action="store_true", help="ignore the real chains")
    ap.add_argument("--workers", type=int, default=max(1, min(4, (os.cpu_count() or 2) - 1)))
    ap.add_argument("--quick", action="store_true", help="a short run on two indices, to see that everything works")
    a = ap.parse_args()
    dest = ROOT / "reports" / "index_family"
    if a.quick:
        global OUT
        OUT = OUT.with_name("index_family_quick")      # never over the full run
        dest, a.start = OUT / "report", max(a.start, "2024-06-01")
    if a.stage == "one":
        return one_cases(a)
    if a.stage in ("cases", "all"):
        run_cases(a)
    if a.stage in ("fit", "all"):
        import index_family_fit as iff
        iff.fit(OUT, quick=a.quick)
    if a.stage in ("report", "all"):
        import index_family_fit as iff
        iff.report(OUT, dest)


if __name__ == "__main__":
    main()
