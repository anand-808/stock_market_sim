"""Data for the Profile 2 test report: python reports/profile2/make_data.py (after tools/run_profiles.py)."""

from __future__ import annotations

import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
sys.path.insert(0, str(ROOT))

from optionselling.algo_profiles import PROFILES  # noqa: E402


def rnd(v):
    if isinstance(v, float):
        return round(v, 2)
    if isinstance(v, dict):
        return {k: rnd(x) for k, x in v.items()}
    if isinstance(v, list):
        return [rnd(x) for x in v]
    return v


def main() -> None:
    P = json.loads((ROOT / "data" / "lab" / "profiles.json").read_text(encoding="utf-8"))
    R = json.loads((ROOT / "reports" / "algo_test_2026" / "data.json").read_text(encoding="utf-8"))
    out = {"profile": PROFILES[2], "profile1": PROFILES[1], "chosen": P["chosen"], "sel": P["sel"], "test": P["test"],
           "periods": P["periods"], "alone": P["alone"], "grid_top": P["grid_top"], "combos": P["combos"],
           "trades": P["trades"], "all": P["all"], "sessions": R["sessions"], "events": R["events"],
           "nifty": R.get("nifty"), "capital": 250000}
    (HERE / "data.json").write_text(json.dumps(rnd(out), separators=(",", ":"), default=str), encoding="utf-8")
    print("written", len(out["trades"]), "test trades,", len(out["all"]), "in all")


if __name__ == "__main__":
    main()
