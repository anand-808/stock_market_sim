"""The trade management lab: today's exits, the guards, and no reading of the future."""
import sys
from datetime import date, timedelta
from pathlib import Path

import numpy as np
import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from optionselling import manage_lab as mg  # noqa: E402
from optionselling import master_manager as mm  # noqa: E402


def make_tape(days=40, seed=3, jump=None, vol=0.0009):
    rng = np.random.default_rng(seed)
    out, d, px = [], date(2024, 1, 1), 22000.0
    n = 0
    while n < days:
        if d.weekday() < 5:
            if jump and n == jump[0]:
                px *= 1 + jump[1]
            for b in range(mg.BARS):
                o = px
                px = px * (1 + rng.normal(0, vol))
                hi, lo = max(o, px) * 1.0002, min(o, px) * 0.9998
                out.append((np.datetime64(d) + np.timedelta64(9 * 60 + 15 + 5 * b, "m"), o, hi, lo, px, 14.0, 14.0))
            n += 1
        d += timedelta(days=1)
    c = list(zip(*out))
    return mg.Tape(np.array(c[0], dtype="datetime64[m]"), *(np.array(x, float) for x in c[1:]))


def daily(tape):
    return [{"day": d.isoformat(), "open": float(o), "close": float(c), "vix_close": 14.0}
            for d, o, c in zip(tape.days, tape.do, tape.dc)]


@pytest.fixture(scope="module")
def setup():
    tape = make_tape()
    pr = mg.Pricer()
    gaps = mg.Gaps([{"day": (date(2015, 1, 1) + timedelta(days=i)).isoformat(), "open": 100 * (1 + 0.004 * ((i % 7) - 3)),
                     "close": 100.0, "vix_close": 14.0} for i in range(3000)])
    return tape, pr, gaps


def strangle(tape, pr, i=20, slot="15:29", lots=2, key="short_strangle"):
    specs = [s for s in mg.replay_specs(tape, pr, (slot,), date(2024, 1, 1), lots) if s.key == key]
    return next(s for s in specs if s.day >= tape.days[i])


def test_leg_starts_at_the_recorded_premium(setup):
    tape, pr, gaps = setup
    s = strangle(tape, pr, slot="11:00")
    s.legs = [(q, c, x, p * 1.2) for q, c, x, p in s.legs]
    t = mg.Trade(s, tape, pr, gaps)
    assert t.pnl_at.__self__ is t
    for g in t.legs0:
        assert g.px[t.k0, 0] == pytest.approx(g.entry, rel=1e-3)


def test_stop_target_and_costs(setup):
    tape, pr, gaps = setup
    t = mg.Trade(strangle(tape, pr), tape, pr, gaps)
    r = t.run()
    credit = -sum(q * p for q, _, _, p in t.spec.legs)
    floor = mg.MIN_RISK_POINTS * 2 * mg.LOT
    assert t.risk == pytest.approx(max(credit / 4, floor)) and t.target0 == pytest.approx(2 * t.risk)
    assert r["net"] == pytest.approx(r["gross"] - r["charges"] - r["slippage"])
    if r["reason"] == "stop":
        assert r["gross"] <= -t.risk * (1 + mg.STOP_SLIP) + 1e-6
    if r["reason"] == "target":
        assert r["gross"] >= t.target0 - 1e-6


def test_a_gap_fills_at_the_open_not_at_the_stop():
    tape = make_tape(jump=(22, 0.04))
    pr = mg.Pricer()
    s = next(x for x in mg.replay_specs(tape, pr, ("15:29",), date(2024, 1, 1)) if x.day == tape.days[21] and x.key == "short_strangle")
    t = mg.Trade(s, tape, pr, mg.Gaps(daily(tape)))
    r = t.run()
    assert r["reason"] == "stop" and r["bar"] == 0
    assert r["gross"] < -4 * t.risk                                   # far past the stop, not at it


def test_nothing_fills_in_the_last_bar_but_the_expiry(setup):
    tape, pr, gaps = setup
    for s in mg.replay_specs(tape, pr, ("11:00", "15:29"), date(2024, 1, 20)):
        try:
            r = mg.Trade(s, tape, pr, gaps).run()
        except ValueError:                                             # too small a credit for the book's exits
            continue
        assert r["bar"] != mg.LAST or r["reason"] in ("expiry", "stop", "target", "breakeven", "one_rupee")


def test_guards_refuse_more_risk(setup):
    tape, pr, gaps = setup
    t = mg.Trade(strangle(tape, pr), tape, pr, gaps)
    t.run()
    t.floor, t.goal = -t.risk, t.target0
    assert not t.apply(mg.Act("stop", level=-2 * t.risk), 3)          # a wider stop
    assert not t.apply(mg.Act("target", level=2 * t.target0), 3)      # a further target on its own
    assert not t.apply(mg.Act("run", level=-0.5 * t.risk), 3)         # a further target without a locked profit
    assert t.floor == -t.risk and t.goal == t.target0
    assert t.apply(mg.Act("run", level=0.5 * t.risk), 3)
    assert t.floor == 0.5 * t.risk and t.goal == pytest.approx(t.target0 + t.risk)


def test_wings_cap_the_loss_and_half_needs_two_lots(setup):
    tape, pr, gaps = setup
    t = mg.Trade(strangle(tape, pr), tape, pr, gaps)
    t.run(lambda tr, k, pnl: mg.Act("wings", "test") if k == 2 else None)
    if t.adjusted:
        assert np.isfinite(mg.payoff_range(t.legs)[1])
    one = mg.Trade(strangle(tape, pr, lots=1), tape, pr, gaps)
    r = one.run(mg.half_at(0.0))
    assert not any(a[1] == "half" for a in r["actions"])


def test_a_policy_cannot_see_the_future(setup):
    """Prices after a check change nothing it reads."""
    tape, pr, gaps = setup
    s = strangle(tape, pr)
    a = mg.Trade(s, tape, pr, gaps)
    a.run()
    i = a.slice.start + 30
    other = make_tape()
    for name in ("o", "h", "l", "c", "vix", "vix_o"):
        x = getattr(other, name)
        x[i + 1:] = x[i + 1:] * 1.07
    seen = {}

    def look(name):
        def policy(t, k, pnl):
            if k == 30:
                seen[name] = mm.inputs(t, k, pnl, np.zeros(4))
            return mg.Act("stop", "keep", -10 * t.risk) if k < 30 else mg.Act("exit", "end")
        return policy
    for name, tp in (("as is", tape), ("changed", other)):
        t = mg.Trade(s, tp, pr, gaps)
        t.risk, t.target0 = 1e9, 1e9                                   # keeps it open to bar 30
        t.run(look(name))
    assert np.allclose(seen["as is"], seen["changed"], equal_nan=True)


def test_world_inputs_and_labels():
    rng = np.random.default_rng(1)
    c = 100 * np.exp(np.cumsum(rng.normal(0, 0.01, 300)))
    o, h, l = c * 0.999, c * 1.006, c * 0.994
    X = mm.world_inputs(o, h, l, c)
    c2, h2, l2, o2 = (x.copy() for x in (c, h, l, o))
    for x in (c2, h2, l2, o2):
        x[201:] *= 1.3
    X2 = mm.world_inputs(o2, h2, l2, c2)
    assert np.allclose(X[61:201], X2[61:201]) and X.shape[1] == len(mm.WORLD_FEATURES)
    scaled = mm.world_inputs(o * 50, h * 50, l * 50, c * 50)
    assert np.allclose(X[61:], scaled[61:])                            # no price level goes in
    Y = mm.world_labels(h, l, c)
    a = np.mean([max(h[j] - l[j], abs(h[j] - c[j - 1]), abs(l[j] - c[j - 1])) / c[j] for j in range(81, 101)])
    assert Y[100, 0] == float(h[101] / c[100] - 1 >= a)
    assert np.isnan(Y[-5:]).all()


def test_the_policy_only_tightens():
    rules = {"tail_exit": 0.3, "stop_tighten": 0.2, "goal_nearer": 0.2, "goal_run": 0.9}
    assert mm.decide((0.5, 0, 0.5), rules, 0.1, -1, 2, 1000, False).kind == "exit"
    a = mm.decide((0.1, 0.4, 0.5), rules, 0.6, -1, 2, 1000, False)
    assert a.kind == "stop" and a.level == 0
    a = mm.decide((0.1, 0.4, 0.5), rules, -0.2, -1, 2, 1000, False)
    assert a.kind == "stop" and -1000 < a.level < -200
    a = mm.decide((0.1, 0.1, 0.95), rules, 1.7, 0, 2, 1000, False)
    assert a.kind == "run" and a.level == pytest.approx(1200)
    assert mm.decide((0.1, 0.1, 0.95), rules, 0.5, -1, 2, 1000, False) is None
    assert mm.decide((0.1, 0.1, 0.5), rules, 0.5, -1, 2, 1000, False) is None


def test_prices_match_the_desk_functions():
    from optionselling.option_estimator import implied_vol
    from optionselling.pricing import black_76_value_array, norm_cdf
    x = np.linspace(-9, 9, 721)
    assert np.allclose(mg.ndtr(x), [norm_cdf(v) for v in x], atol=1e-14)
    f, k, t = np.linspace(20000, 24000, 41), 22000.0, 0.012
    for call, kind in ((True, "U"), (False, "L")):
        a = black_76_value_array(f, k, t, 0.14, mg.RATE, kind)
        assert np.allclose(mg.b76(f, k, t, 0.14, call), a, atol=1e-8)
        assert mg.solve_iv(float(a[18]), float(f[18]), k, t, call) == pytest.approx(
            float(implied_vol(a[18], f[18], k, t, call)), abs=1e-6)


def _review_tool():
    import importlib.util
    f = Path(__file__).resolve().parent.parent / "tools" / "run_manage_review.py"
    spec = importlib.util.spec_from_file_location("run_manage_review", f)
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


def test_a_filter_skips_only_trades_above_its_line_and_random_skips_are_the_yardstick():
    v = _review_tool()
    rng = np.random.default_rng(0)
    rows = []
    for i in range(400):
        tail = float(rng.uniform(0, 6))
        net = -3000.0 if tail > 4 else 1000.0                 # the filter is right by construction
        rows.append({"day": f"2023-{1 + i % 12:02d}-{1 + i % 28:02d}", "slot": 1, "risk": 1000.0, "margin": 1e5, "entry_tail": tail,
                     "today": [net, 10.0, 10.0, "stop", "2023-12-30", 9, 0, 0, 0.0]})
    x = v.with_filters(rows)
    skip, half = "skip, night tail > 4R", "half size, night tail > 4R"
    for r in x:
        assert (r[skip][3] == "skipped") == (r["entry_tail"] > 4)
        assert r[half][0] == (r["today"][0] / 2 if r["entry_tail"] > 4 else r["today"][0])
    t = v.table(x, ["today", skip, half])
    got = v.at_random(t, skip, t["year"] == 2023)
    assert got["beats_random"] == 1.0 and got["r_total"] > got["r_total_today"]
    assert len(v.trades(t, skip, False)) == sum(r["entry_tail"] <= 4 for r in rows)       # the book holds only what was taken
    assert len(v.trades(t, skip, True)) == sum(r["entry_tail"] > 4 for r in rows)         # the change holds only what was skipped


def test_late_decisions_use_the_chances_of_the_bar_before():
    import importlib.util
    f = Path(__file__).resolve().parent.parent / "tools" / "run_master_manager.py"
    spec = importlib.util.spec_from_file_location("run_master_manager", f)
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)

    class T:
        risk, floor, goal = 1000.0, -1000.0, 2000.0

        def last_night(self, k):
            return False
    p = {5: np.array([0.5, 0.0, 0.5])}
    assert m.Cached(p, {"tail_exit": 0.3})(T(), 5, 0.0).kind == "exit"
    assert m.Cached(p, {"tail_exit": 0.3, "lag": 1})(T(), 5, 0.0) is None
    assert m.Cached(p, {"tail_exit": 0.3, "lag": 1})(T(), 6, 0.0).kind == "exit"
