"""Walk-forward testing of rules and the pass gate (plan step 1.4).

Each rule is run once for every exit setting in a small grid (stop distance, target, buying or selling the
option). For each test year the setting with the best result on the years before it is chosen and only that
year's trades of that setting are kept, so every trade in the out-of-sample record comes from a choice made
without seeing its year. The pass gate then reads that record:

* at least `min_trades` out-of-sample trades, and a profit after costs with a profit factor above 1.1;
* profitable in at least 60% of the test years, and no single year making more than half of the profit;
* still profitable on recorded option prices where they exist (April 2025 on), not only on estimated ones.

Passing is a proposal: the user approves which rules go on to paper trading.
"""
from __future__ import annotations

from dataclasses import dataclass, replace
from itertools import product

import numpy as np
import pandas as pd

from .backtest import Market, Setup, simulate, summary
from .rules import Rule


@dataclass(frozen=True)
class Variant:
    stop_atr: float
    target_r: float | None
    trade: str

    @property
    def key(self) -> str:
        tgt = "none" if self.target_r is None else f"{self.target_r:g}R"
        return f"{self.trade} stop {self.stop_atr:g}ATR target {tgt}"

    def apply(self, rule: Rule) -> Rule:
        exits = replace(rule.exits, stop_atr=self.stop_atr, target_r=self.target_r)
        if self.trade == "sell":
            exits = replace(exits, premium_stop=1.0)        # a sold option is closed if its premium doubles
        return rule.with_(exits=exits, trade=self.trade)


def default_grid(rule: Rule) -> list[Variant]:
    stops = (0.75, 1.25) if rule.style == "intraday" else (1.0, 1.5)
    targets = (1.5, 2.5, None)
    return [Variant(s, t, tr) for s, t, tr in product(stops, targets, ("buy", "sell"))]


@dataclass
class WalkForward:
    rule: Rule
    variants: dict[str, pd.DataFrame]          # every variant's full trade list
    chosen: dict[int, str]                      # test year -> variant chosen on the years before it
    oos: pd.DataFrame                           # the out-of-sample trades

    def report(self) -> dict:
        return {"rule": self.rule.name, "style": self.rule.style, "description": self.rule.description,
                "chosen": self.chosen, "oos": summary(self.oos)}


def _score(trades: pd.DataFrame, min_trades: int) -> float:
    if len(trades) < min_trades:
        return -np.inf
    r = trades["r"].clip(-3, 6)
    # mean R, shrunk towards zero when there are few trades
    return float(r.mean() * len(r) / (len(r) + 50))


def walk_forward(rule: Rule, mkt: Market, setup: Setup, grid: list[Variant] | None = None,
                 first_test_year: int = 2018, min_train_trades: int = 30) -> WalkForward:
    grid = grid or default_grid(rule)
    f = mkt.f
    signals = (rule.long_when(f).fillna(False).to_numpy(dtype=bool),
               rule.short_when(f).fillna(False).to_numpy(dtype=bool))
    variants = {v.key: simulate(v.apply(rule), mkt, setup, signals=signals) for v in grid}
    years = sorted({d.year for d in mkt.days if d.year >= first_test_year})
    chosen: dict[int, str] = {}
    parts = []
    for year in years:
        best_key, best = None, -np.inf
        for key, trades in variants.items():
            if trades.empty:
                continue
            yr = pd.to_datetime(trades["entry_ts"]).dt.year
            sc = _score(trades[yr < year], min_train_trades)
            if sc > best:
                best_key, best = key, sc
        if best_key is None:
            continue
        chosen[year] = best_key
        trades = variants[best_key]
        parts.append(trades[pd.to_datetime(trades["entry_ts"]).dt.year == year].assign(variant=best_key))
    oos = pd.concat(parts, ignore_index=True) if parts else pd.DataFrame()
    return WalkForward(rule, variants, chosen, oos)


@dataclass(frozen=True)
class Gate:
    min_trades: int = 100
    min_profit_factor: float = 1.1
    min_positive_years: float = 0.6
    max_best_year_share: float = 0.5
    min_real_trades: int = 20


def pass_gate(wf: WalkForward, real_check: pd.DataFrame | None = None, gate: Gate = Gate()) -> dict:
    """Verdict on a rule's out-of-sample record; `real_check` is the same period's trades on recorded prices."""
    s = summary(wf.oos)
    reasons = []
    if s.get("trades", 0) < gate.min_trades:
        reasons.append(f"only {s.get('trades', 0)} out-of-sample trades (need {gate.min_trades})")
    if s.get("trades", 0):
        if s["net"] <= 0:
            reasons.append(f"loses after costs (Rs {s['net']:,})")
        if s["profit_factor"] < gate.min_profit_factor:
            reasons.append(f"profit factor {s['profit_factor']} (need {gate.min_profit_factor})")
        if s["years"] and s["positive_years"] / s["years"] < gate.min_positive_years:
            reasons.append(f"profitable in {s['positive_years']} of {s['years']} years")
        if s["net"] > 0 and s.get("best_year_share") and s["best_year_share"] > gate.max_best_year_share:
            reasons.append(f"one year makes {100 * s['best_year_share']:.0f}% of the profit")
    real = None
    if real_check is not None and len(real_check):
        real = summary(real_check)
        if real["trades"] >= gate.min_real_trades and real["net"] <= 0:
            reasons.append(f"loses on recorded option prices (Rs {real['net']:,} over {real['trades']} trades)")
    return {"rule": wf.rule.name, "passed": not reasons, "reasons": reasons, "oos": s, "recorded_prices": real,
            "chosen": wf.chosen}
