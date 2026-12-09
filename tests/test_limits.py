"""Step 24: buyer risk limits and sizing."""
from dataclasses import replace
from datetime import timedelta

import pytest

from conftest import priced_at
from optionselling.buyer import LimitBreach, RiskBook, RiskLimits, trade_metrics
from optionselling.simulator import Simulator
from optionselling.strategies import BUYING_LIBRARY, build


def upper(p0, units=1):
    return build(BUYING_LIBRARY["long_call"], p0, units=units)


def test_risk_per_trade_and_sizing(cfg, p0):
    book = RiskBook(RiskLimits(capital=1_000_000, risk_per_trade_pct=0.01), cfg)
    b = upper(p0)
    paid = -b.net_premium()
    costs = book.costs.round_trip(b.legs, b.multiple)
    assert book.risk_of(b, "intraday", 0.35) == pytest.approx(0.35 * paid + costs)
    assert book.risk_of(b, "btst", 0.35) == pytest.approx(paid + costs)   # a gap can skip the SL
    assert book.max_units(b, "intraday", 0.35) == int(10_000 // (0.35 * paid + costs))
    assert book.max_units(b, "btst", 0.35) == int(10_000 // (paid + costs))


def test_size_above_cap_is_refused(cfg, t0, p0):
    sim = Simulator(cfg, risk=RiskBook(RiskLimits(risk_per_trade_pct=0.005), cfg))
    with pytest.raises(LimitBreach) as err:
        sim.place(upper(p0, units=5), p0, t0)
    assert "at most" in str(err.value) and err.value.units_allowed >= 1
    assert sim.journal()[-1]["action"] == "refused"


def test_premium_caps_and_open_carry_trades(cfg, t0, p0):
    limits = RiskLimits(max_premium_per_trade=5_000)
    with pytest.raises(LimitBreach, match="per-trade maximum"):
        Simulator(cfg, risk=RiskBook(limits, cfg)).place(upper(p0), p0, t0)

    limits = RiskLimits(max_premium_per_day=12_000, risk_per_trade_pct=0.05, max_open_risk_pct=1.0)
    sim = Simulator(cfg, risk=RiskBook(limits, cfg))
    sim.place(upper(p0), p0, t0)
    with pytest.raises(LimitBreach, match="daily premium maximum"):
        sim.place(build(BUYING_LIBRARY["long_put"], p0), p0, t0)

    limits = RiskLimits(max_open_carry_trades=1, risk_per_trade_pct=0.05, max_premium_per_day=1e9,
                        max_premium_per_week=1e9, max_open_risk_pct=1.0)
    sim = Simulator(cfg, risk=RiskBook(limits, cfg))
    sim.place(upper(p0), p0, t0, holding="btst")
    with pytest.raises(LimitBreach, match="open carry trades"):
        sim.place(build(BUYING_LIBRARY["long_put"], p0), p0, t0, holding="swing")
    sim.place(build(BUYING_LIBRARY["long_put"], p0), p0, t0, holding="intraday")


def test_combined_open_risk_counts_all_positions_as_one_bet(cfg, t0, p0):
    limits = RiskLimits(max_open_risk_pct=0.004, risk_per_trade_pct=0.05, max_premium_per_day=1e9, max_premium_per_week=1e9)
    sim = Simulator(cfg, risk=RiskBook(limits, cfg))
    sim.place(upper(p0), p0, t0)
    with pytest.raises(LimitBreach, match="combined open risk"):
        sim.place(build(BUYING_LIBRARY["long_put"], p0), p0, t0)


def test_no_averaging_down(cfg, t0, p0):
    limits = RiskLimits(risk_per_trade_pct=0.05, max_premium_per_day=1e9, max_premium_per_week=1e9, max_open_risk_pct=1.0)
    sim = Simulator(cfg, risk=RiskBook(limits, cfg))
    first = sim.place(upper(p0), p0, t0)
    t = t0 + timedelta(minutes=10)
    p1 = priced_at(t, 23950)
    sim.mark(p1, t)
    assert first.status == "open" and first.last_mark.gd < 0
    with pytest.raises(LimitBreach, match="averaging down"):
        sim.place(upper(p1), p1, t)
    sim.place(build(BUYING_LIBRARY["long_put"], p1), p1, t)   # the other direction is not averaging down


def test_string_of_losses_stops_new_buys_on_time(cfg, t0, p0):
    """Done when: a simulated string of losses shows the limits stopping new buys on time."""
    limits = RiskLimits(daily_loss_limit=8_000, cooloff_minutes=0, risk_per_trade_pct=0.05,
                        max_premium_per_day=1e9, max_premium_per_week=1e9, max_open_risk_pct=1.0)
    sim = Simulator(cfg, risk=RiskBook(limits, cfg))
    now, placed, refused = t0, 0, None
    for _ in range(10):
        p = priced_at(now, 24000)
        try:
            pos = sim.place(upper(p), p, now)
        except LimitBreach as err:
            refused = err
            break
        placed += 1
        now += timedelta(minutes=10)
        sim.mark(priced_at(now, 23850), now)
        assert pos.exit_reason == "premium_sl"
        now += timedelta(minutes=1)
    assert refused is not None and "daily loss limit reached" in refused.reasons
    realized = sim.risk.realized(now)
    assert realized <= -limits.daily_loss_limit
    worst_single = min(r["gd"] for r in sim.risk.closed)
    assert realized > -limits.daily_loss_limit + worst_single   # stopped by the first trade past the limit
    assert placed == len(sim.risk.closed)


def test_cooloff_and_losing_streak(cfg, t0, p0):
    limits = RiskLimits(cooloff_minutes=60, risk_per_trade_pct=0.05, max_premium_per_day=1e9, max_premium_per_week=1e9,
                        max_open_risk_pct=1.0, daily_loss_limit=1e9, weekly_loss_limit=1e9, streak_length=3)
    sim = Simulator(cfg, risk=RiskBook(limits, cfg))
    full = sim.risk.max_units(upper(p0), "intraday", 0.35)
    sim.place(upper(p0), p0, t0)
    t = t0 + timedelta(minutes=10)
    sim.mark(priced_at(t, 23850), t)
    with pytest.raises(LimitBreach, match="cool-off"):
        sim.place(upper(p0), p0, t + timedelta(minutes=5))
    sim.risk.limits = replace(limits, cooloff_minutes=0)
    for i in range(2):
        t += timedelta(minutes=5)
        p = priced_at(t, 24000)
        sim.place(upper(p), p, t)
        t += timedelta(minutes=10)
        sim.mark(priced_at(t, 23850), t)
    assert sim.risk.losing_streak() == 3 and sim.risk.size_factor() == 0.5
    assert sim.risk.max_units(upper(p0), "intraday", 0.35) == int(full * 0.5) or \
        sim.risk.max_units(upper(p0), "intraday", 0.35) <= full // 2 + 1


def test_weekly_loss_limit(cfg, t0, p0):
    book = RiskBook(RiskLimits(weekly_loss_limit=5_000, daily_loss_limit=1e9), cfg)
    sim = Simulator(cfg, risk=book)
    book.closed.append({"trade_id": "X", "ts": t0 - timedelta(minutes=30), "gd": -6_000.0, "sl_hit": False,
                        "decay_paid": 0.0, "holding": "intraday"})
    with pytest.raises(LimitBreach, match="weekly loss limit"):
        sim.place(upper(p0), p0, t0)


def test_trade_metrics():
    res = [{"gd": g, "decay_paid": 10.0} for g in (500, -100, -200, -150, 900, -50)]
    m = trade_metrics(res)
    assert m["trades"] == 6 and m["win_rate"] == pytest.approx(2 / 6)
    assert m["avg_win"] == pytest.approx(700) and m["avg_loss"] == pytest.approx(-125)
    assert m["expectancy"] == pytest.approx(900 / 6)
    assert m["longest_losing_streak"] == 3
    assert m["max_drawdown"] == pytest.approx(450)
    assert m["decay_paid"] == pytest.approx(60)
    assert trade_metrics([])["trades"] == 0
