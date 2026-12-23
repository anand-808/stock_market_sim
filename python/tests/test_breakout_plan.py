"""The breakout plan (optionselling/breakout_plan.py): its replay on small made-up days, and the numbers the page shows."""
import json
import re
from pathlib import Path

import numpy as np
import pandas as pd

from optionselling import breakout_plan as bp

HERE = Path(__file__).resolve().parents[1]
UI = HERE.parent / "rust" / "ui_static"
PLAN = bp.Plan(entry="break", trigger="day", valid=3, chase=0.5, stop=1.5, target=3.0, hold=10)


def end(days: list[tuple[float, float, float, float]]) -> pd.Series:
    """What becomes of a stock that closed at 990 with a high of 1,000 and an average day of 20: buy above 1,000."""
    idx = pd.bdate_range("2026-01-05", periods=len(days) + 1)
    bars = {"X": pd.DataFrame([(985, 1000, 980, 990), *days], columns=["open", "high", "low", "close"], index=idx, dtype=float)}
    rows = pd.DataFrame({"day": [idx[0]], "symbol": ["X"], "close": [990.0], "atr": [20.0], "up_day": [1000.0], "dn_day": [980.0], "up_high20": [1000.0], "dn_high20": [980.0]})
    return bp.replay(bp.tape(rows, bars, bars), 1, PLAN).iloc[0]


def test_a_plan_is_bought_past_its_price_and_ends_at_its_target_stop_or_time():
    flat = (1005, 1010, 1000, 1005)
    assert end([(995, 1008, 994, 1006), (1010, 1061, 1005, 1050), *[flat] * 10])["status"] == "target"
    assert end([(995, 1008, 994, 1006), (1000, 1002, 969, 975), *[flat] * 10])["status"] == "stop"
    assert end([(995, 1008, 994, 1006), *[flat] * 12])["status"] == "time"


def test_no_trade_when_it_opens_far_past_or_never_gets_there():
    quiet = (985, 995, 980, 990)
    assert end([(1015, 1030, 1012, 1020), *[quiet] * 12])["status"] == "late"
    assert end([quiet, quiet, quiet, (995, 1040, 990, 1030), *[quiet] * 10])["status"] == "waiting"


def test_the_page_shows_the_tests_numbers():
    s = json.loads((HERE / "reports" / "breakout_plan" / "summary.json").read_text(encoding="utf-8"))["chosen"]
    page = (UI / "plan.js").read_text(encoding="utf-8")
    shown = [[float(x) for x in t.split(",")] for t in re.findall(r"\[(20\d\d, [\d., ]+)\]", page)]
    want = [[y, round(k["pct"], 1), round(k["won"] * k["trades"]), k["trades"]] for y in (2024, 2025, 2026) for k in [s["scores"][str(y)]]]
    assert shown == want
    late = s["scores"]["2025-26"]
    assert f"{round(late['won'] * 100)} of 100" in page
    assert f"₹{round(-late['fall_r'] * 2.5) * 1000:,}" in page and "failed the reviewer" in page
    p = s["plan"]
    rust = (HERE.parent / "rust" / "crates" / "recorder" / "src" / "plan.rs").read_text(encoding="utf-8")
    for name, value in {"VALID": p["valid"], "CHASE": p["chase"], "STOP": p["stop"], "TARGET": p["target"], "HOLD": p["hold"]}.items():
        assert float(re.search(rf"const {name}: \w+ = ([\d.]+);", rust).group(1)) == value, name
