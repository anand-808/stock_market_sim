import math
from datetime import date

import numpy as np
import pytest

from optionselling.model import Kind, finite
from optionselling.strategies import (
    DIRECT,
    INVERSE,
    LIBRARY,
    Leg,
    LegSpec,
    StrikeRule,
    StrategyBuild,
    StrategyTemplate,
    breakevens,
    build,
    describe,
    extremes,
    margin_estimate,
    make_single_leg,
    payoff_at_expiry,
    payoff_today,
    exit_levels,
    template_from_dict,
    template_to_dict,
)

H = date(2026, 12, 2)
M = 75


def make(legs, key="custom", defined=False):
    return StrategyBuild(key, key, legs, M, LIBRARY["short_straddle"].exit, defined, 24000.0, 24010.0)


def comp(kind, strike, side, entry, units=1, iv=0.13):
    return Leg(kind, strike, H, side, units, entry, iv)


def test_short_straddle_exact_numbers():
    b = make([comp(Kind.UPPER, 24100, INVERSE, 120.0), comp(Kind.LOWER, 24100, INVERSE, 110.0)])
    assert b.net_premium() == pytest.approx(230.0 * M)
    assert breakevens(b) == pytest.approx([23870.0, 24330.0])
    max_profit, max_loss = extremes(b)
    assert max_profit == pytest.approx(230.0 * M)
    assert max_loss == -math.inf
    assert payoff_at_expiry(b, [24100.0])[0] == pytest.approx(230.0 * M)
    assert payoff_at_expiry(b, [24500.0])[0] == pytest.approx((230.0 - 400.0) * M)


def test_iron_condor_exact_numbers():
    b = make(
        [
            comp(Kind.UPPER, 24300, INVERSE, 40.0),
            comp(Kind.UPPER, 24500, DIRECT, 10.0),
            comp(Kind.LOWER, 23700, INVERSE, 45.0),
            comp(Kind.LOWER, 23500, DIRECT, 12.0),
        ],
        defined=True,
    )
    premium = (40 - 10 + 45 - 12) * M
    assert b.net_premium() == pytest.approx(premium)
    max_profit, max_loss = extremes(b)
    assert max_profit == pytest.approx(premium)
    assert max_loss == pytest.approx(premium - 200 * M)
    assert breakevens(b) == pytest.approx([23700 - 63.0, 24300 + 63.0])


def test_upside_and_bear_call_spreads():
    up = make([comp(Kind.LOWER, 23900, INVERSE, 55.0), comp(Kind.LOWER, 23700, DIRECT, 15.0)], defined=True)
    assert breakevens(up) == pytest.approx([23860.0])
    assert extremes(up) == pytest.approx((40 * M, (40 - 200) * M))
    down = make([comp(Kind.UPPER, 24150, INVERSE, 42.0), comp(Kind.UPPER, 24350, DIRECT, 7.0)], defined=True)
    assert breakevens(down) == pytest.approx([24185.0])
    assert extremes(down) == pytest.approx((35 * M, (35 - 200) * M))


def test_single_leg_losses():
    lower = make([comp(Kind.LOWER, 23750, INVERSE, 20.0)])
    assert extremes(lower) == pytest.approx((20 * M, (20 - 23750) * M))
    assert breakevens(lower) == pytest.approx([23730.0])
    upper = make([comp(Kind.UPPER, 24250, INVERSE, 20.0)])
    assert extremes(upper)[1] == -math.inf
    assert breakevens(upper) == pytest.approx([24270.0])


def test_held_straddle_has_unbounded_profit():
    b = make([comp(Kind.UPPER, 24000, DIRECT, 100.0), comp(Kind.LOWER, 24000, DIRECT, 95.0)])
    max_profit, max_loss = extremes(b)
    assert max_profit == math.inf
    assert max_loss == pytest.approx(-195 * M)


def test_payoff_today_converges_to_expiry():
    b = make([comp(Kind.UPPER, 24100, INVERSE, 120.0), comp(Kind.LOWER, 24100, INVERSE, 110.0)])
    grid = np.arange(23525.0, 24700.0, 50.0)  # off-strike points; at the strike itself time value never fully vanishes
    today = payoff_today(b, grid, 1e-9, 0.065, futures_ratio=1.0)
    assert today == pytest.approx(payoff_at_expiry(b, grid), abs=1e-3)


@pytest.mark.parametrize("key", sorted(LIBRARY))
def test_every_template_builds_and_describes(key, priced, cfg):
    t = LIBRARY[key]
    b = build(t, priced, cfg=cfg)
    assert len(b.legs) == len(t.specs)
    assert [c.side for c in b.legs] == [s.side for s in t.specs]
    assert all(c.entry > 0 and finite(c.entry_iv) for c in b.legs)
    desc = describe(b, priced, cfg)
    assert desc["net_premium"] > 0
    assert desc["breakevens"]
    max_profit, max_loss = extremes(b)
    assert finite(max_loss) == (t.defined_risk or all(c.kind is Kind.LOWER for c in b.legs))
    assert max_profit == pytest.approx(b.net_premium())
    assert abs(desc["gd_now"]) < 0.5 * M  # mid entry against curve IV: close to zero at build time
    assert desc["margin"]["total"] > 0


def test_strike_rules_on_synthetic(priced, cfg):
    expiry = priced.nearest_expiry()
    step = priced.frame.strike_step(expiry)
    b = build(LIBRARY["iron_condor"], priced, cfg=cfg)
    inner_upper, wing_upper, inner_lower, wing_lower = b.legs
    assert wing_upper.strike - inner_upper.strike == pytest.approx(4 * step)
    assert inner_lower.strike - wing_lower.strike == pytest.approx(4 * step)
    jac = priced.row(expiry, inner_upper.strike, Kind.UPPER).sens.delta
    others = [abs(p.sens.delta - 0.20) for p in priced.rows_of(expiry, Kind.UPPER) if p.sens]
    assert abs(jac - 0.20) == pytest.approx(min(others))

    fwd = priced.futures[expiry]
    by_points = StrategyTemplate("t", "t", (LegSpec(Kind.UPPER, INVERSE, StrikeRule.by_distance_points(210)),),
                                 LIBRARY["short_straddle"].exit, False)
    strike = build(by_points, priced, cfg=cfg).legs[0].strike
    assert abs(strike - (fwd + 210)) <= step / 2

    at_wall = StrategyTemplate("p", "p", (LegSpec(Kind.UPPER, INVERSE, StrikeRule.at_chain_level("call_wall")),),
                               LIBRARY["short_straddle"].exit, False)
    wall_strike = build(at_wall, priced, cfg=cfg).legs[0].strike
    upper_rows = [r for r in priced.frame.rows_for(expiry, Kind.UPPER)]
    assert wall_strike == max(upper_rows, key=lambda r: r.oi).strike


def test_iron_butterfly_is_centered(priced, cfg):
    b = build(LIBRARY["iron_butterfly"], priced, cfg=cfg)
    expiry = priced.nearest_expiry()
    assert b.legs[0].strike == b.legs[1].strike == priced.central_strike(expiry)


def test_template_round_trip():
    for t in list(LIBRARY.values()) + [make_single_leg(Kind.UPPER, 0.1)]:
        assert template_from_dict(template_to_dict(t)) == t


def test_bad_rules_rejected():
    with pytest.raises(ValueError):
        StrikeRule("sideways")
    with pytest.raises(ValueError):
        StrikeRule("steps_from", 2)
    with pytest.raises(ValueError):
        StrikeRule.at_chain_level("somewhere")
    with pytest.raises(ValueError):
        LegSpec(Kind.UPPER, 0, StrikeRule.central())


def test_margin_defined_risk_below_open_risk(priced, cfg):
    expiry = priced.nearest_expiry()
    tau, spot = priced.taus[expiry], priced.frame.spot
    open_risk = margin_estimate(build(LIBRARY["short_strangle"], priced, cfg=cfg), spot, tau, priced.rate, cfg)
    constrained = build(LIBRARY["iron_condor"], priced, cfg=cfg)
    defined = margin_estimate(constrained, spot, tau, priced.rate, cfg)
    assert defined.total < open_risk.total
    assert defined.exposure == 0.0
    assert defined.scan_loss <= abs(extremes(constrained)[1]) + 1e-6


def test_exit_levels(priced, cfg):
    b = build(LIBRARY["short_straddle"], priced, cfg=cfg)
    levels = exit_levels(b, cfg)
    assert levels.sl_gd == pytest.approx(-0.5 * b.net_premium())
    assert levels.target_gd == pytest.approx(0.5 * b.net_premium())
    assert levels.time_exit.hour == 15 and levels.time_exit.minute == 0
    capped = build(LIBRARY["iron_butterfly"], priced, cfg=cfg)
    assert exit_levels(capped, cfg).sl_gd >= extremes(capped)[1]


# ---- step 19: buying strategy library -----------------------------------------------------

from optionselling.strategies import (
    CORE_KEYS,
    EXTRA_LIBRARY,
    FULL_LIBRARY,
    MORE_LIBRARY,
    OUTLOOKS,
    STRATEGY_INFO,
    STRIKE_STYLES,
    BUYING_LIBRARY,
    cost_estimate,
    payoff_after,
    pick_expiry,
    side_of,
    with_holding,
    with_strike_style,
)


@pytest.mark.parametrize("key", sorted(BUYING_LIBRARY))
def test_every_buying_template_builds(key, priced, cfg):
    t = BUYING_LIBRARY[key]
    b = build(t, priced, cfg=cfg)
    assert t.family == "buying" and side_of(b) == "buying"
    paid = -b.net_premium()
    assert paid > 0
    max_profit, max_loss = extremes(b)
    assert max_loss == pytest.approx(-paid)               # the maximum loss is the premium paid
    desc = describe(b, priced, cfg)
    assert desc["side"] == "buying"
    assert desc["cost_estimate"]["premium_paid"] == pytest.approx(paid)
    assert desc["max_loss_with_costs"] < max_loss
    assert desc["breakevens"]
    assert all(c.side == DIRECT for c in b.legs)
    assert desc["margin"]["total"] == 0              # plain buying needs no margin


def test_same_code_prices_futures_and_short_straddle_with_signs_reversed():
    inv = make([comp(Kind.UPPER, 24100, INVERSE, 120.0), comp(Kind.LOWER, 24100, INVERSE, 110.0)])
    fwd = make([comp(Kind.UPPER, 24100, DIRECT, 120.0), comp(Kind.LOWER, 24100, DIRECT, 110.0)], key="fwd")
    grid = np.linspace(23500, 24700, 25)
    assert payoff_at_expiry(fwd, grid) == pytest.approx(-payoff_at_expiry(inv, grid))
    assert payoff_today(fwd, grid, 0.01, 0.065) == pytest.approx(-payoff_today(inv, grid, 0.01, 0.065))
    assert breakevens(fwd) == breakevens(inv)
    inv_profit, inv_loss = extremes(inv)
    fwd_profit, fwd_loss = extremes(fwd)
    assert fwd_loss == pytest.approx(-inv_profit) and fwd_profit == -inv_loss == math.inf
    assert fwd.net_premium() == pytest.approx(-inv.net_premium())


def test_strike_styles(priced, cfg):
    expiry = priced.nearest_expiry()
    for style, aim in STRIKE_STYLES.items():
        b = build(with_strike_style(BUYING_LIBRARY["long_call"], style), priced, cfg=cfg)
        jac = priced.row(expiry, b.legs[0].strike, Kind.UPPER).sens.delta
        best = min(abs(p.sens.delta - aim) for p in priced.rows_of(expiry, Kind.UPPER) if p.sens)
        assert abs(jac - aim) == pytest.approx(best)
    with pytest.raises(ValueError):
        with_strike_style(BUYING_LIBRARY["long_call"], "anywhere")


def test_expiry_rule(priced):
    expiries = [h for h in priced.expiries() if priced.taus[h] > 0]
    assert pick_expiry(priced, BUYING_LIBRARY["long_call"].expiry_rule) == expiries[0]
    carry = with_holding(BUYING_LIBRARY["long_call"], "btst")
    first_days = priced.taus[expiries[0]] * 365
    expected = expiries[0] if first_days >= 3 else expiries[1]
    assert pick_expiry(priced, carry.expiry_rule) == expected


def test_payoff_after_days(priced, cfg):
    b = build(BUYING_LIBRARY["long_straddle"], priced, cfg=cfg)
    tau = priced.taus[b.expiry]
    a = priced.frame.spot
    assert payoff_after(b, [a], 0, tau, priced.rate) == pytest.approx(payoff_today(b, [a], tau, priced.rate))
    assert payoff_after(b, [a], 1, tau, priced.rate)[0] < payoff_today(b, [a], tau, priced.rate)[0]


def test_cost_estimate_and_full_library_round_trip(priced, cfg):
    b = build(BUYING_LIBRARY["long_call"], priced, cfg=cfg)
    est = cost_estimate(b)
    assert est["total"] == pytest.approx(est["premium_paid"] + est["round_trip_costs"]) and est["round_trip_costs"] > 0
    for t in FULL_LIBRARY.values():
        assert template_from_dict(template_to_dict(t)) == t
    assert set(FULL_LIBRARY) == set(LIBRARY) | set(BUYING_LIBRARY) | set(MORE_LIBRARY) | set(EXTRA_LIBRARY)
    assert len(FULL_LIBRARY) == 61
    assert set(CORE_KEYS) == set(LIBRARY) | set(BUYING_LIBRARY)
    assert set(STRATEGY_INFO) == set(FULL_LIBRARY) and {o for o, _ in STRATEGY_INFO.values()} <= set(OUTLOOKS)


# ---- strategies from the Options Industry Council's list --------------------------------------------

# (key, capped profit, capped loss, expected credit (+1) or debit (-1) or either (0)); "capped" here means the
# payoff is flat beyond the last strike on that side, so a short put's loss is open even though Nifty stops at zero.
SHAPES = [
    ("short_call", True, False, 1), ("short_call_butterfly", True, True, 1), ("short_put_butterfly", True, True, 1),
    ("short_ratio_call_spread", True, False, 0), ("short_ratio_put_spread", True, False, 0),
    ("synthetic_short", False, False, 0), ("bull_call_spread", True, True, -1), ("bear_put_spread", True, True, -1),
    ("double_bull_spread", True, True, 0), ("double_bear_spread", True, True, 0),
    ("call_ratio_backspread", False, True, 0), ("put_ratio_backspread", False, True, 0),
    ("synthetic_long", False, False, 0), ("long_call_butterfly", True, True, -1), ("long_put_butterfly", True, True, -1),
    ("long_call_condor", True, True, -1), ("long_put_condor", True, True, -1), ("long_iron_butterfly", True, True, -1),
    ("long_iron_condor", True, True, -1),
    # more from Macroption's and Sensibull's lists
    ("bull_call_ladder", True, False, -1), ("bear_call_ladder", False, True, 1), ("bear_put_ladder", True, False, -1),
    ("bull_put_ladder", False, True, 1), ("long_box", True, True, -1), ("short_box", True, True, 1),
    ("short_call_condor", True, True, 1), ("short_put_condor", True, True, 1), ("long_guts", False, True, -1),
    ("short_guts", True, False, 1), ("range_forward", False, False, 0), ("risk_reversal", False, False, 0),
    ("strap", False, True, -1), ("strip", False, True, -1), ("bull_condor", True, True, -1),
    ("bear_condor", True, True, -1), ("bull_butterfly", True, True, -1), ("bear_butterfly", True, True, -1),
    ("double_plateau", True, True, -1), ("batman", True, False, 1), ("jade_lizard", True, False, 1),
    ("reverse_jade_lizard", True, False, 1), ("big_lizard", True, False, 1),
    ("call_broken_wing_butterfly", True, True, 0), ("put_broken_wing_butterfly", True, True, 0),
    ("call_christmas_tree", True, True, -1), ("put_christmas_tree", True, True, -1),
    ("bull_seagull", True, False, 0), ("bear_seagull", True, False, 0), ("call_zebra", False, True, -1),
    ("put_zebra", False, True, -1),
]


@pytest.mark.parametrize("key,capped_profit,capped_loss,sign", SHAPES)
def test_more_strategies_build_with_their_textbook_shape(key, capped_profit, capped_loss, sign, priced, cfg):
    t = FULL_LIBRARY[key]
    b = build(t, priced, cfg=cfg)
    strikes = sorted({c.strike for c in b.legs})
    lo, hi = strikes[0], strikes[-1]
    far = payoff_at_expiry(b, [lo * 0.7, lo * 0.8, hi * 1.2, hi * 1.3])
    left_flat, right_flat = abs(far[0] - far[1]) < 1e-6, abs(far[2] - far[3]) < 1e-6
    # each tail: flat where both profit and loss are capped on that side
    if capped_profit and capped_loss:
        assert left_flat and right_flat
    max_profit, max_loss = extremes(b)
    assert (max_profit < 1e7) == capped_profit or not capped_profit
    if capped_loss:
        assert max_loss > -1e6 and t.defined_risk
    else:
        assert not t.defined_risk
    if sign:
        assert (b.net_premium() > 0) == (sign > 0)
        if key in EXTRA_LIBRARY:                            # a credit sits with selling, a debit with buying
            assert t.family == ("selling" if sign > 0 else "buying")
    assert len(b.legs) == len(t.specs) and all(c.units >= 1 for c in b.legs)


def test_butterflies_and_condors_peak_in_the_middle_and_wings_mirror(priced, cfg):
    long_fly = build(MORE_LIBRARY["long_call_butterfly"], priced, cfg=cfg)
    short_fly = build(MORE_LIBRARY["short_call_butterfly"], priced, cfg=cfg)
    mid = sorted({c.strike for c in long_fly.legs})[1]
    grid = [mid - 400, mid, mid + 400]
    lp, sp = payoff_at_expiry(long_fly, grid), payoff_at_expiry(short_fly, grid)
    assert lp[1] > lp[0] and lp[1] > lp[2]                 # the long fly pays most at the body
    assert sp[1] < sp[0] and sp[1] < sp[2]                 # the short fly is its mirror
    assert [round(x, 6) for x in lp] == [round(-x, 6) for x in sp]
    ratio = build(MORE_LIBRARY["call_ratio_backspread"], priced, cfg=cfg)
    assert sorted(c.units for c in ratio.legs) == [1, 2]


def test_every_listed_strategy_has_a_shape_test_and_box_is_worth_the_gap(priced, cfg):
    assert {k for k, *_ in SHAPES} == set(MORE_LIBRARY) | set(EXTRA_LIBRARY)
    box = build(EXTRA_LIBRARY["long_box"], priced, cfg=cfg)
    k = sorted({c.strike for c in box.legs})
    pay = payoff_at_expiry(box, [k[0] - 500, (k[0] + k[1]) / 2, k[1] + 500])
    assert max(pay) - min(pay) < 1e-6                      # the same at every price
    tree = build(EXTRA_LIBRARY["call_christmas_tree"], priced, cfg=cfg)
    assert sorted(c.units for c in tree.legs) == [1, 2, 3]
