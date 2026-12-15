"""Trim data/lab/test_report.json (from tools/test_report.py) into the page's data.json."""
import json
import sys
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
out["book_free"] = rnd(r["book_free"])
out["book_buy"] = rnd(r["book_buy"])
out["registered"] = rnd(r["registered"])
out["multiday"] = rnd(r.get("multiday", {}))
_bt = HERE.parent.parent / "data" / "lab" / "btst" / "report.json"
out["btst"] = json.loads(_bt.read_text(encoding="utf-8")) if _bt.exists() else {}
out["errors"] = out["btst"].get("errors", []) + out["errors"]
_b2 = HERE.parent.parent / "data" / "lab" / "btst_v2" / "report.json"
out["btst_v2"] = {k: v for k, v in json.loads(_b2.read_text(encoding="utf-8")).items() if k not in ("trades", "trades_rules")} \
    if _b2.exists() else {}
out["profiles_v2"] = []
for _n in (2, 3, 4):                     # each profile with BTST v2, beside the original (tools/run_profiles.py v2)
    _p = HERE.parent.parent / "data" / "lab" / f"profile{_n}_v2.json"
    if _p.exists():
        _j = json.loads(_p.read_text(encoding="utf-8"))
        _name = {2: "Profile 2", 3: "Profile 3", 4: "Profile 4"}[_n]
        _strip = lambda x: {k: x[k] for k in ("n", "net", "won", "dd") if k in x}  # noqa: E731
        out["profiles_v2"].append({"n": _n, "name": _name,
                                   "v1": {"test": _strip(_j["v1"]["test"]), "sel": _strip(_j["v1"]["sel"]),
                                          "years": [{"year": y["year"], "n": y["n"], "net": y["net"]} for y in _j["v1"]["years"]]},
                                   "v2": {"test": _strip(_j["test"]), "sel": _strip(_j["sel"]),
                                          "years": [{"year": y["year"], "n": y["n"], "net": y["net"]} for y in _j["years"]]}})
_be = HERE.parent.parent / "data" / "lab" / "breakeven.json"
out["breakeven"] = json.loads(_be.read_text(encoding="utf-8")) if _be.exists() else {}
_pr = HERE.parent.parent / "data" / "lab" / "profiles.json"
out["profiles"] = rnd(json.loads(_pr.read_text(encoding="utf-8"))) if _pr.exists() else {}
sys.path.insert(0, str(HERE.parent.parent))
from optionselling.algo_profiles import PROFILES  # noqa: E402
out["profiles"]["saved"] = PROFILES
out["design"] = {k: v for k, v in r["design"].items() if k != "grid"}
(HERE / "data.json").write_text(json.dumps(out, separators=(",", ":")), encoding="utf-8")
print((HERE / "data.json").stat().st_size)
