"""Step 16: trade generator (candidates, sizing, ranking, stages A and B, safety, paper against replay)."""
from dataclasses import replace
from datetime import date, datetime, time, timedelta

import pytest

from optionselling.clock import market_zone
from optionselling.config import DEFAULT
from optionselling.evaluator import EvaluatorSettings, HardRules
from optionselling.feeds import SyntheticFeed
from optionselling.generator import (
    AS_BUILT,
    JOURNAL_ACTION,
    GeneratorRules,
    TradeGenerator,
    PaperCollector,
    PaperRules,
    PaperTrader,
    consistency,
    desk_paper_study,
    generator_plan,
    paper_report,
    paper_trades,
)
from optionselling.harness import Plan, price_history, backtest, store_history, synthetic_history
from optionselling.pricing import price_chain
from optionselling.buyer import RiskBook, RiskLimits
from optionselling.simulator import Simulator
from optionselling.strategies import CORE_KEYS, FULL_LIBRARY, LIBRARY, STRIKE_STYLES
from optionselling.volatility import synthetic_daily_bars

ZONE = market_zone(DEFAULT)
# Evaluator settings that let most builds through, so the ranking, sizing and safety rules decide.
OPEN_DOOR = EvaluatorSettings(paths=300, min_ev=-1e9, max_prob_sl=1.0, require_profit_ge_loss=False)


def market(when: datetime, seed: int = 7, spot: float = 24000.0):
    priced = price_chain(SyntheticFeed(spot=spot, seed=seed, move_spot=False, cfg=DEFAULT).fetch_frame(when),
                          DEFAULT, when)
    raw = synthetic_daily_bars(when.date() - timedelta(days=440), 300, seed=seed, long_trade_vol=0.12)
    scale = priced.frame.spot / raw[-1]["close"]
    bars = [dict(b, open=b["open"] * scale, high=b["high"] * scale, low=b["low"] * scale, close=b["close"] * scale)
            for b in raw]
    return priced, bars


def at(day: date, hh: int, mm: int = 0) -> datetime:
    return datetime.combine(day, time(hh, mm), ZONE)


DAY = date(2026, 11, 30)


def test_rules_check_their_inputs():
    with pytest.raises(ValueError):
        GeneratorRules(sizing="by feel")
    with pytest.raises(ValueError):
        GeneratorRules(sides=("both",))
    with pytest.raises(ValueError):
        GeneratorRules(keys=("not_a_strategy",))
    with pytest.raises(ValueError, match="live stage is not built"):
        PaperRules(stage="live")
    with pytest.raises(ValueError):
        PaperRules(max_open=0)


def test_candidates_cover_both_libraries_strike_styles_and_holding_types():
    variants = TradeGenerator().variants()
    keys = {v[0] for v in variants}
    assert keys == set(CORE_KEYS)                    # the strategies added later only when named in keys
    named = {v[0] for v in TradeGenerator(GeneratorRules(keys=("bull_call_spread", "iron_condor"))).variants()}
    assert named == {"bull_call_spread", "iron_condor"}
    styles = {v[1] for v in variants if v[0] == "iron_condor"}
    assert styles == set(STRIKE_STYLES)
    assert {v[1] for v in variants if v[0] == "iron_butterfly"} == {AS_BUILT}
    styled = {(v[1], v[2]) for v in variants if v[0] == "long_call"}
    assert styled == {(s, h) for s in STRIKE_STYLES for h in ("intraday", "btst")}
    only = TradeGenerator(GeneratorRules(sides=("selling",), strike_styles=("atm",))).variants()
    assert {FULL_LIBRARY[v[0]].family for v in only} == {"selling"} and {v[1] for v in only} <= {"atm", AS_BUILT}


def test_generation_scores_sizes_ranks_and_explains():
    now = at(DAY, 10, 30)
    priced, bars = market(now)
    gen = TradeGenerator(GeneratorRules(paths=300), DEFAULT, settings=OPEN_DOOR)
    g = gen.generate(priced, bars, now)
    assert g.proposals, "the open-door evaluator should let some builds through"
    scores = [p.score for p in g.proposals]
    assert scores == sorted(scores, reverse=True)
    signatures = set()
    risk = RiskBook(RiskLimits(capital=gen.hard.capital), DEFAULT)
    for p in g.proposals:
        assert p.take and 1 <= p.units <= gen.rules.max_units and p.reasons
        assert min(c.units for c in p.build.legs) == p.units
        sig = (p.holding, tuple((c["kind"], c["strike"], c["side"]) for c in p.legs))
        assert sig not in signatures
        signatures.add(sig)
        if p.side == "buying":
            assert p.sizing["method"] == "premium at risk"
            assert p.sizing["cap"] == pytest.approx(risk.limits.risk_per_trade_pct * risk.limits.capital)
        else:
            assert p.sizing["method"] == "volatility"
            assert p.units == min(int(p.sizing["cap"] // p.sizing["per_unit"]), gen.rules.max_units)
    assert all(p.reasons for p in g.rejected)
    best = g.best()
    assert best is g.proposals[0] and best.score > g.min_score
    summary = g.summary()
    assert summary["best"]["label"] == best.label and summary["counts"]["passed"] == len(g.proposals)
    assert set(g.situation["picker"]) == {"selling", "buying"}


def test_fixed_fraction_sizing_uses_margin_against_the_capital():
    now = at(DAY, 10, 30)
    priced, bars = market(now)
    gen = TradeGenerator(GeneratorRules(sides=("selling",), sizing="fixed_fraction", capital_fraction=0.02, paths=300),
                       DEFAULT, settings=OPEN_DOOR)
    g = gen.generate(priced, bars, now)
    sized = [p for p in g.proposals + g.rejected if p.sizing]
    assert sized and all(p.sizing["method"] == "fixed fraction of capital" for p in sized)
    assert all(p.sizing["cap"] == pytest.approx(0.02 * gen.hard.capital) for p in sized)


def test_hard_rules_and_capital_filter_every_candidate():
    now = at(DAY, 10, 30)
    priced, bars = market(now)
    tight = TradeGenerator(GeneratorRules(paths=300), DEFAULT, hard=HardRules(max_loss_per_trade=50.0), settings=OPEN_DOOR)
    g = tight.generate(priced, bars, now)
    assert not g.proposals and g.best() is None
    assert any("maximum loss per trade" in r for p in g.rejected for r in p.reasons)
    assert g.no_trade_reasons()[0].startswith("no candidate passed")


def test_warm_up_and_a_high_bar_give_no_trade():
    now = at(DAY, 10, 30)
    priced, bars = market(now)
    gen = TradeGenerator(GeneratorRules(paths=300), DEFAULT, settings=OPEN_DOOR)
    g = gen.generate(priced, bars[:5], now)
    assert g.best() is None and g.no_trade_reasons()[0].startswith("warming up")
    picky = TradeGenerator(GeneratorRules(paths=300, min_score=5.0), DEFAULT, settings=OPEN_DOOR)
    g = picky.generate(priced, bars, now)
    assert g.proposals and g.best() is None and "not above" in g.no_trade_reasons()[0]


def trader(stage: str = "proposals", store=None, **rules) -> PaperTrader:
    sim = Simulator(DEFAULT, store=store, risk=RiskBook(cfg=DEFAULT))
    gen = TradeGenerator(GeneratorRules(paths=300, min_score=-10.0), DEFAULT, settings=OPEN_DOOR)
    return PaperTrader(sim, gen, PaperRules(stage=stage, **rules))


def test_stage_a_proposes_and_places_only_what_you_approve():
    r = trader("proposals")
    now = at(DAY, 10, 0)
    priced, bars = market(now)
    assert r.on_capture(priced, now, bars) is None and not r.sim.positions
    gen = r.propose(priced, bars, now)
    best = gen.best()
    made = r.approve(priced, now, bars, best.key, best.style, best.holding)
    assert made["payoff"] == "placed" and made["how"] == "approved"
    assert r.sim.positions[made["trade_id"]].build.key == best.key
    missing = r.approve(priced, now, bars, "iron_condor", "no such style", "intraday")
    assert missing["payoff"] == "not_placed"
    notes = [a for a in r.sim.journal() if a["action"] == JOURNAL_ACTION]
    assert [n["detail"]["payoff"] for n in notes] == ["placed", "not_placed"]
    assert notes[0]["trade_id"] == made["trade_id"]


def test_stage_b_places_at_the_entry_time_once_and_respects_max_open():
    r = trader("paper", max_open=1)
    priced, bars = market(at(DAY, 9, 30))
    assert r.on_capture(priced, at(DAY, 9, 30), bars) is None
    made = r.on_capture(priced, at(DAY, 10, 0), bars)
    assert made["payoff"] == "placed" and made["how"] == "paper"
    assert r.on_capture(priced, at(DAY, 10, 15), bars) is None          # one entry a day
    nxt = DAY + timedelta(days=1)
    if r.sim.open_positions():
        later = r.on_capture(priced, at(nxt, 10, 0), bars)
        assert later["payoff"] == "skip" and later["reason"] == "maximum open trades"
    r.set_stage("proposals", at(nxt, 11, 0))
    assert r.rules.stage == "proposals" and r.decisions[-1]["payoff"] == "stage"


def test_daily_loss_limit_exits_open_trades_and_stops_new_ones_for_the_day():
    r = trader("proposals", daily_loss_limit=1.0)
    now = at(DAY, 10, 0)
    priced, bars = market(now)
    gen = r.propose(priced, bars, now)
    best = gen.best()
    r.approve(priced, now, bars, best.key, best.style, best.holding)
    r.sim.mark(priced, at(DAY, 10, 3))
    assert r.day_gd(at(DAY, 10, 3)) < 0                                 # costs alone put the day in loss
    assert r.check_loss(priced, at(DAY, 10, 3)) is True
    assert not r.sim.open_positions()
    assert all(p.exit_reason == "daily_loss_limit" for p in r.sim.closed_positions())
    assert r.blocked(at(DAY, 11, 0)).startswith("daily loss limit")
    skipped = r.approve(priced, at(DAY, 11, 0), bars, best.key, best.style, best.holding)
    assert skipped["payoff"] == "skip"
    assert r.blocked(at(DAY + timedelta(days=1), 10, 0)) is None


def test_kill_switch_exits_everything_until_resumed():
    r = trader("paper", max_open=3)
    now = at(DAY, 10, 0)
    priced, bars = market(now)
    assert r.on_capture(priced, now, bars)["payoff"] == "placed"
    n = r.shutdown("feed looks wrong", priced, at(DAY, 10, 6))
    assert n == 1 and not r.sim.open_positions()
    assert r.sim.closed_positions()[0].exit_reason == "kill_switch"
    nxt = DAY + timedelta(days=1)
    made = r.on_capture(priced, at(nxt, 10, 0), bars)
    assert made["payoff"] == "skip" and made["reason"].startswith("kill switch")
    r.resume(at(nxt, 10, 30))
    assert r.halted is None and r.blocked(at(nxt, 10, 30)) is None
    payoffs = [d["payoff"] for d in r.decisions]
    assert payoffs == ["placed", "shutdown", "skip", "resume"]


def test_every_decision_reaches_the_sqlite(store):
    r = trader("paper", store=store, max_open=3)
    now = at(DAY, 10, 0)
    priced, bars = market(now)
    made = r.on_capture(priced, now, bars)
    r.shutdown("end of test", priced, at(DAY, 10, 9))
    actions = [a for a in store.sim_actions() if a["action"] == JOURNAL_ACTION]
    assert [a["detail"]["payoff"] for a in actions] == ["placed", "shutdown"]
    assert actions[0]["trade_id"] == made["trade_id"] and actions[0]["detail"]["top"]
    trades = paper_trades(store)
    assert [x["trade_id"] for x in trades] == [made["trade_id"]] and trades[0]["reason"] == "kill_switch"


def test_consistency_passes_like_for_like_and_flags_a_different_paper():
    replay = [{"trade_id": f"R{i}", "day": f"2026-01-{i + 1:02d}", "key": "iron_condor",
               "gd": (500.0 if i % 3 else -400.0)} for i in range(24)]
    same = consistency(list(replay), replay, sessions=70)
    assert same["consistent"] and same["verdict"] == "consistent" and same["agreement"] == 1.0
    short = consistency(list(replay), replay, sessions=30)
    assert not short["consistent"] and short["verdict"].startswith("consistent so far")
    worse = [dict(x, gd=x["gd"] - 2500.0) for x in replay]
    bad = consistency(worse, replay, sessions=70)
    assert bad["verdict"] == "not consistent"
    failed = {c["name"] for c in bad["checks"] if c["status"] == "fail"}
    assert {"expectancy", "drawdown"} <= failed
    fewer = consistency(replay[:8], replay, sessions=70)
    assert "trade rate" in {c["name"] for c in fewer["checks"] if c["status"] == "fail"}


def test_replay_harness_calls_the_capture_hook_after_every_mark():
    hist = price_history(synthetic_history(date(2026, 1, 5), 2, DEFAULT, interval_minutes=60, seed=3,
                                           strikes_each_side=8), DEFAULT)
    seen = []
    backtest(Plan("hook", LIBRARY["iron_condor"]), hist, DEFAULT,
                on_capture=lambda sim, priced, ts: seen.append(ts))
    assert seen == [ts for ts, _ in hist]


def test_generator_plan_replays_with_the_paper_rules():
    hist = price_history(synthetic_history(date(2026, 1, 5), 4, DEFAULT, interval_minutes=30, seed=7,
                                           strikes_each_side=10), DEFAULT)
    prior = synthetic_daily_bars(date(2025, 1, 6), 60, seed=7, spot=hist[0][1].frame.spot)
    gen = TradeGenerator(GeneratorRules(paths=200, min_score=-10.0), DEFAULT, settings=OPEN_DOOR)
    plan = generator_plan(gen, PaperRules(stage="paper", max_open=1, daily_loss_limit=1e9), prior)
    res = backtest(plan, hist, DEFAULT, risk_limits=RiskLimits())
    assert res.trades
    trader_ = plan.builder.traders[0]
    assert trader_.rules.stage == "paper"
    assert any(d["payoff"] == "proposed" for d in trader_.decisions)


def test_desk_paper_matches_the_replay_on_the_same_snapshots():
    report = desk_paper_study(days=6, seed=7, generator_rules=GeneratorRules(paths=200), min_sessions=5)
    assert report["paper"]["trades"] > 0
    assert report["consistent"], report["checks"]
    assert report["agreement"] == 1.0


def test_unattended_paper_on_stored_snapshots_matches_the_replay(tmp_path):
    from optionselling.telemetry import TelemetryStore

    cfg = replace(DEFAULT, capture_interval_minutes=15)
    start = date(2026, 1, 5)
    store = TelemetryStore(tmp_path / "paper.db", cfg)
    try:
        feed = SyntheticFeed(seed=7, move_spot=True, expiry_base=start, cfg=cfg)
        raw = synthetic_daily_bars(start - timedelta(days=440), 300, seed=7, long_trade_vol=feed.vix / 100.0 / 1.1)
        scale = feed.spot / raw[-1]["close"]
        for b in raw:
            if date.fromisoformat(b["day"]) < start:
                store.save_daily_bar(date.fromisoformat(b["day"]), b["open"] * scale, b["high"] * scale,
                                     b["low"] * scale, b["close"] * scale, feed.vix, "synthetic")
        collector = PaperCollector(feed, store, cfg, TradeGenerator(GeneratorRules(paths=200), cfg))
        now, end = datetime.combine(start, time(9, 0), market_zone(cfg)), start + timedelta(days=7)
        while now.date() <= end:
            collector.step(now)
            now += timedelta(minutes=5)
        assert collector.trader.placed
        hist = price_history(store_history(store, datetime.combine(start, time(0), market_zone(cfg)),
                                           datetime.combine(end + timedelta(days=1), time(0), market_zone(cfg))), cfg)
        prior = store.daily_bars(end=start - timedelta(days=1))
        report = paper_report(store, hist, TradeGenerator(GeneratorRules(paths=200), cfg), PaperRules(stage="paper"),
                                prior, start, end, cfg, min_sessions=5)
    finally:
        store.close()
    assert report["paper"]["trades"] > 0
    assert report["consistent"], report["checks"]


def test_cli_generate_and_generator_test(capsys):
    from optionselling.cli import main

    main(["generate", "--rejected", "--show", "3", "--paths", "200"])
    out = capsys.readouterr().out
    assert "Proposal:" in out and "Passed (" in out and "Rejected (" in out
    main(["generator-test", "--days", "4", "--paths", "200", "--min-sessions", "60"])
    out = capsys.readouterr().out
    assert "Verdict over 4 sessions" in out and "same days and strategies" in out
