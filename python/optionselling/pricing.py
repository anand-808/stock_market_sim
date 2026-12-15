"""Step 2: pricing engine.

Fair value, implied volatility (IV) and Greeks for any option:

* Black-76 model on the futures, and the Black-Scholes model on the spot with carry.
* IV solver: Newton steps on vega with a bracketed (Brent) fallback.
* Greeks: delta, gamma, theta and vega, plus finite-difference checks.
* IV smile per expiry: a simple polynomial in moneyness, fitted on outer options.
* price_chain: IV, Greeks and the gap between market value and curve value for every strike.
* Holding-period tools: a scenario grid (a option's value after N days for spot moves and IV
  changes), the theta cost of a holding window, the implied move for a expiry or window
  (from the ATM straddle), and the IV percentile against its own history.

Conventions: tau is in years; theta is the value change per calendar day; vega
is the value change per one IV point (0.01).
"""
from __future__ import annotations

import math
from dataclasses import dataclass, field
from datetime import date, datetime
from statistics import median

import numpy as np

from .clock import localize, tau_years
from .config import DEFAULT, Settings
from .model import Kind, ChainFrame, ChainRow, finite

SQRT_2 = math.sqrt(2.0)
SQRT_2PI = math.sqrt(2.0 * math.pi)
IV_POINT = 0.01
MODELS = ("black-76", "black_scholes")


def norm_cdf(x: float) -> float:
    return 0.5 * math.erfc(-x / SQRT_2)


def norm_pdf(x: float) -> float:
    return math.exp(-0.5 * x * x) / SQRT_2PI


@dataclass(frozen=True)
class Greeks:
    delta: float = 0.0
    gamma: float = 0.0
    theta: float = 0.0
    vega: float = 0.0

    def scaled(self, factor: float) -> "Greeks":
        return Greeks(
            self.delta * factor,
            self.gamma * factor,
            self.theta * factor,
            self.vega * factor,
        )

    def __add__(self, other: "Greeks") -> "Greeks":
        return Greeks(
            self.delta + other.delta,
            self.gamma + other.gamma,
            self.theta + other.theta,
            self.vega + other.vega,
        )


def intrinsic(kind: Kind, underlying: float, strike: float) -> float:
    if kind is Kind.UPPER:
        return max(underlying - strike, 0.0)
    return max(strike - underlying, 0.0)


def _step_delta(kind: Kind, underlying: float, strike: float, scale: float) -> float:
    if kind is Kind.UPPER:
        return scale if underlying > strike else 0.0
    return -scale if underlying < strike else 0.0


def _d1_d2(fwd: float, strike: float, tau: float, iv: float) -> tuple[float, float]:
    root = iv * math.sqrt(tau)
    d1 = (math.log(fwd / strike) + 0.5 * root * root) / root
    return d1, d1 - root


# --------------------------------------------------------------------------------------------
# Black-76 model (on the futures)
# --------------------------------------------------------------------------------------------


def black_76_value(fwd: float, strike: float, tau: float, iv: float, rate: float, kind: Kind | str) -> float:
    kind = Kind.parse(kind)
    if tau <= 0.0 or iv <= 0.0:
        return math.exp(-rate * max(tau, 0.0)) * intrinsic(kind, fwd, strike)
    disc = math.exp(-rate * tau)
    d1, d2 = _d1_d2(fwd, strike, tau, iv)
    if kind is Kind.UPPER:
        return disc * (fwd * norm_cdf(d1) - strike * norm_cdf(d2))
    return disc * (strike * norm_cdf(-d2) - fwd * norm_cdf(-d1))


def _black_76_noise_raw(fwd: float, strike: float, tau: float, iv: float, rate: float) -> float:
    """d(value)/d(IV) per 1.00 of IV."""
    d1, _ = _d1_d2(fwd, strike, tau, iv)
    return math.exp(-rate * tau) * fwd * norm_pdf(d1) * math.sqrt(tau)


def black_76_greeks(fwd: float, strike: float, tau: float, iv: float, rate: float, kind: Kind | str,
                            year_days: float = 365.0) -> Greeks:
    """Greeks of the Black-76 value; delta and gamma are taken against the futures."""
    kind = Kind.parse(kind)
    if tau <= 0.0 or iv <= 0.0:
        return Greeks(_step_delta(kind, fwd, strike, math.exp(-rate * max(tau, 0.0))))
    disc = math.exp(-rate * tau)
    root_t = math.sqrt(tau)
    d1, _ = _d1_d2(fwd, strike, tau, iv)
    pdf = norm_pdf(d1)
    jac = disc * norm_cdf(d1) if kind is Kind.UPPER else -disc * norm_cdf(-d1)
    hess = disc * pdf / (fwd * iv * root_t)
    value = black_76_value(fwd, strike, tau, iv, rate, kind)
    dv_dtau = -rate * value + disc * fwd * pdf * iv / (2.0 * root_t)
    return Greeks(jac, hess, -dv_dtau / year_days, disc * fwd * pdf * root_t * IV_POINT)


# --------------------------------------------------------------------------------------------
# Black-Scholes model (on the spot with carry)
# --------------------------------------------------------------------------------------------


def black_scholes_value(spot: float, strike: float, tau: float, iv: float, rate: float, yld: float,
                      kind: Kind | str) -> float:
    kind = Kind.parse(kind)
    if tau <= 0.0 or iv <= 0.0:
        t0 = max(tau, 0.0)
        return math.exp(-rate * t0) * intrinsic(kind, spot * math.exp((rate - yld) * t0), strike)
    carry_disc = math.exp(-yld * tau)
    disc = math.exp(-rate * tau)
    root = iv * math.sqrt(tau)
    d1 = (math.log(spot / strike) + (rate - yld + 0.5 * iv * iv) * tau) / root
    d2 = d1 - root
    if kind is Kind.UPPER:
        return spot * carry_disc * norm_cdf(d1) - strike * disc * norm_cdf(d2)
    return strike * disc * norm_cdf(-d2) - spot * carry_disc * norm_cdf(-d1)


def black_scholes_greeks(spot: float, strike: float, tau: float, iv: float, rate: float, yld: float,
                              kind: Kind | str, year_days: float = 365.0) -> Greeks:
    """Greeks of the Black-Scholes value; delta and gamma are taken against the spot."""
    kind = Kind.parse(kind)
    if tau <= 0.0 or iv <= 0.0:
        t0 = max(tau, 0.0)
        return Greeks(
            _step_delta(kind, spot * math.exp((rate - yld) * t0), strike, math.exp(-yld * t0))
        )
    carry_disc = math.exp(-yld * tau)
    disc = math.exp(-rate * tau)
    root_t = math.sqrt(tau)
    root = iv * root_t
    d1 = (math.log(spot / strike) + (rate - yld + 0.5 * iv * iv) * tau) / root
    d2 = d1 - root
    pdf = norm_pdf(d1)
    common = -spot * carry_disc * pdf * iv / (2.0 * root_t)
    if kind is Kind.UPPER:
        jac = carry_disc * norm_cdf(d1)
        dv_dt = common - rate * strike * disc * norm_cdf(d2) + yld * spot * carry_disc * norm_cdf(d1)
    else:
        jac = -carry_disc * norm_cdf(-d1)
        dv_dt = common + rate * strike * disc * norm_cdf(-d2) - yld * spot * carry_disc * norm_cdf(-d1)
    hess = carry_disc * pdf / (spot * iv * root_t)
    noise = spot * carry_disc * pdf * root_t * IV_POINT
    return Greeks(jac, hess, dv_dt / year_days, noise)


# --------------------------------------------------------------------------------------------
# IV solver
# --------------------------------------------------------------------------------------------


def value_limits(kind: Kind, fwd: float, strike: float, tau: float, rate: float) -> tuple[float, float]:
    """No-arbitrage floor and ceiling of a option's value."""
    disc = math.exp(-rate * tau)
    if kind is Kind.UPPER:
        return disc * max(fwd - strike, 0.0), disc * fwd
    return disc * max(strike - fwd, 0.0), disc * strike


def _start_guess(price: float, floor: float, fwd: float, strike: float, tau: float, rate: float) -> float:
    disc = math.exp(-rate * tau)
    by_distance = math.sqrt(2.0 * abs(math.log(fwd / strike)) / tau)
    by_time_value = SQRT_2PI / math.sqrt(tau) * (price - floor) / (disc * fwd)
    return max(by_distance, by_time_value, 0.05)


def _bracketed_root(fn, a: float, b: float, xtol: float = 1e-12) -> float:
    try:
        from scipy.optimize import brentq
    except ImportError:  # plain bisection when the optional dependency is missing
        brentq = None
    if brentq is not None:
        return float(brentq(fn, a, b, xtol=xtol, maxiter=200))
    fa = fn(a)
    for _ in range(200):
        mid = 0.5 * (a + b)
        fm = fn(mid)
        if fa * fm <= 0.0:
            b = mid
        else:
            a, fa = mid, fm
        if b - a < xtol:
            break
    return 0.5 * (a + b)


def solve_iv(price: float, fwd: float, strike: float, tau: float, rate: float, kind: Kind | str, *,
             lo: float = 1e-4, hi: float = 5.0, tol: float = 1e-12, max_iter: int = 60) -> float:
    """IV that reproduces `price` under the Black-76 model, or NaN when none can.

    For the Black-Scholes model pass fwd = spot * exp((rate - yld) * tau); both models give the
    same value on that futures, so the solved IV is the same.
    """
    kind = Kind.parse(kind)
    if not (finite(price) and finite(fwd) and fwd > 0 and strike > 0 and tau > 0):
        return math.nan
    floor, ceiling = value_limits(kind, fwd, strike, tau, rate)
    if price <= floor + 1e-12 * max(1.0, fwd) or price >= ceiling:
        return math.nan

    def miss(iv: float) -> float:
        return black_76_value(fwd, strike, tau, iv, rate, kind) - price

    scale = tol * max(1.0, price)
    iv = min(max(_start_guess(price, floor, fwd, strike, tau, rate), 2.0 * lo), 0.5 * hi)
    for _ in range(max_iter):
        diff = miss(iv)
        if abs(diff) <= scale:
            return iv
        slope = _black_76_noise_raw(fwd, strike, tau, iv, rate)
        if slope <= 1e-14:
            break
        nxt = iv - diff / slope
        if not (lo < nxt < hi):
            break
        if abs(nxt - iv) < 1e-15:
            return nxt
        iv = nxt
    f_lo, f_hi = miss(lo), miss(hi)
    if f_lo * f_hi > 0.0:
        return math.nan
    return _bracketed_root(miss, lo, hi)


# --------------------------------------------------------------------------------------------
# Finite-difference checks
# --------------------------------------------------------------------------------------------


def finite_difference_greeks(value_fn, underlying: float, tau: float, iv: float,
                                    year_days: float = 365.0, rel_step: float = 1e-4) -> Greeks:
    """Central-difference Greeks of value_fn(underlying, tau, iv)."""
    h = underlying * rel_step
    up = value_fn(underlying + h, tau, iv)
    mid = value_fn(underlying, tau, iv)
    dn = value_fn(underlying - h, tau, iv)
    jac = (up - dn) / (2.0 * h)
    hess = (up - 2.0 * mid + dn) / (h * h)
    dt = min(1e-5, 0.25 * tau)
    dv_dtau = (value_fn(underlying, tau + dt, iv) - value_fn(underlying, tau - dt, iv)) / (2.0 * dt)
    dl = 1e-4
    noise = (value_fn(underlying, tau, iv + dl) - value_fn(underlying, tau, iv - dl)) / (2.0 * dl) * IV_POINT
    return Greeks(jac, hess, -dv_dtau / year_days, noise)


# --------------------------------------------------------------------------------------------
# Futures from parity, IV smile
# --------------------------------------------------------------------------------------------


def parity_futures(rows: list[ChainRow], spot: float, tau: float, rate: float, near: int = 3) -> float:
    """Futures implied by upper/lower parity at the strikes nearest the spot; NaN without pairs."""
    quotes: dict[float, dict[Kind, float]] = {}
    for r in rows:
        value = r.mid()
        if finite(value) and value > 0:
            quotes.setdefault(r.strike, {})[r.kind] = value
    pairs = [(strike, q[Kind.UPPER], q[Kind.LOWER]) for strike, q in quotes.items() if len(q) == 2]
    if not pairs or not finite(spot):
        return math.nan
    pairs.sort(key=lambda t: (abs(t[0] - spot), t[0]))
    growth = math.exp(rate * max(tau, 0.0))
    return float(median(strike + growth * (u - lw) for strike, u, lw in pairs[:near]))


@dataclass
class IVSmile:
    """IV as a polynomial in moneyness k = ln(strike / futures) for one expiry."""

    expiry: date
    futures: float
    tau: float
    coeffs: tuple[float, ...]  # highest degree first
    degree: int
    points: int
    rmse: float
    iv_floor: float = 1e-4
    iv_ceiling: float = 5.0

    @classmethod
    def fit(cls, expiry: date, strikes, ivs, futures: float, tau: float, degree: int = 2, weights=None,
            iv_floor: float = 1e-4, iv_ceiling: float = 5.0) -> "IVSmile":
        k = np.log(np.asarray(strikes, dtype=float) / futures)
        y = np.asarray(ivs, dtype=float)
        mask = np.isfinite(k) & np.isfinite(y)
        count = int(mask.sum())
        if count < 2:
            raise ValueError("need at least two finite points to fit a IV smile")
        deg = min(degree, count - 1)
        w = None if weights is None else np.asarray(weights, dtype=float)[mask]
        coeffs = np.polyfit(k[mask], y[mask], deg, w=w)
        fitted = np.polyval(coeffs, k[mask])
        rmse = float(np.sqrt(np.mean((fitted - y[mask]) ** 2)))
        return cls(expiry, futures, tau, tuple(float(c) for c in coeffs), deg, count, rmse, iv_floor, iv_ceiling)

    def iv_at(self, strike: float) -> float:
        k = math.log(strike / self.futures)
        value = float(np.polyval(self.coeffs, k))
        return min(max(value, self.iv_floor), self.iv_ceiling)

    def asymmetry_pct(self, pct: float) -> float:
        """IV at futures*(1-pct) minus IV at futures*(1+pct); positive when the lower side is richer."""
        return self.iv_at(self.futures * (1.0 - pct)) - self.iv_at(self.futures * (1.0 + pct))


# --------------------------------------------------------------------------------------------
# Pricing a full chain
# --------------------------------------------------------------------------------------------


@dataclass
class PricedRow:
    row: ChainRow
    futures: float
    tau: float
    market_value: float
    iv: float
    sens: Greeks | None
    moneyness: float
    curve_iv: float = math.nan
    model_value: float = math.nan
    gap: float = math.nan  # market value minus model value from the IV smile

    @property
    def strike(self) -> float:
        return self.row.strike

    @property
    def kind(self) -> Kind:
        return self.row.kind

    @property
    def expiry(self) -> date:
        return self.row.expiry


@dataclass
class PricedChain:
    frame: ChainFrame
    now: datetime
    rate: float
    model: str
    rows: dict[date, list[PricedRow]] = field(default_factory=dict)
    curves: dict[date, IVSmile] = field(default_factory=dict)
    futures: dict[date, float] = field(default_factory=dict)
    taus: dict[date, float] = field(default_factory=dict)

    def expiries(self) -> list[date]:
        return sorted(self.rows)

    def nearest_expiry(self) -> date | None:
        live = [h for h in self.expiries() if self.taus[h] > 0]
        return live[0] if live else None

    def rows_of(self, expiry: date, kind: Kind | str | None = None) -> list[PricedRow]:
        want = Kind.parse(kind) if kind is not None else None
        return [p for p in self.rows.get(expiry, []) if want is None or p.kind is want]

    def row(self, expiry: date, strike: float, kind: Kind | str) -> PricedRow | None:
        want = Kind.parse(kind)
        for p in self.rows.get(expiry, []):
            if p.strike == strike and p.kind is want:
                return p
        return None

    def nearest_delta(self, expiry: date, kind: Kind | str, desired: float) -> PricedRow | None:
        candidates = [p for p in self.rows_of(expiry, kind) if p.sens is not None]
        if not candidates:
            return None
        return min(candidates, key=lambda p: (abs(p.sens.delta - desired), p.strike))

    def central_strike(self, expiry: date) -> float:
        fwd = self.futures[expiry]
        return min({p.strike for p in self.rows_of(expiry)}, key=lambda n: (abs(n - fwd), n))

    def current_iv(self, expiry: date, strike: float, kind: Kind | str) -> float:
        p = self.row(expiry, strike, kind)
        if p is None:
            return math.nan
        return p.iv if finite(p.iv) else p.curve_iv


def _greeks(model: str, fwd: float, spot: float, strike: float, tau: float, iv: float, rate: float,
                   yld: float, kind: Kind, year_days: float) -> Greeks:
    if model == "black_scholes":
        return black_scholes_greeks(spot, strike, tau, iv, rate, yld, kind, year_days)
    return black_76_greeks(fwd, strike, tau, iv, rate, kind, year_days)


def _is_outer(p: PricedRow, fwd: float) -> bool:
    return (p.kind is Kind.LOWER and p.strike <= fwd) or (p.kind is Kind.UPPER and p.strike >= fwd)


def price_chain(frame: ChainFrame, cfg: Settings = DEFAULT, now: datetime | None = None,
                 model: str = "black-76") -> PricedChain:
    """IV, Greeks, IV smile and model-vs-market gap for every strike of every expiry.

    Black-76: futures from upper/lower parity near the spot (falls back to the carried spot).
    Black-Scholes: spot with cfg.carry_rate and cfg.carry_yield.
    """
    if model not in MODELS:
        raise ValueError(f"model must be one of {MODELS}")
    now = localize(now or frame.ts, cfg)
    rate, yld = cfg.carry_rate, cfg.carry_yield
    out = PricedChain(frame=frame, now=now, rate=rate, model=model)
    for expiry in frame.expiries():
        tau = tau_years(now, expiry, cfg)
        rows = frame.rows_for(expiry)
        carried = frame.spot * math.exp((rate - yld) * tau)
        fwd = carried
        if model == "black-76" and tau > 0:
            implied = parity_futures(rows, frame.spot, tau, rate)
            if finite(implied):
                fwd = implied
        priced: list[PricedRow] = []
        for r in rows:
            value = r.mid()
            iv = solve_iv(value, fwd, r.strike, tau, rate, r.kind, lo=cfg.iv_floor, hi=cfg.iv_ceiling) if tau > 0 else math.nan
            sens = (
                _greeks(model, fwd, frame.spot, r.strike, tau, iv, rate, yld, r.kind, cfg.year_days)
                if finite(iv) else None
            )
            priced.append(PricedRow(r, fwd, tau, value, iv, sens, math.log(r.strike / fwd)))
        out.rows[expiry] = priced
        out.futures[expiry] = fwd
        out.taus[expiry] = tau

        # Fit on outer options that carry real information: skip near-tick prices, weight by vega.
        outer = [
            p for p in priced
            if finite(p.iv) and p.sens is not None and _is_outer(p, fwd) and p.market_value >= cfg.curve_min_value
        ]
        if tau > 0 and len(outer) >= cfg.curve_min_points:
            curve = IVSmile.fit(
                expiry, [p.strike for p in outer], [p.iv for p in outer], fwd, tau,
                degree=cfg.curve_degree, weights=[p.sens.vega for p in outer],
                iv_floor=cfg.iv_floor, iv_ceiling=cfg.iv_ceiling,
            )
            out.curves[expiry] = curve
            for p in priced:
                p.curve_iv = curve.iv_at(p.strike)
                p.model_value = black_76_value(fwd, p.strike, tau, p.curve_iv, rate, p.kind)
                if finite(p.market_value):
                    p.gap = p.market_value - p.model_value
    return out


# --------------------------------------------------------------------------------------------
# Holding-period tools
# --------------------------------------------------------------------------------------------

DEFAULT_GRID_DAYS = (0, 1, 2, 3, 5)
DEFAULT_GRID_MOVES = (-3, -2, -1, 0, 1, 2, 3)
DEFAULT_GRID_IV_SHIFTS = (-0.02, 0.0, 0.02)


def scenario_grid(kind: Kind | str, strike: float, fwd: float, tau: float, iv: float, rate: float,
                  days=DEFAULT_GRID_DAYS, moves_pct=DEFAULT_GRID_MOVES, iv_shifts=DEFAULT_GRID_IV_SHIFTS,
                  year_days: float = 365.0, iv_floor: float = 1e-4) -> dict:
    """A option's value after N days for a set of spot moves (percent) and IV changes (absolute)."""
    kind = Kind.parse(kind)
    rows = []
    for d in days:
        left = max(tau - d / year_days, 0.0)
        for shift in iv_shifts:
            v = max(iv + shift, iv_floor)
            rows.append({
                "days": d,
                "iv_shift": shift,
                "values": [black_76_value(fwd * (1.0 + m / 100.0), strike, left, v, rate, kind) for m in moves_pct],
            })
    return {"moves_pct": list(moves_pct), "rows": rows}


def holding_decay_cost(kind: Kind | str, strike: float, fwd: float, tau: float, iv: float, rate: float,
                       window_days: float, year_days: float = 365.0) -> float:
    """Value lost to theta over a holding window with spot and IV unchanged (calendar days)."""
    later = max(tau - window_days / year_days, 0.0)
    return black_76_value(fwd, strike, tau, iv, rate, kind) - black_76_value(fwd, strike, later, iv, rate, kind)


def atm_iv(priced: PricedChain, expiry: date) -> float:
    strike = priced.central_strike(expiry)
    ivs = [priced.current_iv(expiry, strike, k) for k in (Kind.UPPER, Kind.LOWER)]
    ivs = [v for v in ivs if finite(v)]
    return sum(ivs) / len(ivs) if ivs else math.nan


def implied_move(priced: PricedChain, expiry: date, window_days: float | None = None) -> dict:
    """Implied move from the ATM straddle, in points and percent of the spot.

    Without a window it is the market price of the ATM straddle to the expiry. With a
    window it is that straddle priced for the window only, at the ATM IV.
    """
    strike = priced.central_strike(expiry)
    tau = priced.taus[expiry]
    fwd = priced.futures[expiry]
    iv = atm_iv(priced, expiry)
    if window_days is None:
        rows = [priced.row(expiry, strike, k) for k in (Kind.UPPER, Kind.LOWER)]
        points = sum(r.market_value for r in rows if r is not None and finite(r.market_value))
        tau_used = tau
    else:
        tau_used = min(max(window_days, 0.0) / 365.0, tau)
        points = (black_76_value(fwd, strike, tau_used, iv, priced.rate, Kind.UPPER)
                  + black_76_value(fwd, strike, tau_used, iv, priced.rate, Kind.LOWER)) if finite(iv) else math.nan
    spot = priced.frame.spot
    return {
        "strike": strike,
        "iv": iv,
        "points": points,
        "pct": points / spot * 100.0 if finite(points) and spot else math.nan,
        "window_days": window_days,
        "tau_days": tau_used * 365.0,
    }


def percentile_rank(value: float, history) -> float:
    """Percent of the history at or below `value` (ties count half); NaN without history."""
    values = [h for h in history if finite(h)]
    if not values or not finite(value):
        return math.nan
    below = sum(1 for h in values if h < value)
    equal = sum(1 for h in values if h == value)
    return (below + 0.5 * equal) / len(values) * 100.0


def _ndtr(x: np.ndarray) -> np.ndarray:
    try:
        from scipy.special import ndtr
    except ImportError:  # elementwise fallback when the optional dependency is missing
        return np.vectorize(norm_cdf)(x)
    return ndtr(x)


def black_76_value_array(fwd, strike: float, tau, iv, rate: float, kind: Kind | str) -> np.ndarray:
    """Vectorised Black-76 value over arrays of futures (and optionally tau / IV)."""
    kind = Kind.parse(kind)
    fwd = np.asarray(fwd, dtype=float)
    tau = np.broadcast_to(np.asarray(tau, dtype=float), fwd.shape)
    iv = np.broadcast_to(np.asarray(iv, dtype=float), fwd.shape)
    disc = np.exp(-rate * np.maximum(tau, 0.0))
    live = (tau > 0) & (iv > 0)
    root = np.where(live, iv * np.sqrt(np.maximum(tau, 1e-300)), 1.0)
    d1 = np.where(live, (np.log(fwd / strike) + 0.5 * root * root) / root, 0.0)
    d2 = d1 - root
    if kind is Kind.UPPER:
        value = disc * (fwd * _ndtr(d1) - strike * _ndtr(d2))
        dead = disc * np.maximum(fwd - strike, 0.0)
    else:
        value = disc * (strike * _ndtr(-d2) - fwd * _ndtr(-d1))
        dead = disc * np.maximum(strike - fwd, 0.0)
    return np.where(live, value, dead)
