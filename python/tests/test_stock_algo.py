"""The stock algo's sums (optionselling/stock_algo.py) and its saved models."""
import json
from pathlib import Path

import numpy as np

from optionselling import live_models as lm
from optionselling import stock_algo as sa

HERE = Path(__file__).resolve().parents[1]
STOCKS = HERE / "optionselling" / "trained" / "stocks"
one = lambda x: np.array([float(x)])


def test_prices_keep_put_call_parity_and_rise_with_volatility():
    s, k, t = one(1400), one(1420), one(8)
    c, p = sa.price(s, k, t, one(0.27), True), sa.price(s, k, t, one(0.27), False)
    f = 1400 * np.exp(sa.RATE * 8 / sa.YEAR)
    assert abs((c - p)[0] - (f - 1420) * np.exp(-sa.RATE * 8 / sa.YEAR)) < 1e-9
    assert sa.price(s, k, t, one(0.35), True)[0] > c[0]


def test_every_trade_has_a_risk_and_sold_ones_a_limit():
    p, atr, t, iv, qty = one(1400), one(30), one(8), one(0.27), one(350)
    for inst in (*sa.INSTRUMENTS, *sa.NEUTRALS[:-1]):
        legs, prem, risk, best = sa.levels(inst, one(1), p, atr, 0.5 * atr, t, iv, qty)
        assert risk[0] > 0, inst
        assert np.isinf(best[0]) == (inst == "buy"), inst
        assert (prem[0] < 0) == (inst not in ("buy", "debit_spread")), inst
        # a trade costs something on the way in and out
        assert sa.costs(legs, p, t, iv, p, t, iv, qty, np.False_)[0] > 0


def test_the_saved_models_give_what_the_rust_test_expects():
    g = json.loads((HERE.parent / "rust" / "golden" / "data" / "stock_algo.json").read_text(encoding="utf-8"))
    x = np.array([g["manager"]["x"]])
    assert abs(lm.load("algo_manager", STOCKS).predict(x)[0] - g["manager"]["left"]) < 1e-9
    assert [c["style"] for c in g["cases"]] == ["intraday", "btst", "multiday", "btst_am", "neutral", "multiday"]


def test_the_books_results_are_the_ones_the_page_and_the_card_show():
    b = json.loads((HERE / "reports" / "stock_algo" / "books.json").read_text(encoding="utf-8"))
    page = (HERE.parent / "rust" / "ui_static" / "stockalgo.js").read_text(encoding="utf-8")
    for sim, name in {"s5_intraday": "Intraday", "s5_btst": "BTST", "s5_btst2": "BTST v2", "s5_multiday": "Multi-day", "s5_sell": "Naked selling", "s5_buy": "Naked buying", "s6": "Profile 6"}.items():
        assert f"{sim}: [{b[name]['rs_a_trade']}, {b[name]['deepest_fall']}," in page, name
        assert b[name]["reviewer"] == "fail"
    card = next(m for m in json.loads((HERE / "optionselling" / "trained" / "models.json").read_text(encoding="utf-8"))["models"] if m["key"] == "stock_algo")
    assert [s["value"] for s in card["training"]["fixed"]["STOCKS"]] == [b[k]["r_a_trade"] for k in ("BTST", "BTST v2", "Multi-day", "Profile 6")]
