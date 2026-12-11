"""The server's numpy rule signals must be the backtests' pandas signals, bar for bar.

On 12 years of real minutes they differ at one bar (30 Jul 2021 10:19, where the close equals VWAP to the last
digit and pandas' compensated sum rounds the other way); on these synthetic bars they must agree exactly."""
import numpy as np

from optionselling import npcore, nprules
from optionselling.indicators import feature_frame
from optionselling.rules import starter_rules
from test_indicators import minute_bars


def test_rule_signals_match_pandas():
    m1 = minute_bars(days=130, seed=11)
    f = feature_frame(m1, None)
    b = npcore.Bars(m1.index.values, m1.open.values, m1.high.values, m1.low.values, m1.close.values)
    p = npcore.feature_panel(b, None)
    seen = 0
    for r in starter_rules():
        lp = r.long_when(f).fillna(False).to_numpy(bool)
        sp = r.short_when(f).fillna(False).to_numpy(bool)
        ln, sn = nprules.SIGNALS[r.name](p, b)
        assert (lp == ln).all() and (sp == sn).all(), r.name
        seen += int(lp.sum() + sp.sum())
    assert seen > 200
    assert set(nprules.SIGNALS) == {r.name for r in starter_rules()}


def test_first_in_day_and_crosses():
    m1 = minute_bars(days=2, seed=2)
    b = npcore.Bars(m1.index.values, m1.open.values, m1.high.values, m1.low.values, m1.close.values)
    cond = np.zeros(len(b), bool)
    cond[[5, 9, 380, 400]] = True
    got = nprules.first_in_day(cond, b)
    assert np.flatnonzero(got).tolist() == [5, 380]
    a = np.array([1.0, 2.0, 3.0, 2.0, np.nan, 3.0])
    assert nprules.cross_up(a, 2.5).tolist() == [False, False, True, False, False, False]
    assert nprules.cross_down(a, 2.5).tolist() == [False, False, False, True, False, False]
