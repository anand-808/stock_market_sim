"""Test report pages for Profiles 2 and 3: python reports/profiles/make_data.py [2] [3]
(after tools/run_profiles.py). Writes reports/profile2/ and reports/profile3/ (index.html from template.html, data.json)."""

from __future__ import annotations

import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
sys.path.insert(0, str(ROOT))

from optionselling.algo_profiles import PROFILES  # noqa: E402

SOURCES = {2: "profiles.json", 3: "profile3.json"}
WHAT = {2: "multi-day strategy model plus BTST model, every instrument",
        3: "hedged trades only with option buying: spreads, iron condors and butterflies, bought options"}


def rnd(v):
    if isinstance(v, float):
        return round(v, 2)
    if isinstance(v, dict):
        return {k: rnd(x) for k, x in v.items()}
    if isinstance(v, (list, tuple)):
        return [rnd(x) for x in v]
    return v


def main(which) -> None:
    lab = ROOT / "data" / "lab"
    R = json.loads((ROOT / "reports" / "algo_test_2026" / "data.json").read_text(encoding="utf-8"))
    tpl = (HERE / "template.html").read_text(encoding="utf-8")
    for n in which:
        P = json.loads((lab / SOURCES[n]).read_text(encoding="utf-8"))
        others = [{"name": PROFILES[k]["name"], "net": PROFILES[k]["test"]["net"], "n": PROFILES[k]["test"]["trades"]}
                  for k in sorted(PROFILES) if k != n]
        out = {"name": PROFILES[n]["name"], "profile": PROFILES[n], "profile1": PROFILES[1], "others": others,
               **{k: P[k] for k in ("chosen", "sel", "test", "periods", "alone", "grid_top", "combos", "trades", "all")},
               "min_buying": P.get("min_buying", 0), "sessions": R["sessions"], "events": R["events"], "capital": 250000}
        folder = ROOT / "reports" / f"profile{n}"
        folder.mkdir(exist_ok=True)
        (folder / "data.json").write_text(json.dumps(rnd(out), separators=(",", ":"), default=str), encoding="utf-8")
        (folder / "index.html").write_text(tpl.replace("__NAME__", PROFILES[n]["name"]).replace("__WHAT__", WHAT[n]),
                                           encoding="utf-8")
        print(f"profile {n}: {len(out['trades'])} test trades, {len(out['all'])} in all")


if __name__ == "__main__":
    main([int(a) for a in sys.argv[1:]] or [2, 3])
