"""Trim data/lab/test_report.json (from tools/test_report.py) into the page's data.json."""
import json
from pathlib import Path

HERE = Path(__file__).resolve().parent
r = json.loads((HERE.parents[1] / "data" / "lab" / "test_report.json").read_text(encoding="utf-8"))


def rnd(v):
    if isinstance(v, float):
        return round(v, 2)
    if isinstance(v, list):
        return [rnd(x) for x in v]
    if isinstance(v, dict):
        return {k: rnd(x) for k, x in v.items()}
    return v


out = {k: r[k] for k in ("built", "start", "end", "sessions", "limits", "nifty", "events", "credit", "errors",
                         "recorded_until", "signals_by_day")}
out["book"] = rnd(r["book"])
out["book_zero"] = rnd(r["book_zero"])
out["design"] = {k: v for k, v in r["design"].items() if k != "grid"}
(HERE / "data.json").write_text(json.dumps(out, separators=(",", ":")), encoding="utf-8")
print((HERE / "data.json").stat().st_size)
