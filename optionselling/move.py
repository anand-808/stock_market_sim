"""Step 21: move signals.

For a buyer the question is whether Nifty will move, which way and by how much within the
holding window.

* build_samples(): one decision sample per operating day at a set time, with features known at
  that moment only (trend and momentum, distance to recent high and low, chain levels and OI
  build-up, IV and VIX with their changes, the regime, global cues, day of week, days to expiry,
  the event calendar) and the move over the holding window as the label.
* BaselineSignal: simple rules first (follow the previous day's direction).
* MoveModel: gradient boosting for two targets, the probability that the move exceeds a set size
  up and that it exceeds it down, calibrated on a later slice of the training data; a quantile model
  gives the size of the move. Uses the lightgbm or xgboost package when installed, otherwise
  scikit-learn's histogram lightGBMs (the same gradient boosting family).
* walk_forward_validate(): walk-forward folds only, by regime and by day type, scoring calibration (Brier),
  hit rate and the average move after costs against the baseline. A model that finds nothing is a
  valid result: the verdict is then "rules" and the buyer side stays rule-based.
"""
from __future__ import annotations

import math
from dataclasses import dataclass
from datetime import date, datetime, time, timedelta

import numpy as np

from .analyzer import analyze
from .config import DEFAULT, Settings
from .model import finite
from .pricing import PricedChain, atm_iv, norm_cdf, price_chain
from .volatility import rule_regime

REGIME_CODES = {"calm": 0, "trending": 1, "stressed": 2}
FEATURES = (
    "ret_1d", "ret_5d", "ret_20d", "ma_gap_5", "ma_gap_20", "atr_14", "dist_high_20", "dist_low_20",
    "close_strength", "intraday_ret", "wall_dist", "trough_dist", "pcr_oi", "pcr_change", "net_buildup",
    "oi_change_upper", "oi_change_lower", "iv", "iv_change", "vix", "vix_change", "regime", "remote_gap",
    "us_ret", "day_of_week", "days_to_expiry", "event_next", "event_in_window",
)
SIGNALS = ("up", "down", "no_signal")


@dataclass
class Sample:
    ts: datetime
    day: date
    spot: float
    features: dict
    move: float          # log move over the holding window
    move_points: float
    regime: str
    weekday: int

    def vector(self) -> list[float]:
        return [float(self.features.get(name, math.nan)) for name in FEATURES]


def _frame_of(item):
    return item.frame if isinstance(item, PricedChain) else item


def _group_by_day(history) -> list[tuple[date, list]]:
    days: dict[date, list] = {}
    for ts, item in history:
        days.setdefault(ts.date(), []).append((ts, item))
    return sorted(days.items())


def _pick_at(rows, when: time):
    for i, (ts, item) in enumerate(rows):
        if ts.timetz().replace(tzinfo=None) >= when:
            return i
    return None


def _event_flags(events, day: date, window_end: date) -> tuple[float, float]:
    nxt = [e for e in events or () if e.importance >= 3 and day < e.day <= day + timedelta(days=4)]
    inside = [e for e in events or () if e.importance >= 3 and day < e.day <= window_end]
    first_next = min((e.day for e in nxt), default=None)
    return (1.0 if first_next is not None and (first_next - day).days <= 3 else 0.0), (1.0 if inside else 0.0)


def build_samples(history, decision_time: time = time(15, 10), window_sessions: int = 1,
                  window_minutes: int | None = None, cfg: Settings = DEFAULT, cues: dict | None = None,
                  events=(), lookback_days: int = 20, window_end: str = "same_time",
                  daily_bars: list[dict] | None = None, regimes: dict | None = None) -> list[Sample]:
    """Decision samples from snapshots (raw or priced), one per day once `lookback_days` exist.

    window_end: "same_time" ends the window `window_sessions` later at the decision time; "open"
    ends it at that session's first snapshot (the BTST window: close to next open).
    daily_bars: real daily bars (for end-of-day histories, one snapshot a day): the past bars and, on a day with a
    single snapshot, that day's open, high and low come from them; the previous snapshot is then the previous
    day's close. regimes: {day: regime}, rule-based when None."""
    days = _group_by_day(history)
    real = {str(b["day"])[:10]: b for b in daily_bars or ()}
    bars = []
    for day, rows in days:
        spots = [_frame_of(item).spot for _, item in rows]
        bar = real.get(day.isoformat())
        bars.append({"day": day.isoformat(), "open": bar["open"], "high": bar["high"], "low": bar["low"],
                     "close": spots[-1]} if bar and len(rows) == 1 else
                    {"day": day.isoformat(), "open": spots[0], "high": max(spots), "low": min(spots),
                     "close": spots[-1]})
    if regimes is None:
        regimes = rule_regime(bars)
    samples: list[Sample] = []
    prev_iv = prev_vix = None
    for i, (day, rows) in enumerate(days):
        at = _pick_at(rows, decision_time)
        if at is None:
            prev_iv = prev_vix = None
            continue
        ts, item = rows[at]
        frame = _frame_of(item)
        priced = item if isinstance(item, PricedChain) else price_chain(frame, cfg, ts)
        expiry = priced.nearest_expiry()
        if expiry is None:
            continue
        iv = atm_iv(priced, expiry)
        if i < lookback_days:
            prev_iv, prev_vix = iv, frame.vix
            continue
        # label: the move to the end of the holding window
        if window_minutes is not None:
            end_rows = [r for r in rows[at:] if r[0] >= ts + timedelta(minutes=window_minutes)]
            if not end_rows:
                continue
            end_spot = _frame_of(end_rows[0][1]).spot
            window_end = day
        else:
            j = i + window_sessions
            if j >= len(days):
                break
            end_day, end_rows = days[j]
            if window_end == "open":
                k = 0
            else:
                k = _pick_at(end_rows, decision_time)
            end_spot = _frame_of(end_rows[k if k is not None else -1][1]).spot
            window_end = end_day
        past = bars[:i]
        closes = np.array([b["close"] for b in past])
        spot = frame.spot
        so_far = [_frame_of(r[1]).spot for r in rows[: at + 1]]
        hi, lo = max(so_far), min(so_far)
        if len(rows) == 1 and day.isoformat() in real:     # end-of-day history: the day's real range
            hi, lo = max(bars[i]["high"], spot), min(bars[i]["low"], spot)
            so_far = [bars[i]["open"]] + so_far
        trs = [max(b["high"], c_prev) - min(b["low"], c_prev) for b, c_prev in zip(past[-14:], closes[-15:-1])]
        prev_frame = _frame_of(rows[at - 1][1]) if at > 0 else None
        if prev_frame is None and len(rows) == 1 and i > 0:   # end-of-day history: the previous close
            prev_frame = _frame_of(days[i - 1][1][-1][1])
        feats_m = analyze(frame, expiry=expiry, prev=prev_frame, priced=priced, cfg=cfg)
        counts = feats_m.buildup_counts
        pcr_prev = math.nan
        if prev_frame is not None:
            try:
                pcr_prev = analyze(prev_frame, expiry=expiry, cfg=cfg).pcr_oi
            except ValueError:          # the expiry had no traded rows the session before (a new contract)
                pass
        cue = (cues or {}).get(day.isoformat(), {})
        prev_cue = (cues or {}).get(past[-1]["day"], {}) if past else {}
        event_next, event_in = _event_flags(events, day, window_end)
        f = {
            "ret_1d": math.log(spot / closes[-1]),
            "ret_5d": math.log(spot / closes[-5]),
            "ret_20d": math.log(spot / closes[-20]),
            "ma_gap_5": spot / closes[-5:].mean() - 1.0,
            "ma_gap_20": spot / closes[-20:].mean() - 1.0,
            "atr_14": float(np.mean(trs)) / spot if trs else math.nan,
            "dist_high_20": spot / max(b["high"] for b in past[-20:]) - 1.0,
            "dist_low_20": spot / min(b["low"] for b in past[-20:]) - 1.0,
            "close_strength": (spot - lo) / (hi - lo) if hi > lo else 0.5,
            "intraday_ret": math.log(spot / so_far[0]),
            "wall_dist": feats_m.call_wall.distance_pct / 100.0 if feats_m.call_wall else math.nan,
            "trough_dist": feats_m.put_wall.distance_pct / 100.0 if feats_m.put_wall else math.nan,
            "pcr_oi": feats_m.pcr_oi,
            "pcr_change": feats_m.pcr_oi - pcr_prev if finite(pcr_prev) else math.nan,
            "net_buildup": float(counts.get("long build-up", 0) + counts.get("short covering", 0)
                                 - counts.get("short build-up", 0) - counts.get("long unwinding", 0)),
            "oi_change_upper": float(np.nansum([a.upper_oi_change for a in feats_m.activity])),
            "oi_change_lower": float(np.nansum([a.lower_oi_change for a in feats_m.activity])),
            "iv": iv,
            "iv_change": iv - prev_iv if prev_iv is not None and finite(prev_iv) else math.nan,
            "vix": frame.vix,
            "vix_change": frame.vix - prev_vix if prev_vix is not None and finite(prev_vix) else math.nan,
            "regime": float(REGIME_CODES.get(regimes.get(past[-1]["day"], "calm"), 0)),
            "remote_gap": cue.get("gift_nifty", math.nan) / spot - 1.0 if cue.get("gift_nifty") else math.nan,
            "us_ret": (math.log(cue["us_close"] / prev_cue["us_close"])
                       if cue.get("us_close") and prev_cue.get("us_close") else math.nan),
            "day_of_week": float(day.weekday()),
            "days_to_expiry": priced.taus[expiry] * 365.0,
            "event_next": event_next,
            "event_in_window": event_in,
        }
        move = math.log(end_spot / spot)
        samples.append(Sample(ts, day, spot, f, move, end_spot - spot, regimes.get(past[-1]["day"], "calm"),
                              day.weekday()))
        prev_iv, prev_vix = iv, frame.vix
    return samples


# --------------------------------------------------------------------------------------------
# Models
# --------------------------------------------------------------------------------------------


def available_backend() -> str:
    for name in ("lightgbm", "xgboost"):
        try:
            __import__(name)
            return name
        except ImportError:
            continue
    return "sklearn"


def _classifier(backend: str, seed: int):
    if backend == "lightgbm":
        from lightgbm import LGBMClassifier

        return LGBMClassifier(n_estimators=100, learning_rate=0.05, num_leaves=4, min_child_samples=30,
                              subsample=0.8, subsample_freq=1, colsample_bytree=0.8, random_state=seed, verbose=-1)
    if backend == "xgboost":
        from xgboost import XGBClassifier

        return XGBClassifier(n_estimators=100, learning_rate=0.05, max_depth=2, subsample=0.8, colsample_bytree=0.8,
                             random_state=seed, eval_metric="logloss")
    from sklearn.ensemble import HistGradientBoostingClassifier

    return HistGradientBoostingClassifier(max_depth=2, learning_rate=0.05, max_iter=100, min_samples_leaf=30,
                                          l2_regularization=5.0, random_state=seed)


def _quantile_regressor(backend: str, q: float, seed: int):
    if backend == "lightgbm":
        from lightgbm import LGBMRegressor

        return LGBMRegressor(objective="quantile", alpha=q, n_estimators=150, learning_rate=0.05, num_leaves=7,
                             min_child_samples=20, random_state=seed, verbose=-1)
    if backend == "xgboost":
        from xgboost import XGBRegressor

        return XGBRegressor(objective="reg:quantileerror", quantile_alpha=q, n_estimators=150, learning_rate=0.05,
                            max_depth=3, random_state=seed)
    from sklearn.ensemble import HistGradientBoostingRegressor

    return HistGradientBoostingRegressor(loss="quantile", quantile=q, max_depth=3, learning_rate=0.05, max_iter=150,
                                         min_samples_leaf=20, random_state=seed)


class _Calibrated:
    """Classifier probabilities mapped through a logistic fit on a later slice (Platt scaling)."""

    def __init__(self, backend: str, seed: int):
        self.backend, self.seed = backend, seed
        self.model = None
        self.constant = None
        self.a, self.b = 1.0, 0.0

    @staticmethod
    def _logit(p):
        p = np.clip(p, 1e-4, 1 - 1e-4)
        return np.log(p / (1 - p))

    def fit(self, X_fit, y_fit, X_cal, y_cal) -> "_Calibrated":
        if len(set(y_fit.tolist())) < 2:
            self.constant = float(np.mean(np.concatenate([y_fit, y_cal]))) if len(y_cal) else float(np.mean(y_fit))
            return self
        self.model = _classifier(self.backend, self.seed).fit(X_fit, y_fit)
        if len(y_cal) >= 20 and len(set(y_cal.tolist())) == 2:
            from sklearn.linear_model import LogisticRegression

            z = self._logit(self.model.predict_proba(X_cal)[:, 1]).reshape(-1, 1)
            lr = LogisticRegression(C=1.0).fit(z, y_cal)
            self.a, self.b = float(lr.coef_[0][0]), float(lr.intercept_[0])
        return self

    def predict(self, X) -> np.ndarray:
        if self.constant is not None:
            return np.full(len(X), self.constant)
        z = self._logit(self.model.predict_proba(X)[:, 1])
        return 1.0 / (1.0 + np.exp(-(self.a * z + self.b)))


class MoveModel:
    """P(move > +threshold), P(move < -threshold) and the 10/50/90 percent quantiles of the move."""

    name = "move_model"

    def __init__(self, threshold: float = 0.003, backend: str | None = None, seed: int = 0,
                 calib_fraction: float = 0.25, p_min: float = 0.5, lead_min: float = 0.15):
        self.threshold = threshold
        self.backend = backend or available_backend()
        self.seed = seed
        self.calib_fraction = calib_fraction
        self.p_min = p_min
        self.lead_min = lead_min
        self.up = self.down = None
        self.quantiles: dict[float, object] = {}

    def fit(self, samples: list[Sample]) -> "MoveModel":
        if len(samples) < 60:
            raise ValueError("need at least 60 samples")
        X = np.array([s.vector() for s in samples])
        moves = np.array([s.move for s in samples])
        y_up = (moves >= self.threshold).astype(int)
        y_down = (moves <= -self.threshold).astype(int)
        cut = int(len(samples) * (1 - self.calib_fraction))
        self.up = _Calibrated(self.backend, self.seed).fit(X[:cut], y_up[:cut], X[cut:], y_up[cut:])
        self.down = _Calibrated(self.backend, self.seed).fit(X[:cut], y_down[:cut], X[cut:], y_down[cut:])
        self.quantiles = {q: _quantile_regressor(self.backend, q, self.seed).fit(X, moves) for q in (0.1, 0.5, 0.9)}
        return self

    def signal(self, p_up: float, p_down: float) -> str:
        if p_up >= self.p_min and p_up - p_down >= self.lead_min:
            return "up"
        if p_down >= self.p_min and p_down - p_up >= self.lead_min:
            return "down"
        return "no_signal"

    def predict(self, samples) -> list[dict]:
        X = np.array([s.vector() if isinstance(s, Sample) else s for s in samples])
        p_up, p_down = self.up.predict(X), self.down.predict(X)
        qs = {q: m.predict(X) for q, m in self.quantiles.items()}
        out = []
        for i in range(len(X)):
            lo, mid, hi = sorted((qs[0.1][i], qs[0.5][i], qs[0.9][i]))
            out.append({"p_up": float(p_up[i]), "p_down": float(p_down[i]), "q10": lo, "q50": mid, "q90": hi,
                        "signal": self.signal(float(p_up[i]), float(p_down[i]))})
        return out

    @staticmethod
    def expected_abs_move(pred: dict, spot: float) -> float:
        """Expected absolute move in points from the quantiles (normal fit through 10, 50 and 90)."""
        sd = max((pred["q90"] - pred["q10"]) / 2.563, 1e-9)
        mu = pred["q50"]
        e_abs = sd * math.sqrt(2 / math.pi) * math.exp(-mu * mu / (2 * sd * sd)) + mu * (1 - 2 * norm_cdf(-mu / sd))
        return spot * e_abs

    def move_function(self, sample: Sample):
        """A step 22 move model: function(priced, window_days) -> expected absolute move in points."""
        pred = self.predict([sample])[0]

        def fn(priced, window_days):
            return self.expected_abs_move(pred, priced.frame.spot)

        return fn


class BaselineSignal:
    """Simple rules: follow the previous day's direction, with base rates as probabilities."""

    name = "baseline"

    def __init__(self, threshold: float = 0.003):
        self.threshold = threshold
        self.rates = {}

    def fit(self, samples: list[Sample]) -> "BaselineSignal":
        for sign in (1, -1):
            group = [s for s in samples if (s.features["ret_1d"] >= 0) == (sign > 0)] or samples
            moves = np.array([s.move for s in group])
            self.rates[sign] = (float(np.mean(moves >= self.threshold)), float(np.mean(moves <= -self.threshold)))
        return self

    def predict(self, samples) -> list[dict]:
        out = []
        for s in samples:
            sign = 1 if s.features["ret_1d"] >= 0 else -1
            p_up, p_down = self.rates[sign]
            out.append({"p_up": p_up, "p_down": p_down, "signal": "up" if sign > 0 else "down"})
        return out


# --------------------------------------------------------------------------------------------
# Walk-forward validation
# --------------------------------------------------------------------------------------------


def _score(samples, preds, threshold: float, cost_points: float) -> dict:
    moves = np.array([s.move for s in samples])
    y_up = (moves >= threshold).astype(float)
    y_down = (moves <= -threshold).astype(float)
    p_up = np.array([p["p_up"] for p in preds])
    p_down = np.array([p["p_down"] for p in preds])
    calls = [(s, p) for s, p in zip(samples, preds) if p["signal"] in ("up", "down")]
    signed = [(s.move_points if p["signal"] == "up" else -s.move_points) for s, p in calls]
    return {
        "samples": len(samples),
        "brier": float(np.mean((p_up - y_up) ** 2) + np.mean((p_down - y_down) ** 2)) / 2.0,
        "calls": len(calls),
        "hit_rate": float(np.mean([m > 0 for m in signed])) if calls else math.nan,
        "avg_move_after_costs": float(np.mean(signed) - cost_points) if calls else math.nan,
    }


def walk_forward_validate(samples: list[Sample], folds: int = 4, min_train: int = 80, threshold: float = 0.003,
                      cost_points: float = 2.0, make_model=None) -> dict:
    """Expanding-window walk-forward folds; the model must beat the baseline consistently, after costs."""
    if len(samples) < min_train + folds * 10:
        raise ValueError("not enough samples for walk-forward validation")
    make_model = make_model or (lambda: MoveModel(threshold=threshold))
    size = (len(samples) - min_train) // folds
    fold_rows = []
    all_test, all_model, all_ref = [], [], []
    for k in range(folds):
        start = min_train + k * size
        end = len(samples) if k == folds - 1 else start + size
        train, test = samples[:start], samples[start:end]
        model = make_model().fit(train)
        ref = BaselineSignal(threshold).fit(train)
        pm, pr = model.predict(test), ref.predict(test)
        m, r = _score(test, pm, threshold, cost_points), _score(test, pr, threshold, cost_points)
        better_after_costs = (m["calls"] == 0 and (not finite(r["avg_move_after_costs"]) or r["avg_move_after_costs"] <= 0)) \
            or (finite(m["avg_move_after_costs"]) and m["avg_move_after_costs"] > (r["avg_move_after_costs"] if finite(r["avg_move_after_costs"]) else -math.inf))
        fold_rows.append({"fold": k + 1, "model": m, "baseline": r,
                          "beats": m["brier"] < r["brier"] and better_after_costs})
        all_test += test
        all_model += pm
        all_ref += pr
    overall_m = _score(all_test, all_model, threshold, cost_points)
    overall_r = _score(all_test, all_ref, threshold, cost_points)
    by_regime, by_day_type = {}, {}
    for key_fn, bucket in ((lambda s: s.regime, by_regime), (lambda s: "pre-weekend" if s.weekday == 4 else "weekday", by_day_type)):
        groups: dict = {}
        for s, pm_, pr_ in zip(all_test, all_model, all_ref):
            groups.setdefault(key_fn(s), ([], [], []))
            groups[key_fn(s)][0].append(s)
            groups[key_fn(s)][1].append(pm_)
            groups[key_fn(s)][2].append(pr_)
        for label, (ss, mm, rr) in groups.items():
            bucket[label] = {"model": _score(ss, mm, threshold, cost_points), "baseline": _score(ss, rr, threshold, cost_points)}
    wins = sum(1 for f in fold_rows if f["beats"])
    consistent = wins >= folds - 1 and overall_m["brier"] < overall_r["brier"] and (
        overall_m["calls"] > 0 and finite(overall_m["avg_move_after_costs"]) and overall_m["avg_move_after_costs"] > 0
        and overall_m["avg_move_after_costs"] > overall_r["avg_move_after_costs"])
    return {
        "backend": make_model().backend if hasattr(make_model(), "backend") else "custom",
        "folds": fold_rows,
        "overall": {"model": overall_m, "baseline": overall_r},
        "by_regime": by_regime,
        "by_day_type": by_day_type,
        "folds_won": wins,
        "verdict": "model" if consistent else "rules",
    }
