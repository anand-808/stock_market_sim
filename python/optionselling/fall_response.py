"""Step 7: fall-response study.

How volatility and VIX behave after Nifty falls, learned from daily history (stored NSE bars or
our own closes):

* fall_events(): for every session, its close-to-close move in percent, the regime the market was in
  when the session started (the previous close, so nothing looks ahead), the next session's VIX change
  in points and the realized volatility of the next 1 to 5 sessions as a multiple of the level over
  the 20 sessions before the move.
* event_study(): count, mean and quantiles of each payoff by fall band (0.5 to 1, 1 to 2, 2 to 3 and
  3 percent or more) and by regime, next to the sessions that did not fall.
* Quantile regression (fit_location_scale): each payoff is a location plus a scale times a
  standard shape. Location and scale are both linear in the size of the fall and of the rise, fitted
  per regime; the shape is the empirical distribution of the standardized residuals, so quantiles for
  any fall size follow. Volatility multiples are fitted on the log scale.
* FallResponseTable.lookup(move_pct, regime): what the evaluator and the exit manager read. A band
  cell with enough falls comes first, then the regime's regression, then the pooled band and the
  pooled regression. Saved and loaded as JSON.
* stability_report(): the study on separate periods. "Done when" is that every period shows the fall
  effect with the same sign and a similar size, for the VIX change and for the volatility multiples.
"""
from __future__ import annotations

import json
import math
from dataclasses import asdict, dataclass, field
from datetime import date
from pathlib import Path

import numpy as np

from .volatility import daily_variances, rule_regime

REGIMES = ("calm", "trending", "stressed")
ALL = "all"
BANDS = ((0.5, 1.0), (1.0, 2.0), (2.0, 3.0), (3.0, math.inf))
NO_FALL = "no fall"
EXPIRIES = (1, 2, 3, 4, 5)
QUANTILES = (0.1, 0.25, 0.5, 0.75, 0.9)
PAYOFFS = ("vix_change",) + tuple(f"vol_multiple_{k}" for k in EXPIRIES)
LOG_PAYOFFS = frozenset(PAYOFFS[1:])      # multiples are fitted on the log scale


def band_label(lo: float, hi: float) -> str:
    return f"{lo:g}%+" if math.isinf(hi) else f"{lo:g}-{hi:g}%"


BAND_LABELS = tuple(band_label(lo, hi) for lo, hi in BANDS)


def band_of(move_pct: float) -> str | None:
    """Fall band of a signed move in percent; None when it is not a fall of at least the smallest band."""
    if move_pct is None or not math.isfinite(move_pct):
        return None
    drop = -move_pct
    for (lo, hi), label in zip(BANDS, BAND_LABELS):
        if lo <= drop < hi:
            return label
    return None


def _qkey(q: float) -> str:
    return f"q{int(round(q * 100))}"


def _regime_name(value) -> str | None:
    if value is None:
        return None
    name = getattr(value, "regime", value)
    return name if name in REGIMES else None


# --------------------------------------------------------------------------------------------
# Events
# --------------------------------------------------------------------------------------------


@dataclass
class FallEvents:
    days: list[str]
    move_pct: np.ndarray
    regime: list[str | None]
    payoffs: dict[str, np.ndarray]

    def __len__(self) -> int:
        return len(self.days)

    def subset(self, mask) -> "FallEvents":
        mask = np.asarray(mask, dtype=bool)
        return FallEvents([d for d, m in zip(self.days, mask) if m], self.move_pct[mask],
                          [s for s, m in zip(self.regime, mask) if m], {k: v[mask] for k, v in self.payoffs.items()})

    def regime_mask(self, regime: str) -> np.ndarray:
        if regime == ALL:
            return np.ones(len(self), dtype=bool)
        return np.array([s == regime for s in self.regime], dtype=bool)

    def falls(self) -> np.ndarray:
        return self.move_pct <= -BANDS[0][0]


def _has_parkinsons(bars) -> bool:
    try:
        return all(float(b["high"]) > 0 and float(b["low"]) > 0 and float(b["open"]) > 0 for b in bars)
    except (KeyError, TypeError, ValueError):
        return False


def fall_events(bars, regimes: dict | None = None, trailing: int = 20, estimator: str | None = None) -> FallEvents:
    """One record per session with a full trailing window and a next session.

    regimes: {day: regime name or RegimeCall}; the rule-based regimes when None. The regime of a record is
    the one at the previous close (the regime the session started in).
    estimator: daily variance estimator; "total" (gap plus intraday range) when the bars have open,
    high and low, else close-to-close."""
    n = len(bars)
    if n < trailing + 3:
        raise ValueError(f"need at least {trailing + 3} daily bars")
    estimator = estimator or ("total" if _has_parkinsons(bars) else "close")
    closes = np.array([float(b["close"]) for b in bars])
    vix = np.array([float(b["vix_close"]) if b.get("vix_close") not in (None, "") else math.nan for b in bars])
    vix = np.where(vix > 0, vix, math.nan)
    vol = daily_variances(bars, estimator)
    if regimes is None:
        regimes = rule_regime(bars)
    days, moves, regime_of = [], [], []
    out = {name: [] for name in PAYOFFS}
    for i in range(trailing + 1, n - 1):
        base = float(np.nanmean(vol[i - trailing:i]))
        if not (base > 0) or not (closes[i - 1] > 0):
            continue
        days.append(str(bars[i]["day"])[:10])
        moves.append((closes[i] / closes[i - 1] - 1.0) * 100.0)
        regime_of.append(_regime_name(regimes.get(str(bars[i - 1]["day"])[:10])))
        out["vix_change"].append(vix[i + 1] - vix[i])
        for k in EXPIRIES:
            if i + k < n:
                ahead = vol[i + 1:i + 1 + k]
                ahead = ahead[np.isfinite(ahead)]
                out[f"vol_multiple_{k}"].append(math.sqrt(float(ahead.mean()) / base) if len(ahead) else math.nan)
            else:
                out[f"vol_multiple_{k}"].append(math.nan)
    return FallEvents(days, np.asarray(moves, dtype=float), regime_of,
                      {k: np.asarray(v, dtype=float) for k, v in out.items()})


# --------------------------------------------------------------------------------------------
# Event study
# --------------------------------------------------------------------------------------------


def describe(values) -> dict:
    v = np.asarray(values, dtype=float)
    v = v[np.isfinite(v)]
    if not len(v):
        return {"count": 0}
    out = {"count": int(len(v)), "mean": float(v.mean())}
    out.update({_qkey(q): float(np.quantile(v, q)) for q in QUANTILES})
    return out


def _band_mask(ev: FallEvents, label: str) -> np.ndarray:
    if label == NO_FALL:
        return ev.move_pct > -BANDS[0][0]
    lo, hi = BANDS[BAND_LABELS.index(label)]
    drop = -ev.move_pct
    return (drop >= lo) & (drop < hi)


def event_study(ev: FallEvents) -> dict:
    """{regime or "all": {band label or "no fall": {payoff: describe(...)}}}."""
    out: dict = {}
    for regime in (ALL,) + REGIMES:
        smask = ev.regime_mask(regime)
        out[regime] = {}
        for label in BAND_LABELS + (NO_FALL,):
            mask = smask & _band_mask(ev, label)
            out[regime][label] = {name: describe(ev.payoffs[name][mask]) for name in PAYOFFS}
    return out


# --------------------------------------------------------------------------------------------
# Quantile regression
# --------------------------------------------------------------------------------------------


@dataclass
class LocationScale:
    """payoff = location(move) + scale(move) * z, with location and scale linear in the fall size
    and the rise size (percent) and z drawn from the standardized residuals."""

    loc: tuple[float, float, float]      # intercept, per percent of fall, per percent of rise
    scale: tuple[float, float, float]
    z: tuple[float, ...]                 # standardized residual quantiles at QUANTILES
    n: int
    falls: int
    se_fall: float                       # robust standard error of the per-percent-of-fall location term
    log: bool = False
    scale_floor: float = 1e-6

    @staticmethod
    def _x(move_pct: float) -> np.ndarray:
        return np.array([1.0, max(-move_pct, 0.0), max(move_pct, 0.0)])

    @property
    def fall_slope(self) -> float:
        return self.loc[1]

    def quantiles(self, move_pct: float) -> dict:
        x = self._x(move_pct)
        loc = float(np.dot(self.loc, x))
        sc = max(float(np.dot(self.scale, x)), self.scale_floor)
        out = {}
        for q, z in zip(QUANTILES, self.z):
            value = loc + sc * z
            out[_qkey(q)] = math.exp(value) if self.log else value
        return out

    def to_dict(self) -> dict:
        return asdict(self)

    @classmethod
    def from_dict(cls, raw: dict) -> "LocationScale":
        return cls(tuple(raw["loc"]), tuple(raw["scale"]), tuple(raw["z"]), int(raw["n"]), int(raw["falls"]),
                   float(raw["se_fall"]), bool(raw.get("log", False)), float(raw.get("scale_floor", 1e-6)))


def fit_location_scale(move_pct, values, log: bool = False, min_points: int = 40, min_falls: int = 8) -> LocationScale | None:
    x = np.asarray(move_pct, dtype=float)
    y = np.asarray(values, dtype=float)
    if log:
        y = np.where(y > 0, np.log(np.where(y > 0, y, 1.0)), np.nan)
    m = np.isfinite(x) & np.isfinite(y)
    falls = int(np.sum(m & (x <= -BANDS[0][0])))
    if m.sum() < min_points or falls < min_falls:
        return None
    x, y = x[m], y[m]
    X = np.column_stack([np.ones(len(x)), np.maximum(-x, 0.0), np.maximum(x, 0.0)])
    beta, *_ = np.linalg.lstsq(X, y, rcond=None)
    resid = y - X @ beta
    width, *_ = np.linalg.lstsq(X, np.abs(resid), rcond=None)
    floor = max(0.1 * float(np.mean(np.abs(resid))), 1e-9)
    s = np.maximum(X @ width, floor)
    z = resid / s
    zq = tuple(float(np.quantile(z, q)) for q in QUANTILES)
    # Heteroscedasticity-robust (HC1) standard error of the fall term.
    n, k = X.shape
    xtx_inv = np.linalg.pinv(X.T @ X)
    meat = (X * (resid ** 2)[:, None]).T @ X
    cov = xtx_inv @ meat @ xtx_inv * n / max(n - k, 1)
    se = float(math.sqrt(max(cov[1, 1], 0.0)))
    return LocationScale(tuple(float(b) for b in beta), tuple(float(w) for w in width), zq, int(n), falls, se, log,
                         floor)


def fit_regressions(ev: FallEvents, min_points: int = 40) -> dict:
    """{regime or "all": {payoff: LocationScale}} for the cells with enough data."""
    out: dict = {}
    for regime in (ALL,) + REGIMES:
        mask = ev.regime_mask(regime)
        fits = {}
        for name in PAYOFFS:
            fit = fit_location_scale(ev.move_pct[mask], ev.payoffs[name][mask], name in LOG_PAYOFFS, min_points)
            if fit is not None:
                fits[name] = fit
        out[regime] = fits
    return out


# --------------------------------------------------------------------------------------------
# Lookup table
# --------------------------------------------------------------------------------------------


@dataclass(frozen=True)
class FallRules:
    """How the evaluator and the exit manager read the table."""

    vix_warn_points: float = 1.0       # median next-session VIX rise worth a warning (or a tighter SL)
    warn_multiple: float = 1.25       # volatility over the window this many times the level before the fall
    fail_multiple: float = 1.6        # open-risk selling fails at or above this
    scale_paths: bool = True          # widen the evaluator's bootstrapped moves by the median multiple
    tighten_multiple: float = 1.25    # exit manager: tighten the SL at or above this (next session)
    exit_multiple: float = 1.8     # exit manager: exit at or above this (next session)
    keep: float = 0.5                 # share of the SL distance kept when tightening


@dataclass
class FallResponse:
    move_pct: float
    band: str | None
    regime: str
    source: str            # "band", "regression" or "none" (not a fall)
    count: int             # falls behind the numbers (band cell or regression)
    vix_change: dict = field(default_factory=dict)
    vol_multiple: dict = field(default_factory=dict)     # {sessions: {q10..q90}}
    no_fall: dict = field(default_factory=dict)          # medians for sessions that did not fall

    @property
    def is_fall(self) -> bool:
        return self.band is not None

    def vix_median(self) -> float:
        return float(self.vix_change.get("q50", math.nan))

    def vol_median(self, sessions: int = 1) -> float:
        k = min(max(int(sessions), EXPIRIES[0]), EXPIRIES[-1])
        return float(self.vol_multiple.get(k, {}).get("q50", math.nan))

    def summary(self) -> dict:
        return {"move_pct": self.move_pct, "band": self.band, "regime": self.regime, "source": self.source,
                "count": self.count, "vix_change": self.vix_change,
                "vol_multiple": {str(k): v for k, v in self.vol_multiple.items()}, "no_fall": self.no_fall}

    def text(self, sessions: int = 1) -> str:
        if not self.is_fall:
            return f"move {self.move_pct:+.2f}% is not a fall"
        k = min(max(int(sessions), 1), EXPIRIES[-1])
        return (f"after a fall of {-self.move_pct:.1f}% ({self.band}, {self.regime}, {self.source}, {self.count} falls): "
                f"volatility over the next {k} session{'s' if k > 1 else ''} x{self.vol_median(k):.2f} the level "
                f"before it, VIX {self.vix_median():+.1f} next session")


class FallResponseTable:
    """Event-study cells and regressions, read with lookup(move_pct, regime)."""

    def __init__(self, study: dict, regressions: dict, meta: dict | None = None, min_count: int = 15):
        self.study = study
        self.regressions = regressions
        self.meta = meta or {}
        self.min_count = min_count

    @classmethod
    def from_events(cls, ev: FallEvents, min_count: int = 15, meta: dict | None = None) -> "FallResponseTable":
        info = {"sessions": len(ev), "falls": int(ev.falls().sum()),
                "first": ev.days[0] if ev.days else None, "last": ev.days[-1] if ev.days else None}
        info.update(meta or {})
        return cls(event_study(ev), fit_regressions(ev), info, min_count)

    @classmethod
    def from_bars(cls, bars, regimes: dict | None = None, min_count: int = 15, trailing: int = 20) -> "FallResponseTable":
        return cls.from_events(fall_events(bars, regimes, trailing), min_count,
                               {"regimes": "given" if regimes is not None else "rules"})

    # ---- reading -----------------------------------------------------------------------------

    def _no_fall(self, regime: str) -> dict:
        cell = self.study.get(regime, {}).get(NO_FALL, {})
        return {"vix_change": cell.get("vix_change", {}).get("q50", math.nan),
                "vol_multiple": {k: cell.get(f"vol_multiple_{k}", {}).get("q50", math.nan) for k in EXPIRIES},
                "count": cell.get("vix_change", {}).get("count", 0)}

    def _from_band(self, regime: str, band: str):
        cell = self.study.get(regime, {}).get(band)
        if not cell or cell["vix_change"].get("count", 0) < self.min_count:
            return None
        pick = lambda d: {_qkey(q): d[_qkey(q)] for q in QUANTILES if _qkey(q) in d}  # noqa: E731
        return (cell["vix_change"]["count"], pick(cell["vix_change"]),
                {k: pick(cell[f"vol_multiple_{k}"]) for k in EXPIRIES})

    def _from_regression(self, regime: str, move_pct: float):
        fits = self.regressions.get(regime, {})
        if any(name not in fits for name in PAYOFFS):
            return None
        return (fits["vix_change"].falls, fits["vix_change"].quantiles(move_pct),
                {k: fits[f"vol_multiple_{k}"].quantiles(move_pct) for k in EXPIRIES})

    def lookup(self, move_pct: float, regime: str | None = None) -> FallResponse:
        band = band_of(move_pct)
        regime = _regime_name(regime)
        tried = [regime] if regime else []
        tried.append(ALL)
        if band is None:
            return FallResponse(move_pct, None, regime or ALL, "none", 0, no_fall=self._no_fall(regime or ALL))
        for sc in tried:
            for source, hit in (("band", self._from_band(sc, band)), ("regression", self._from_regression(sc, move_pct))):
                if hit is not None:
                    count, vix_q, vol_q = hit
                    return FallResponse(move_pct, band, sc, source, int(count), vix_q, vol_q, self._no_fall(sc))
        return FallResponse(move_pct, band, ALL, "none", 0, no_fall=self._no_fall(ALL))

    def slopes(self) -> dict:
        """Per regime and payoff: the location change per percent of fall (log scale for multiples)."""
        return {sc: {name: {"per_pct_fall": f.fall_slope, "se": f.se_fall, "falls": f.falls}
                     for name, f in fits.items()} for sc, fits in self.regressions.items()}

    # ---- storage -----------------------------------------------------------------------------

    def to_dict(self) -> dict:
        return {"kind": "fall_response", "version": 1, "min_count": self.min_count, "meta": self.meta,
                "study": self.study,
                "regressions": {sc: {name: f.to_dict() for name, f in fits.items()} for sc, fits in self.regressions.items()}}

    @classmethod
    def from_dict(cls, raw: dict) -> "FallResponseTable":
        if raw.get("kind") != "fall_response":
            raise ValueError("not a fall-response table")
        regs = {sc: {name: LocationScale.from_dict(f) for name, f in fits.items()}
                for sc, fits in raw.get("regressions", {}).items()}
        return cls(raw["study"], regs, raw.get("meta"), int(raw.get("min_count", 15)))

    def save(self, path) -> None:
        Path(path).write_text(json.dumps(self.to_dict(), indent=1, default=_json_default))

    @classmethod
    def load(cls, path) -> "FallResponseTable":
        return cls.from_dict(json.loads(Path(path).read_text()))


def _json_default(value):
    if isinstance(value, float) and not math.isfinite(value):
        return None
    if isinstance(value, (np.floating, np.integer)):
        return value.item()
    raise TypeError(f"cannot store {type(value).__name__}")


_CACHE: dict = {}
_TRAINED: dict = {}


def trained_fall_table(bars) -> FallResponseTable | None:
    """The table trained on the real Nifty history (optionselling/trained/fall.json), for real stored bars only."""
    from .volatility import is_real_history

    if not is_real_history(bars):
        return None
    if "table" not in _TRAINED:
        from .trained import load_model_json

        raw = load_model_json("fall")
        _TRAINED["table"] = FallResponseTable.from_dict(raw["table"]) if raw else None
    return _TRAINED["table"]


def fall_table_cached(bars, min_bars: int = 250) -> FallResponseTable | None:
    """A table from the rule-based regimes of these bars, cached on their length and last day (desk use)."""
    if not bars or len(bars) < min_bars:
        return None
    key = (len(bars), str(bars[0]["day"]), str(bars[-1]["day"]), round(float(bars[-1]["close"]), 4))
    hit = _CACHE.get(key)
    if hit is None:
        trained = trained_fall_table(bars)
        if trained is not None:
            _CACHE[key] = trained
            return trained
        try:
            hit = FallResponseTable.from_bars(bars)
        except ValueError:
            return None
        if len(_CACHE) > 8:
            _CACHE.clear()
        _CACHE[key] = hit
    return hit


def session_move_pct(bars, spot: float, today: date | str) -> float:
    """Percent move of `spot` from the last close before `today`."""
    day = today.isoformat() if isinstance(today, date) else str(today)[:10]
    prev = [b for b in bars or () if str(b["day"])[:10] < day]
    if not prev or not spot or not math.isfinite(spot):
        return math.nan
    close = float(prev[-1]["close"])
    return (spot / close - 1.0) * 100.0 if close > 0 else math.nan


# --------------------------------------------------------------------------------------------
# Stability across periods ("done when")
# --------------------------------------------------------------------------------------------

KEY_PAYOFFS = ("vix_change", "vol_multiple_1", "vol_multiple_5")


def stability_report(bars, periods: int = 3, regimes: dict | None = None, payoffs=KEY_PAYOFFS,
                     rel_tol: float = 0.5, se_mult: float = 2.0, min_falls: int = 20, trailing: int = 20) -> dict:
    """The study on `periods` consecutive stretches of the history.

    For each payoff the fall effect is the regression's location change per percent of fall. It is
    stable when the pooled effect is clear (more than two standard errors from zero) and every
    period's effect has the same sign and lies within `rel_tol` of the pooled one (or within
    `se_mult` of its own standard errors). Every period needs `min_falls` falls."""
    ev = fall_events(bars, regimes, trailing)
    pooled = fit_regressions(ev)[ALL]
    idx = np.array_split(np.arange(len(ev)), periods)
    parts = []
    for p, ix in enumerate(idx):
        mask = np.zeros(len(ev), dtype=bool)
        mask[ix] = True
        sub = ev.subset(mask)
        fits = fit_regressions(sub)
        study = event_study(sub)
        parts.append({
            "period": p + 1, "first": sub.days[0] if sub.days else None, "last": sub.days[-1] if sub.days else None,
            "sessions": len(sub), "falls": int(sub.falls().sum()),
            "effects": {name: ({"per_pct_fall": fits[ALL][name].fall_slope, "se": fits[ALL][name].se_fall}
                               if name in fits[ALL] else None) for name in payoffs},
            "band_1_2": {name: study[ALL][BAND_LABELS[1]][name].get("q50") for name in payoffs},
            "no_fall": {name: study[ALL][NO_FALL][name].get("q50") for name in payoffs},
            "by_regime": {sc: {name: (fits[sc][name].fall_slope if name in fits.get(sc, {}) else None) for name in payoffs}
                         for sc in REGIMES},
        })
    reasons, checks = [], {}
    for p in parts:
        if p["falls"] < min_falls:
            reasons.append(f"period {p['period']} has only {p['falls']} falls (need {min_falls})")
    for name in payoffs:
        fit = pooled.get(name)
        if fit is None:
            reasons.append(f"{name}: too few falls for a pooled fit")
            checks[name] = {"stable": False}
            continue
        b, se = fit.fall_slope, fit.se_fall
        clear = abs(b) > 2.0 * se
        per = [p["effects"][name] for p in parts]
        same_sign = all(e is not None and math.copysign(1.0, e["per_pct_fall"]) == math.copysign(1.0, b) for e in per)
        close = all(e is not None and abs(e["per_pct_fall"] - b) <= max(rel_tol * abs(b), se_mult * e["se"]) for e in per)
        ok = clear and same_sign and close
        checks[name] = {"pooled": b, "pooled_se": se, "clear": clear, "same_sign": same_sign, "close": close,
                        "periods": [e["per_pct_fall"] if e else None for e in per], "stable": ok}
        if not clear:
            reasons.append(f"{name}: no clear fall effect ({b:+.3f} per % of fall, se {se:.3f})")
        elif not same_sign:
            reasons.append(f"{name}: the fall effect changes sign between periods")
        elif not close:
            reasons.append(f"{name}: the fall effect differs by more than {rel_tol:.0%} between periods")
    regime_agree = {}
    for sc in REGIMES:
        signs = []
        for name in payoffs:
            b = pooled.get(name).fall_slope if pooled.get(name) else None
            vals = [p["by_regime"][sc][name] for p in parts]
            if b is None or any(v is None for v in vals):
                continue
            signs.append(all(math.copysign(1.0, v) == math.copysign(1.0, b) for v in vals))
        regime_agree[sc] = {"payoffs_checked": len(signs), "same_sign": int(sum(signs))}
    return {"sessions": len(ev), "falls": int(ev.falls().sum()), "periods": parts, "payoffs": checks,
            "by_regime": regime_agree, "stable": not reasons, "reasons": reasons}


def concatenate_bars(first: list[dict], second: list[dict]) -> list[dict]:
    """Join two daily histories: the second is rescaled to start at the first's last close and placed on
    the trading days that follow (for building histories whose behaviour changes part way)."""
    if not first:
        return list(second)
    from datetime import timedelta

    from .clock import is_operating_day

    scale = float(first[-1]["close"]) / float(second[0]["open"])
    day = date.fromisoformat(str(first[-1]["day"])[:10])
    out = list(first)
    for b in second:
        day += timedelta(days=1)
        while not is_operating_day(day):
            day += timedelta(days=1)
        nb = dict(b, day=day.isoformat())
        for key in ("open", "high", "low", "close"):
            nb[key] = float(b[key]) * scale
        out.append(nb)
    return out
