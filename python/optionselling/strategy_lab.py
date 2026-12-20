"""The strategy lab: everything Phase 1 tests, run on the same market and the same option prices.

* `load_lab` builds the 1-minute market (12 years of Nifty, the indicator panel, VIX), the option price
  source (recorded candles where they exist, the anchored estimator elsewhere) and the expiry calendar.
* `test_rules` runs every starter rule through walk-forward testing and the pass gate.
* `model_rule` turns out-of-sample model probabilities into a rule (long when the long probability is in the
  top tenth of the previous year's predictions and above the short one), so a model is tested exactly as a
  rule is.
* `filter_rule` is the trade filter (meta-labelling): a rule's signals kept only where a model trained on
  that rule's earlier trades gives them a good chance.

Every result is out of sample: settings, thresholds and models for a year are all chosen on earlier years.
"""
from __future__ import annotations

import json
from dataclasses import dataclass
from datetime import date
from pathlib import Path

import numpy as np
import pandas as pd

from .backtest import Market, PriceSource, Setup, simulate, summary
from .indicators import feature_frame
from .minute_store import MinuteStore, session_days
from .option_estimator import ChainSurfaces, OptionEstimator, TradingClock, expiry_calendar
from .option_store import OptionStore
from .rules import Rule, starter_rules
from .underlyings import ACTIVE as _U
from .underlyings import expiry_calendar as index_expiry_calendar
from .walkforward import WalkForward, pass_gate, walk_forward

ROOT = Path(__file__).resolve().parent.parent
SURFACES = _U.surfaces                # data/option_surfaces.parquet for Nifty
REAL_FROM = date(2025, 4, 1)        # recorded option candles start here


@dataclass
class Lab:
    mkt: Market
    setup: Setup
    real_setup: Setup | None        # recorded candles where they exist (None when the store is empty)


def load_lab(start: str | None = None, with_recorded: bool = True) -> Lab:
    store = MinuteStore()
    keep = session_days(store, _U.minute_series)
    m = store.load(_U.minute_series, start=start)
    m = m[[d in keep for d in m.index.date]]
    v = store.load("vix_5m", start=start)
    mkt = Market(feature_frame(m, v))
    clock = TradingClock(keep)
    cal = (expiry_calendar(sorted(keep), date(2015, 1, 1), date(2027, 6, 30)) if _U.is_nifty
           else index_expiry_calendar(_U, sorted(keep), date(2015, 1, 1), date(2027, 6, 30)))   # Bank Nifty: as before
    est = OptionEstimator.load()
    surfaces = ChainSurfaces.load(est, SURFACES, clock)
    setup = Setup(est=est, clock=clock, calendar=cal, prices=PriceSource(est, surfaces, None))
    real = None
    if with_recorded and _U.is_nifty:      # recorded option candles exist for Nifty only
        ostore = OptionStore()
        if ostore.months():
            real = Setup(est=est, clock=clock, calendar=cal, prices=PriceSource(est, surfaces, ostore))
    if real is None and not _U.is_nifty:   # no recorded candles: the labs' "real" prices are the estimator's
        real = setup
    return Lab(mkt, setup, real)


def recorded_check(rule: Rule, lab: Lab, wf: WalkForward) -> pd.DataFrame | None:
    """The out-of-sample trades since recorded prices begin, re-run on recorded candles with the same choices."""
    if lab.real_setup is None or wf.oos.empty:
        return None
    from .walkforward import Variant
    parts = []
    for year, key in wf.chosen.items():
        if year < REAL_FROM.year:
            continue
        trade, _, stop, _, target = key.split(" ")
        variant = Variant(float(stop.replace("ATR", "")), None if target == "none" else float(target[:-1]), trade)
        assert variant.key == key, (variant.key, key)
        start = max(date(year, 1, 1), REAL_FROM)
        parts.append(simulate(variant.apply(rule), lab.mkt, lab.real_setup, start=start, end=date(year, 12, 31)))
    return pd.concat(parts, ignore_index=True) if parts else None


def test_rules(lab: Lab, rules: list[Rule] | None = None, log=print) -> list[dict]:
    verdicts = []
    for rule in rules or starter_rules():
        wf = walk_forward(rule, lab.mkt, lab.setup)
        real = recorded_check(rule, lab, wf)
        verdict = pass_gate(wf, real)
        verdict["oos_trades"] = wf.oos
        verdicts.append(verdict)
        s = verdict["oos"]
        log(f"{rule.name:18s} {'PASS' if verdict['passed'] else 'fail'} trades {s.get('trades')} "
            f"net {s.get('net')} pf {s.get('profit_factor')} avg_r {s.get('avg_r')} "
            f"| {'; '.join(verdict['reasons'])}")
    return verdicts


def thresholds_by_year(p: pd.Series, share: float = 0.1) -> dict[int, float]:
    """For each year, the cut-off that the top `share` of the previous year's predictions passed."""
    years = sorted(set(p.index.year))
    cut = {}
    for y in years:
        prev = p[p.index.year == y - 1].dropna()
        if len(prev) > 100:
            cut[y] = float(np.quantile(prev, 1 - share))
    return cut


def model_signals(f_index: pd.DatetimeIndex, probs: pd.DataFrame, share: float = 0.1) -> tuple[np.ndarray, np.ndarray]:
    """Long/short signals on the 1-minute grid from out-of-sample probabilities on decision rows."""
    pl, ps = probs["long_win"], probs["short_win"]
    cl, cs = thresholds_by_year(pl, share), thresholds_by_year(ps, share)
    yl = pl.index.year.map(lambda y: cl.get(y, np.inf)).to_numpy()
    ys = ps.index.year.map(lambda y: cs.get(y, np.inf)).to_numpy()
    long_rows = (pl.to_numpy() >= yl) & (pl.to_numpy() > ps.to_numpy())
    short_rows = (ps.to_numpy() >= ys) & (ps.to_numpy() > pl.to_numpy())
    pos = f_index.get_indexer(probs.index)
    long_, short_ = np.zeros(len(f_index), bool), np.zeros(len(f_index), bool)
    ok = pos >= 0
    long_[pos[ok & long_rows]] = True
    short_[pos[ok & short_rows]] = True
    return long_, short_


def model_rule(name: str, f_index: pd.DatetimeIndex, probs: pd.DataFrame, share: float = 0.1) -> Rule:
    long_, short_ = model_signals(f_index, probs, share)

    def lw(f):
        return pd.Series(long_, index=f.index)

    def sw(f):
        return pd.Series(short_, index=f.index)
    return Rule(name=name, style="intraday", long_when=lw, short_when=sw, atr_col="atr14_5m",
                description=f"model signal: top {int(share * 100)}% of the previous year's predictions")


def save_verdicts(verdicts: list[dict], path: Path) -> None:
    keep = [{k: v for k, v in d.items() if k != "oos_trades"} for d in verdicts]
    path.write_text(json.dumps(keep, indent=1, default=str), encoding="utf-8")


def oos_summary_table(verdicts: list[dict]) -> pd.DataFrame:
    rows = []
    for v in verdicts:
        s = v["oos"]
        r = v.get("recorded_prices") or {}
        rows.append({"rule": v["rule"], "passed": v["passed"], "trades": s.get("trades"), "win_rate": s.get("win_rate"),
                     "net": s.get("net"), "pf": s.get("profit_factor"), "avg_r": s.get("avg_r"),
                     "max_dd": s.get("max_drawdown"), "pos_years": f"{s.get('positive_years')}/{s.get('years')}",
                     "recorded_trades": r.get("trades"), "recorded_net": r.get("net")})
    return pd.DataFrame(rows)


__all__ = ["Lab", "load_lab", "test_rules", "model_rule", "model_signals", "summary", "simulate"]


# ---- the trade filter (meta-labelling) ------------------------------------------------------------

def filter_dataset(lab: Lab, rules: list[Rule], inputs: pd.DataFrame) -> tuple[pd.DataFrame, pd.DataFrame, np.ndarray]:
    """Every signal of every rule, with the model inputs at it, which rule and side it is, and whether Nifty
    then reached 2 ATRs in its favour before 1 ATR against it (the filter's label)."""
    from .features import barrier_labels
    f = lab.mkt.f
    rows, rule_id, side = [], [], []
    for k, rule in enumerate(rules):
        lw = rule.long_when(f).fillna(False).to_numpy(dtype=bool)
        sw = rule.short_when(f).fillna(False).to_numpy(dtype=bool)
        lo_m = rule.window[0].hour * 60 + rule.window[0].minute - 556
        hi_m = rule.window[1].hour * 60 + rule.window[1].minute - 556
        inside = (lab.mkt.minute >= lo_m) & (lab.mkt.minute <= hi_m)
        for arr, sd in ((lw & ~sw & inside, 1), (sw & ~lw & inside, -1)):
            idx = np.flatnonzero(arr)
            rows.append(idx)
            rule_id.append(np.full(len(idx), k))
            side.append(np.full(len(idx), sd))
    rows = np.concatenate(rows)
    rule_id = np.concatenate(rule_id)
    side = np.concatenate(side)
    order = np.argsort(rows, kind="stable")
    rows, rule_id, side = rows[order], rule_id[order], side[order]
    X = inputs.iloc[rows].copy()
    X["side"] = side.astype("float32")
    for k, rule in enumerate(rules):
        X[f"rule_{rule.name}"] = (rule_id == k).astype("float32")
    lab_ = barrier_labels(f, rows)
    win = np.where(side > 0, lab_["long_win"].to_numpy(), lab_["short_win"].to_numpy())
    Y = pd.DataFrame({"win": win}, index=X.index)
    meta = pd.DataFrame({"row": rows, "rule": rule_id, "side": side}, index=X.index)
    return X, Y, meta.to_numpy()


def filtered_rule(rule: Rule, k: int, meta: np.ndarray, probs: pd.Series, n_rows: int, keep_share: float = 0.5) -> Rule:
    """`rule` with only the signals whose filter probability is in the top `keep_share` of that rule's
    predictions in the previous year."""
    mine = meta[:, 1] == k
    p = probs[mine]
    cut = thresholds_by_year(p, keep_share)
    years = p.index.year
    keep = p.to_numpy() >= years.map(lambda y: cut.get(y, np.inf)).to_numpy()
    rows = meta[mine, 0].astype(int)
    sides = meta[mine, 2]
    long_ = np.zeros(n_rows, bool)
    short_ = np.zeros(n_rows, bool)
    long_[rows[keep & (sides > 0)]] = True
    short_[rows[keep & (sides < 0)]] = True

    def lw(f):
        return pd.Series(long_, index=f.index)

    def sw(f):
        return pd.Series(short_, index=f.index)
    return rule.with_(name=f"{rule.name}+filter", long_when=lw, short_when=sw,
                      description=f"{rule.description}; only signals the trade filter rates in its top "
                                  f"{int(keep_share * 100)}%")
