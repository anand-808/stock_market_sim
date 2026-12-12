import json
from datetime import date
from types import SimpleNamespace as NS

import numpy as np
import pandas as pd

from optionselling import multiday_lab as ml
from optionselling.model import Kind

EXP = date(2026, 8, 13)


def straddle(side=1):
    legs = [NS(kind=Kind.UPPER, strike=24000.0, expiry=EXP, side=side, units=1, entry=100.0),
            NS(kind=Kind.LOWER, strike=24000.0, expiry=EXP, side=side, units=1, entry=100.0)]
    return NS(legs=legs, multiple=65)


def test_intraday_extremes_pair_calls_and_puts_with_the_same_move():
    # (open, high, low, close) per leg; a long straddle's worst moment is not both legs at their lows
    px = {("2026-08-12", 24000.0, "CE"): (100.0, 160.0, 60.0, 120.0),
          ("2026-08-12", 24000.0, "PE"): (100.0, 150.0, 50.0, 80.0)}
    px = {(EXP.isoformat(), k[1], k[2]): v for k, v in px.items()}
    b = straddle(+1)
    day = date(2026, 8, 12)
    assert ml._value(b, day, 24000.0, px, 3) == 65 * (20 - 20)
    # Nifty up: call 160, put 50 -> +10; Nifty down: call 60, put 150 -> +10; never 60 + 50
    assert ml._value(b, day, 24000.0, px, -1) == 65 * 10
    s = straddle(-1)
    assert ml._value(s, day, 24000.0, px, -1) == -65 * 10
    assert ml._value(b, day, 24000.0, {}, 3) is None
    # on expiry day the close is the intrinsic value
    assert ml._value(b, EXP, 24100.0, {}, 3) == 65 * (100 - 200)


def cases():
    rows = []
    for i, (day, xd, p, gross) in enumerate([("2026-01-01", "2026-01-05", 0.5, 4000.0), ("2026-01-02", "2026-01-06", 0.9, 9000.0),
                                             ("2026-01-05", "2026-01-08", 0.3, -2000.0), ("2026-01-07", "2026-01-09", -0.2, 1.0)]):
        rows.append({"day": day, "exit_day": xd, "exit_day_pess": xd, "expiry": xd, "key": "long_call", "family": "buying",
                     "p": p, "risk": 2000.0, "target": 4000.0, "costs": 100.0, "capital": 4000.0, "gross": gross,
                     "gross_pess": gross, "gross_exp": gross, "exit": "target", "exit_pess": "target", "held": 2,
                     "legs_json": json.dumps([]), "legs_pess_json": json.dumps([]), "spot": 1.0, "exit_spot": 1.0,
                     "exit_spot_pess": 1.0, "held_pess": 2, "max_loss": -4000.0, "vix": 12.0, "ret5_z": 0.0, "d_rsi14": 50.0,
                     "d_ema_gap": 0.0, "d_bb_rank": 0.5, "d_donchian": 0.5, "d_ma50_gap": 0.0,
                     **{f"{c}{v}": x for v in ("_be10", ml.BOOK_VARIANT)
                        for c, x in (("gross", gross), ("exit", "target"), ("held", 2), ("exit_day", xd))}})
    return pd.DataFrame(rows)


def test_book_one_position_at_a_time_and_bar():
    tr = ml.run_book(cases(), "p", bar=0.0)
    assert [t["day"] for t in tr] == ["2026-01-01", "2026-01-05"]      # 2 Jan skipped: 1 Jan still open; 7 Jan below bar
    assert tr[0]["lots"] == 2                                            # 2% of 2.5L / 2,000 risk
    assert tr[0]["net"] == 2 * (4000 - 100)
    free = ml.run_book(cases(), "p", bar=0.0, one_at_a_time=False)
    assert [t["day"] for t in free] == ["2026-01-01", "2026-01-02", "2026-01-05"]
    s = ml.summary(tr)
    assert s["n"] == 2 and np.isclose(s["net"], 7800 - 4200) and s["dd"] == -4200
    lo, mid, hi = ml.bootstrap(tr)
    assert lo <= mid <= hi


def test_losses_stop_at_the_most_the_structure_can_lose_and_the_gap_cap():
    df = cases().assign(gross_exp=-9000.0, gross_pess=-12000.0, max_loss=[-4000.0, -4000.0, -9000.0, -np.inf])
    c = ml.clean(df)
    assert c["gross_pess"].tolist()[:3] == [-4000.0, -4000.0, -9000.0]
    assert c["gross_pess"].iloc[3] == -12000.0                          # open-ended: nothing to clamp at
    assert c["gap_ok"].tolist() == [True, True, False, False]          # 2,000 risk: at most 2R = 4,000
    assert np.isclose(c["r_pess"].iloc[0], (-4000 - 100) / 2000)


def test_book_takes_the_first_entry_time_of_a_day_that_clears_the_bar():
    base = cases().iloc[[0]]
    day = pd.concat([base.assign(slot="0920", p=-0.1, gross=1.0), base.assign(slot="1100", p=0.2, gross=500.0),
                     base.assign(slot="1300", p=0.8, gross=900.0), base.assign(slot="close", p=0.9, gross=950.0)])
    day = day.assign(**{"gross" + ml.BOOK_VARIANT: day["gross"]})
    tr = ml.run_book(day, "p", bar=0.0)
    assert [t["slot"] for t in tr] == ["1100"]       # 09:20 below the bar; later times not known at 11:00, then busy
    again = pd.concat([day, cases().iloc[[2]].assign(slot="0920", day="2026-01-05"),
                       cases().iloc[[2]].assign(slot="close", day="2026-01-05", p=0.4)])
    again = again.assign(**{"gross" + ml.BOOK_VARIANT: again["gross"]})
    days = [(t["day"], t["slot"]) for t in ml.run_book(again, "p", bar=0.0)]
    assert days == [("2026-01-01", "1100"), ("2026-01-05", "close")]   # the first closes 5 Jan: only that close
