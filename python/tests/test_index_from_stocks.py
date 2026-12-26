"""The stock-led index forecast on made-up markets: it must find an edge that was planted, find none in pure noise, and
never use a bar after the one it forecasts from."""
import numpy as np
import pytest

from optionselling import index_from_stocks as fs

pytest.importorskip("lightgbm")


def market(days=160, bars=25, stocks=12, lead=0.0, seed=0):
    """Random stocks sharing a market move; with `lead`, part of the next bar's shared move is this bar's move of the
    three heaviest stocks' own part."""
    rng = np.random.default_rng(seed)
    T = days * bars
    own = rng.normal(0, 0.001, (T, stocks))
    shared = rng.normal(0, 0.0008, T)
    w = np.sort(rng.dirichlet(np.ones(stocks) * 3))[::-1]
    shared[1:] += lead * own[:-1, :3].mean(1)
    day = np.repeat(np.arange(days), bars)
    r = own + shared[:, None]
    p = 100 * np.exp(np.cumsum(r, 0))
    ix = 1000 * np.exp(np.cumsum(r @ w))
    c = np.column_stack([p, ix, ix]).astype(np.float32)
    o = np.vstack([c[:1], c[:-1]])
    hi, lo = np.maximum(o, c) * 1.0002, np.minimum(o, c) * 0.9998
    ts = np.datetime64("2025-01-01T09:15") + day * np.timedelta64(1, "D") + np.tile(np.arange(bars), days) * np.timedelta64(15, "m")
    W = np.repeat(np.column_stack([w, w])[None].astype(np.float32), T, 0)
    v = rng.lognormal(10, 0.3, c.shape).astype(np.float32)
    return fs.Cube(ts.astype("datetime64[s]"), day, np.tile(np.arange(bars), days), [f"S{k}" for k in range(stocks)], ["nifty", "banknifty"],
                   o, hi, lo, c, v, c.copy(), W, np.full(T, 15.0, np.float32), np.arange(stocks) // 3)


def run(cu, how):
    d = fs.build(cu, ["1", "close"], (1, 2, 3, 6, 25))
    t = np.arange(len(cu.ts))
    tr, te = t[(cu.day >= 25) & (cu.day < 118)], t[cu.day >= 120]
    z = fs.stock_trees(d, tr, te) if how == "trees" else fs.fit_net(d, tr, te, how == "attention", seq_len=6, epochs=3, batch=128, log=lambda m: None)
    p = fs.roll_up_at(d, te, z)
    return fs.score(cu.day[te], p[:, 0, 0], d.y[te, cu.n_s, 0], d.s[te, cu.n_s, 0], boots=200)


@pytest.mark.parametrize("how", ["trees", "attention"])
def test_finds_a_planted_edge(how):
    if how == "attention":
        pytest.importorskip("torch")
    s = run(market(lead=1.2), how)
    assert s["corr"] > 0.25 and s["low"] > 0.15, s


def test_finds_nothing_in_noise():
    s = run(market(lead=0.0, seed=3), "trees")
    assert abs(s["corr"]) < 0.08 and s["r2"] < 0.01, s


def test_real_moves_add_up_to_the_index():
    cu = market()
    d = fs.build(cu, ["1", "3", "close", "next"], (1, 2, 3, 6, 25))
    S = cu.n_s
    z = d.y[:, :S] / d.s[:, :S]
    r = fs.roll_up(d, z)
    for h in range(4):
        ok = np.isfinite(r[:, 0, h]) & np.isfinite(d.y[:, S, h])
        assert np.corrcoef(r[ok, 0, h], d.y[ok, S, h])[0, 1] > 0.995


def test_inputs_and_sizes_ignore_the_future():
    cu = market(days=60)
    cut = 45 * 25 + 11
    a = fs.build(cu, ["1", "3", "close", "next"], (1, 2, 3, 6, 25))
    later = market(days=60)
    rng = np.random.default_rng(9)
    for k in ("o", "h", "l", "c", "v", "entry"):
        x = getattr(later, k).copy()
        x[cut + 1:] *= rng.uniform(0.9, 1.1, x[cut + 1:].shape)
        setattr(later, k, x)
    b = fs.build(later, ["1", "3", "close", "next"], (1, 2, 3, 6, 25))
    for x, y in ((a.x, b.x), (a.seq, b.seq), (a.s, b.s)):
        np.testing.assert_allclose(x[: cut + 1], y[: cut + 1], rtol=1e-3, atol=1e-3)


def test_moves_start_after_the_forecast_and_stay_in_the_day():
    cu = market(days=30)
    y = fs.forward(cu, "3")
    end = fs.day_ends(cu.day)
    t = np.arange(len(cu.ts))
    assert np.isnan(y[t + 3 > end]).all() and np.isfinite(y[t + 3 <= end]).all()
    assert np.isnan(fs.forward(cu, "next")[t != end]).all()
