"""tools/btst_v2_rework.py: its day inputs use nothing from the trade's own day after the open."""
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "tools"))

import btst_v2_rework as rw  # noqa: E402


def test_inputs_do_not_see_the_days_close_or_later():
    rows = rw.daily()[:400]
    day = rows[300]["day"]
    before = rw.features(rows)[day]
    changed = [dict(r) for r in rows]
    for r in changed[300:]:
        r["close"] *= 1.05                 # the day's own close and everything after it
    for r in changed[301:]:
        r["open"] *= 0.95
        r["vix"] += 3
    assert rw.features(changed)[day] == before


def test_lag_moves_every_input_one_day_back():
    rows = rw.daily()[:400]
    assert rw.features(rows, lag=1)[rows[300]["day"]] == rw.features(rows)[rows[299]["day"]]
