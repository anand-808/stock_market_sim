"""Exit model policy: close at the first check below the threshold; thresholds chosen on earlier years only."""
import numpy as np
import pandas as pd

from optionselling.exit_lab import policy_change, policy_report, variant_of


def test_variant_keys():
    v = variant_of("buy stop 0.75ATR target 1.5R")
    assert (v.trade, v.stop_atr, v.target_r) == ("buy", 0.75, 1.5)
    assert variant_of("sell stop 1.25ATR target none").target_r is None


def data():
    meta = pd.DataFrame({"rule": "a", "trade": [0, 0, 1, 2], "row": [10, 15, 20, 30], "year": [2021, 2021, 2022, 2022],
                         "gain": [20.0, -5.0, -40.0, 10.0]})
    p = np.array([0.6, 0.2, 0.1, 0.45])
    trades = pd.DataFrame({"rule": "a", "trade": [0, 1, 2], "year": [2021, 2022, 2022], "net": [100.0, -50.0, 30.0]})
    return meta, p, trades


def test_first_check_below_the_threshold_closes_the_trade():
    meta, p, _ = data()
    ch = policy_change(meta, p, 0.4)
    assert ch.to_dict() == {("a", 0): 5.0, ("a", 1): 40.0}        # trade 0 closed at row 15, trade 1 at row 20
    ch = policy_change(meta, p, 0.5)
    assert ch.to_dict() == {("a", 0): 5.0, ("a", 1): 40.0, ("a", 2): -10.0}


def test_report_picks_each_years_threshold_on_earlier_years():
    meta, p, trades = data()
    rep = policy_report(meta, p, trades)
    assert rep["chosen"] == {2021: 0.4, 2022: 0.3}                # 2022: every threshold tied on 2021, first kept
    assert rep["years"] == {2021: [100, 105], 2022: [-20, 20]}
    assert rep["total"] == {"fixed_net": 80, "model_net": 125, "years_better": 2, "years": 2}
    assert rep["rules"]["a"]["closed_early"] == 2
