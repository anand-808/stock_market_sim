"""Step 8: regime model.

Tags each day as calm, trending or stressed with a hidden Markov model on three daily observations:
the size of the recent trend (absolute 5-day return in units of daily volatility), recent realized
volatility (whole-day estimator, log scale) and the VIX level.

* HiddenMarkovModel: Gaussian emissions over three latent states that persist from day to day, fitted by
  expectation-maximisation (forward-backward in log space) from several starts. States are named
  by what they hold: the highest volatility and VIX is "stressed", the strongest trend among the
  rest is "trending", the remaining one is "calm".
* Filtering only uses data up to each day, so the regime and its probability never look ahead.
  regimes_without_look_ahead() also refits on an expanding window for backtests.
* compare_with_rules() measures agreement with the simple rule-based baseline (volatility.rule_regime)
  and, on synthetic history, with the true regimes; regime_separation() measures how differently a
  strategy behaves per regime (the "done when" check).
"""
from __future__ import annotations

import copy
import math
from dataclasses import dataclass

import numpy as np

from .volatility import daily_variances, rule_regime

REGIMES = ("calm", "trending", "stressed")
FEATURE_NAMES = ("abs_trend", "log_volatility", "vix")


def _log(x) -> np.ndarray:
    return np.log(np.maximum(x, 1e-300))


def _logsumexp(a: np.ndarray, axis=None) -> np.ndarray:
    m = np.max(a, axis=axis, keepdims=True)
    m = np.where(np.isfinite(m), m, 0.0)
    out = np.log(np.sum(np.exp(a - m), axis=axis, keepdims=True)) + m
    return np.squeeze(out, axis=axis) if axis is not None else out.item()


def regime_observations(bars, trend_days: int = 5, vol_days: int = 5, sd_days: int = 60,
                       min_days: int = 15) -> tuple[list[str], np.ndarray]:
    """(days, observations) using only data up to each day; the first `min_days` are skipped."""
    closes = np.array([float(b["close"]) for b in bars])
    rets = np.diff(np.log(closes))
    vol = daily_variances(bars, "total")
    vix = np.array([float(b.get("vix_close") or math.nan) for b in bars])
    days, rows = [], []
    for i in range(max(min_days, trend_days + 1), len(bars)):
        window = rets[max(0, i - sd_days):i]
        sd = float(np.std(window)) if len(window) >= 5 else math.nan
        if not (sd > 0):
            continue
        trend = abs(math.log(closes[i] / closes[i - trend_days])) / (sd * math.sqrt(trend_days))
        recent = vol[max(1, i - vol_days + 1):i + 1]
        log_vol = math.log(max(float(np.nanmean(recent)) * 252.0, 1e-10))
        level = vix[i] if math.isfinite(vix[i]) else math.sqrt(max(float(np.nanmean(recent)) * 252.0, 1e-10)) * 100
        days.append(bars[i]["day"])
        rows.append([trend, log_vol, level])
    return days, np.asarray(rows, dtype=float)


class HiddenMarkovModel:
    """Three latent states, each with diagonal Gaussian emissions, and day-to-day stay and switch probabilities."""

    # When the two non-stressed states differ in trend by less than this (in standard units of the trend
    # observation), the model found volatility levels, not a trend state: both are named "calm" and a
    # non-stressed day is called "trending" when its own trend observation is at least TREND_SPLIT.
    MIN_TREND_GAP = 0.2   # real Nifty 2008-2026: 0.02; a synthetic market with a true trend regime: 0.43
    TREND_SPLIT = 1.0     # |5-day move| of at least 1 standard deviation of 5-day moves

    def __init__(self, n_states: int = 3, n_init: int = 6, max_iter: int = 200, tol: float = 1e-5, seed: int = 0,
                 vol_floor: float = 1e-3):
        self.k = n_states
        self.n_init = n_init
        self.max_iter = max_iter
        self.tol = tol
        self.seed = seed
        self.vol_floor = vol_floor
        self.center = self.scale = None
        self.means = self.vols = self.trans = self.start = None
        self.loglik = -math.inf
        self.names: dict[int, str] = {}
        self.trend_split: float | None = None   # set when trending comes from the trend observation (see MIN_TREND_GAP)

    # ---- internals ---------------------------------------------------------------------------

    def _z(self, X):
        return (np.asarray(X, dtype=float) - self.center) / self.scale

    def _log_emission(self, Z, means, vol):
        diff = Z[:, None, :] - means[None, :, :]
        return -0.5 * np.sum(diff * diff / vol[None, :, :] + np.log(2 * math.pi * vol[None, :, :]), axis=2)

    @staticmethod
    def _futures(log_b, log_start, log_trans):
        n, k = log_b.shape
        alpha = np.empty((n, k))
        alpha[0] = log_start + log_b[0]
        for t in range(1, n):
            alpha[t] = _logsumexp(alpha[t - 1][:, None] + log_trans, axis=0) + log_b[t]
        return alpha, float(_logsumexp(alpha[-1]))

    @staticmethod
    def _backward(log_b, log_trans):
        n, k = log_b.shape
        beta = np.zeros((n, k))
        for t in range(n - 2, -1, -1):
            beta[t] = _logsumexp(log_trans + log_b[t + 1][None, :] + beta[t + 1][None, :], axis=1)
        return beta

    def _em(self, Z, rng):
        n, d = Z.shape
        means = Z[rng.choice(n, self.k, replace=False)] + rng.normal(0, 0.1, (self.k, d))
        vol = np.ones((self.k, d))
        trans = np.full((self.k, self.k), 0.1 / (self.k - 1))
        np.fill_diagonal(trans, 0.9)
        start = np.full(self.k, 1.0 / self.k)
        last = -math.inf
        for _ in range(self.max_iter):
            log_b = self._log_emission(Z, means, vol)
            alpha, ll = self._futures(log_b, _log(start), _log(trans))
            beta = self._backward(log_b, _log(trans))
            post = np.exp(alpha + beta - ll)
            log_xi = (alpha[:-1, :, None] + _log(trans)[None, :, :] + log_b[1:, None, :] + beta[1:, None, :] - ll)
            xi = np.exp(log_xi).sum(axis=0)
            start = post[0] / post[0].sum()
            trans = xi / np.maximum(xi.sum(axis=1, keepdims=True), 1e-12)
            weights = post.sum(axis=0)[:, None]
            means = (post.T @ Z) / np.maximum(weights, 1e-12)
            vol = (post.T @ (Z * Z)) / np.maximum(weights, 1e-12) - means * means
            vol = np.maximum(vol, self.vol_floor)
            if ll - last < self.tol:
                break
            last = ll
        return ll, means, vol, trans, start

    # ---- public ------------------------------------------------------------------------------

    def fit(self, X) -> "HiddenMarkovModel":
        X = np.asarray(X, dtype=float)
        if len(X) < 40:
            raise ValueError("need at least 40 days of observations")
        self.center = X.mean(axis=0)
        self.scale = np.where(X.std(axis=0) > 0, X.std(axis=0), 1.0)
        Z = self._z(X)
        rng = np.random.default_rng(self.seed)
        best = None
        for _ in range(self.n_init):
            result = self._em(Z, rng)
            if best is None or result[0] > best[0]:
                best = result
        self.loglik, self.means, self.vols, self.trans, self.start = best
        self._name_states()
        return self

    def _name_states(self) -> None:
        """Name the states by what they hold: the highest volatility and VIX is stressed, the clearly stronger
        trend among the rest is trending, the remaining one is calm (see MIN_TREND_GAP for the other case)."""
        stress = self.means[:, 1] + self.means[:, 2]
        stressed = int(np.argmax(stress))
        rest = sorted((s for s in range(self.k) if s != stressed), key=lambda s: self.means[s, 0])
        self.names = {stressed: "stressed"}
        self.trend_split = None
        if len(rest) >= 2 and self.means[rest[-1], 0] - self.means[rest[0], 0] < self.MIN_TREND_GAP:
            self.trend_split = self.TREND_SPLIT
        elif rest:
            self.names[rest[-1]] = "trending"
        for s in range(self.k):
            self.names.setdefault(s, "calm")

    def filter(self, X) -> np.ndarray:
        """Probability of each state given data up to each day (no look-ahead)."""
        log_b = self._log_emission(self._z(X), self.means, self.vols)
        alpha, _ = self._futures(log_b, _log(self.start), _log(self.trans))
        return np.exp(alpha - _logsumexp(alpha, axis=1)[:, None])

    def smooth(self, X) -> np.ndarray:
        """Probability of each state given the whole sample (for study only; it looks ahead)."""
        log_b = self._log_emission(self._z(X), self.means, self.vols)
        alpha, ll = self._futures(log_b, _log(self.start), _log(self.trans))
        beta = self._backward(log_b, _log(self.trans))
        return np.exp(alpha + beta - ll)

    def regime_probabilities(self, probs: np.ndarray, X=None) -> list[dict]:
        """Probability of each regime name per day. With `trend_split` set, pass the observations: a non-stressed
        day's probability goes to trending when its trend observation reaches the split, otherwise to calm."""
        trend = None
        if self.trend_split is not None and X is not None:
            trend = np.asarray(X, dtype=float)[-len(probs):, 0]
        out = []
        for i, row in enumerate(probs):
            by_name = {name: 0.0 for name in REGIMES}
            for state, p in enumerate(row):
                name = self.names[state]
                if name == "calm" and trend is not None and trend[i] >= self.trend_split:
                    name = "trending"
                by_name[name] += float(p)
            out.append(by_name)
        return out

    def calls(self, X) -> list[dict]:
        """Regime probabilities for each day from data up to that day (filter, then name)."""
        return self.regime_probabilities(self.filter(X), X)

    def to_dict(self) -> dict:
        return {"n_states": self.k, "center": self.center.tolist(), "scale": self.scale.tolist(),
                "means": self.means.tolist(), "vols": self.vols.tolist(), "trans": self.trans.tolist(),
                "start": self.start.tolist(), "names": {str(k): v for k, v in self.names.items()},
                "trend_split": self.trend_split, "loglik": self.loglik, "features": list(FEATURE_NAMES)}

    @classmethod
    def from_dict(cls, raw: dict) -> "HiddenMarkovModel":
        out = cls(n_states=int(raw["n_states"]))
        for name in ("center", "scale", "means", "vols", "trans", "start"):
            setattr(out, name, np.asarray(raw[name], dtype=float))
        out.names = {int(k): v for k, v in raw["names"].items()}
        out.trend_split = raw.get("trend_split")
        out.loglik = float(raw.get("loglik", -math.inf))
        return out

    def describe(self) -> dict:
        names = {s: self.names[s] for s in range(self.k)}
        if self.trend_split is not None:    # two volatility levels both named calm: tell them apart
            calm = sorted((s for s in names if names[s] == "calm"), key=lambda s: self.means[s, 1])
            for label, s in zip(("calm (quiet)", "calm (normal)"), calm):
                names[s] = label
        return {
            "trend_split": self.trend_split,
            "states": {names[s]: {"means": dict(zip(FEATURE_NAMES, (self.means[s] * self.scale + self.center).tolist())),
                                       "stay_probability": float(self.trans[s, s])} for s in range(self.k)},
            "loglik": self.loglik,
        }


@dataclass
class RegimeCall:
    day: str
    regime: str
    probability: float
    probabilities: dict


def current_regime(bars, model: HiddenMarkovModel | None = None) -> RegimeCall:
    """Today's regime and its probability from the filtered state probabilities."""
    days, X = regime_observations(bars)
    model = model or HiddenMarkovModel().fit(X)
    probs = model.calls(X)[-1]
    regime = max(probs, key=probs.get)
    return RegimeCall(days[-1], regime, probs[regime], probs)


def regimes_without_look_ahead(bars, warmup: int = 120, refit_every: int = 40, seed: int = 0) -> dict[str, RegimeCall]:
    """{day: RegimeCall} where each day's regime comes from a model fitted and filtered on data up to that day."""
    days, X = regime_observations(bars)
    out: dict[str, RegimeCall] = {}
    model = None
    for i in range(warmup, len(days)):
        if model is None or (i - warmup) % refit_every == 0:
            model = HiddenMarkovModel(seed=seed).fit(X[: i + 1])
        probs = model.calls(X[: i + 1])[-1]
        regime = max(probs, key=probs.get)
        out[days[i]] = RegimeCall(days[i], regime, probs[regime], probs)
    return out


def regimes_for_entry(calls: dict, bars) -> dict[str, str]:
    """Regime known at entry on each day: the previous day's call (today's needs today's close)."""
    day_list = [b["day"] for b in bars]
    out = {}
    for prev, cur in zip(day_list, day_list[1:]):
        if prev in calls:
            out[cur] = calls[prev].regime if isinstance(calls[prev], RegimeCall) else calls[prev]
    return out


def compare_with_rules(bars, calls: dict, truth: dict | None = None) -> dict:
    """Agreement of the model with the rule-based baseline, and with true regimes when known."""
    rules = rule_regime(bars)
    days = [d for d in calls if d in rules]
    model = {d: (calls[d].regime if isinstance(calls[d], RegimeCall) else calls[d]) for d in days}
    out = {"days": len(days),
           "agreement_with_rules": float(np.mean([model[d] == rules[d] for d in days])) if days else math.nan}
    if truth:
        common = [d for d in days if d in truth]
        out["model_vs_truth"] = float(np.mean([model[d] == truth[d] for d in common])) if common else math.nan
        out["rules_vs_truth"] = float(np.mean([rules[d] == truth[d] for d in common])) if common else math.nan
    return out


def regime_separation(trades, a: str = "calm", b: str = "stressed") -> dict:
    """How differently trades behaved in two regimes: difference in mean P and L and Welch's t."""
    xa = np.array([r.gd for r in trades if r.regime == a])
    xb = np.array([r.gd for r in trades if r.regime == b])
    if len(xa) < 3 or len(xb) < 3:
        return {"n_a": len(xa), "n_b": len(xb), "difference": math.nan, "t": math.nan}
    se = math.sqrt(xa.var(ddof=1) / len(xa) + xb.var(ddof=1) / len(xb))
    diff = float(xa.mean() - xb.mean())
    return {"n_a": len(xa), "n_b": len(xb), "mean_a": float(xa.mean()), "mean_b": float(xb.mean()),
            "difference": diff, "t": diff / se if se > 0 else math.inf}


_MODEL_CACHE: dict = {}


def trained_regime_model(bars) -> HiddenMarkovModel | None:
    """The regime model trained on the real Nifty history (optionselling/trained/regime.json), for real stored
    bars only; None otherwise."""
    from .volatility import is_real_history

    if not is_real_history(bars):
        return None
    from .trained import load_model_json

    raw = load_model_json("regime")
    return HiddenMarkovModel.from_dict(raw["model"]) if raw else None


def regime_model_for(bars, X, seed: int = 0) -> HiddenMarkovModel:
    """The trained model on the real history, otherwise a fresh fit on `X` (the observations of `bars`)."""
    return trained_regime_model(bars) or HiddenMarkovModel(seed=seed).fit(X)


def regime_model_cached(bars, seed: int = 0) -> tuple[HiddenMarkovModel, list[str], np.ndarray]:
    """Fitted regime model (with its days and observations) reused while the same bars list is passed."""
    key = (id(bars), len(bars), bars[-1]["day"] if bars else None, seed)
    hit = _MODEL_CACHE.get(key)
    if hit is None:
        days, X = regime_observations(bars)
        hit = (regime_model_for(bars, X, seed), days, X)
        if len(_MODEL_CACHE) > 16:
            _MODEL_CACHE.clear()
        _MODEL_CACHE[key] = hit
    return hit


# regime_view's answer per history (length, first and last day and close): the HMM filter and the rule baseline run over every
# stored day (~4,600), so they are worked out once per new daily bar, not on every page refresh.
_VIEW_CACHE: dict = {}


def regime_view(bars) -> dict | None:
    """Today's regime from the model with its probability, and the rule-based baseline."""
    if not bars or len(bars) < 60:
        return None
    key = (len(bars), bars[0]["day"], float(bars[0]["close"]), bars[-1]["day"], float(bars[-1]["close"]))
    hit = _VIEW_CACHE.get(key)
    if hit is None:
        if len(_VIEW_CACHE) > 16:
            _VIEW_CACHE.clear()
        hit = _VIEW_CACHE[key] = _regime_view(bars)
    return copy.deepcopy(hit)   # callers may change what they get; the cached reading stays as computed


def _regime_view(bars) -> dict | None:
    model, days, X = regime_model_cached(bars)
    probs = model.calls(X)[-1]
    regime = max(probs, key=probs.get)
    return {"day": days[-1], "regime": regime, "probability": probs[regime], "probabilities": probs,
            "rules": rule_regime(bars).get(bars[-1]["day"]), "model": model.describe()}
