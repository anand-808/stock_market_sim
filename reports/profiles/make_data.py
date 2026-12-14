"""Test report pages for the profiles: python reports/profiles/make_data.py [1] [2] [3] [4] [2v] [3v] [4v]
(after tools/run_profiles.py; "Nv" = the profile with BTST v2, after tools/run_profiles.py v2).
Writes reports/profileN/ or reports/profileN_v2/ (index.html from template.html, data.json)."""

from __future__ import annotations

import json
import math
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
sys.path.insert(0, str(ROOT))

from optionselling.algo_profiles import PROFILES  # noqa: E402

SOURCES = {1: "profile1.json", 2: "profiles.json", 3: "profile3.json", 4: "profile4.json"}
WHAT = {1: "the intraday trade model inside the user's limits",
        2: "multi-day strategy model plus BTST model, every instrument",
        3: "hedged trades only with option buying: spreads, iron condors and butterflies, bought options",
        4: "Profile 2 with intraday trades and more multi-day positions added"}
FIXED_NOTE = {4: "(Profile 2's multi-day and BTST settings kept; which intraday trades to add, how picky, how many "
                 "multi-day positions open at once and how many trades a day)"}


def rnd(v):
    if isinstance(v, float):
        return round(v, 2) if math.isfinite(v) else None
    if isinstance(v, dict):
        return {k: rnd(x) for k, x in v.items()}
    if isinstance(v, (list, tuple)):
        return [rnd(x) for x in v]
    return v


def main(which) -> None:
    lab = ROOT / "data" / "lab"
    R = json.loads((ROOT / "reports" / "algo_test_2026" / "data.json").read_text(encoding="utf-8"))
    tpl = (HERE / "template.html").read_text(encoding="utf-8")
    for key in which:
        n, v2 = int(str(key).rstrip("v")), str(key).endswith("v")
        P = json.loads((lab / (f"profile{n}_v2.json" if v2 else SOURCES[n])).read_text(encoding="utf-8"))
        name = PROFILES[n]["name"] + (" · BTST v2" if v2 else "")
        others = [{"name": PROFILES[k]["name"], "net": PROFILES[k]["test"]["net"], "n": PROFILES[k]["test"]["trades"]}
                  for k in sorted(PROFILES) if k != n and PROFILES[k].get("test")]
        prof = PROFILES[n]
        if v2 and "btst" in prof.get("pieces", {}):
            prof = dict(prof, pieces=dict(prof["pieces"], btst=dict(
                prof["pieces"]["btst"], model="BTST v2 model, MLP",
                what="the best choice at 15:00, 15:15 or 15:25 (first slot that clears the bar), reading the last hour, "
                     "4-hour support and resistance zones, Fibonacci levels, global markets, events and streaks",
                exits="stop half a daily ATR on Nifty, target 2-4R, out by 09:30 the next session")))
        out = {"name": name, "profile": prof, "v1": P.get("v1"), "btst_model": P.get("btst_model", "BTST"), "profile1": PROFILES[1], "others": others,
               **{k: P[k] for k in ("chosen", "sel", "test", "periods", "alone", "grid_top", "combos", "trades", "all",
                                    "years")},
               "min_buying": P.get("min_buying", 0), "need_intraday": P.get("need_intraday", 0),
               "fixed_note": FIXED_NOTE.get(n, ""), "base": P.get("base"), "dd_cap": P.get("dd_cap"), "sessions": R["sessions"], "events": R["events"], "capital": 250000}
        folder = ROOT / "reports" / (f"profile{n}_v2" if v2 else f"profile{n}")
        folder.mkdir(exist_ok=True)
        (folder / "data.json").write_text(json.dumps(rnd(out), separators=(",", ":"), default=str), encoding="utf-8")
        what = WHAT[n] + ("; its BTST trades from BTST v2 (entry 15:00-15:30, out by 09:30 next session), every "
                          "other setting as chosen" if v2 else "")
        (folder / "index.html").write_text(tpl.replace("__NAME__", name).replace("__WHAT__", what),
                                           encoding="utf-8")
        print(f"{name}: {len(out['trades'])} test trades, {len(out['all'])} in all")


if __name__ == "__main__":
    main(sys.argv[1:] or ["1", "2", "3", "4"])
