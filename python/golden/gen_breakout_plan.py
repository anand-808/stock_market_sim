"""rust/golden/data/breakout_plan.json: past plans played out by optionselling/breakout_plan.py, for the Rust test
(rust/crates/recorder/tests/test_plan.rs). Needs the chart data and the forecaster's cache (tools/run_breakout_plan.py).

    python golden/gen_breakout_plan.py CHART CACHE"""
import json
import sys
from pathlib import Path

import numpy as np

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / "tools"))
import run_breakout_plan as rp  # noqa: E402
from optionselling import breakout_plan as bp  # noqa: E402

PLAN = bp.Plan("break", "day", 3, 0.5, 1.5, 3.0, 10)


def main(chart: Path, cache: Path) -> None:
    r = rp.Run(chart, cache)
    st, hr = r.prices()
    rows = r.rows()
    rows = rows[(rows["day"] >= "2024-06-01") & (rows["day"] < "2026-11-20") & rp.listed(rows, "up", 10, 0.0)]
    rows = rows.sample(230, random_state=4).sort_values(["day", "symbol"])
    out = []
    for kind, bars in (("daily", st), ("hourly", hr)):
        t = bp.tape(rows, st, bars, longest=13)
        x = bp.replay(t, 1, PLAN)
        for i in range(len(t.rows) if kind == "daily" else 70):
            row, ok = t.rows.iloc[i], t.s[i] <= 13
            days = st[row["symbol"]].index
            k = days.get_loc(row["day"])
            if x["status"][i] == "cut" or np.busday_count(days[k].date(), days[k + 13].date()) > 25:
                continue
            if any(a.dayofweek > 4 for a in days[k + 1:k + 14]) or (np.abs(t.h[i][ok] - row["up_day"]) < 0.006).any():
                continue     # a special Saturday session, which the desk's calendar has no rule for; a high that only touches the price
            f = lambda v: round(float(v), 2)  # noqa: E731
            res = x.iloc[i]
            out.append({"bars": kind, "symbol": row["symbol"], "list_day": days[k].date().isoformat(), "close": f(row["close"]), "atr": round(float(row["atr"]), 4), "buy": f(row["up_day"]),
                        "days": [d.date().isoformat() for d in days[k + 1:k + 14]], "s": t.s[i][ok].tolist(), "ohlc": [[f(a) for a in q] for q in zip(t.o[i][ok], t.h[i][ok], t.l[i][ok], t.c[i][ok])],
                        "status": res["status"], "entry": None if np.isnan(res["entry"]) else round(res["entry"], 4), "exit": None if np.isnan(res["exit"]) else round(res["exit"], 4)})
    p = ROOT.parent / "rust" / "golden" / "data" / "breakout_plan.json"
    p.write_text("[\n" + ",\n".join(json.dumps(o, separators=(",", ":")) for o in out) + "\n]\n")
    print(len(out), "plans,", p.stat().st_size // 1000, "KB")


if __name__ == "__main__":
    main(Path(sys.argv[1]), Path(sys.argv[2]))
