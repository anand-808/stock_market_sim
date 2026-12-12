"""Phase 1.7: the exit model, tested against the fixed stop, target and trail.

While a trade is open, every few minutes: does holding it to its planned exit (the stop, target, trail or time
exit the backtest actually reached) beat closing it now? The model (LightGBM or DL, trained year by year in
models.walk_forward_models) gives that chance; the policy closes a trade at the first check where the chance
falls below a threshold. The threshold for each year is the one that did best on the years before it, so
nothing is tuned on the year being scored.

The rows come from each rule's out-of-sample trades (the exits the walk-forward chose), priced exactly as the
backtest priced them, so "exit now" and "hold" are compared on the same option prices and slippage.
"""
from __future__ import annotations

import math

import numpy as np
import pandas as pd

from .backtest import Market
from .rules import Rule
from .walkforward import Variant

CHECK_EVERY = 5                       # minutes between checks while a trade is open
THRESHOLDS = (0.3, 0.35, 0.4, 0.45, 0.5)
FIRST_THRESHOLD = 0.4                 # the first scored year has no earlier year to choose from


def variant_of(key: str) -> Variant:
    """'buy stop 0.75ATR target 1.5R' -> Variant(0.75, 1.5, 'buy')."""
    trade, _, stop, _, target = key.split(" ")
    return Variant(float(stop.replace("ATR", "")), None if target == "none" else float(target[:-1]), trade)


def _time_exit_bar(mkt: Market, rule: Rule, i: int) -> int:
    ex = rule.exits
    d = int(mkt.day_id[i])
    if ex.hold_days <= 0:
        return mkt.first_at_or_after(d, ex.exit_by)
    return mkt.first_at_or_after(min(d + ex.hold_days, len(mkt.days) - 1), ex.last_day_exit)


def exit_dataset(lab, rule: Rule, oos: pd.DataFrame, inputs: pd.DataFrame,
                 every: int = CHECK_EVERY) -> tuple[pd.DataFrame, pd.DataFrame]:
    """(X, meta). One row per check: the model inputs at the last closed bar plus the trade's state there.
    meta: rule, trade number, the minute-frame row of that bar, the trade's net and year, `gain` (Rs: what
    holding to the real exit gained over closing at this bar's open) and the label `hold` (gain > 0)."""
    mkt, setup = lab.mkt, lab.setup
    slip = setup.slippage
    atr_col = mkt.col(rule.atr_col)
    feats, rows, meta = [], [], []
    for n, t in enumerate(oos.itertuples()):
        v = variant_of(str(t.variant))
        ex = v.apply(rule).exits
        i, k_exit = int(t.signal_i), int(t.exit_i)
        entry = i + 1
        if k_exit - entry <= every:
            continue
        side, buying, is_call = int(t.side), v.trade == "buy", t.kind == "CE"
        sign = 1.0 if buying else -1.0
        atr_v = float(atr_col[i])
        stop_dist = ex.stop_atr * atr_v
        u_in = float(mkt.o[entry])
        stop = u_in - side * stop_dist
        target = u_in + side * ex.target_r * stop_dist if ex.target_r else None
        last = _time_exit_bar(mkt, rule.with_(exits=ex), i)
        path = setup.prices.path(mkt, entry, k_exit + 1, t.expiry, float(t.strike), is_call)
        unit_risk = float(t.risk) / float(t.qty)
        best, moved = u_in, False
        for k in range(entry, k_exit):
            j = k - entry
            if j > 0 and j % every == 0:
                fill_now = slip.fill(max(float(path.o[j]), 0.05), buying=not buying)
                gain = (float(t.prem_out) - fill_now) * sign * float(t.qty)
                c_prev = float(mkt.c[k - 1])
                a_now = float(atr_col[k - 1]) if math.isfinite(atr_col[k - 1]) and atr_col[k - 1] > 0 else atr_v
                feats.append({
                    "held_min": float(j), "left_min": float(last - k),
                    "r_now": (fill_now - float(t.prem_in)) * sign / unit_risk if unit_risk > 0 else 0.0,
                    "move_r": side * (c_prev - u_in) / stop_dist, "best_r": side * (best - u_in) / stop_dist,
                    "to_stop_atr": side * (c_prev - stop) / a_now,
                    "to_target_atr": side * (target - c_prev) / a_now if target is not None else np.nan,
                    "has_target": float(target is not None),
                    "trailing": float(moved), "buying": float(buying), "trade_side": float(side),
                    "days_left": float(t.days_left), "prem_change": float(path.c[j - 1]) / float(path.o[0]) - 1.0,
                })
                rows.append(k - 1)
                meta.append((rule.name, n, k - 1, float(t.net), int(pd.Timestamp(t.entry_ts).year), gain,
                             float(gain > 0), pd.Timestamp(mkt.ts[k])))
            # the trail as the backtest moves it, with bar k
            best = max(best, float(mkt.h[k])) if side > 0 else min(best, float(mkt.l[k]))
            if ex.trail_after_r is not None and side * (best - u_in) >= ex.trail_after_r * stop_dist:
                a_k = float(atr_col[k]) if math.isfinite(atr_col[k]) else atr_v
                new = best - side * ex.trail_atr * a_k
                if (side > 0 and new > stop) or (side < 0 and new < stop):
                    stop, moved = new, True
    m = pd.DataFrame(meta, columns=["rule", "trade", "row", "net", "year", "gain", "hold", "ts"])
    X = inputs.iloc[rows].reset_index(drop=True)
    X = pd.concat([X, pd.DataFrame(feats).astype("float32")], axis=1)
    X.index = pd.DatetimeIndex(m["ts"])
    m.index = X.index
    return X, m


def policy_change(meta: pd.DataFrame, p: np.ndarray, theta: float) -> pd.Series:
    """Change in each trade's net (Rs) when it is closed at its first check with p < theta."""
    d = meta.assign(p=p).dropna(subset=["p"])
    hit = d[d["p"] < theta].sort_values("row")
    first = hit.groupby(["rule", "trade"], sort=False).head(1)
    return (-first["gain"]).groupby([first["rule"], first["trade"]]).sum()


def policy_report(meta: pd.DataFrame, p: np.ndarray, trades: pd.DataFrame,
                  thresholds=THRESHOLDS, first: float = FIRST_THRESHOLD) -> dict:
    """Walk-forward score of the early-exit policy against the fixed exits, by rule and year.

    trades: every scored trade with columns rule, trade, year, net (the fixed-exit result)."""
    scored = sorted(set(meta.loc[np.isfinite(p), "year"]))
    by_theta = {th: policy_change(meta, p, th) for th in thresholds}
    years_out, chosen = [], {}
    for y in scored:
        earlier = [yy for yy in scored if yy < y]
        if earlier:
            def total(th):
                ch = by_theta[th]
                keys = trades.loc[trades["year"].isin(earlier), ["rule", "trade"]]
                return float(ch.reindex(pd.MultiIndex.from_frame(keys)).fillna(0).sum())
            th = max(thresholds, key=total)
        else:
            th = first
        chosen[int(y)] = th
        ch = by_theta[th]
        ty = trades[trades["year"] == y]
        delta = ch.reindex(pd.MultiIndex.from_frame(ty[["rule", "trade"]])).fillna(0).to_numpy()
        years_out.append(ty.assign(change=delta))
    if not years_out:
        return {"years": {}, "rules": {}, "chosen": {}}
    allt = pd.concat(years_out)
    allt["with_model"] = allt["net"] + allt["change"]
    rules = {}
    for name, g in allt.groupby("rule"):
        by_y = g.groupby("year")[["net", "with_model"]].sum()
        rules[name] = {"trades": int(len(g)), "fixed_net": round(float(g["net"].sum())),
                       "model_net": round(float(g["with_model"].sum())),
                       "closed_early": int((g["change"] != 0).sum()),
                       "years_better": int((by_y["with_model"] > by_y["net"]).sum()), "years": int(len(by_y)),
                       "by_year": {int(k): [round(float(a)), round(float(b))]
                                   for k, (a, b) in by_y.iterrows()}}
    tot = allt.groupby("year")[["net", "with_model"]].sum()
    return {"chosen": chosen, "rules": rules,
            "total": {"fixed_net": round(float(allt["net"].sum())), "model_net": round(float(allt["with_model"].sum())),
                      "years_better": int((tot["with_model"] > tot["net"]).sum()), "years": int(len(tot))},
            "years": {int(k): [round(float(a)), round(float(b))] for k, (a, b) in tot.iterrows()}}


GAIN_THRESHOLDS = (-0.3, -0.2, -0.1, -0.05, 0.0)      # close when the expected gain of holding (R) is below


def walk_forward_gain(X: pd.DataFrame, gain_r: np.ndarray, first_test: int = 2021) -> np.ndarray:
    """LightGBM regression of the gain from holding (in R), year by year as models.walk_forward_models trains:
    train on years before Y-1, early stop on Y-1, predict Y. NaN outside the scored years."""
    from .models import train_lgbm, year_folds
    pred = np.full(len(X), np.nan)
    y = np.clip(np.asarray(gain_r, dtype=float), -3.0, 3.0)        # a few huge moves must not run the fit
    for fold in year_folds(X.index, first_test):
        b = train_lgbm(X[fold.train], y[fold.train], X[fold.valid], y[fold.valid],
                       params={"objective": "huber", "metric": "l2", "alpha": 1.0})
        pred[np.flatnonzero(fold.test)] = b.predict(X[fold.test])
    return pred
