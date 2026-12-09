"""Step 10: backtester."""
from datetime import date, time

import pytest

from optionselling.config import DEFAULT
from optionselling.harness import (
    Plan,
    _exit_verdict,
    bar_history,
    bars_from_history,
    compare_exit_rules,
    fixed_buyer_rules,
    price_history,
    backtest,
    summary_table,
    synthetic_history,
    walk_forward_splits,
    walk_forward_choice,
)
from optionselling.buyer import BuyerExitRules, RiskLimits
from optionselling.strategies import LIBRARY, BUYING_LIBRARY, with_strike_style
from optionselling.volatility import rule_regime, synthetic_daily_bars


@pytest.fixture(scope="module")
def rich_world():
    """IV rich: the market realizes 60 percent of its VIX."""
    return price_history(synthetic_history(date(2026, 1, 5), 40, DEFAULT, interval_minutes=30, seed=3,
                                           realized_ratio=0.6), DEFAULT)


SIMPLE = Plan("simple: short strangle", LIBRARY["short_strangle"])
BAD = Plan("bad: OTM long strangle daily", with_strike_style(BUYING_LIBRARY["long_strangle"], "otm"))


def test_simple_strategy_believable_and_bad_one_shown_as_bad(rich_world):
    """Done when: a known simple strategy gives believable results and a deliberately bad one is shown as bad."""
    simple = backtest(SIMPLE, rich_world).metrics()
    bad = backtest(BAD, rich_world).metrics()
    assert simple["trades"] >= 15 and bad["trades"] >= 30
    assert simple["expectancy"] > 0 and simple["win_rate"] > 0.6
    assert bad["expectancy"] < 0 and bad["win_rate"] < 0.3
    assert bad["gd_total"] < 0 < simple["gd_total"]
    assert simple["costs"] > 0 and bad["costs"] > 0                    # costs always included


def test_touch_fills_cost_more_than_mid(rich_world):
    touch = backtest(BAD, rich_world).metrics()
    mid = backtest(Plan("bad at mid", BAD.template, fill="mid"), rich_world).metrics()
    assert touch["expectancy"] < mid["expectancy"]


def test_splits_keep_the_final_period_untouched(rich_world):
    res = backtest(SIMPLE, rich_world)
    splits = walk_forward_splits(res.days, folds=3, final_fraction=0.2)
    assert [s[0] for s in splits] == ["fold1", "fold2", "fold3", "final"]
    assert splits[-1][2] == res.days[-1] and splits[0][1] == res.days[0]
    hidden = res.by_split(splits)
    assert hidden["final"] == "untouched" and isinstance(hidden["fold1"], dict)
    shown = res.by_split(splits, reveal_final=True)
    assert sum(m["trades"] for m in shown.values()) == len(res.trades)
    with pytest.raises(ValueError):
        walk_forward_splits(res.days[:2], folds=3)


def test_walk_forward_choice_and_summary(rich_world):
    plans = [SIMPLE, BAD]
    days = sorted({ts.date() for ts, _ in rich_world})
    choices = walk_forward_choice(plans, rich_world, walk_forward_splits(days, folds=3))
    assert [c["fold"] for c in choices] == ["fold2", "fold3"]
    assert all(c["chosen"] == SIMPLE.name for c in choices)
    rows = summary_table({p.name: backtest(p, rich_world) for p in plans})
    assert rows[0]["expectancy"] > rows[1]["expectancy"]


def test_results_by_regime(rich_world):
    regimes = rule_regime(bars_from_history(rich_world))
    res = backtest(SIMPLE, rich_world, regimes=regimes)
    groups = res.by("regime")
    assert set(groups) <= {"calm", "trending", "stressed", None}
    assert sum(m["trades"] for m in groups.values()) == len(res.trades)


def test_carry_trades_hold_overnight_and_pay_decay(rich_world):
    rules = BuyerExitRules(gap_plan="exit_early", gap_exit_minutes=20, decay_vs_profit_fraction=1e9,
                                 time_stop_sessions=10)
    plan = Plan("BTST long call", BUYING_LIBRARY["long_call"], entry_times=(time(15, 10),),
                holding="btst", buyer_rules=rules)
    res = backtest(plan, rich_world)
    overnight = [r for r in res.trades if r.exited_at and r.exited_at.date() > r.opened_at.date()]
    assert len(overnight) >= 20
    assert all(r.decay_paid > 0 for r in overnight)
    weekend = [r for r in overnight if r.opened_at.weekday() == 4]
    weekday = [r for r in overnight if r.opened_at.weekday() < 3]
    assert weekend and weekday
    assert min(r.decay_paid for r in weekend) > 0
    assert any(r.reason == "gap_plan" for r in overnight)


def test_rule_set_comparison_and_limits(rich_world):
    fixed = backtest(Plan("fixed", BUYING_LIBRARY["long_call"], buyer_rules=fixed_buyer_rules()), rich_world)
    rules = backtest(Plan("rules", BUYING_LIBRARY["long_call"]), rich_world)
    assert "time_stop" in rules.reasons() and "time_stop" not in fixed.reasons()
    assert fixed.metrics()["trades"] == rules.metrics()["trades"] == 40
    tight = backtest(Plan("limited", BUYING_LIBRARY["long_call"]), rich_world,
                        risk_limits=RiskLimits(daily_loss_limit=1, weekly_loss_limit=3_000, cooloff_minutes=0))
    assert tight.refused and len(tight.trades) < 40


BARS = [
    {"day": "2026-01-05", "open": 24000.0, "high": 24180.0, "low": 23910.0, "close": 24150.0, "vix_close": 14.0},
    {"day": "2026-01-06", "open": 24140.0, "high": 24160.0, "low": 23880.0, "close": 23900.0, "vix_close": None},
    {"day": "2026-01-07", "open": 23920.0, "high": 24010.0, "low": 23850.0, "close": 23990.0, "vix_close": 12.5},
]


def test_bar_history_follows_each_daily_bar():
    history = bar_history(BARS, DEFAULT, interval_minutes=15, seed=5, vix=13.0)
    for bar in BARS:
        frames = [f for ts, f in history if ts.date().isoformat() == bar["day"]]
        levels = [f.spot for f in frames]
        assert len(frames) > 10
        assert levels[0] == pytest.approx(bar["open"]) and levels[-1] == pytest.approx(bar["close"])
        assert max(levels) == pytest.approx(bar["high"]) and min(levels) == pytest.approx(bar["low"])
        up = bar["close"] >= bar["open"]
        assert (levels.index(min(levels)) < levels.index(max(levels))) == up   # the low comes first on an up day
    closes = {ts.date().isoformat(): f.vix for ts, f in history}
    assert closes["2026-01-05"] == pytest.approx(14.0)
    assert closes["2026-01-06"] == pytest.approx(14.0)   # no VIX close: keeps the previous one
    assert closes["2026-01-07"] == pytest.approx(12.5)
    again = bar_history(BARS, DEFAULT, interval_minutes=15, seed=5, vix=13.0)
    other = bar_history(BARS, DEFAULT, interval_minutes=15, seed=6, vix=13.0)
    assert [f.spot for _, f in again] == [f.spot for _, f in history]
    assert [f.spot for _, f in other] != [f.spot for _, f in history]
    with pytest.raises(ValueError):
        bar_history([{"day": "2026-01-05", "open": None, "high": 1, "low": 1, "close": 1}])


def test_exit_rule_comparison_reports_each_case_and_a_verdict():
    bars = synthetic_daily_bars(date(2026, 1, 5), 12, seed=4)
    worlds = [(f"path {k}", price_history(bar_history(bars, DEFAULT, interval_minutes=30, seed=k), DEFAULT))
              for k in (1, 2)]
    intraday = (("intraday", time(10, 0)),)
    report = compare_exit_rules(worlds, DEFAULT, cases=intraday)
    h = report["holding_types"]["intraday"]
    assert report["worlds"] == ["path 1", "path 2"] and len(h["cases"]) == 4 and h["scored"] == 4
    assert h["summary"]["rules"]["trades"] == h["summary"]["baseline"]["trades"] == 4 * 12
    assert "time_stop" not in h["summary"]["baseline"]["reasons"]
    assert all(row["rules_folds"]["final"] == "untouched" for row in h["cases"])
    assert isinstance(h["beats"], bool) and h["beats"] == (h["why_not"] == [])
    shown = compare_exit_rules(worlds[:1], DEFAULT, cases=intraday, reveal_final=True)
    assert isinstance(shown["holding_types"]["intraday"]["cases"][0]["rules_folds"]["final"], dict)

    same = compare_exit_rules(worlds[:1], DEFAULT, rules=fixed_buyer_rules(), cases=intraday)
    s = same["holding_types"]["intraday"]
    assert s["wins"] == 0 and not s["beats"] and "mean expectancy is not higher" in s["why_not"]


def _case(rules_exp, ref_exp, rules_dd=100.0, ref_dd=100.0):
    def side(e, dd):
        return {"trades": 10, "expectancy": e, "gd_total": 10 * e, "win_rate": 0.5, "max_drawdown": dd}
    return {"world": "w", "strategy": "s", "rules": side(rules_exp, rules_dd), "baseline": side(ref_exp, ref_dd)}


def test_exit_verdict_needs_higher_mean_enough_wins_and_no_worse_drawdown():
    none = {"rules": {}, "baseline": {}}
    good = _exit_verdict([_case(50, 10), _case(40, 20), _case(5, 10)], none, 2 / 3)
    assert good["beats"] and good["wins"] == 2 and good["why_not"] == []
    lucky = _exit_verdict([_case(500, 10), _case(1, 20), _case(5, 10)], none, 2 / 3)
    assert not lucky["beats"] and lucky["why_not"] == ["wins 1 of 3 cases, below 67%"]
    deeper = _exit_verdict([_case(50, 10, rules_dd=300), _case(40, 20, rules_dd=300)], none, 2 / 3)
    assert not deeper["beats"] and deeper["why_not"] == ["mean drawdown is worse"]
    empty = _exit_verdict([], none, 2 / 3)
    assert not empty["beats"] and empty["why_not"] == ["no trades on one side"]
