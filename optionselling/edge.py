"""Step 22: buyer edge check.

A correct direction call still loses when the premium paid already priced the move in. For a
candidate option (strike, kind, expiry) and a holding window this compares:

* the implied move: the price of the ATM straddle for the holding window (step 2),
* the forecast move: expected absolute move from the step 6 volatility forecast,
* the move model from step 21 when one is supplied (otherwise the forecast stands alone),

and works out the breakeven move needed (premium paid plus costs, valued at the end of the
window), the probability of exceeding it, the expected value after theta and costs, the IV
percentile and the IV vs forecast gap. Scheduled events inside the window are flagged because IV
usually falls after them (IV crush). The verdict is cheap, fair or rich; a rich premium comes with a
suggestion to switch from a plain buy to an debit spread.
"""
from __future__ import annotations

import math
from dataclasses import dataclass, field
from datetime import date, datetime, timedelta

import numpy as np

from .clock import market_zone
from .config import DEFAULT, Settings
from .costs import CostModel
from .model import Kind, finite
from .pricing import PricedChain, atm_iv, implied_move, norm_cdf, percentile_rank, black_76_value
from .strategies import STRIKE_STYLES

SQRT_2_OVER_PI = math.sqrt(2.0 / math.pi)
VERDICTS = ("cheap", "fair", "rich")


def forecast_move_points(spot: float, sigma: float, window_days: float) -> float:
    """Expected absolute spot move over the window from an annual volatility forecast.

    IV and the forecast are both annual figures. A window of w calendar days holds about
    w * 252 / 365 trading days, so the window variance is sigma^2 * w / 365 on either basis.
    """
    t = max(window_days, 0.0) / 365.0
    return spot * sigma * math.sqrt(t) * SQRT_2_OVER_PI


@dataclass
class EdgeVerdict:
    expiry: date
    kind: str
    strike: float
    style: str | None
    window_days: float
    premium: float                 # per option, at the touch
    cost_points: float            # round-trip costs per option, in price points
    implied_move: float
    forecast_move: float
    model_move: float | None
    balance_move: float           # spot move needed by the end of the window (signed)
    prob_exceed: float
    ev_per_option: float             # expected value per option after theta and costs, in price points
    ev: float                     # in currency for the units asked
    iv: float
    iv_percentile: float
    iv_gap: float                 # IV minus the forecast
    iv_crush_event: str | None
    verdict: str
    suggestion: str | None
    reasons: list[str] = field(default_factory=list)


def _value_after(kind: Kind, strike: float, spot_then: float, ratio: float, tau_left: float, iv: float, rate: float) -> float:
    return black_76_value(spot_then * ratio, strike, tau_left, iv, rate, kind)


def _balance_level(kind: Kind, strike: float, ratio: float, tau_left: float, iv: float, rate: float, need: float,
                   spot: float) -> float:
    """Spot level at the end of the window where the option is worth `need` (bisection)."""
    rising = kind is Kind.UPPER
    lo, hi = spot * 0.5, spot * 1.5

    def f(x):
        return _value_after(kind, strike, x, ratio, tau_left, iv, rate) - need

    if rising and f(hi) < 0 or not rising and f(lo) < 0:
        return math.nan
    for _ in range(80):
        mid = 0.5 * (lo + hi)
        above = f(mid) >= 0
        if rising:
            hi, lo = (mid, lo) if above else (hi, mid)
        else:
            lo, hi = (mid, hi) if above else (lo, mid)
    return 0.5 * (lo + hi)


def _events_in_window(events, start: datetime, window_days: float, min_importance: int, cfg: Settings):
    zone = market_zone(cfg)
    end = start + timedelta(days=window_days)
    for ev in events or ():
        at = datetime.combine(ev.day, ev.at or cfg.market_open, zone)
        if ev.importance >= min_importance and start < at <= end:
            return ev
    return None


def edge_check(priced: PricedChain, kind: Kind | str, strike: float, expiry: date, window_days: float,
               sigma_forecast: float, cfg: Settings = DEFAULT, costs: CostModel | None = None, units: int = 1,
               iv_history=None, events=(), move_model=None, band: float = 0.1, crush_pct: float = 0.15,
               min_event_importance: int = 3, style: str | None = None) -> EdgeVerdict:
    """Cheap, fair or rich verdict for buying one option over a holding window."""
    kind = Kind.parse(kind)
    costs = costs or CostModel.from_settings(cfg)
    spot = priced.frame.spot
    tau = priced.taus[expiry]
    window_days = min(window_days, tau * 365.0)
    tau_left = max(tau - window_days / 365.0, 0.0)
    ratio = priced.futures[expiry] / spot
    row = priced.row(expiry, strike, kind)
    if row is None:
        raise ValueError(f"strike {strike:g} is not quoted on {expiry}")
    iv = row.iv if finite(row.iv) else row.curve_iv
    premium = row.row.ask if finite(row.row.ask) and row.row.ask > 0 else row.market_value
    mult = cfg.unit_multiple
    cost_points = (2 * costs.order_cost(premium, mult)) / mult + 2 * costs.slippage_points
    need = premium + cost_points
    reasons: list[str] = []

    crush = _events_in_window(events, priced.now, window_days, min_event_importance, cfg)
    iv_after = iv * (1 - crush_pct) if crush is not None else iv
    if crush is not None:
        reasons.append(f"IV crush risk: {crush.title} on {crush.day} falls inside the window")

    latent = implied_move(priced, expiry, window_days)["points"]
    forecast = forecast_move_points(spot, sigma_forecast, window_days)
    model = None
    if move_model is not None:
        model = float(move_model(priced, window_days))
        baseline = 0.5 * (forecast + model)
    else:
        baseline = forecast

    level = _balance_level(kind, strike, ratio, tau_left, iv_after, priced.rate, need, spot)
    balance = level - spot if finite(level) else math.nan
    sig = sigma_forecast * math.sqrt(max(window_days, 1e-6) / 365.0)
    if finite(level):
        z = math.log(level / spot) / sig + 0.5 * sig
        prob = 1.0 - norm_cdf(z) if kind is Kind.UPPER else norm_cdf(z)
    else:
        prob = 0.0

    strikes_z, weights = np.polynomial.hermite_e.hermegauss(40)
    weights = weights / weights.sum()
    ends = spot * np.exp(-0.5 * sig * sig + sig * strikes_z)
    values = np.array([_value_after(kind, strike, x, ratio, tau_left, iv_after, priced.rate) for x in ends])
    ev_per_option = float(values @ weights) - need

    hist = [h for h in (iv_history or []) if finite(h)]
    pct = percentile_rank(atm_iv(priced, expiry), hist) if hist else math.nan
    iv_gap = iv - sigma_forecast

    move_ratio = latent / baseline if baseline > 0 else math.inf
    if move_ratio > 1 + band:
        verdict = "rich"
        reasons.append(f"implied move {latent:,.1f} is {move_ratio:.2f}x the expected move {baseline:,.1f}")
    elif move_ratio < 1 - band:
        verdict = "cheap"
        reasons.append(f"implied move {latent:,.1f} is only {move_ratio:.2f}x the expected move {baseline:,.1f}")
    else:
        verdict = "fair"
        reasons.append(f"implied move {latent:,.1f} is close to the expected move {baseline:,.1f}")
    if crush is not None and verdict == "cheap":
        verdict = "fair"
    if ev_per_option < 0:
        reasons.append(f"expected value after theta and costs is {ev_per_option:,.1f} points per option")
    suggestion = None
    if verdict == "rich" or crush is not None:
        suggestion = "Premium is rich: switch to an debit spread (buy this strike, sell a further one) or skip"
    return EdgeVerdict(
        expiry=expiry, kind=kind.value, strike=strike, style=style, window_days=window_days, premium=premium,
        cost_points=cost_points, implied_move=latent, forecast_move=forecast, model_move=model, balance_move=balance,
        prob_exceed=prob, ev_per_option=ev_per_option, ev=ev_per_option * mult * units, iv=iv, iv_percentile=pct,
        iv_gap=iv_gap, iv_crush_event=crush.title if crush is not None else None, verdict=verdict,
        suggestion=suggestion, reasons=reasons,
    )


def scan_edges(priced: PricedChain, window_days: float, sigma_forecast: float, cfg: Settings = DEFAULT,
               costs: CostModel | None = None, styles=("atm", "itm", "otm"), kinds=(Kind.UPPER, Kind.LOWER),
               expiries=None, **kwargs) -> list[EdgeVerdict]:
    """Edge verdicts for the candidate strikes of each strike style, kind and live expiry."""
    out = []
    live = expiries or [h for h in priced.expiries() if priced.taus[h] > 0]
    for expiry in live:
        for kind in kinds:
            sign = 1.0 if kind is Kind.UPPER else -1.0
            for style in styles:
                row = priced.nearest_delta(expiry, kind, sign * STRIKE_STYLES[style])
                if row is None:
                    continue
                try:
                    out.append(edge_check(priced, kind, row.strike, expiry, window_days, sigma_forecast, cfg, costs,
                                          style=style, **kwargs))
                except ValueError:
                    continue
    return out
