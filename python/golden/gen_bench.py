"""Golden data for the weekly model check: rust/golden/data/bench.json, made by optionselling/benchmarks.py.

    python golden/gen_bench.py

Made-up predictions (a fixed seed): every kind of benchmark, live and replayed rows of the same day, two versions, one
trade in several books, few results, and each mark.
"""
from __future__ import annotations

import json
import random
import sys
from datetime import date, timedelta
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from optionselling import benchmarks as bm  # noqa: E402

OUT = ROOT.parent / "rust" / "golden" / "data" / "bench.json"
COLUMNS = ("id", "day", "made_at", "source", "version", "target", "label", "value", "actual", "baseline", "inside")
METRICS = ("closer", "chance_closer", "vol_closer", "held", "lean", "apart", "mean_r", "ranking")


def rows_for(metric: str, rng: random.Random, days: int, worse_from: int) -> list[dict]:
    out, start = [], date(2025, 1, 1)
    for i in range(days):
        day = (start + timedelta(days=i)).isoformat()
        for k in range(rng.randint(1, 2)):
            bad = 3.0 if i >= worse_from else 1.0
            r = {"id": len(out) + 1, "day": day, "made_at": f"{day}T10:{k:02d}:00+05:30", "source": "replay", "version": "a",
                 "target": "t", "label": rng.choice(["stressed", "calm", "trending"]), "value": 0.0, "actual": 0.0, "baseline": None, "inside": None}
            if metric == "chance_closer":
                p = rng.uniform(0.1, 0.6)
                r.update(value=p if bad == 1 else 1 - p, actual=float(rng.random() < p), baseline=0.35)
            elif metric in ("mean_r", "ranking"):
                r.update(target="trade_r", value=round(rng.uniform(-0.5, 0.8), 2), actual=rng.gauss(0.2 if bad == 1 else -1.0, 1.2))
            else:
                x = rng.uniform(8, 22)
                said = x * rng.uniform(0.8, 1.25) * (0.5 if bad > 1 else 1)
                r.update(value=said, actual=x * (2.0 if r["label"] == "stressed" and metric == "apart" else 1.0), inside=int(abs(said - x) < 3))
                r["baseline"] = x * rng.uniform(0.6, 1.5) if rng.random() < 0.9 else None
            r = {k: (round(v, 3) if isinstance(v, float) else v) for k, v in r.items()}
            out.append(r)
            if rng.random() < 0.2:
                out.append({**r, "id": len(out) + 1, "source": "live", "value": round(r["value"] * 1.01, 3)})
            if rng.random() < 0.1:
                out.append({**r, "id": -len(out), "version": "old"})
            if r["target"] == "trade_r" and rng.random() < 0.2:
                out.append({**r, "id": len(out) + 1, "made_at": r["made_at"][:17] + "40+05:30"})
    out[rng.randrange(len(out))]["actual"] = None
    return out


def main() -> None:
    rng = random.Random(22)
    cases = []
    for metric in METRICS:
        for days, worse, count, own in ((200, 160, "days", False), (15, 999, "days", False), (230, 999, "results", True)):
            rows = rows_for(metric, rng, days, worse)
            b = {"metric": metric, "group": "stressed", "window": 40, "least": 20, "count": count}
            if own:
                b["reference"] = {"kind": "own"}
            use = bm.usable(rows, ["t", "trade_r"])
            early = use[:len(use) * 2 // 3]
            refs = [None] if own else [None, bm.usual(early, b)]
            if metric == "mean_r":
                refs.append(bm.usual_trades([r["actual"] for r in early], (early[0]["day"], early[-1]["day"])))
            checks = [{"reference": ref, "before": before, "check": bm.check(use, b, ref, {"under_floor": before})} for ref in refs for before in (False, True)]
            cases.append({"bench": b, "rows": [[r[k] for k in COLUMNS] for r in rows], "usable": [r["id"] for r in use], "checks": checks,
                          "stretches": [[d, bm.rounded(v, 9)] for d, v in bm.stretches(use, b, bm.STEP)]})
    OUT.write_text(json.dumps({"columns": COLUMNS, "cases": cases}, separators=(",", ":")) + "\n")
    states = sorted({c["check"]["state"] for x in cases for c in x["checks"]})
    print(f"{len(cases)} cases, states {states}, {OUT.stat().st_size // 1024} KB")


if __name__ == "__main__":
    main()
