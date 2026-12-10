"""Step 9: premium model upgrade.

The premium of a option is mostly the pricing engine applied to the spot, the time left and the IV. A
model that aims at the raw premium spends its effort re-learning the pricing engine and the spot
move. This one predicts the change in each option's IV instead, and the premium follows through the
pricing engine. The same numbers serve buyers: a premium that is expected to fall is a reason not
to buy.

* iv_change_rows(): one row per session close, expiry and strike on the outer side of the futures
  within a moneyness band. The aim is the option's IV change to the close `ahead` sessions later.
  Options priced at a few ticks, or with under a day left, are left out on both ends: their IV is
  mostly rounding noise and would swamp the error measures.
  Features: VIX and its change, forecast volatility to expiry and the gap of IV against it (for the
  option and for the atm), regime, days to expiry, moneyness (in percent and in standard moves),
  the option's IV against the IV smile and its value against the curve's fair value, OI and PCR
  changes, and chain analyzer outputs (distance to the call wall, put wall and objective
  extremum, queue imbalance, curve asymmetry), plus the spot's move today and over five sessions.
* StagedTrees: a sequential lightGBM. Each small regression tree is fitted to what the trees
  before it left unexplained, on binned features (missing values get their own branch), with
  shrinkage, row subsampling and early stopping on the latest training rows. numpy only.
* PremiumModel: the features and the ensemble together. Predicts for the current chain or for a
  strategy's legs; saved and loaded as JSON.
* walk_forward_validation(): refits along time on an expanding window, with a gap so that no training
  aim overlaps the test block. Error against the baseline "no change", overall, by regime, by days
  to expiry and per block of sessions, plus the premium error once the spot move is known.
  "Done when" is that it beats the baseline consistently: in most blocks, with a clear t-statistic
  over blocks, and still ahead once its best blocks are left out.
* synthetic_iv_history(): a synthetic market with one capture per session close whose IV has
  learnable dynamics of the kind the features describe (a markup over forecast volatility that
  fades, a reaction to falls that is only half priced at the close, a expiry structure that rolls
  with days to expiry and depends on the volatility level, option slippages from the curve that
  fade). learnable=False gives the same market with nothing to learn, the control.
"""
from __future__ import annotations

import json
import math
from dataclasses import dataclass
from datetime import date, datetime, timedelta
from pathlib import Path

import numpy as np

from .analyzer import analyze, put_call_ratio
from .clock import is_operating_day, localize, session_bounds, tau_years
from .config import DEFAULT, Settings
from .model import Kind, ChainFrame, ChainRow, finite
from .pricing import atm_iv, black_76_value, black_76_value_array
from .volatility import HARRVForecaster, daily_variances, rule_regime

FEATURES = (
    "vix", "vix_change", "forecast_vol", "gap", "atm_gap", "iv", "curve_gap", "value_gap_pct",
    "regime", "days_to_expiry", "moneyness", "moneyness_sd", "kind",
    "move_1d", "move_5d", "oi_change", "pcr_oi", "pcr_oi_change",
    "wall_distance_pct", "trough_distance_pct", "extremum_distance_pct", "queue_imbalance", "curve_asymmetry",
)
REGIME_CODES = {"calm": 0.0, "trending": 1.0, "stressed": 2.0}
DAY_BUCKETS = ((0.0, 2.0), (2.0, 5.0), (5.0, 10.0), (10.0, math.inf))


def _regime_code(value) -> float:
    name = getattr(value, "regime", value)
    return REGIME_CODES.get(name, math.nan)


def _bucket(days: float) -> str:
    for lo, hi in DAY_BUCKETS:
        if lo <= days < hi:
            return f"{lo:g}+ days" if math.isinf(hi) else f"{lo:g}-{hi:g} days"
    return "n/a"


# --------------------------------------------------------------------------------------------
# Sequential lightGBM
# --------------------------------------------------------------------------------------------


@dataclass
class _Tree:
    feat: np.ndarray      # -1 at leaves
    thr: np.ndarray
    nan_left: np.ndarray
    left: np.ndarray
    right: np.ndarray
    value: np.ndarray     # already scaled by the learning rate

    def predict(self, X: np.ndarray) -> np.ndarray:
        n = len(X)
        strike = np.zeros(n, dtype=np.int64)
        rows = np.arange(n)
        while True:
            f = self.feat[strike]
            split = f >= 0
            if not split.any():
                return self.value[strike]
            x = X[rows, np.where(split, f, 0)]
            missing = ~np.isfinite(x)
            go_left = np.where(missing, self.nan_left[strike], x <= self.thr[strike])
            strike = np.where(split, np.where(go_left, self.left[strike], self.right[strike]), strike)

    def to_dict(self) -> dict:
        return {"feat": self.feat.tolist(), "thr": self.thr.tolist(), "nan_left": self.nan_left.astype(int).tolist(),
                "left": self.left.tolist(), "right": self.right.tolist(), "value": self.value.tolist()}

    @classmethod
    def from_dict(cls, raw: dict) -> "_Tree":
        return cls(np.asarray(raw["feat"], dtype=np.int64), np.asarray(raw["thr"], dtype=float),
                   np.asarray(raw["nan_left"], dtype=bool), np.asarray(raw["left"], dtype=np.int64),
                   np.asarray(raw["right"], dtype=np.int64), np.asarray(raw["value"], dtype=float))


class StagedTrees:
    """Sequential lightGBM for regression with squared error (numpy only), optionally weighted per row.

    Rows are expected sorted by time: with early stopping the latest `valid_share` of them choose the
    number of trees, then (refit_all) the ensemble is grown again on every row with that number."""

    def __init__(self, n_trees: int = 300, learning_rate: float = 0.05, max_depth: int = 3, min_leaf: int = 40,
                 bins: int = 32, subsample: float = 0.8, l2: float = 1.0, early_stop: int = 30,
                 valid_share: float = 0.15, clip: float = 0.005, refit_all: bool = True, seed: int = 0):
        self.n_trees = n_trees
        self.learning_rate = learning_rate
        self.max_depth = max_depth
        self.min_leaf = min_leaf
        self.bins = bins
        self.subsample = subsample
        self.l2 = l2
        self.early_stop = early_stop
        self.valid_share = valid_share
        self.clip = clip
        self.refit_all = refit_all
        self.seed = seed
        self.base = 0.0
        self.trees: list[_Tree] = []
        self.profit = np.zeros(0)
        self.valid_curve: list[float] = []

    def params(self) -> dict:
        return {k: getattr(self, k) for k in ("n_trees", "learning_rate", "max_depth", "min_leaf", "bins", "subsample",
                                              "l2", "early_stop", "valid_share", "clip", "refit_all", "seed")}

    # ---- growing -------------------------------------------------------------------------------

    def _edges(self, X: np.ndarray) -> list[np.ndarray]:
        qs = np.linspace(0.0, 1.0, self.bins + 1)[1:-1]
        out = []
        for f in range(X.shape[1]):
            col = X[:, f]
            col = col[np.isfinite(col)]
            out.append(np.unique(np.quantile(col, qs)) if len(col) else np.empty(0))
        return out

    @staticmethod
    def _bin(X: np.ndarray, edges: list[np.ndarray]) -> list[np.ndarray]:
        out = []
        for f, e in enumerate(edges):
            col = X[:, f]
            b = np.searchsorted(e, col, side="left").astype(np.int64)
            b[~np.isfinite(col)] = len(e) + 1
            out.append(b)
        return out

    def _best_split(self, binned, edges, g: np.ndarray, rows: np.ndarray, G: float, N: int, h=None):
        """g: weighted residuals; h: row weights (None: all 1). Gains use the weight sums, leaf sizes the counts."""
        H = float(h[rows].sum()) if h is not None else float(N)
        parent = G * G / (H + self.l2)
        best, best_profit = None, 1e-12
        for f, e in enumerate(edges):
            m = len(e)
            if m == 0:
                continue
            b = binned[f][rows]
            hg = np.bincount(b, weights=g, minlength=m + 2)
            hn = np.bincount(b, minlength=m + 2).astype(float)
            hh = np.bincount(b, weights=h[rows], minlength=m + 2) if h is not None else hn
            cg, cn, ch = np.cumsum(hg[:m]), np.cumsum(hn[:m]), np.cumsum(hh[:m])
            mg, mn, mh = hg[m + 1], hn[m + 1], hh[m + 1]
            for nan_left in ((False, True) if mn > 0 else (False,)):
                lg = cg + (mg if nan_left else 0.0)
                ln = cn + (mn if nan_left else 0.0)
                lh = ch + (mh if nan_left else 0.0)
                rg, rn, rh = G - lg, N - ln, H - lh
                ok = (ln >= self.min_leaf) & (rn >= self.min_leaf)
                if not ok.any():
                    continue
                profit = np.where(ok, lg * lg / (lh + self.l2) + rg * rg / (rh + self.l2) - parent, -np.inf)
                j = int(np.argmax(profit))
                if profit[j] > best_profit:
                    best_profit, best = float(profit[j]), (f, j, nan_left, float(profit[j]))
        return best

    def _grow(self, binned, edges, resid: np.ndarray, rows: np.ndarray, h=None) -> _Tree:
        feat, thr, nan_left, left, right, value = [], [], [], [], [], []

        def grow(idx: np.ndarray, depth: int) -> int:
            i = len(feat)
            g = resid[idx]
            G, N = float(g.sum()), len(idx)
            H = float(h[idx].sum()) if h is not None else float(N)
            feat.append(-1)
            thr.append(0.0)
            nan_left.append(False)
            left.append(-1)
            right.append(-1)
            value.append(self.learning_rate * G / (H + self.l2))
            if depth >= self.max_depth or N < 2 * self.min_leaf:
                return i
            split = self._best_split(binned, edges, g, idx, G, N, h)
            if split is None:
                return i
            f, j, nl, gn = split
            b = binned[f][idx]
            go_left = (b <= j) | ((b == len(edges[f]) + 1) & nl)
            feat[i], thr[i], nan_left[i] = f, float(edges[f][j]), nl
            self.profit[f] += gn
            li = grow(idx[go_left], depth + 1)
            ri = grow(idx[~go_left], depth + 1)
            left[i], right[i] = li, ri
            return i

        grow(rows, 0)
        return _Tree(np.asarray(feat, dtype=np.int64), np.asarray(thr), np.asarray(nan_left, dtype=bool),
                     np.asarray(left, dtype=np.int64), np.asarray(right, dtype=np.int64), np.asarray(value))

    def _trade(self, X, y, Xv=None, yv=None, n_trees: int | None = None, w=None, wv=None) -> int:
        n_trees = self.n_trees if n_trees is None else n_trees
        rng = np.random.default_rng(self.seed)
        edges = self._edges(X)
        binned = self._bin(X, edges)
        self.base = float(np.average(y, weights=w))
        self.trees = []
        self.profit = np.zeros(X.shape[1])
        pred = np.full(len(y), self.base)
        pv = np.full(len(yv), self.base) if yv is not None else None
        best_n, best_err = 0, float(np.average((yv - self.base) ** 2, weights=wv)) if yv is not None else math.inf
        self.valid_curve = [best_err] if yv is not None else []
        all_rows = np.arange(len(y))
        for t in range(n_trees):
            resid = (y - pred) * w if w is not None else y - pred
            rows = all_rows[rng.random(len(y)) < self.subsample] if self.subsample < 1.0 else all_rows
            if len(rows) < 2 * self.min_leaf:
                rows = all_rows
            tree = self._grow(binned, edges, resid, rows, w)
            self.trees.append(tree)
            pred += tree.predict(X)
            if yv is not None:
                pv += tree.predict(Xv)
                err = float(np.average((yv - pv) ** 2, weights=wv))
                self.valid_curve.append(err)
                if err < best_err - 1e-15:
                    best_err, best_n = err, t + 1
                elif self.early_stop and t + 1 - best_n >= self.early_stop:
                    break
        return best_n if yv is not None else len(self.trees)

    def fit(self, X, y, weights=None) -> "StagedTrees":
        """weights: one per row (rows with a weight that is not finite and positive are left out); None: all equal."""
        X = np.asarray(X, dtype=float)
        y = np.asarray(y, dtype=float)
        keep = np.isfinite(y)
        w = None
        if weights is not None:
            w = np.asarray(weights, dtype=float)
            keep &= np.isfinite(w) & (w > 0)
            w = w[keep] / w[keep].mean()       # mean 1, so l2 and the leaf sizes keep their meaning
        X, y = X[keep], y[keep]
        if len(y) < 4 * self.min_leaf:
            raise ValueError(f"need at least {4 * self.min_leaf} rows, have {len(y)}")
        if self.clip:
            lo, hi = np.quantile(y, [self.clip, 1.0 - self.clip])
            y = np.clip(y, lo, hi)
        cut = int(len(y) * (1.0 - self.valid_share))
        if self.early_stop and self.valid_share > 0 and cut >= 4 * self.min_leaf and len(y) - cut >= self.min_leaf:
            wt, wv = (w[:cut], w[cut:]) if w is not None else (None, None)
            best_n = self._trade(X[:cut], y[:cut], X[cut:], y[cut:], w=wt, wv=wv)
            if self.refit_all:
                curve = self.valid_curve
                self._trade(X, y, n_trees=best_n, w=w)
                self.valid_curve = curve
            else:
                self.trees = self.trees[:best_n]
        else:
            self._trade(X, y, w=w)
        return self

    def predict(self, X) -> np.ndarray:
        X = np.atleast_2d(np.asarray(X, dtype=float))
        out = np.full(len(X), self.base)
        for tree in self.trees:
            out += tree.predict(X)
        return out

    def to_dict(self) -> dict:
        return {"params": self.params(), "base": self.base, "profit": self.profit.tolist(),
                "trees": [t.to_dict() for t in self.trees]}

    @classmethod
    def from_dict(cls, raw: dict) -> "StagedTrees":
        out = cls(**raw["params"])
        out.base = float(raw["base"])
        out.profit = np.asarray(raw.get("profit", []), dtype=float)
        out.trees = [_Tree.from_dict(t) for t in raw["trees"]]
        return out


# --------------------------------------------------------------------------------------------
# Features
# --------------------------------------------------------------------------------------------


def _outer_kind(strike: float, fwd: float) -> Kind:
    return Kind.UPPER if strike >= fwd else Kind.LOWER


def _forecast_fn(bars_before):
    """forecast(sessions) -> annualized volatility to expiry from the bars before today (NaN if too few)."""
    if len(bars_before) < 40:
        return None
    try:
        model = HARRVForecaster().fit(bars_before)
    except (ValueError, np.linalg.LinAlgError):
        return None
    return model


def expiry_context(priced, expiry: date, prev, bars_before, spot: float, regime, forecaster,
                    cfg: Settings = DEFAULT) -> dict | None:
    """Expiry-level features at one moment. `bars_before`: daily bars before today; `prev`: the
    previous session close's PricedChain (or None); `forecaster`: a fitted forecaster or None."""
    tau = priced.taus.get(expiry)
    if tau is None or tau <= 0:
        return None
    days = tau * cfg.year_days
    fwd = priced.futures[expiry]
    sessions = max(1, int(round(days * 5.0 / 7.0)))
    fvar = math.nan
    if forecaster is not None:
        try:
            fvar = float(forecaster.forecast(sessions))
        except (ValueError, FloatingPointError):
            fvar = math.nan
    clu = atm_iv(priced, expiry)
    prev_frame = prev.frame if prev is not None else None
    try:
        an = analyze(priced.frame, expiry, prev=prev_frame if prev_frame is not None and expiry in prev_frame.expiries() else None,
                     priced=priced, cfg=cfg)
    except ValueError:
        an = None
    pcr_prev = math.nan
    if prev_frame is not None and expiry in prev_frame.expiries():
        pcr_prev = put_call_ratio(prev_frame.rows_for(expiry), "oi")
    closes = [float(b["close"]) for b in bars_before]
    oi_change = {}
    if an is not None:
        for a in an.activity:
            for kind, oi, chg in ((Kind.UPPER, a.upper_oi, a.upper_oi_change), (Kind.LOWER, a.lower_oi, a.lower_oi_change)):
                before = oi - chg if finite(chg) else math.nan
                oi_change[(a.strike, kind)] = chg / before if finite(before) and before > 0 else math.nan
    pcr_oi = an.pcr_oi if an is not None else math.nan
    prev_vix = prev_frame.vix if prev_frame is not None else math.nan
    return {
        "vix": priced.frame.vix,
        "vix_change": priced.frame.vix - prev_vix if finite(prev_vix) else math.nan,
        "forecast_vol": fvar,
        "atm_gap": clu - fvar if finite(clu) and finite(fvar) else math.nan,
        "regime": _regime_code(regime),
        "days": days,
        "tau": tau,
        "fwd": fwd,
        "move_1d": (spot / closes[-1] - 1.0) * 100.0 if closes and closes[-1] > 0 else math.nan,
        "move_5d": (spot / closes[-5] - 1.0) * 100.0 if len(closes) >= 5 and closes[-5] > 0 else math.nan,
        "oi_change": oi_change,
        "pcr_oi": pcr_oi,
        "pcr_oi_change": pcr_oi - pcr_prev if finite(pcr_oi) and finite(pcr_prev) else math.nan,
        "wall_distance_pct": an.call_wall.distance_pct if an is not None and an.call_wall else math.nan,
        "trough_distance_pct": an.put_wall.distance_pct if an is not None and an.put_wall else math.nan,
        "extremum_distance_pct": (an.max_pain_distance / spot * 100.0
                                  if an is not None and finite(an.max_pain_distance) and spot else math.nan),
        "queue_imbalance": an.queue_imbalance if an is not None else math.nan,
        "curve_asymmetry": an.curve_asymmetry if an is not None else math.nan,
    }


def option_features(ctx: dict, p) -> list[float]:
    """Feature vector (laid out as FEATURES) for one priced option under a expiry context."""
    iv = p.iv if finite(p.iv) else p.curve_iv
    sd = iv * math.sqrt(ctx["tau"]) if finite(iv) and iv > 0 else math.nan
    fvar = ctx["forecast_vol"]
    value_gap = p.gap / p.model_value if finite(p.gap) and finite(p.model_value) and p.model_value > 0 else math.nan
    return [
        ctx["vix"], ctx["vix_change"], fvar, iv - fvar if finite(iv) and finite(fvar) else math.nan, ctx["atm_gap"],
        iv, iv - p.curve_iv if finite(iv) and finite(p.curve_iv) else math.nan, value_gap,
        ctx["regime"], ctx["days"], p.moneyness * 100.0, p.moneyness / sd if finite(sd) and sd > 0 else math.nan,
        1.0 if p.kind is Kind.UPPER else -1.0,
        ctx["move_1d"], ctx["move_5d"], ctx["oi_change"].get((p.strike, p.kind), math.nan), ctx["pcr_oi"], ctx["pcr_oi_change"],
        ctx["wall_distance_pct"], ctx["trough_distance_pct"], ctx["extremum_distance_pct"], ctx["queue_imbalance"],
        ctx["curve_asymmetry"],
    ]


# --------------------------------------------------------------------------------------------
# Rows from history
# --------------------------------------------------------------------------------------------


@dataclass
class IVChangeData:
    X: np.ndarray
    y: np.ndarray
    day_index: np.ndarray
    days: list[str]
    regime: np.ndarray            # regime names ("" when unknown)
    days_to_expiry: np.ndarray
    premium: dict                 # arrays for the premium error: strike, kind, iv, value_next, fwd_next, tau_next
    ahead: int
    rate: float
    features: tuple[str, ...] = FEATURES

    def __len__(self) -> int:
        return len(self.y)

    def subset(self, mask) -> "IVChangeData":
        mask = np.asarray(mask, dtype=bool)
        return IVChangeData(self.X[mask], self.y[mask], self.day_index[mask], self.days, self.regime[mask],
                            self.days_to_expiry[mask], {k: v[mask] for k, v in self.premium.items()}, self.ahead,
                            self.rate, self.features)


def session_closes(priced_history) -> list[tuple[date, object]]:
    """The last priced snapshot of each day, sorted by day."""
    by_day: dict[date, object] = {}
    for ts, priced in priced_history:
        by_day[ts.date()] = priced
    return sorted(by_day.items())


def usable(p, min_value: float, min_days: float, year_days: float) -> bool:
    """A option whose IV carries information: priced above `min_value` with at least `min_days` left."""
    return (p is not None and finite(p.iv) and p.iv > 0 and finite(p.market_value) and p.market_value >= min_value
            and p.tau * year_days >= min_days)


def iv_change_rows(priced_history, ahead: int = 1, regimes: dict | None = None, max_moneyness_sd: float = 2.0,
                   expiries: int = 2, min_days_to_expiry: float = 1.0, min_value: float = 2.0,
                   max_abs_change: float = 0.5, warmup: int = 40, refit_every: int = 20,
                   bars: list[dict] | None = None, cfg: Settings = DEFAULT) -> IVChangeData:
    """Training rows from a priced history (see the module notes). `bars`: daily bars matching the
    history's days (built from the history when None); `regimes`: {day: regime}, rule-based when None.
    Rows whose IV moves more than `max_abs_change` in one step are treated as broken quotes."""
    from .harness import bars_from_history

    closes = session_closes(priced_history)
    if bars is None:
        bars = bars_from_history(priced_history)
    day_pos = {str(b["day"])[:10]: i for i, b in enumerate(bars)}
    if regimes is None:
        regimes = rule_regime(bars)
    X, y, day_idx, regime_of, dth = [], [], [], [], []
    pay = {k: [] for k in ("strike", "kind", "iv", "value_next", "fwd_next", "tau_next")}
    forecaster, fitted_at = None, None
    rate = closes[0][1].rate if closes else cfg.carry_rate
    for i in range(warmup, len(closes) - ahead):
        day, priced = closes[i]
        b_at = day_pos.get(day.isoformat())
        if b_at is None:
            continue
        before = bars[:b_at]
        if forecaster is None or fitted_at is None or b_at - fitted_at >= refit_every:
            forecaster, fitted_at = _forecast_fn(before), b_at
        elif len(before) >= 2:
            forecaster.history = (forecaster.history + [float(daily_variances(before[-2:], forecaster.estimator)[-1])])[-22:]
        nxt = closes[i + ahead][1]
        nxt_index = {(p.expiry, p.strike, p.kind): p for h in nxt.rows for p in nxt.rows[h]}
        prev = closes[i - 1][1]
        regime = regimes.get(day.isoformat())
        live = [h for h in priced.expiries() if priced.taus[h] * cfg.year_days >= min_days_to_expiry]
        for h in live[:expiries]:
            if nxt.taus.get(h, 0.0) <= 0:
                continue
            ctx = expiry_context(priced, h, prev, before, priced.frame.spot, regime, forecaster, cfg)
            if ctx is None:
                continue
            fwd = ctx["fwd"]
            for p in priced.rows[h]:
                if p.kind is not _outer_kind(p.strike, fwd) or not usable(p, min_value, min_days_to_expiry, cfg.year_days):
                    continue
                if abs(p.moneyness) / (p.iv * math.sqrt(ctx["tau"])) > max_moneyness_sd:
                    continue
                q = nxt_index.get((h, p.strike, p.kind))
                if not usable(q, min_value, 0.5 * min_days_to_expiry, cfg.year_days) or abs(q.iv - p.iv) > max_abs_change:
                    continue
                X.append(option_features(ctx, p))
                y.append(q.iv - p.iv)
                day_idx.append(i)
                regime_of.append(getattr(regime, "regime", regime) or "")
                dth.append(ctx["days"])
                pay["strike"].append(p.strike)
                pay["kind"].append(1.0 if p.kind is Kind.UPPER else -1.0)
                pay["iv"].append(p.iv)
                pay["value_next"].append(q.market_value)
                pay["fwd_next"].append(nxt.futures[h])
                pay["tau_next"].append(nxt.taus[h])
    if not y:
        raise ValueError("no rows: the history is too short or has no matching options on consecutive sessions")
    return IVChangeData(np.asarray(X, dtype=float), np.asarray(y, dtype=float), np.asarray(day_idx), [d.isoformat() for d, _ in closes],
                        np.asarray(regime_of, dtype=object), np.asarray(dth, dtype=float),
                        {k: np.asarray(v, dtype=float) for k, v in pay.items()}, ahead, rate)


# --------------------------------------------------------------------------------------------
# Model
# --------------------------------------------------------------------------------------------


WEIGHTINGS = ("none", "vega", "vega2")


def row_weights(data: IVChangeData, weighting: str) -> np.ndarray | None:
    """Training weights from each row's Black-76 vega at the next close (the premium an IV error costs):
    "vega" or "vega2" (vega squared: the squared premium error); None for "none"."""
    if weighting == "none":
        return None
    pay = data.premium
    fwd, strike, tau, iv = pay["fwd_next"], pay["strike"], pay["tau_next"], pay["iv"]
    with np.errstate(divide="ignore", invalid="ignore"):
        sd = iv * np.sqrt(tau)
        d1 = (np.log(fwd / strike) + 0.5 * sd * sd) / sd
        vega = fwd * np.exp(-data.rate * tau) * np.exp(-0.5 * d1 * d1) / math.sqrt(2.0 * math.pi) * np.sqrt(tau)
    vega = np.where(np.isfinite(vega) & (vega > 0), vega, np.nan)
    return vega if weighting == "vega" else vega * vega


class PremiumModel:
    """IV change model: features from the chain, a StagedTrees ensemble, and the step in sessions."""

    def __init__(self, ahead: int = 1, trees: StagedTrees | None = None, warn_share: float = 0.03,
                 fail_share: float = 0.08, max_moneyness_sd: float = 2.0, min_value: float = 2.0,
                 min_days_to_expiry: float = 1.0, meta: dict | None = None, weighting: str = "none"):
        if weighting not in WEIGHTINGS:
            raise ValueError(f"weighting must be one of {WEIGHTINGS}")
        self.ahead = ahead
        self.weighting = weighting         # "vega2": rows count by vega squared, i.e. the squared premium error
        self.trees = trees or StagedTrees()
        self.warn_share = warn_share       # buyers: warn when the IV move alone takes this share of the premium
        self.fail_share = fail_share       # buyers: fail beyond this share
        self.max_moneyness_sd = max_moneyness_sd
        self.min_value = min_value
        self.min_days_to_expiry = min_days_to_expiry
        self.features = FEATURES
        self.meta = meta or {}

    def fit(self, data: IVChangeData) -> "PremiumModel":
        if data.ahead != self.ahead:
            raise ValueError(f"rows step {data.ahead} sessions, the model steps {self.ahead}")
        self.trees.fit(data.X, data.y, row_weights(data, self.weighting))
        self.meta.update({"weighting": self.weighting, "rows": int(len(data)), "first": data.days[int(data.day_index.min())],
                          "last": data.days[int(data.day_index.max())], "trees": len(self.trees.trees)})
        return self

    def predict(self, X) -> np.ndarray:
        return self.trees.predict(X)

    def importance(self, top: int | None = None) -> list[tuple[str, float]]:
        g = self.trees.profit
        total = float(g.sum()) if len(g) else 0.0
        pairs = sorted(((name, float(v) / total if total > 0 else 0.0) for name, v in zip(self.features, g)),
                       key=lambda kv: -kv[1])
        return pairs[:top] if top else pairs

    # ---- live use ------------------------------------------------------------------------------

    @staticmethod
    def _bars_before(bars, now: datetime) -> list[dict]:
        day = now.date().isoformat()
        return [b for b in bars or () if str(b["day"])[:10] < day]

    def _contexts(self, priced, bars, regime, prev, now, cfg, expiries):
        now = localize(now or priced.now, cfg)
        before = self._bars_before(bars, now)
        forecaster = _forecast_fn(before)
        out = {}
        for h in expiries:
            ctx = expiry_context(priced, h, prev, before, priced.frame.spot, regime, forecaster, cfg)
            if ctx is not None:
                out[h] = ctx
        return out

    def predict_chain(self, priced, bars, regime=None, prev=None, now: datetime | None = None, expiries: int = 2,
                       cfg: Settings = DEFAULT) -> list[dict]:
        """Predicted IV change for every outer option within the moneyness band of the nearest expiries."""
        live = [h for h in priced.expiries() if priced.taus[h] * cfg.year_days >= self.min_days_to_expiry][:expiries]
        ctxs = self._contexts(priced, bars, regime, prev, now, cfg, live)
        keys, X = [], []
        for h, ctx in ctxs.items():
            for p in priced.rows[h]:
                if p.kind is not _outer_kind(p.strike, ctx["fwd"]) or not usable(p, self.min_value, self.min_days_to_expiry,
                                                                              cfg.year_days):
                    continue
                if abs(p.moneyness) / (p.iv * math.sqrt(ctx["tau"])) > self.max_moneyness_sd:
                    continue
                keys.append(p)
                X.append(option_features(ctx, p))
        if not X:
            return []
        pred = self.predict(np.asarray(X))
        return [{"expiry": p.expiry.isoformat(), "strike": p.strike, "kind": p.kind.value, "iv": p.iv,
                 "iv_change": float(d), "iv_next": p.iv + float(d)} for p, d in zip(keys, pred)]

    def predict_legs(self, legs, priced, bars, regime=None, now: datetime | None = None,
                           cfg: Settings = DEFAULT, prev=None) -> list[float | None]:
        """Predicted IV change for each leg's strike (read on the outer side of its expiry's
        futures, which carries the IV of that strike); None where the chain has no such option."""
        expiries = sorted({c.expiry for c in legs})
        ctxs = self._contexts(priced, bars, regime, prev, now, cfg, expiries)
        out, X, at = [], [], []
        for i, c in enumerate(legs):
            ctx = ctxs.get(c.expiry)
            if ctx is None:
                out.append(None)
                continue
            p = priced.row(c.expiry, c.strike, _outer_kind(c.strike, ctx["fwd"])) or priced.row(c.expiry, c.strike, c.kind)
            if p is None or not (finite(p.iv) or finite(p.curve_iv)):
                out.append(None)
                continue
            out.append(math.nan)
            X.append(option_features(ctx, p))
            at.append(i)
        if X:
            for i, d in zip(at, self.predict(np.asarray(X))):
                out[i] = float(d)
        return out

    # ---- storage -------------------------------------------------------------------------------

    def to_dict(self) -> dict:
        return {"kind": "premium_model", "version": 1, "ahead": self.ahead, "features": list(self.features),
                "warn_share": self.warn_share, "fail_share": self.fail_share,
                "max_moneyness_sd": self.max_moneyness_sd, "min_value": self.min_value,
                "min_days_to_expiry": self.min_days_to_expiry, "weighting": self.weighting, "meta": self.meta,
                "trees": self.trees.to_dict()}

    @classmethod
    def from_dict(cls, raw: dict) -> "PremiumModel":
        if raw.get("kind") != "premium_model":
            raise ValueError("not a premium model")
        if tuple(raw.get("features", ())) != FEATURES:
            raise ValueError("the stored model was built on a different feature list")
        return cls(int(raw["ahead"]), StagedTrees.from_dict(raw["trees"]), float(raw.get("warn_share", 0.03)),
                   float(raw.get("fail_share", 0.08)), float(raw.get("max_moneyness_sd", 2.0)),
                   float(raw.get("min_value", 2.0)), float(raw.get("min_days_to_expiry", 1.0)), raw.get("meta"),
                   raw.get("weighting", "none"))

    def save(self, path) -> None:
        Path(path).write_text(json.dumps(self.to_dict()))

    @classmethod
    def load(cls, path) -> "PremiumModel":
        return cls.from_dict(json.loads(Path(path).read_text()))


_TRAINED: dict = {}


def usable_for_desk(validation: dict) -> bool:
    """Walk-forward results good enough for the evaluator: IV change beats "IV unchanged" consistently, and the
    premium at the next close comes out closer too."""
    gain = (validation.get("premium") or {}).get("improvement_pct")
    return bool(validation.get("beats_baseline")) and gain is not None and finite(gain) and gain > 0


def trained_premium_model(bars) -> "PremiumModel | None":
    """The model trained on real Nifty chains (optionselling/trained/premium.json), for the stored Nifty history only,
    and only when its walk-forward validation beat "IV unchanged" both on the IV change and on the premium it gives
    (the evaluator turns the IV change into a premium change, so a model that makes premiums worse is not used)."""
    from .volatility import is_real_history

    if not bars or not is_real_history(bars):
        return None
    if "model" not in _TRAINED:
        from .trained import load_model_json

        raw = load_model_json("premium")
        ok = bool(raw) and usable_for_desk(raw.get("validation") or {})
        _TRAINED["model"] = PremiumModel.from_dict(raw) if ok else None
    return _TRAINED["model"]


# --------------------------------------------------------------------------------------------
# Walk-forward validation ("done when")
# --------------------------------------------------------------------------------------------


def _err(y: np.ndarray, pred: np.ndarray) -> dict:
    if not len(y):
        return {"rows": 0}
    model, ref = (y - pred) ** 2, y ** 2
    mse_m, mse_r = float(model.mean()), float(ref.mean())
    return {"rows": int(len(y)), "mse_model": mse_m, "mse_baseline": mse_r,
            "mae_model": float(np.abs(y - pred).mean()), "mae_baseline": float(np.abs(y).mean()),
            "improvement_pct": (mse_r - mse_m) / mse_r * 100.0 if mse_r > 0 else math.nan,
            "beats": mse_m < mse_r}


def _premium_errors(data: IVChangeData, rows: np.ndarray, pred: np.ndarray) -> dict:
    """Mean absolute premium error at the next close's futures and time left, with the IV unchanged
    (baseline) and with the predicted IV change (model)."""
    pay = {k: v[rows] for k, v in data.premium.items()}
    ref_err, mod_err = np.empty(len(pred)), np.empty(len(pred))
    for sign, kind in ((1.0, Kind.UPPER), (-1.0, Kind.LOWER)):
        m = pay["kind"] == sign
        if not m.any():
            continue
        strike, fwd, tau, iv, actual = pay["strike"][m], pay["fwd_next"][m], pay["tau_next"][m], pay["iv"][m], pay["value_next"][m]
        ref_err[m] = np.abs(black_76_value_array(fwd, strike, tau, iv, data.rate, kind) - actual)
        mod_err[m] = np.abs(black_76_value_array(fwd, strike, tau, np.maximum(iv + pred[m], 1e-4), data.rate, kind) - actual)
    ok = np.isfinite(ref_err) & np.isfinite(mod_err)
    r, mo = float(ref_err[ok].mean()), float(mod_err[ok].mean())
    return {"mae_baseline": r, "mae_model": mo, "improvement_pct": (r - mo) / r * 100.0 if r > 0 else math.nan}


def walk_forward_validation(data: IVChangeData, make_model=None, min_train_sessions: int = 120, block_sessions: int = 20,
                        refit_every: int = 60, drop_best: float = 0.2, min_win_share: float = 0.65,
                        min_t: float = 2.0) -> dict:
    """Expanding-window refits along time; every block of `block_sessions` sessions is predicted by
    a model fitted only on rows whose aim was known before the block started."""
    make_model = make_model or (lambda: PremiumModel(data.ahead))
    sessions = np.unique(data.day_index)
    if len(sessions) < min_train_sessions + block_sessions:
        raise ValueError(f"need at least {min_train_sessions + block_sessions} sessions of rows, have {len(sessions)}")
    first = sessions[0] + min_train_sessions
    test = sessions[sessions >= first]
    blocks = [test[k:k + block_sessions] for k in range(0, len(test), block_sessions)]
    if len(blocks) > 1 and len(blocks[-1]) < block_sessions // 2:
        blocks[-2] = np.concatenate([blocks[-2], blocks[-1]])
        blocks.pop()
    pred = np.full(len(data), math.nan)
    model, fitted_at, fits = None, None, 0
    block_rows = []
    for block in blocks:
        start = int(block[0])
        if model is None or start - fitted_at >= refit_every:
            train = data.day_index + data.ahead <= start
            model = make_model().fit(data.subset(train))
            fitted_at, fits = start, fits + 1
        rows = np.isin(data.day_index, block)
        if rows.any():
            pred[rows] = model.predict(data.X[rows])
        block_rows.append(rows)
    tested = np.isfinite(pred)
    y, p = data.y[tested], pred[tested]
    overall = _err(y, p)
    by_regime = {}
    for sc in sorted(set(data.regime[tested].tolist())):
        m = data.regime[tested] == sc
        by_regime[sc or "unknown"] = _err(y[m], p[m])
    by_days = {}
    buckets = np.array([_bucket(d) for d in data.days_to_expiry[tested]])
    for lo, hi in DAY_BUCKETS:
        label = _bucket(lo)
        m = buckets == label
        if m.any():
            by_days[label] = _err(y[m], p[m])
    per_block, per_rows = [], []
    for block, rows in zip(blocks, block_rows):
        if not rows.any():
            continue
        e = _err(data.y[rows], pred[rows])
        e.update({"first": data.days[int(block[0])], "last": data.days[int(block[-1])]})
        per_block.append(e)
        per_rows.append(rows)
    rel_all = np.array([b.get("improvement_pct", math.nan) for b in per_block], dtype=float)
    ok = np.isfinite(rel_all)
    rel = rel_all[ok]
    wins = float(np.mean(rel > 0)) if len(rel) else math.nan
    t_stat = float(rel.mean() / (rel.std(ddof=1) / math.sqrt(len(rel)))) if len(rel) > 2 and rel.std(ddof=1) > 0 else math.nan
    keep = max(1, int(round(int(ok.sum()) * (1.0 - drop_best))))
    kept_rows = np.zeros(len(data), dtype=bool)
    for k in np.argsort(np.where(ok, rel_all, np.inf))[:keep]:      # leave out the blocks where it did best
        kept_rows |= per_rows[int(k)]
    without_best = _err(data.y[kept_rows], pred[kept_rows]) if kept_rows.any() else {"improvement_pct": math.nan}
    premium = _premium_errors(data, tested, p)
    consistent = bool(overall["improvement_pct"] > 0 and finite(wins) and wins >= min_win_share and finite(t_stat)
                      and t_stat >= min_t and finite(without_best["improvement_pct"]) and without_best["improvement_pct"] > 0)
    reasons = []
    if not overall["improvement_pct"] > 0:
        reasons.append(f"error {overall['improvement_pct']:+.1f}% against no change")
    if not (finite(wins) and wins >= min_win_share):
        reasons.append(f"ahead in {wins:.0%} of blocks (need {min_win_share:.0%})")
    if not (finite(t_stat) and t_stat >= min_t):
        reasons.append(f"t-statistic over blocks {t_stat:.2f} (need {min_t:g})")
    if not (finite(without_best["improvement_pct"]) and without_best["improvement_pct"] > 0):
        reasons.append("not ahead once the best blocks are left out")
    return {"rows": int(tested.sum()), "sessions": int(len(test)), "blocks": len(per_block), "fits": fits,
            "overall": overall, "by_regime": by_regime, "by_days_to_expiry": by_days, "per_block": per_block,
            "block_win_share": wins, "t_stat": t_stat, "without_best": without_best, "premium": premium,
            "beats_baseline": consistent, "reasons": reasons}


# --------------------------------------------------------------------------------------------
# Synthetic market with learnable IV dynamics
# --------------------------------------------------------------------------------------------


def _weekly_expiries(day: date, count: int, weekday: int = 3) -> list[date]:
    out, d = [], day
    while len(out) < count:
        while d.weekday() != weekday:
            d += timedelta(days=1)
        h = d
        while not is_operating_day(h):
            h -= timedelta(days=1)
        if h >= day:
            out.append(h)
        d += timedelta(days=1)
    return out


def synthetic_iv_history(start: date, days: int, seed: int = 5, cfg: Settings = DEFAULT, spot: float = 24000.0,
                         long_trade: float = 0.14, expiries: int = 2, strikes_each_side: int = 10, strike_step: float = 50.0,
                         markup: float = 0.015, markup_persistence: float = 0.8, markup_noise: float = 0.006,
                         option_persistence: float = 0.5, option_noise: float = 0.004, expiry_slope: float = 0.01,
                         priced_in: float = 0.5, slope: float = -0.6, curvature: float = 3.0,
                         learnable: bool = True) -> list[tuple[datetime, ChainFrame]]:
    """One snapshot five minutes before each session close (see the module notes).

    Volatility follows the asymmetric recursion (falls raise it more). The market prices
    `priced_in` of tomorrow's change at the close and the rest the next day. IV of a expiry is the
    forecast volatility to that expiry plus a markup that fades (`markup_persistence`), plus a
    expiry slope (richer far expiries in calm stretches, richer near ones when volatility is high),
    plus the curve in moneyness, plus a option slippage that fades (`option_persistence`). With
    learnable=False the markup is a random walk, IV does not follow volatility, there is no expiry
    slope and no option slippage: nothing but the curve and unpredictable steps."""
    rng = np.random.default_rng(seed)
    daily_long = long_trade ** 2 / 252.0
    alpha, lean, beta = 0.04, 0.12, 0.85
    persistence = alpha + 0.5 * lean + beta
    omega = daily_long * (1.0 - persistence)
    vol, prev_r, close = daily_long, 0.0, spot
    m = 0.0
    dev: dict[tuple, float] = {}
    oi_state: dict[tuple, float] = {}
    rate = cfg.carry_rate
    unit = cfg.unit_multiple
    stationary = option_noise / math.sqrt(max(1.0 - option_persistence ** 2, 1e-6))
    out = []
    day, taken = start, 0
    while taken < days:
        if not is_operating_day(day):
            day += timedelta(days=1)
            continue
        vol = omega + (alpha + (lean if prev_r < 0 else 0.0)) * prev_r * prev_r + beta * vol
        r = math.sqrt(vol) * float(rng.standard_normal())
        close *= math.exp(r)
        prev_r = r
        vol_next = omega + (alpha + (lean if r < 0 else 0.0)) * r * r + beta * vol
        seen = vol + priced_in * (vol_next - vol)
        if learnable:
            m = markup_persistence * m + markup_noise * float(rng.standard_normal())
        else:
            m = m + markup_noise * float(rng.standard_normal())
        ts = localize(session_bounds(day, cfg)[1] - timedelta(minutes=5), cfg)

        def forecast(sessions: int) -> float:
            k = np.arange(1, max(sessions, 1) + 1)
            path = daily_long + persistence ** k * (seen - daily_long)
            return math.sqrt(max(float(path.mean()), 1e-12) * 252.0)

        rows = []
        first_fwd = close
        for h_index, h in enumerate(_weekly_expiries(day, expiries)):
            tau = tau_years(ts, h, cfg)
            if tau <= 0:
                continue
            fwd = close * math.exp(rate * tau)
            if h_index == 0:
                first_fwd = fwd
            cal_days = tau * cfg.year_days
            if learnable:
                stretch = 1.0 if seen < 1.3 * daily_long else -0.5
                base = forecast(max(1, int(round(cal_days * 5 / 7)))) + markup + m + stretch * expiry_slope * (cal_days - 7.0) / 7.0
            else:
                base = long_trade + markup + m
            central = round(close / strike_step) * strike_step
            for i in range(-strikes_each_side, strikes_each_side + 1):
                strike = central + i * strike_step
                key = (h, strike)
                if learnable:
                    u = dev.get(key)
                    u = float(rng.normal(0.0, stationary)) if u is None else option_persistence * u + option_noise * float(rng.standard_normal())
                    dev[key] = u
                else:
                    u = 0.0
                k = math.log(strike / fwd)
                iv = max(0.03, base + slope * k + curvature * k * k + u)
                for kind in (Kind.UPPER, Kind.LOWER):
                    fair = black_76_value(fwd, strike, tau, iv, rate, kind)
                    ltp = max(0.05, round(fair / 0.05) * 0.05)
                    half = max(0.05, round(0.004 * fair / 0.05) * 0.05)
                    level = 1_000_000.0 * (0.3 + math.exp(-0.5 * (i / 8.0) ** 2)) * (1.0 if h_index == 0 else 0.5)
                    prev_oi = oi_state.get((h, strike, kind))
                    oi = level * (1.0 + 0.05 * float(rng.uniform(-1, 1))) if prev_oi is None else prev_oi * (1.0 + 0.03 * float(rng.uniform(-1, 1)))
                    oi_state[(h, strike, kind)] = oi
                    rows.append(ChainRow(expiry=h, strike=strike, kind=kind, ltp=ltp, bid=max(0.05, ltp - half),
                                          ask=ltp + half, bid_qty=unit * int(rng.integers(1, 40)),
                                          ask_qty=unit * int(rng.integers(1, 40)),
                                          volume=round(oi * float(rng.uniform(0.5, 1.5)) * math.exp(-abs(strike - fwd) / (6 * strike_step))),
                                          oi=round(oi / unit) * unit, iv=iv))
        vix = 100.0 * ((forecast(21) + markup + m) if learnable else base)
        out.append((ts, ChainFrame(ts=ts, spot=round(close, 2), rows=rows, futures=round(first_fwd, 2), vix=vix,
                                    source="synthetic")))
        taken += 1
        day += timedelta(days=1)
        if len(dev) > 4000:
            live = {k for k in dev if k[0] >= day}
            dev = {k: v for k, v in dev.items() if k in live}
            oi_state = {k: v for k, v in oi_state.items() if k[0] >= day}
    return out
