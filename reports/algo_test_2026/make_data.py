"""Trim data/lab/test_report.json (from tools/test_report.py) into the page's data.json."""
import json
from pathlib import Path

HERE = Path(__file__).resolve().parent
r = json.loads((HERE.parents[1] / "data" / "lab" / "test_report.json").read_text(encoding="utf-8"))


def rnd(v, n=2):
    return round(v, n) if isinstance(v, float) else v


BOOK = ["rule", "style", "trade", "side", "signal_ts", "entry_ts", "exit_ts", "reason", "expiry", "strike", "kind",
        "spot_in", "spot_out", "prem_in", "prem_out", "stop", "target", "atr", "stop_atr", "target_r", "delta", "variant",
        "entry_why", "exit_why", "why_values", "real_share", "days_left", "lots", "qty", "book_net", "book_gross",
        "book_costs", "margin", "risk_rs", "reward_risk", "book_mfe", "book_mae", "mfe_prem", "mae_prem", "mfe_ts",
        "mae_ts", "spot_best", "spot_worst"]
SIG = ["rule", "trade", "side", "entry_ts", "exit_ts", "reason", "strike", "kind", "prem_in", "prem_out", "net", "mfe", "mae"]
out = {k: r[k] for k in ("built", "start", "end", "sessions", "limits", "nifty", "events", "skipped", "live_book",
                         "playbook", "credit", "errors", "recorded_until")}
out["book"] = [{k: rnd(t.get(k)) for k in BOOK} for t in r["book"]]
out["signals"] = [{k: rnd(t.get(k)) for k in SIG} for t in r["rule_trades"]]
(HERE / "data.json").write_text(json.dumps(out, separators=(",", ":")), encoding="utf-8")
print((HERE / "data.json").stat().st_size)
