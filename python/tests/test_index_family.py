"""One model for the index family: exits, costs, the move forecast and the real-chain path."""
import math
import os
import subprocess
import sys
from pathlib import Path

import numpy as np
import pandas as pd
import pytest

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "tools"))

from optionselling import index_density as den  # noqa: E402
from optionselling import index_family as fam  # noqa: E402
from optionselling.trained import history_bars  # noqa: E402
from optionselling.underlyings import ALL  # noqa: E402


class _Leg:
    def __init__(self, side, entry):
        self.side, self.units, self.entry = side, 1, entry


class _B:
    multiple = 10

    def __init__(self, *legs):
        self.legs = [_Leg(*x) for x in legs]


def path(*days):
    """days of (open, high, low, 15:20) for one bought option."""
    return np.array(days, float)[:, :, None]


def test_exits():
    b = _B((1, 100.0))                       # 10 options bought at 100: risk 200, target 400
    out = fam.manage(b, path((100, 110, 95, 105), (100, 150, 100, 145)), 200, 400)
    assert (out["exit"], out["gross"], out["held"]) == ("expiry", 450.0, 2)
    out = fam.manage(b, path((100, 101, 70, 90), (90, 90, 90, 90)), 200, 400)
    assert (out["exit"], round(out["gross"])) == ("stop", -220)             # a tenth of the risk past the level
    out = fam.manage(b, path((60, 101, 55, 90), (90, 90, 90, 90)), 200, 400)
    assert (out["exit"], out["gross"]) == ("stop", -400.0)                  # opened through it: the open
    out = fam.manage(b, path((100, 141, 99, 141), (100, 100, 100, 100)), 200, 400)
    assert (out["exit"], out["held"]) == ("target", 1)
    out = fam.manage(b, path((100, 131, 99, 131), (120, 120, 95, 110), (0, 0, 0, 0)), 200, 400)
    assert (out["exit"], round(out["gross"])) == ("breakeven", -20)


def test_spread_costs_follow_the_index():
    b = _B((1, 250.0))
    nifty, fin = fam.quoted_cost(b, "nifty")[1], fam.quoted_cost(b, "finnifty")[1]
    assert nifty == pytest.approx(2 * 10 * 0.75) and fin == pytest.approx(2 * 10 * 3.25)


def test_the_forecast_never_sees_later_moves():
    """Changing every price from 2024 on leaves a model for 2024 as it was."""
    keys = ("nifty", "finnifty", "midcpnifty")
    bars = {k: history_bars(ALL[k].history_csv) for k in keys}
    a = den.fit(pd.concat([den.panel(k, bars[k]) for k in keys], ignore_index=True), "2024-01-01")
    bent = {k: [dict(b, close=b["close"] * (1.5 if b["day"] >= "2024" else 1.0)) for b in bars[k]] for k in keys}
    b = den.fit(pd.concat([den.panel(k, bent[k]) for k in keys], ignore_index=True), "2024-01-01")
    assert np.allclose(a.coef["shared"], b.coef["shared"]) and np.allclose(a.z[5], b.z[5])
    x = den.panel("midcpnifty", bars["midcpnifty"]).tail(5)
    assert np.isfinite(a.vol("shared", "midcpnifty", x)).all() and (a.vol("shared", "midcpnifty", x) < 1).all()


def test_expected_payoff_of_a_butterfly():
    legs = [(1, "CE", 90.0), (-2, "CE", 100.0), (1, "CE", 110.0)]
    v = den.expected_payoff(legs, 100.0, np.log([0.8, 0.95, 1.0, 1.05, 1.2]))
    assert np.allclose(v, [0, 5, 10, 5, 0])


REAL = """
import sys
from dataclasses import replace
from datetime import date
import pandas as pd
from optionselling import index_family as fam, multiday_lab as ml
from optionselling.config import DEFAULT
from optionselling.trained import history_bars
from optionselling.underlyings import ACTIVE as U
bars = fam.bars_1520(history_bars(U.history_csv), None)
days = [date.fromisoformat(b["day"]) for b in bars]
est, _ = fam.estimator()
cfg = replace(DEFAULT, unit_multiple=U.lot)
sim = fam.StandIn(bars, days, est, cfg)
start = date(2026, 10, 1)
cal = [e for e in fam.monthly_only(fam.index_calendar(days)) if start <= e <= days[-1]]
rows = []
for t, d in enumerate(days):
    if d < start:
        continue
    e = next((x for x in cal if x >= d), None)
    if e is None:
        continue
    fr = sim.frame(t, e)
    if fr is None:
        continue
    for r in fr.rows:
        rows.append(dict(day=d.isoformat(), instrument="OPT", expiry=e.isoformat(), strike=r.strike,
                         kind="CE" if r.kind.value == "U" else "PE", open=r.ltp, high=r.ltp * 1.05, low=r.ltp * 0.95, close=r.ltp,
                         settle=r.ltp, contracts=100))
pd.DataFrame(rows).to_csv(sys.argv[1], index=False)
ml.NEAR_DAYS = 40
real = fam.RealChains(bars, days, est, cfg, ml.load_chains([sys.argv[1]], start))
a, b = fam.cases("monthly", sim, start=start), fam.cases("monthly", real, start=start)
m = a.merge(b, on=["day", "key"], suffixes=("", "_real"))
print(len(a), len(b), len(m), bool(b["real"].all()), float((m["risk"] / m["risk_real"] - 1).abs().median()),
      float((m["exit"] == m["exit_real"]).mean()))
"""


def test_real_chains_read_like_the_stand_in(tmp_path):
    """The exchange's file, made here from the stand-in's own closes, gives the same trades."""
    env = {**os.environ, "OPTIONSELLING_UNDERLYING": "finnifty"}
    out = subprocess.run([sys.executable, "-c", REAL, str(tmp_path / "chain.csv")], cwd=ROOT, env=env, capture_output=True, text=True)
    assert out.returncode == 0, out.stderr[-2000:]
    n_sim, n_real, both, real, risk, same = out.stdout.split()
    assert int(n_real) > 0.8 * int(n_sim) > 50 and real == "True"
    assert float(risk) < 0.03 and float(same) > 0.6 and math.isfinite(float(risk))


def test_next_50_is_left_out_of_trading():
    from optionselling.underlyings import NIFTYNXT50, NOT_TRADED, SENSEX, require_traded
    assert set(NOT_TRADED) == {"niftynxt50"} and set(fam.FAMILY) == set(ALL) - set(NOT_TRADED)
    require_traded(SENSEX)
    with pytest.raises(SystemExit, match="left out of trading"):
        require_traded(NIFTYNXT50)
    folder = NIFTYNXT50.trained_dir              # what the desk's algos would need; with neither they take no trade
    assert not (folder / "algo_playbook.json").exists() and not (folder / "algo_models").exists()
    env = {**os.environ, "OPTIONSELLING_UNDERLYING": "niftynxt50"}
    out = subprocess.run([sys.executable, str(ROOT / "tools" / "export_playbook.py")], cwd=ROOT, env=env, capture_output=True, text=True)
    assert out.returncode == 1 and "left out of trading" in out.stderr and not (folder / "algo_playbook.json").exists()
