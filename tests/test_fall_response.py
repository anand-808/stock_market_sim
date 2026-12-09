"""Step 7: fall-response study, and its use by the evaluator and the exit manager."""
import math
from dataclasses import replace
from datetime import date, timedelta

import numpy as np
import pytest

from optionselling.evaluator import EvaluatorSettings, evaluate_entry
from optionselling.fall_response import (
    ALL,
    BAND_LABELS,
    NO_FALL,
    FallResponseTable,
    FallRules,
    band_of,
    concatenate_bars,
    fall_events,
    fall_table_cached,
    session_move_pct,
    stability_report,
)
from optionselling.exits import ExitManager, ExitManagerRules
from optionselling.simulator import Simulator
from optionselling.strategies import LIBRARY, BUYING_LIBRARY, build
from optionselling.volatility import AsymmetricParams, synthetic_daily_bars

FAST = EvaluatorSettings(paths=800)


@pytest.fixture(scope="module")
def long_bars():
    return synthetic_daily_bars(date(2018, 1, 1), 1500, seed=11)


@pytest.fixture(scope="module")
def table(long_bars):
    return FallResponseTable.from_bars(long_bars)


def scaled_bars(last_close: float, days: int = 300, seed: int = 3):
    raw = synthetic_daily_bars(date(2025, 1, 6), days, seed=seed, long_trade_vol=0.12)
    k = last_close / raw[-1]["close"]
    return [dict(b, open=b["open"] * k, high=b["high"] * k, low=b["low"] * k, close=b["close"] * k) for b in raw]


def test_bands():
    assert band_of(-0.7) == "0.5-1%" and band_of(-1.0) == "1-2%" and band_of(-2.5) == "2-3%" and band_of(-3.5) == "3%+"
    assert band_of(-0.2) is None and band_of(0.8) is None and band_of(math.nan) is None
    assert BAND_LABELS == ("0.5-1%", "1-2%", "2-3%", "3%+")


def test_events_line_up_with_the_next_sessions():
    closes = [100.0, 101.0, 100.0, 101.0, 100.0, 98.0, 99.0, 97.0, 97.5]
    bars = [{"day": f"2026-01-{i + 5:02d}", "open": c, "high": c, "low": c, "close": c, "vix_close": 10.0 + i}
            for i, c in enumerate(closes)]
    regimes = {b["day"]: ("stressed" if i == 4 else "calm") for i, b in enumerate(bars)}
    ev = fall_events(bars, regimes, trailing=3)
    i = ev.days.index("2026-01-10")               # the 2 percent fall from 100 to 98
    assert ev.move_pct[i] == pytest.approx(-2.0)
    assert ev.regime[i] == "stressed"              # the regime at the previous close
    assert ev.payoffs["vix_change"][i] == pytest.approx(1.0)
    r = np.diff(np.log(closes))
    base = np.mean(r[1:4] ** 2)                   # the three sessions before the fall
    assert ev.payoffs["vol_multiple_1"][i] == pytest.approx(abs(r[5]) / math.sqrt(base))
    assert ev.payoffs["vol_multiple_2"][i] == pytest.approx(math.sqrt(np.mean(r[5:7] ** 2) / base))
    assert math.isnan(ev.payoffs["vol_multiple_5"][i])          # not enough sessions left


def test_falls_raise_vix_and_volatility(table):
    cell, calm = table.study[ALL]["1-2%"], table.study[ALL][NO_FALL]
    assert cell["vix_change"]["count"] >= 50
    assert cell["vix_change"]["q50"] > calm["vix_change"]["q50"] + 0.5
    assert cell["vol_multiple_1"]["q50"] > calm["vol_multiple_1"]["q50"] * 1.1
    slopes = table.slopes()[ALL]
    assert slopes["vix_change"]["per_pct_fall"] > 3 * slopes["vix_change"]["se"]
    assert slopes["vol_multiple_1"]["per_pct_fall"] > 0


def test_done_when_stable_across_periods(long_bars):
    rep = stability_report(long_bars, periods=3)
    assert rep["stable"], rep["reasons"]
    assert all(p["falls"] >= 20 for p in rep["periods"])
    for name in ("vix_change", "vol_multiple_1", "vol_multiple_5"):
        assert rep["payoffs"][name]["same_sign"] and rep["payoffs"][name]["close"]


def test_a_history_whose_reaction_changes_is_not_stable():
    daily_long = 0.15 ** 2 / 252
    flat = AsymmetricParams(omega=daily_long, alpha=0.0, lean=0.0, beta=0.0)     # no reaction to anything
    bars = concatenate_bars(synthetic_daily_bars(date(2018, 1, 1), 750, seed=11),
                            synthetic_daily_bars(date(2018, 1, 1), 750, seed=61, params=flat))
    days = [b["day"] for b in bars]
    assert days == sorted(days) and len(set(days)) == len(days)
    rep = stability_report(bars, periods=3)
    assert not rep["stable"] and rep["reasons"]


def test_lookup_fallbacks_and_quantiles(table):
    band = table.lookup(-1.4, "calm")
    assert band.source == "band" and band.regime == "calm" and band.band == "1-2%" and band.count >= table.min_count
    deep = table.lookup(-2.6, "calm")
    assert deep.source == "regression" and deep.band == "2-3%"
    thin = table.lookup(-1.4, "stressed")                      # few stressed falls: pooled numbers
    assert thin.regime == ALL
    none = table.lookup(0.4, "calm")
    assert not none.is_fall and none.source == "none" and math.isfinite(none.no_fall["vix_change"])
    for r in (band, deep):
        q = r.vix_change
        assert q["q10"] <= q["q25"] <= q["q50"] <= q["q75"] <= q["q90"]
        assert all(r.vol_multiple[k]["q50"] > 0 for k in range(1, 6))
    assert table.lookup(-4.0).vix_median() > table.lookup(-2.5).vix_median()
    assert table.lookup(-4.0).vol_median(1) > table.lookup(-2.5).vol_median(1) > 1.0
    assert "after a fall of 2.6%" in deep.text(2)


def test_save_and_load(table, tmp_path):
    path = tmp_path / "fall.json"
    table.save(path)
    again = FallResponseTable.load(path)
    for move, regime in ((-1.4, "calm"), (-2.6, None), (-0.7, "trending")):
        a, b = table.lookup(move, regime), again.lookup(move, regime)
        assert (a.source, a.regime, a.count) == (b.source, b.regime, b.count)
        assert a.vix_median() == pytest.approx(b.vix_median()) and a.vol_median(3) == pytest.approx(b.vol_median(3))
    with pytest.raises(ValueError):
        FallResponseTable.from_dict({"kind": "other"})


def test_session_move_and_cache():
    bars = scaled_bars(24000.0)
    last = date.fromisoformat(bars[-1]["day"])
    assert session_move_pct(bars, 23520.0, last + timedelta(days=1)) == pytest.approx(-2.0)
    assert session_move_pct(bars, 23520.0, last) == pytest.approx((23520.0 / bars[-2]["close"] - 1) * 100)
    assert math.isnan(session_move_pct([], 100.0, last))
    assert fall_table_cached(bars[:100]) is None
    assert fall_table_cached(bars) is fall_table_cached(bars)


# ---- evaluator ---------------------------------------------------------------------------------


def test_evaluator_reads_the_table_after_a_fall(priced, now, table):
    fallen = scaled_bars(priced.frame.spot / 0.978)            # the spot is 2.2 percent below the last close
    flat = scaled_bars(priced.frame.spot)
    sort_b = build(LIBRARY["short_strangle"], priced)
    quiet = evaluate_entry(sort_b, priced, flat, now, settings=FAST, fall_table=table)
    assert "Fall response" not in {c.name for c in quiet.checks} and "fall_response" not in quiet.numbers
    plain = evaluate_entry(sort_b, priced, fallen, now, settings=FAST)
    read = evaluate_entry(sort_b, priced, fallen, now, settings=FAST, fall_table=table)
    check = next(c for c in read.checks if c.name == "Fall response")
    pcr = read.numbers["fall_response"]
    assert pcr["band"] == "2-3%" and pcr["path_scale"] > 1.0 and check.status in ("warn", "fail")
    assert read.numbers["tail_loss"] < plain.numbers["tail_loss"]          # wider moves after the fall
    strict = evaluate_entry(sort_b, priced, fallen, now, settings=FAST, fall_table=table,
                             fall_rules=FallRules(fail_multiple=1.05))
    assert not strict.take and any(r.startswith("Fall response") for r in strict.reasons)
    proc = evaluate_entry(build(BUYING_LIBRARY["long_call"], priced), priced, fallen, now, "intraday",
                           settings=FAST, fall_table=table)
    assert next(c for c in proc.checks if c.name == "Fall response").status == "pass"
    cv = evaluate_entry(sort_b, priced, fallen, now, settings=EvaluatorSettings(paths=300, method="garch"),
                         fall_table=table)
    assert cv.numbers["fall_response"]["path_scale"] == 1.0     # the recursion already reacts to falls


# ---- exit manager ---------------------------------------------------------------------------


@pytest.fixture
def placed(cfg, t0, p0):
    sim = Simulator(cfg)
    return sim, sim.place(build(LIBRARY["short_strangle"], p0), p0, t0)


def test_exit_manager_fall_rule(cfg, placed, p0, t0, table):
    _, pos = placed
    rules = ExitManagerRules(wall_break="off", cost_after_decay=1.0)
    now = t0 + timedelta(hours=1)
    fallen = replace(pos.last_mark, spot=pos.last_mark.spot * 0.978)
    yesterday = t0 - timedelta(days=3)                                  # the previous operating day (a Friday)
    mgr = ExitManager(rules, cfg, fall_table=table)
    mgr.evaluate(pos, replace(pos.last_mark, ts=yesterday), p0, yesterday)   # sees the previous close
    acts = mgr.evaluate(pos, fallen, p0, now)
    g = [a for a in acts if a.kind == "sl"]
    assert g and g[0].reason == "fall_response" and g[0].value == pytest.approx(pos.sl_gd * 0.5)
    assert ("flag", "fall_tightened") in [(a.kind, a.reason) for a in acts]
    pos.flags["fall_tightened"] = True
    assert not [a for a in mgr.evaluate(pos, fallen, p0, now) if a.reason == "fall_response"]
    pos.flags.pop("fall_tightened")
    exit = ExitManager(rules, cfg, fall_table=table, fall_rules=FallRules(exit_multiple=1.1))
    exit.note_close(yesterday.date(), pos.last_mark.spot)
    assert [(a.kind, a.reason) for a in exit.evaluate(pos, fallen, p0, now)] == [("exit", "fall_response")]
    small = replace(pos.last_mark, spot=pos.last_mark.spot * 0.998)
    assert not [a for a in exit.evaluate(pos, small, p0, now) if a.reason == "fall_response"]
    without = ExitManager(rules, cfg)
    without.note_close(yesterday.date(), pos.last_mark.spot)
    assert not [a for a in without.evaluate(pos, fallen, p0, now) if a.reason == "fall_response"]


def test_cli_fall_study_and_evaluate(tmp_path, capsys):
    from optionselling.cli import main

    path = tmp_path / "fall.json"
    main(["fall-study", "--days", "900", "--move", "-1.6", "--regime", "calm", "--save", str(path)])
    out = capsys.readouterr().out
    assert "Stable across 3 periods" in out and "Lookup: after a fall of 1.6%" in out and path.exists()
    main(["evaluate", "--strategy", "short_strangle", "--move", "-2.2", "--fall-table", str(path)])
    out = capsys.readouterr().out
    assert "Fall response:" in out
