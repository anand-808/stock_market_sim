"""BTST v2's own report page, laid out like the profile reports: the v2 model alone (one BTST a day, Rs 2.5 lakh,
2% risk, the bar the test chose), a calendar of the test with every day's trades, trade cards, year and month tables.

  python tools/btst_v2_report.py      # after tools/run_btst_v2_lab.py report -> reports/btst_v2/
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / "tools"))

import run_profiles as rp  # noqa: E402

from optionselling.algo_profiles import PROFILES  # noqa: E402

SEL = (rp.EARLY, "2026-08-07")
NAME = "BTST v2"
WHAT = "the BTST v2 model alone: in at 15:00-15:30, out by 09:30 the next session, one trade a day"


def main() -> None:
    from optionselling.strategy_lab import load_lab
    rep_v2 = json.loads((rp.LAB / "btst_v2" / "report.json").read_text(encoding="utf-8"))
    bar = float(rep_v2["bar"])
    lab = load_lab()
    trades = rp.btst_v2_pieces(lab, ["all"], bars=(bar,))[("all", bar)]
    P = rp.report([rp.combine(trades, 1, lo, hi) for lo, hi in rp.chunks(SEL)], SEL)
    first = rep_v2.get("first_btst_model") or {}
    R = json.loads((ROOT / "reports" / "algo_test_2026" / "data.json").read_text(encoding="utf-8"))
    profile = {
        "name": NAME, "capital": 250_000,
        "summary": "The BTST v2 model on its own: every day at 15:00, 15:15 and 15:25 it weighs 48 trades (Nifty up or "
                   "down x buy, sell, debit or credit spread x target 2, 3 or 4 times the stop x trailing or not) and "
                   "takes the first slot's best when it expects a profit; out by 09:30 the next session.",
        "pieces": {"btst": {"model": f"BTST v2 model, {rep_v2['model']} (walk-forward: each year fitted only on the "
                                     "years before it)", "bar_r": bar, "trades": "every instrument",
                            "what": "reads the market inputs of the first BTST model plus the last hour, 4-hour support "
                                    "and resistance zones, Fibonacci levels, US and Japan markets, scheduled events, "
                                    "crisis signs and streaks",
                            "exits": "stop half a daily ATR on Nifty, target 2-4R (trailing or not), whatever is open "
                                     "is closed at 09:30 the next session"}},
        "limits_text": "One BTST a day · risk at the stop at most 2% of capital · margin within capital",
    }
    others = [{"name": PROFILES[k]["name"], "net": PROFILES[k]["test"]["net"], "n": PROFILES[k]["test"]["trades"]}
              for k in sorted(PROFILES) if PROFILES[k].get("test")]
    if first:
        others.append({"name": "the first BTST model", "net": first["window"]["net"], "n": first["window"]["n"]})
    out = {"name": NAME, "profile": profile, "profile1": PROFILES[1], "others": others, "chosen": None, "grid_top": [],
           "alone": {}, "combos": 0, "min_buying": 0, "need_intraday": 0, "fixed_note": "", "base": None,
           "dd_cap": None, "sessions": R["sessions"], "events": R["events"], "capital": 250_000,
           "intro": f"{profile['summary']} From {SEL[0][:4]} to 7 Aug 2026 it made",
           **{k: P[k] for k in ("sel", "test", "periods", "trades", "all", "years")}}
    sys.path.insert(0, str(ROOT / "reports" / "profiles"))
    from make_data import rnd
    folder = ROOT / "reports" / "btst_v2"
    folder.mkdir(exist_ok=True)
    (folder / "data.json").write_text(json.dumps(rnd(out), separators=(",", ":"), default=str), encoding="utf-8")
    tpl = (ROOT / "reports" / "profiles" / "template.html").read_text(encoding="utf-8")
    (folder / "index.html").write_text(tpl.replace("__NAME__", NAME).replace("__WHAT__", WHAT), encoding="utf-8")
    print(f"{NAME}: test {P['test']['n']} trades {P['test']['net']:,}; {len(P['all'])} trades since {SEL[0][:4]}")


if __name__ == "__main__":
    main()
