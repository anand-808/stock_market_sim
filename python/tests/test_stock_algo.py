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
        x = b[name]
        head = f"{sim}: [{x['rs_a_trade']}, {x['deepest_fall']}, {x['first_test_same_years']['rs_a_trade']}, "
        assert head in page, name
        assert len(json.loads(page.split(head)[1].split("],\n")[0])) == len(x["failed"]), name
        assert (x["reviewer"], x["checks"], len(x["not_checked"])) == ("fail", 16, 3), name
    card = next(m for m in json.loads((HERE / "optionselling" / "trained" / "models.json").read_text(encoding="utf-8"))["models"] if m["key"] == "stock_algo")
    assert [s["value"] for s in card["training"]["fixed"]["STOCKS"]] == [b[k]["r_a_trade"] for k in ("BTST", "BTST v2", "Multi-day", "Naked buying", "Profile 6")]


def test_the_stricter_test_never_uses_what_comes_after_the_order():
    """Changing the candle after 15:15 changes what a trade makes, not what its model is told."""
    class D:
        pass
    T, S = 90, 2
    rng = np.random.default_rng(3)
    d = D()
    base = np.cumprod(1 + rng.normal(0, 0.01, (T, S)), axis=0) * 1000
    d.o, d.h, d.lo, d.c, d.v = base, base * 1.01, base * 0.99, base * 1.002, np.full((T, S), 1e6)
    keys = ("pc", "nd", "atr", "c5", "c20", "c60", "ma20", "ma50", "ma200", "h20", "h55", "h250", "l20", "l55", "l250", "updays", "tight5", "vol5_20", "vol20_250", "av20", "turnover")
    fill = {"nd": 0.015, "atr": 18.0, "updays": 0.5, "tight5": 1.0, "vol5_20": 0.0, "vol20_250": 0.0, "av20": 1e6, "turnover": 1e9}
    d.b = {k: np.full((T, S), fill.get(k, 1000.0)) for k in keys}
    d.m = {k: np.full(T, fill.get(k, 24000.0)) for k in keys}
    d.b["h20"], d.b["l20"] = np.full((T, S), 1020.0), np.full((T, S), 980.0)
    d.vix = np.full(T, 14.0); d.vix_prev = np.full(T, 13.0); d.vix5 = d.vix_prev5 = np.full(T, 13.5)
    d.p_up = d.p_dn = np.full((T, S), 0.1)
    d.days, d.wd, d.lot_value = np.arange(T), np.arange(T) % 5, np.full(S, 7e5)
    d.exp = np.column_stack([np.arange(T) + k for k in (9, 29, 49)])
    i, j = np.array([40, 41, 42]), np.array([0, 1, 0])
    z, p = np.zeros(3), base[i, j] * 1.003
    sig = {k: np.ones(3) for k in sa.SIGNALS}

    def made():
        rest = (p, d.h[i, j], d.lo[i, j], d.c[i, j], z, z + 0.04)
        return sa.table(d, "btst", i, j, np.ones(3), base[i, j], p * 1.001, p * 0.99, p, np.full(3, 24100.0), sig, rest, 1.0, eod=True,
                        asof={"fill": p, "vol": np.full(3, 9e5), "last": (d.h, d.lo, d.c)})
    _, X, v = made()
    d.c, d.h, d.vix = d.c * 1.01, d.h * 1.02, d.vix * 1.0
    d.v = d.v * 3
    _, X2, v2 = made()
    np.testing.assert_array_equal(X, X2)
    np.testing.assert_array_equal(v[["rr", "prem_pct", "risk_pct"]], v2[["rr", "prem_pct", "risk_pct"]])
    assert np.abs(v["r"] - v2["r"]).max() > 0.01
