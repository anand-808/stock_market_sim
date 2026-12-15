"""Step 6: volatility forecast and the IV vs vol gap.

* Realized volatility estimators from daily bars: close-to-close, Parkinson and Garman-Klass.
* Forecasters with one interface (fit on bars, forecast the next day or the average to a expiry,
  all annualized over trading days):
    BaselineForecaster      forecast = recent realized volatility (the baseline to beat)
    HARRVForecaster   regression on daily, weekly and monthly realized variance
    GJRGARCHForecaster  falls raise volatility more than rises (maximum likelihood fit)
* walk_forward_validation(): refit on data up to each day, forecast the next day, score against the
  baseline. "Done when" is that the walk-forward error beats the baseline.
* variance_risk_premium(): IV minus the forecast, with which side it favours: sellers want
  IV above the forecast, buyers want IV at or below it.
* rule_regime(): a simple rule-based regime tag (calm, trending, stressed), the baseline that the
  step 8 regime model will have to beat.
* synthetic_daily_bars(): daily history with asymmetric volatility clustering, for tests and demos.
"""
from __future__ import annotations

import math
import random
from dataclasses import dataclass
from datetime import date, timedelta

import numpy as np

from .clock import is_operating_day

TRADING_DAYS_PER_YEAR = 252
LN2 = math.log(2.0)


# --------------------------------------------------------------------------------------------
# Realized estimators (daily variance, not annualized, unless stated)
# --------------------------------------------------------------------------------------------


def _arr(bars, key) -> np.ndarray:
    return np.asarray([float(b[key]) for b in bars], dtype=float)


def log_returns(bars) -> np.ndarray:
    closes = _arr(bars, "close")
    return np.diff(np.log(closes))


def parkinson_variance(bar) -> float:
    """Parkinson estimator of one day's variance from high and low."""
    hl = math.log(float(bar["high"]) / float(bar["low"]))
    return hl * hl / (4.0 * LN2)


def garman_klass_variance(bar) -> float:
    """Garman-Klass estimator of one day's variance from open, high, low and close."""
    hl = math.log(float(bar["high"]) / float(bar["low"]))
    co = math.log(float(bar["close"]) / float(bar["open"]))
    return max(0.5 * hl * hl - (2.0 * LN2 - 1.0) * co * co, 0.0)


def daily_variances(bars, estimator: str = "multi") -> np.ndarray:
    """Per-day variance: "close" (squared close-to-close return), "parkinson", "multi", or "total"
    (overnight gap squared plus the Garman-Klass intraday variance: the whole day, low noise)."""
    if estimator == "close":
        r = log_returns(bars)
        return np.concatenate([[np.nan], r * r])
    if estimator == "total":
        intraday = np.asarray([garman_klass_variance(b) for b in bars], dtype=float)
        opens, closes = _arr(bars, "open"), _arr(bars, "close")
        gaps = np.concatenate([[0.0], np.log(opens[1:] / closes[:-1]) ** 2])
        return intraday + gaps
    fn = {"parkinson": parkinson_variance, "multi": garman_klass_variance}[estimator]
    return np.asarray([fn(b) for b in bars], dtype=float)


def realized(bars, window: int = 20, estimator: str = "close") -> float:
    """Annualized realized volatility over the last `window` days."""
    if estimator == "close":
        r = log_returns(bars)[-window:]
        if len(r) < 2:
            return math.nan
        return float(np.sqrt(np.mean(r * r) * TRADING_DAYS_PER_YEAR))
    v = daily_variances(bars[-window:], estimator)
    return float(np.sqrt(np.nanmean(v) * TRADING_DAYS_PER_YEAR))


def annualize(daily_variance: float) -> float:
    return math.sqrt(max(daily_variance, 0.0) * TRADING_DAYS_PER_YEAR)


# --------------------------------------------------------------------------------------------
# Forecasters
# --------------------------------------------------------------------------------------------


class BaselineForecaster:
    """Forecast equals recent realized volatility (close-to-close over `window` days)."""

    name = "baseline"

    def __init__(self, window: int = 20):
        self.window = window
        self.level = math.nan

    def fit(self, bars) -> "BaselineForecaster":
        r = log_returns(bars)[-self.window:]
        self.level = float(np.mean(r * r)) if len(r) else math.nan
        return self

    def daily_path(self, days: int) -> np.ndarray:
        return np.full(days, self.level)

    def forecast(self, days: int = 1) -> float:
        return annualize(float(np.mean(self.daily_path(max(days, 1)))))


class HARRVForecaster:
    """Next-day variance regressed on the last day, the last week and the last month of realized
    variance (whole-day estimator: overnight gap plus Garman-Klass), fitted by least squares.

    The regression aim is the next day's squared close-to-close return, which is unbiased, so
    the forecast is calibrated even when parkinson-based inputs read low. Longer expiries iterate."""

    name = "har_rv"

    def __init__(self, estimator: str = "total"):
        self.estimator = estimator
        self.coef = None
        self.history: list[float] = []

    def fit(self, bars) -> "HARRVForecaster":
        v = daily_variances(bars, self.estimator)
        v = np.where(np.isfinite(v), v, np.nanmean(v))
        actual = daily_variances(bars, "close")
        rows, ys = [], []
        for t in range(21, len(v) - 1):
            if not np.isfinite(actual[t + 1]):
                continue
            rows.append([1.0, v[t], v[t - 4:t + 1].mean(), v[t - 21:t + 1].mean()])
            ys.append(actual[t + 1])
        if len(rows) < 10:
            raise ValueError("need at least about 35 days of bars")
        coef, *_ = np.linalg.lstsq(np.asarray(rows), np.asarray(ys), rcond=None)
        self.coef = coef
        self.history = list(v[-22:])
        return self

    def daily_path(self, days: int) -> np.ndarray:
        hist = list(self.history)
        out = []
        floor = 0.05 * float(np.mean(hist))
        # forecasts are on the close-to-close scale; feed them back on the input scale
        scale = float(np.mean(hist)) / max(float(np.array([1.0, np.mean(hist), np.mean(hist), np.mean(hist)]) @ self.coef), 1e-18)
        for _ in range(days):
            x = np.array([1.0, hist[-1], np.mean(hist[-5:]), np.mean(hist[-22:])])
            nxt = max(float(x @ self.coef), floor)
            out.append(nxt)
            hist.append(nxt * scale)
        return np.asarray(out)

    def forecast(self, days: int = 1) -> float:
        return annualize(float(np.mean(self.daily_path(max(days, 1)))))

    def refilter(self, bars) -> "HARRVForecaster":
        """Keep the fitted coefficients and take the last month of daily variances from `bars`."""
        if self.coef is None:
            raise ValueError("fit first")
        v = daily_variances(bars, self.estimator)
        v = np.where(np.isfinite(v), v, np.nanmean(v))
        self.history = list(v[-22:])
        return self

    def to_dict(self) -> dict:
        return {"estimator": self.estimator, "coef": [float(c) for c in self.coef],
                "coef_names": ["constant", "last day", "last week", "last month"]}

    @classmethod
    def from_dict(cls, raw: dict) -> "HARRVForecaster":
        out = cls(raw.get("estimator", "total"))
        out.coef = np.asarray(raw["coef"], dtype=float)
        return out


@dataclass
class AsymmetricParams:
    omega: float
    alpha: float
    lean: float
    beta: float

    @property
    def persistence(self) -> float:
        return self.alpha + 0.5 * self.lean + self.beta

    @property
    def long_trade(self) -> float:
        p = self.persistence
        return self.omega / (1.0 - p) if p < 1 else math.nan


def asymmetric_variance_path(returns: np.ndarray, params: AsymmetricParams, start_vol: float) -> np.ndarray:
    """Conditional daily variance for each day given the returns before it."""
    n = len(returns)
    vol = np.empty(n + 1)
    vol[0] = start_vol
    for t in range(n):
        r = returns[t]
        shock = params.alpha + (params.lean if r < 0 else 0.0)
        vol[t + 1] = params.omega + shock * r * r + params.beta * vol[t]
    return vol


class GJRGARCHForecaster:
    """GARCH where falls raise volatility more than rises, fitted by maximum
    likelihood; forecasts revert to the long-trade level at the fitted persistence."""

    name = "gjr_garch"

    def __init__(self):
        self.params: AsymmetricParams | None = None
        self.next_vol = math.nan

    @staticmethod
    def _unpack(x) -> AsymmetricParams:
        omega = math.exp(min(max(float(x[0]), -60.0), 60.0))
        a, g, b = (1.0 / (1.0 + math.exp(-min(max(float(v), -60.0), 60.0))) for v in x[1:])
        # keep alpha + lean/2 + beta below one
        scale = 0.999 / max(a + 0.5 * g + b, 1e-9) if a + 0.5 * g + b >= 0.999 else 1.0
        return AsymmetricParams(omega, a * scale, g * scale, b * scale)

    def fit(self, bars) -> "GJRGARCHForecaster":
        r = log_returns(bars)
        r = r - r.mean()
        if len(r) < 60:
            raise ValueError("need at least 60 days of bars")
        start = float(np.var(r))

        def nll(x):
            p = self._unpack(x)
            vol = asymmetric_variance_path(r, p, start)[:-1]
            vol = np.maximum(vol, 1e-12)
            return 0.5 * float(np.sum(np.log(vol) + r * r / vol))

        x0 = np.array([math.log(start * 0.05), -2.5, -2.0, 2.0])
        try:
            from scipy.optimize import minimize

            res = minimize(nll, x0, method="Nelder-Mead", options={"maxiter": 2000, "xatol": 1e-4, "fatol": 1e-6})
            best = res.x
        except ImportError:  # coarse search when the optional dependency is missing
            best, best_val = x0, nll(x0)
            for b in (1.0, 1.5, 2.0, 2.5, 3.0):
                for g in (-3.0, -2.0, -1.0):
                    for a in (-3.5, -2.5, -1.5):
                        cand = np.array([x0[0], a, g, b])
                        val = nll(cand)
                        if val < best_val:
                            best, best_val = cand, val
        self.params = self._unpack(best)
        self.next_vol = float(asymmetric_variance_path(r, self.params, start)[-1])
        return self

    def refilter(self, bars) -> "GJRGARCHForecaster":
        """Bring the garch up to date with newer bars, keeping the fitted parameters."""
        if self.params is None:
            raise ValueError("fit first")
        r = log_returns(bars)
        r = r - r.mean()
        self.next_vol = float(asymmetric_variance_path(r, self.params, float(np.var(r)))[-1])
        return self

    def to_dict(self) -> dict:
        p = self.params
        half_life = math.log(0.5) / math.log(p.persistence) if 0 < p.persistence < 1 else None
        return {"omega": p.omega, "alpha": p.alpha, "lean": p.lean, "beta": p.beta, "persistence": p.persistence,
                "long_run_vol": annualize(p.long_trade) if math.isfinite(p.long_trade) else None,
                "half_life_sessions": half_life}

    @classmethod
    def from_dict(cls, raw: dict) -> "GJRGARCHForecaster":
        out = cls()
        out.params = AsymmetricParams(float(raw["omega"]), float(raw["alpha"]), float(raw["lean"]), float(raw["beta"]))
        return out

    def daily_path(self, days: int) -> np.ndarray:
        p = self.params
        long_trade = p.long_trade if math.isfinite(p.long_trade) else self.next_vol
        k = np.arange(days)
        return long_trade + (p.persistence ** k) * (self.next_vol - long_trade)

    def forecast(self, days: int = 1) -> float:
        return annualize(float(np.mean(self.daily_path(max(days, 1)))))


FORECASTERS = {
    "baseline": BaselineForecaster,
    "har_rv": HARRVForecaster,
    "gjr_garch": GJRGARCHForecaster,
}

_FIT_CACHE: dict = {}


REAL_SOURCES = frozenset({"kite", "nse", "own", "broker"})   # daily_bars sources that are real Nifty days


def is_real_history(bars) -> bool:
    """True for stored Nifty history (bars carry a real source), False for synthetic or test bars."""
    return bool(bars) and bars[0].get("source") in REAL_SOURCES and bars[-1].get("source") in REAL_SOURCES


def trained_forecaster(name: str, bars):
    """The forecaster trained on the real Nifty history (optionselling/trained/volatility.json), brought up to
    date with `bars`; None when there is no trained file or `bars` is not real history."""
    if name not in ("har_rv", "gjr_garch") or len(bars) < 60 or not is_real_history(bars):
        return None
    from .trained import load_model_json

    raw = load_model_json("volatility")
    if not raw or name not in raw:
        return None
    cls = HARRVForecaster if name == "har_rv" else GJRGARCHForecaster
    return cls.from_dict(raw[name]).refilter(bars)


def fit_cached(name: str, bars):
    """Fitted forecaster for a history, reused while the same bars list is passed again. On the real Nifty
    history the trained parameters are used (rolled forward to the last bar) instead of a fresh fit."""
    key = (name, id(bars), len(bars), bars[-1]["day"] if bars else None)
    model = _FIT_CACHE.get(key)
    if model is None:
        model = trained_forecaster(name, bars) or FORECASTERS[name]().fit(bars)
        if len(_FIT_CACHE) > 16:
            _FIT_CACHE.clear()
        _FIT_CACHE[key] = model
    return model


# --------------------------------------------------------------------------------------------
# Walk-forward validation
# --------------------------------------------------------------------------------------------


def _qlike(actual: float, forecast: float) -> float:
    """QLIKE in the form that ranks forecasts fairly against a noisy but unbiased actual
    (defined when the actual is zero)."""
    return actual / forecast + math.log(forecast)


def walk_forward_validation(bars, make_forecaster, start: int = 250, refit_every: int = 20, actual: str = "close",
                        baseline_window: int = 20) -> dict:
    """Refit on data up to each day (every `refit_every` days), forecast the next day's variance,
    and score against the baseline with QLIKE and mean squared error on variance."""
    actuals = daily_variances(bars, actual)
    model_scores, ref_scores, model_se, ref_se = [], [], [], []
    model = None
    for t in range(start, len(bars) - 1):
        window = bars[: t + 1]
        if model is None or (t - start) % refit_every == 0:
            model = make_forecaster().fit(window)
        elif hasattr(model, "next_vol"):  # roll the garch futures without refitting
            r = log_returns(window[-2:])[-1] - 0.0
            p = model.params
            model.next_vol = p.omega + (p.alpha + (p.lean if r < 0 else 0.0)) * r * r + p.beta * model.next_vol
        elif hasattr(model, "history"):
            model.history = (model.history + [float(daily_variances(window[-2:], model.estimator)[-1])])[-22:]
        y = actuals[t + 1]
        if not (math.isfinite(y) and y >= 0):
            continue
        f_model = float(model.daily_path(1)[0])
        f_ref = float(BaselineForecaster(baseline_window).fit(window).daily_path(1)[0])
        if f_model <= 0 or f_ref <= 0:
            continue
        model_scores.append(_qlike(y, f_model))
        ref_scores.append(_qlike(y, f_ref))
        model_se.append((y - f_model) ** 2)
        ref_se.append((y - f_ref) ** 2)
    n = len(model_scores)
    if not n:
        raise ValueError("not enough data after the start index")
    q_model, q_ref = float(np.mean(model_scores)), float(np.mean(ref_scores))
    return {
        "days": n,
        "qlike_model": q_model,
        "qlike_baseline": q_ref,
        "mse_model": float(np.mean(model_se)),
        "mse_baseline": float(np.mean(ref_se)),
        "beats_baseline": q_model < q_ref,
        "improvement_pct": (q_ref - q_model) / abs(q_ref) * 100.0,
    }


# --------------------------------------------------------------------------------------------
# IV vs forecast
# --------------------------------------------------------------------------------------------


@dataclass
class UncertaintyGap:
    iv: float
    forecast: float
    gap: float          # IV minus forecast, in volatility units (0.01 = one point)
    verdict: str        # rich | fair | cheap
    favours: str        # sellers | buyers | neither


def variance_risk_premium(iv: float, forecast: float, band: float = 0.01) -> UncertaintyGap:
    """IV against the forecast to expiry. Sellers want IV above the forecast; buyers want it
    at or below. Within `band` it is fair."""
    gap = iv - forecast
    if gap > band:
        return UncertaintyGap(iv, forecast, gap, "rich", "sellers")
    if gap < -band:
        return UncertaintyGap(iv, forecast, gap, "cheap", "buyers")
    return UncertaintyGap(iv, forecast, gap, "fair", "buyers" if gap <= 0 else "neither")


def forecast_report(bars, iv: float | None = None, days_to_expiry: float = 5.0,
                    model: str = "gjr_garch", models=None) -> dict:
    """Forecasts for the next day and to expiry (from every forecaster, or those in `models`),
    plus the IV gap against the chosen model."""
    sessions = max(1, int(round(days_to_expiry * 5 / 7)))
    out = {"realized": {
        "close_20": realized(bars, 20, "close"),
        "parkinson_20": realized(bars, 20, "parkinson"),
        "multi_20": realized(bars, 20, "multi"),
    }, "forecasts": {}}
    for name, cls in FORECASTERS.items():
        if models is not None and name not in models and name != "baseline":
            continue
        try:
            f = fit_cached(name, bars)
            out["forecasts"][name] = {"next_day": f.forecast(1), "to_expiry": f.forecast(sessions)}
        except ValueError as err:
            out["forecasts"][name] = {"error": str(err)}
    chosen = out["forecasts"].get(model, {}).get("to_expiry")
    if chosen is None or not math.isfinite(chosen):
        chosen = out["forecasts"]["baseline"]["to_expiry"]
    out["model"] = model
    out["to_expiry"] = chosen
    out["sessions_to_expiry"] = sessions
    if iv is not None and math.isfinite(iv):
        out["gap"] = variance_risk_premium(iv, chosen).__dict__
    return out


# --------------------------------------------------------------------------------------------
# Simple regime rules (baseline for step 8) and synthetic history
# --------------------------------------------------------------------------------------------


def rule_regime(bars, short: int = 10, long: int = 60, trend_days: int = 20) -> dict:
    """{day: "calm" | "trending" | "stressed"} from simple rules on daily bars."""
    out = {}
    r = log_returns(bars)
    for i in range(1, len(bars)):
        day = bars[i]["day"]
        lo = max(0, i - long)
        hist = r[lo:i]
        if len(hist) < 10:
            out[day] = "calm"
            continue
        sd_long = float(np.std(hist)) or 1e-9
        sd_short = float(np.std(r[max(0, i - short):i])) if i >= 3 else sd_long
        move = math.log(float(bars[i]["close"]) / float(bars[max(0, i - trend_days)]["close"]))
        if sd_short > 1.5 * sd_long or r[i - 1] < -2.5 * sd_long:
            out[day] = "stressed"
        elif abs(move) > 1.0 * sd_long * math.sqrt(trend_days):
            out[day] = "trending"
        else:
            out[day] = "calm"
    return out


def synthetic_daily_bars(start: date, days: int, seed: int = 11, spot: float = 24000.0, long_trade_vol: float = 0.15,
                         params: AsymmetricParams | None = None, iv_markup: float = 1.1, overnight_share: float = 0.2,
                         holidays=frozenset()) -> list[dict]:
    """Daily bars whose volatility follows the GJR-GARCH recursion (falls raise it more),
    with an intraday path for high and low and a VIX close that carries an IV markup."""
    rng = random.Random(seed)
    daily_long = long_trade_vol ** 2 / TRADING_DAYS_PER_YEAR
    p = params or AsymmetricParams(omega=daily_long * 0.05, alpha=0.04, lean=0.12, beta=0.85)
    p = AsymmetricParams(daily_long * (1 - p.persistence), p.alpha, p.lean, p.beta) if params is None else p
    vol = daily_long
    close = spot
    bars, day, prev_r = [], start, 0.0
    while len(bars) < days:
        if not is_operating_day(day, holidays):
            day += timedelta(days=1)
            continue
        vol = p.omega + (p.alpha + (p.lean if prev_r < 0 else 0.0)) * prev_r * prev_r + p.beta * vol
        sd = math.sqrt(vol)
        gap = rng.gauss(0.0, sd * math.sqrt(overnight_share))
        open_ = close * math.exp(gap)
        steps = 26
        step_sd = sd * math.sqrt((1 - overnight_share) / steps)
        price, high, low = open_, open_, open_
        for _ in range(steps):
            price *= math.exp(rng.gauss(0.0, step_sd))
            high, low = max(high, price), min(low, price)
        prev_r = math.log(price / close)
        ahead = math.sqrt(max(p.long_trade + (p.persistence ** 15) * (vol - p.long_trade), 1e-12) * TRADING_DAYS_PER_YEAR)
        vix = 100.0 * ahead * iv_markup * (1.0 + rng.gauss(0.0, 0.03))
        bars.append({"day": day.isoformat(), "open": open_, "high": high, "low": low, "close": price, "vix_close": vix,
                     "true_vol": vol})
        close = price
        day += timedelta(days=1)
    return bars
