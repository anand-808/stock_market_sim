"""The new indices' training plumbing: the ranker follows each index's own expiries and test years, and the laptop
tool turns the ranker's walk-forward picks into a strategy reviewer result."""
import json
import os
import subprocess
import sys
from pathlib import Path

import numpy as np
import pytest

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "tools"))

import build_new_indices as bni  # noqa: E402
from optionselling import live_models, reviewer, underlyings  # noqa: E402

PROBE = """
from datetime import date, timedelta
from optionselling import ranker
days, d = [], date(2026, 12, 1)
while d <= date(2027, 2, 26):
    if d.weekday() < 5:
        days.append(d)
    d += timedelta(days=1)
t = days.index(date(2026, 12, 17))
print(ranker.FIRST_TEST_YEAR, days[ranker.expiry_index(days, t)].isoformat())
"""


def probe(key):
    env = {**os.environ, "OPTIONSELLING_UNDERLYING": key}
    out = subprocess.run([sys.executable, "-c", PROBE], cwd=ROOT, env=env, capture_output=True, text=True, check=True)
    year, expiry = out.stdout.split()
    return int(year), expiry


def test_ranker_uses_each_index_calendar():
    assert probe("sensex") == (2024, "2026-12-24")          # weekly Thursday, the next one after the 17th
    assert probe("finnifty")[0] == 2022
    # monthly last Tuesday (no expiries.csv shipped yet): December's is the 29th
    assert probe("midcpnifty") == (2023, "2026-12-29")
    assert probe("nifty")[0] == 2014 and probe("banknifty")[0] == 2017


def test_ranker_picks_become_a_reviewer_result():
    u = underlyings.get("finnifty")
    days = [f"{y}-0{m}-1{d}" for y in (2022, 2023, 2024, 2025) for m in range(1, 7) for d in range(0, 8)]
    picks = {"day": days, "pick": ["short_strangle" if i % 3 else "" for i in range(len(days))],
             "model_gate": [0.004 if i % 3 else 0.0 for i in range(len(days))]}
    res = bni.ranker_result(u, picks, "real", {})
    assert len(res["trades"]) == sum(1 for p in picks["pick"] if p)
    assert res["trades"][0]["net"] == 0.004 * bni.CAPITAL
    assert res["periods"]["test"][0] == "2024-01-01" and res["periods"]["choose"][1] == "2023-12-31"
    rv = reviewer.review(res, bootstrap_runs=200)
    assert rv["verdict"] in ("pass", "warn", "incomplete", "fail")
    json.dumps(rv, default=float)


@pytest.mark.parametrize("key", ["banknifty", "sensex", "finnifty", "midcpnifty"])
def test_every_traded_index_has_the_models_profiles_1_to_5_use(key):
    """Intraday, BTST, BTST v2 and multi-day load, score rows and were fitted on the index's own history."""
    u = underlyings.ALL[key]
    folder = u.trained_dir / "algo_models"
    names = ["intraday", "btst", "btst_v2", "multiday"]
    other = live_models.load("btst_v2", folder).meta.get("average_with")
    for name in names + ([other] if other else []):
        m = live_models.load(name, folder)
        assert m is not None, (key, name)
        X = np.random.default_rng(1).normal(size=(50, len(m.features))).astype(np.float32)
        p = m.predict(X)
        assert np.isfinite(p).all() and p.std() > 0, (key, name)
        nifty = live_models.load(name, underlyings.NIFTY.trained_dir / "algo_models")
        if nifty is not None and nifty.features == m.features:
            assert not np.allclose(nifty.predict(X), p), (key, name)      # not a copy of Nifty's
    assert (u.trained_dir / "option_estimator.json").exists()             # strikes and prices for the paper trades
