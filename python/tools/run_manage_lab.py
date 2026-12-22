"""Exits and position adjustments against today's, on the same trades (points 16 and 17 of the 22 Dec 2026 plan).

    python tools/run_manage_lab.py replays --tape nifty_5m.npz --out DIR      every policy on the replayed trades
    python tools/run_manage_lab.py books --tape nifty_5m.npz --trades review_trades.json --out DIR

The tape is Nifty in five-minute bars with India VIX (`tools/build_manage_tape.py`). Trades: the multi-day book as
exported by run_multiday_tune.py, and the structures it trades most opened on every session (`replay_specs`).
Policies are listed before any result is read; settings are chosen on trades up to 2024 and 2025-26 is read once.
"""
from __future__ import annotations

import argparse
import json
import sys
import time
from multiprocessing import Pool
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

import numpy as np  # noqa: E402

from optionselling import manage_lab as mg  # noqa: E402
from optionselling.trained import history_bars  # noqa: E402

POLICIES = {
    "today": None,
    # 17: new exits
    "half at +0.5R": mg.half_at(0.5), "half at +1R": mg.half_at(1.0), "half at +1.5R": mg.half_at(1.5),
    "cost at +0.75R": mg.cost_at(0.75), "cost at +1R": mg.cost_at(1.0), "cost at +1.25R": mg.cost_at(1.25),
    **{f"close before breaks, tail > {x:g}R": mg.night(x, "exit", True) for x in (0.0, 1.5, 2.0, 3.0, 4.0)},
    **{f"close before nights, tail > {x:g}R": mg.night(x, "exit") for x in (1.5, 2.0, 3.0, 4.0)},
    # 16: adjustments
    **{f"wings for nights, tail > {x:g}R": mg.night(x, "wings") for x in (1.5, 2.0, 3.0, 4.0)},
    "wings for breaks, tail > 2R": mg.night(2.0, "wings", True),
    **{f"wings {n} strikes at -{x:g}R": mg.tested(x, "wings", n) for x in (0.4, 0.6) for n in (2, 4)},
    **{f"roll {n} strikes at -{x:g}R": mg.tested(x, "roll", n) for x in (0.4, 0.6) for n in (2, 4)},
}
CHOSEN = ("cost at +1.25R", "close before breaks, tail > 2R", "roll 4 strikes at -0.4R")      # on trades up to 2024
LATE = {f"late: {n}": mg.late(POLICIES[n]) for n in CHOSEN}
_G: dict = {}


def _init(tape, late=False):
    _G["policies"] = {"today": None, **LATE} if late else POLICIES
    _G["tape"], _G["pr"], _G["gaps"] = mg.Tape.load(tape), mg.Pricer(), mg.Gaps(history_bars())


def _one(spec):
    try:
        t = mg.Trade(spec, _G["tape"], _G["pr"], _G["gaps"])
    except ValueError as err:
        return {"skip": str(err)}
    out = {"day": spec.day.isoformat(), "key": spec.key, "slot": spec.slot, "lots": spec.lots, "kind": t.kind, "risk": t.risk,
           "margin": spec.margin, "entry_tail": round(t.entry_tail(), 3), "recorded": spec.recorded.get("net")}
    for name, p in _G["policies"].items():
        r = t.run(p() if name.startswith("late: ") else p)
        out[name] = [round(r["net"], 1), round(r["charges"], 1), round(r["slippage"], 1), r["reason"], r["exit_day"], r["bar"],
                     len(r["actions"]), len(r["refused"]), round(r["mae"], 1)]
    return out


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("job", choices=("replays", "books"))
    ap.add_argument("--tape", required=True)
    ap.add_argument("--trades")
    ap.add_argument("--out", required=True)
    ap.add_argument("--late", action="store_true", help="only the chosen rules, each decision one bar later")
    ap.add_argument("--workers", type=int, default=4)
    a = ap.parse_args()
    t0 = time.time()
    tape, pr = mg.Tape.load(a.tape), mg.Pricer()
    jobs = {"replays": mg.replay_specs(tape, pr)} if a.job == "replays" else {
        n: mg.book_specs(a.trades, tape, n) for n in ("Profile 5", "Profiles 2 and 4")}
    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    with Pool(a.workers, _init, (a.tape, a.late)) as pool:
        for name, specs in jobs.items():
            rows = pool.map(_one, specs, chunksize=16)
            ok = [r for r in rows if "skip" not in r]
            f = out / f"{'late_' if a.late else ''}{name.lower().replace(' ', '_')}.json"
            f.write_text(json.dumps(ok), encoding="utf-8")
            print(f"{name}: {len(ok)} of {len(specs)} trades, {time.time() - t0:.0f}s -> {f}", flush=True)


if __name__ == "__main__":
    np.seterr(all="ignore")
    main()
