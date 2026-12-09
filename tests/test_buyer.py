"""Step 20: buyer tracker and exits."""
from dataclasses import replace
from datetime import timedelta

import pytest

from conftest import at, priced_at
from optionselling.model import Event
from optionselling.buyer import BuyerExitRules, evaluate_buyer_exits
from optionselling.simulator import Simulator
from optionselling.strategies import BUYING_EXIT, BUYING_LIBRARY, DIRECT, ExpiryRule, INVERSE, Kind, LegSpec, StrategyTemplate, StrikeRule, ATM, build


def place(cfg, t0, p0, key="long_call", units=1, holding="intraday", **rules):
    sim = Simulator(cfg)
    pos = sim.place(build(BUYING_LIBRARY[key], p0, units=units), p0, t0, holding=holding,
                    buyer_rules=BuyerExitRules(**rules))
    return sim, pos


def test_premium_sl(cfg, t0, p0):
    sim, pos = place(cfg, t0, p0)
    t = t0 + timedelta(minutes=20)
    sim.mark(priced_at(t, 23900), t)
    assert pos.exit_reason == "premium_sl"


def test_underlying_sl_comes_first(cfg, t0, p0):
    sim, pos = place(cfg, t0, p0, underlying_sl=23960)
    t = t0 + timedelta(minutes=10)
    sim.mark(priced_at(t, 23950), t)
    assert pos.exit_reason == "underlying_sl"


def test_book_half_at_1r_then_sl_to_cost_then_trail(cfg, t0, p0):
    sim, pos = place(cfg, t0, p0, units=2)
    t1 = t0 + timedelta(minutes=40)
    sim.mark(priced_at(t1, 24150), t1)
    assert pos.status == "open" and pos.first_target_hit
    assert pos.units_open == [1]
    assert pos.sl_gd >= 0
    reasons = [x["detail"].get("reason") for x in sim.journal(pos.trade_id)]
    assert "target_book" in reasons and "sl_to_cost" in reasons
    t2 = t1 + timedelta(minutes=10)
    sim.mark(priced_at(t2, 24300), t2)
    assert pos.sl_gd == pytest.approx(pos.wall_gd * 0.7)
    t3 = t2 + timedelta(minutes=10)
    sim.mark(priced_at(t3, 24050), t3)
    assert pos.exit_reason == "trail_sl" and pos.final_gd > 0


def test_trail_on_underlying(cfg, t0, p0):
    sim, pos = place(cfg, t0, p0, units=2, trail_on_underlying=True, trail_lookback=2)
    for minutes, spot in ((40, 24150), (45, 24200), (50, 24250)):
        t = t0 + timedelta(minutes=minutes)
        sim.mark(priced_at(t, spot), t)
    assert pos.underlying_sl == pytest.approx(24200)
    with pytest.raises(ValueError):
        sim.set_underlying_sl(pos.trade_id, 24000, "loosen", t)


def test_time_stop_intraday(cfg, t0, p0):
    sim, pos = place(cfg, t0, p0, time_stop_minutes=60)
    t = t0 + timedelta(minutes=61)
    sim.mark(priced_at(t, 24000), t)
    assert pos.exit_reason == "time_stop"


def test_time_stop_carry_by_second_session(cfg, t0, p0):
    sim, pos = place(cfg, t0, p0, holding="btst", time_stop_sessions=2, decay_vs_profit_fraction=10)
    evening = at(11, 30, 15, 0)
    sim.mark(priced_at(evening, 23990), evening)
    assert pos.status == "open"
    morning = at(12, 1, 10, 0)
    sim.mark(priced_at(morning, 23995), morning)
    assert pos.exit_reason == "time_stop"


def test_theta_budget(cfg, t0, p0):
    sim, pos = place(cfg, t0, p0, holding="btst", decay_vs_profit_fraction=0.5)
    m = replace(pos.last_mark, gd=500.0, decay_per_day=-400.0, spot=24100, sessions_held=1)
    acts = evaluate_buyer_exits(pos, m, t0 + timedelta(hours=1), cfg)
    assert acts[-1].kind == "exit" and acts[-1].reason == "decay_budget"
    m = replace(m, decay_per_day=-100.0)
    assert not any(a.kind == "exit" for a in evaluate_buyer_exits(pos, m, t0 + timedelta(hours=1), cfg))


def test_expiry_and_session_close_rules(cfg, t0, p0):
    sim, pos = place(cfg, t0, p0)
    m = replace(pos.last_mark, spot=24100)
    assert evaluate_buyer_exits(pos, m, at(11, 30, 15, 20), cfg)[0].reason == "intraday_close"
    assert evaluate_buyer_exits(pos, m, at(12, 2, 15, 20), cfg)[0].reason == "expiry_close"
    _, carry = place(cfg, t0, p0, holding="btst")
    m2 = replace(carry.last_mark, spot=24100)
    assert evaluate_buyer_exits(carry, m2, at(11, 30, 15, 20), cfg) == [] or \
        all(a.kind != "exit" for a in evaluate_buyer_exits(carry, m2, at(11, 30, 15, 20), cfg))
    assert evaluate_buyer_exits(carry, m2, at(12, 1, 15, 20), cfg)[0].reason == "final_day"
    planned = replace(carry, buyer_rules=replace(carry.buyer_rules, planned_final_day=True))
    assert all(a.reason != "final_day" for a in evaluate_buyer_exits(planned, m2, at(12, 1, 15, 20), cfg))


def test_event_rules(cfg, t0, p0):
    event = Event(day=t0.date(), category="rbi", title="Policy", importance=3, at="13:00")  # 2 hours ahead
    _, one = place(cfg, t0, p0)
    m = replace(one.last_mark, spot=24050)
    acts = evaluate_buyer_exits(one, m, t0 + timedelta(hours=1), cfg, events=[event])
    assert acts == [acts[0]] and acts[0].reason == "event"
    sim, two = place(cfg, t0, p0, units=2)
    t = t0 + timedelta(hours=1)
    sim.mark(priced_at(t, 24050), t, events=[event])
    assert two.units_open == [1] and two.event_reduced
    small = Event(day=event.day, category="results", title="Minor", importance=1, at="10:00")
    assert all(a.reason != "event" for a in evaluate_buyer_exits(one, m, t, cfg, events=[small]))


def test_gap_plan_exit_early(cfg, t0, p0):
    sim, pos = place(cfg, t0, p0, holding="btst", gap_plan="exit_early", gap_exit_minutes=20,
                     time_stop_sessions=5, decay_vs_profit_fraction=10)
    early = at(12, 1, 9, 20)
    sim.mark(priced_at(early, 24100), early)
    assert pos.status == "open"
    later = at(12, 1, 9, 36)
    sim.mark(priced_at(later, 24100), later)
    assert pos.exit_reason == "gap_plan"


def test_bull_call_spread_tracked_and_exited(cfg, t0, p0):
    """Done when: a long call and a custom bull call spread can be placed, tracked and exited."""
    sim = Simulator(cfg)
    spread_tpl = StrategyTemplate(
        "bull_call_spread",
        "Bull call spread",
        (LegSpec(Kind.UPPER, DIRECT, StrikeRule.by_delta(ATM)), LegSpec(Kind.UPPER, INVERSE, StrikeRule.steps_from(0, 4))),
        BUYING_EXIT,
        True,
        "buying",
        ExpiryRule("intraday"),
    )
    upper = sim.place(build(BUYING_LIBRARY["long_call"], p0), p0, t0)
    outlay = sim.place(build(spread_tpl, p0), p0, t0)
    assert outlay.family == "buying" and outlay.direction == 1
    assert outlay.premium_paid < upper.premium_paid
    t = t0 + timedelta(minutes=20)
    sim.mark(priced_at(t, 23850), t)
    assert upper.exit_reason == "premium_sl"
    assert outlay.exit_reason == "premium_sl"
    assert outlay.final_gd > -outlay.premium_paid - outlay.costs_paid - 1e-6   # loss capped by the premium


def test_rules_validate():
    with pytest.raises(ValueError):
        BuyerExitRules(premium_sl_pct=0)
    with pytest.raises(ValueError):
        BuyerExitRules(gap_plan="sometimes")


def test_buyer_test_command_on_imported_bars_and_synthetic(tmp_path, capsys):
    from optionselling.cli import main

    bars, vix, db = tmp_path / "bars.csv", tmp_path / "vix.csv", tmp_path / "bars.db"
    days = ["05 Jan 2026", "06 Jan 2026", "07 Jan 2026", "08 Jan 2026", "09 Jan 2026", "12 Jan 2026"]
    rows = [(24000, 24180, 23910, 24150), (24140, 24160, 23880, 23900), (23920, 24010, 23850, 23990),
            (24000, 24260, 23990, 24230), (24220, 24240, 24020, 24060), (24050, 24120, 23800, 23830)]
    bars.write_text("﻿Date,Open,High,Low,Close\n"
                    + "".join(f"{d},{o},{h},{lo},{c}\n" for d, (o, h, lo, c) in zip(days, rows)), encoding="utf-8")
    vix.write_text("﻿Date,Close\n" + "".join(f"{d.replace(' ', '-')},{13 + i * 0.3}\n" for i, d in enumerate(days)),
                  encoding="utf-8")
    main(["import-bars", "--db", str(db)])
    assert "give --csv" in capsys.readouterr().out
    main(["import-bars", "--db", str(db), "--csv", str(bars), "--vix-csv", str(vix)])
    out = capsys.readouterr().out
    assert "imported 6 daily bars" in out and "closing VIX set on 6 daily bars" in out

    main(["buyer-test", "--db", str(db), "--worlds", "1", "--holding-types", "intraday", "--detail"])
    out = capsys.readouterr().out
    assert "6 stored daily bars" in out and "time stop 60 minutes" in out
    assert "intraday:" in out and "btst:" not in out and "verdict:" in out and "path seed 7" in out

    main(["buyer-test", "--days", "8", "--worlds", "1", "--holding-types", "btst", "--time-stop", "0"])
    out = capsys.readouterr().out
    assert "8 synthetic daily bars" in out and "time stop off" in out and "btst:" in out

    main(["buyer-test", "--db", str(db), "--captures"])
    assert "--captures needs --start and --end" in capsys.readouterr().out
    main(["buyer-test", "--db", str(db), "--captures", "--start", "2026-01-05", "--end", "2026-01-09"])
    assert "no history to replay" in capsys.readouterr().out
    main(["buyer-test", "--db", str(tmp_path / "empty.db")])
    assert "no daily bars" in capsys.readouterr().out
