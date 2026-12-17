"""The BTST v2 rework (tools/btst_v2_rework.py): 2026 never shapes the choice, and the late exits are re-booked."""

from __future__ import annotations

import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / "tools"))

import btst_v2_rework as rw  # noqa: E402


def test_the_choice_ignores_2026():
    d = rw.daily()
    t = rw.with_inputs(rw.trades(), d)
    first = rw.choose(t)
    # turn 2026 upside down: the rule chosen on 2021-2025 must not move
    flipped = t.assign(net=t.net.where(t.day <= rw.CHOOSE_END, -10 * t.net))
    assert rw.choose(flipped) == first
    # and each walk-forward pick uses only the years before it
    for w in rw.walk_forward(t):
        assert w["pick"] == rw.choose(t, upto=f"{w['year'] - 1}-12-31")


def test_inputs_use_only_what_was_known_before_the_entry():
    d = rw.daily()
    p = rw.inputs(d)
    day = d.index[300]
    # yesterday's close decides the 50-day reading; today's close does not
    d2 = d.copy()
    d2.loc[day, "close"] *= 1.5
    assert rw.inputs(d2).loc[day, "above50"] == p.loc[day, "above50"]
    assert rw.inputs(d2).loc[day, "ret20"] == p.loc[day, "ret20"]


def test_late_exits_rebooked_after_1527():
    late = rw.late_exits()
    assert {c["day"] for c in late} == {"2026-09-10", "2026-10-21"}
    for c in late:
        assert c["exit_ts"][:10] > c["day"] and c["exit_ts"][11:] in ("09:15", "09:30")
        assert c["was"]["exit_ts"][11:] == "15:29" and "estimated" in c
