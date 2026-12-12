import numpy as np
import pandas as pd

from optionselling.algo_risk import RiskLimits
from optionselling.charges import DEFAULT_CHARGES
from optionselling.trade_lab import best_variants, legs_for, run_book


def test_legs_of_each_instrument():
    assert legs_for("buy", 1, 25000, 25000) == [(1, 25000, True)]
    assert legs_for("sell", 1, 25000, 25000) == [(-1, 25000, False)]                  # long view: sell the put
    assert legs_for("debit_spread", -1, 25000, 25000) == [(1, 25000, False), (-1, 24900.0, False)]
    assert legs_for("credit_spread", -1, 25000, 25000) == [(-1, 25000, True), (1, 25100.0, True)]


class _Mkt:
    def __init__(self):
        self.ts = np.arange(np.datetime64("2026-08-10T09:15"), np.datetime64("2026-08-14T15:30"), np.timedelta64(1, "m"))


def _minute(mkt, day, hhmm):
    return int(np.searchsorted(mkt.ts, np.datetime64(f"2026-08-{day:02d}T{hhmm}")))


def _rows(mkt, specs):
    cands, outs = [], []
    for c, (style, day, t_in, t_out, pred) in enumerate(specs):
        e, x = _minute(mkt, day, t_in), _minute(mkt, *t_out) if isinstance(t_out, tuple) else _minute(mkt, day, t_out)
        cands.append({"i": e - 1, "rule": "r", "side": 1, "style": style, "stop_atr": 1.0, "atr": 20.0})
        outs.append({"cand": c, "instrument": "buy", "risk": 650.0, "rr": 2.0, "margin_lot": 6500.0, "gross": 300.0,
                     "leg0": "+25000CE", "in0": 100.0, "out0": 104.6, "leg1": "", "in1": np.nan, "out1": np.nan,
                     "leg2": "", "in2": np.nan, "out2": np.nan, "leg3": "", "in3": np.nan, "out3": np.nan,
                     "entry_i": e, "exit_i": x, "last_i": x, "mfe": 400.0, "mae": -100.0, "p": pred})
    return pd.DataFrame(outs), pd.DataFrame(cands)


def test_book_keeps_the_user_limits():
    mkt = _Mkt()
    specs = [("intraday", 10, "09:31", "09:50", 0.5), ("intraday", 10, "10:01", "10:30", 0.5),
             ("swing", 10, "10:40", (13, "15:15"), 0.5),          # multi-day: counts in the 3, open for days
             ("intraday", 10, "11:01", "11:30", 0.5),             # 4th trade of the day: refused
             ("btst", 10, "15:21", (11, "15:15"), 0.5),           # BTST on top of the 3
             ("intraday", 11, "09:40", "10:00", 0.05),            # under the bar: waits
             ("swing", 11, "15:21", (14, "15:15"), 0.5),          # second multi-day while one is open: refused
             ("intraday", 11, "10:05", "10:20", 0.5)]             # next day, beside the open multi-day trade
    best, cands = _rows(mkt, specs)
    taken, log = run_book(best, cands, mkt, RiskLimits(), [], {"intraday": 0.2, "overnight": 0.2}, "p", DEFAULT_CHARGES)
    why = {c: (ok, w) for c, ok, w in log}
    assert [t["cand"] for t in taken] == [0, 1, 2, 4, 7]
    assert "3 trades today" in why[3][1]
    assert "under the 0.20R bar" in why[5][1]
    assert "multi-day position is already open" in why[6][1]
    t = taken[0]
    assert t["lots"] == 3 and t["qty"] == 195                    # Rs 2,500 / Rs 650 a lot
    assert t["book_net"] < t["book_gross"] == 900.0


def test_best_variant_per_signal():
    df = pd.DataFrame({"cand": [0, 0, 1, 1], "p": [0.1, 0.4, -0.2, np.nan], "instrument": ["buy", "sell", "buy", "sell"]})
    b = best_variants(df, "p")
    assert list(b["instrument"]) == ["sell", "buy"]
