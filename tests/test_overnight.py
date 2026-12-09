"""Step 14: overnight (BTST) decision."""
import random
from dataclasses import replace
from datetime import date, time

import numpy as np
import pytest

from conftest import at, priced_at
from optionselling.carry import GapModel, cue_lean
from optionselling.harness import Plan, price_history, backtest, shock_events, synthetic_history, synthetic_shocks
from optionselling.model import Event
from optionselling.overnight import OvernightPlanner, OvernightRules, apply_decision, overnight_decision, protective_legs
from optionselling.buyer import BuyerExitRules
from optionselling.simulator import Simulator
from optionselling.strategies import LIBRARY, BUYING_LIBRARY, build, pick_expiry, with_holding

LATER = date(2026, 12, 9)


def gap_model(sd_pct: float, mean_pct: float = 0.0, n: int = 80, regime: str = "calm", seed: int = 1, vix: float = 13.0):
    rng = random.Random(seed)
    m = GapModel()
    m.records = [{"gap": rng.gauss(mean_pct, sd_pct) / 100.0, "intraday": 0.0, "regime": regime, "strength": "mid",
                  "event": False, "long_break": False, "cue": None, "vix": vix} for _ in range(n)]
    return m


def decision_time():
    return at(11, 30, 15, 10)


def selling_trade(cfg, t0, p0, key="short_strangle", expiry=LATER):
    sim = Simulator(cfg)
    pos = sim.place(build(LIBRARY[key], p0, expiry), p0, t0)
    return sim, pos


def carry_trade(cfg, t0, p0, units=2, holding="btst"):
    sim = Simulator(cfg)
    template = with_holding(BUYING_LIBRARY["long_call"], holding)
    pos = sim.place(build(template, p0, LATER, units=units), p0, t0, holding=holding,
                    buyer_rules=BuyerExitRules(time_stop_sessions=4))
    return sim, pos


# ---- gap model --------------------------------------------------------------------------------


def test_gap_model_keeps_regime_longest_and_rescales_to_todays_vix():
    m = GapModel()
    m.records = gap_model(0.2, regime="calm").records + gap_model(2.0, regime="stressed", seed=2).records
    for r in m.records[:10]:
        r["strength"] = "strong"
    recs, basis = m.conditional_records(regime="calm", strength="weak", regime_first=True)
    assert basis.startswith("regime") and all(r["regime"] == "calm" for r in recs)
    _, old_basis = m.conditional_records(regime="calm", strength="weak")
    assert not old_basis.startswith("regime")                  # the carry decision keeps its own sequence
    base, _ = m.scaled_sample(None, regime="calm", regime_first=True)
    doubled, label = m.scaled_sample(26.0, regime="calm", regime_first=True)
    assert np.allclose(doubled, base * 2.0) and "VIX" in label


def test_cue_lean():
    assert cue_lean(24100.0, 24000.0) == "up"
    assert cue_lean(23900.0, 24000.0) == "down"
    assert cue_lean(24010.0, 24000.0) == "flat"
    assert cue_lean(None, 24000.0, us_change=-0.02) == "down"
    assert cue_lean(None, 24000.0) is None


# ---- sellers ---------------------------------------------------------------------------------


def test_seller_holds_a_quiet_night(cfg, t0, p0):
    sim, pos = selling_trade(cfg, t0, p0)
    now = decision_time()
    d = overnight_decision(pos, priced_at(now, 24000), now, gap_model(0.15), [], regime="calm")
    assert d.action == "hold" and d.side == "selling"
    n = d.numbers
    assert n["decay_night"] > 0 and n["ev"] > 0 and n["through_sl"] <= 0.2
    assert n["night_hours"] == pytest.approx(18.12, abs=0.05)          # 15:10 to the 09:17 post-open capture


def test_seller_hedges_or_exits_when_gaps_are_large(cfg, t0, p0):
    _, pos = selling_trade(cfg, t0, p0)
    now = decision_time()
    priced = priced_at(now, 24000)
    d = overnight_decision(pos, priced, now, gap_model(2.5, regime="stressed"), [], regime="stressed")
    assert d.action in ("hedge", "exit")
    assert "tail loss" in " ".join(d.reasons) or "hedge" in " ".join(d.reasons)
    wings = protective_legs(pos, priced, 4)
    issued = {c.kind: c.strike for c in pos.build.legs}
    assert len(wings) == 2 and all(w.side == 1 for w in wings)
    for w in wings:
        assert abs(w.strike - issued[w.kind]) == pytest.approx(200.0)
    _, defined = selling_trade(cfg, t0, p0, "iron_condor")
    assert protective_legs(defined, priced, 4) == []      # already protected: no hedge to add
    assert overnight_decision(defined, priced, now, gap_model(2.5), [], regime="stressed").action in ("hold", "exit")


def test_no_naked_hold_into_a_major_event_or_after_a_headline(cfg, t0, p0):
    _, pos = selling_trade(cfg, t0, p0)
    now = decision_time()
    priced = priced_at(now, 24000)
    event = Event(day=date(2026, 12, 1), category="rbi", title="Policy", importance=3, at="10:00")
    d = overnight_decision(pos, priced, now, gap_model(0.15), [], events=[event], regime="calm")
    assert d.action in ("hedge", "exit") and d.numbers["event_next"] == "Policy"
    assert any("major event next session" in r for r in d.reasons)
    allowed = overnight_decision(pos, priced, now, gap_model(0.15), [], events=[event], regime="calm",
                                 rules=OvernightRules(no_naked_hold_into_event=False))
    assert allowed.action == "hold"
    news = overnight_decision(pos, priced, now, gap_model(0.15), [], regime="calm", news_alert="Shares plunge")
    assert news.action in ("hedge", "exit") and any("headline" in r for r in news.reasons)
    _, defined = selling_trade(cfg, t0, p0, "iron_condor")
    protected = overnight_decision(defined, priced, now, gap_model(0.15), [], events=[event], regime="calm")
    assert protected.action == "hold"                                   # already protected: not a naked hold


# ---- buyers ---------------------------------------------------------------------------------


def test_buyer_hold_book_part_or_exit(cfg, t0, p0):
    _, pos = carry_trade(cfg, t0, p0)
    now = decision_time()
    priced = priced_at(now, 24000)
    fav = overnight_decision(pos, priced, now, gap_model(0.3, mean_pct=0.8), [], regime="trending")
    assert fav.action == "hold" and fav.side == "buying" and fav.numbers["prob_favourable"] > 0.8
    flat = overnight_decision(pos, priced, now, gap_model(0.05), [], regime="calm")
    assert flat.action == "exit" and flat.numbers["decay_night"] < 0
    m = GapModel()
    m.records = [{"gap": g / 100.0, "intraday": 0.0, "regime": "calm", "strength": "mid", "event": False,
                  "long_break": False, "cue": None, "vix": 13.0} for g in [0.3] * 32 + [-0.5] * 48]
    pos.last_mark = replace(pos.last_mark, gd=2000.0)
    part = overnight_decision(pos, priced, now, m, [], regime="calm")
    assert part.action == "book_part" and part.book_fraction == 0.5 and part.numbers["ev"] < 0


def test_trades_without_a_night_get_no_plan(cfg, t0, p0):
    now = decision_time()
    sim = Simulator(cfg)
    intraday = sim.place(build(BUYING_LIBRARY["long_call"], p0), p0, t0, holding="intraday")
    assert overnight_decision(intraday, priced_at(now, 24000), now, gap_model(0.2), []).action == "none"
    _, expiring = selling_trade(cfg, t0, p0, expiry=date(2026, 12, 2))
    last_day = at(12, 2, 15, 10)
    assert overnight_decision(expiring, priced_at(last_day, 24000), last_day, gap_model(0.2), []).action == "none"


def test_plans_are_applied_and_journaled(cfg, t0, p0):
    now = decision_time()
    priced = priced_at(now, 24000)
    sim, pos = selling_trade(cfg, t0, p0)
    d = overnight_decision(pos, priced, now, gap_model(2.5, regime="stressed"), [], regime="stressed",
                           rules=OvernightRules(tail_sl_multiple=50.0, max_through_sl=0.2))
    d = replace(d, action="hedge", hedge=protective_legs(pos, priced, 4))
    costs_before, comps_before = pos.costs_paid, len(pos.build.legs)
    apply_decision(sim, d, priced, now)
    assert len(pos.build.legs) == comps_before + 2 and pos.costs_paid > costs_before
    assert [a["action"] for a in sim.journal(pos.trade_id)][-2:] == ["overnight_plan", "hedge"]
    apply_decision(sim, replace(d, action="exit"), priced, now)
    assert pos.exit_reason == "overnight"
    csim, cpos = carry_trade(cfg, t0, p0, units=2)
    apply_decision(csim, replace(d, trade_id=cpos.trade_id, side="buying", action="book_part", book_fraction=0.5), priced, now)
    assert cpos.units_open == [1]
    with pytest.raises(ValueError):
        csim.add_legs(cpos.trade_id, [], "nothing", priced, now)
    other = replace(d.hedge[0], expiry=date(2026, 12, 2))
    with pytest.raises(ValueError):
        csim.add_legs(cpos.trade_id, [other], "wrong expiry", priced, now)


def test_rules_validate():
    with pytest.raises(ValueError):
        OvernightRules(tail_q=0.7)
    with pytest.raises(ValueError):
        OvernightRules(book_fraction=1.0)


# ---- harness and done when -------------------------------------------------------------------


def test_harness_records_every_overnight_move(cfg):
    world = price_history(synthetic_history(date(2026, 1, 5), 12, cfg, interval_minutes=60, seed=3), cfg)
    res = backtest(Plan("hold", LIBRARY["iron_condor"]), world, cfg)
    m = res.overnight_metrics()
    assert m["nights"] == len(res.overnight) > 0
    assert m["net"] == pytest.approx(m["profit"] - m["loss"])
    assert all(x["family"] == "selling" for x in res.overnight)
    assert res.overnight_decisions == []


def _event_world(seed, cfg):
    shocks = synthetic_shocks(120, seed=seed, every=8, overnight_share=0.6)
    raw = synthetic_history(date(2025, 1, 6), 120, cfg, interval_minutes=60, seed=seed, strikes_each_side=10,
                            realized_ratio=0.6, shocks=shocks)
    return price_history(raw, cfg), shock_events(raw, shocks, cfg)


def _pooled(results):
    tot = {"bd": 0.0, "md": 0.0, "bg": 0.0, "mg": 0.0, "bn": 0.0, "mn": 0.0, "bw": 0.0, "mw": 0.0}
    for base, managed, family in results:
        b, m = base.overnight_metrics(family), managed.overnight_metrics(family)
        tot["bd"] += b["loss"]; tot["md"] += m["loss"]; tot["bg"] += b["profit"]; tot["mg"] += m["profit"]
        tot["bn"] += b["net"]; tot["mn"] += m["net"]
        tot["bw"] = min(tot["bw"], b["worst"]); tot["mw"] = min(tot["mw"], m["worst"])
    return tot


def test_rule_reduces_overnight_losses_for_sold_trades(cfg):
    """Done when: tested on history, the rule reduces overnight losses without giving up most of the profit
    (worlds with event gaps the defaults were not tuned on)."""
    results = []
    for seed in (5, 6, 7, 8):
        world, events = _event_world(seed, cfg)
        for key in ("short_strangle", "iron_condor"):
            base = backtest(Plan("hold", LIBRARY[key]), world, cfg, events=events)
            planner = OvernightPlanner(cfg=cfg)
            managed = backtest(Plan("plan", LIBRARY[key]), world, cfg, events=events, overnight=planner)
            assert {d["action"] for d in managed.overnight_decisions} <= {"hold", "hedge", "exit"}
            results.append((base, managed, "selling"))
    t = _pooled(results)
    assert t["md"] <= 0.6 * t["bd"]          # overnight loss cut by at least 40 percent
    assert t["mg"] >= 0.6 * t["bg"]          # most of the overnight profit kept
    assert t["mw"] > 0.5 * t["bw"]           # the worst night at least halved
    # The net overnight result is not part of the aim: in these worlds it falls about a tenth.


def test_rule_reduces_overnight_losses_for_bought_trades(cfg):
    """Done when, buyer side: multi-session trades on worlds where the gap leans with the close."""
    rules = BuyerExitRules(time_stop_sessions=4, decay_vs_profit_fraction=1e9, event_exit=False)

    def builder(priced, ctx):
        if len(ctx["bars"]) < 30 or len(ctx["bars"]) % 4:
            return "not an entry session"
        t = ctx["today"]
        template = with_holding(BUYING_LIBRARY["long_call" if t["close"] >= t["open"] else "long_put"],
                                "swing")
        return {"build": build(template, priced, pick_expiry(priced, template.expiry_rule), units=2, fill="touch",
                               cfg=cfg), "holding": "swing", "buyer_rules": rules}

    results = []
    for seed in (1, 2, 3, 4):
        world = price_history(synthetic_history(date(2025, 1, 6), 120, cfg, interval_minutes=60, seed=seed,
                                                strikes_each_side=10, gap_bias=2.0), cfg)
        plan = Plan("swing", BUYING_LIBRARY["long_call"], entry_times=(time(15, 10),), holding="swing",
                    builder=builder)
        base = backtest(plan, world, cfg)
        managed = backtest(plan, world, cfg, overnight=OvernightPlanner(cfg=cfg))
        assert {d["action"] for d in managed.overnight_decisions} <= {"hold", "book_part", "exit"}
        results.append((base, managed, "buying"))
    t = _pooled(results)
    assert t["md"] <= 0.75 * t["bd"]
    assert t["mg"] >= 0.6 * t["bg"]
    assert t["mn"] > t["bn"]
