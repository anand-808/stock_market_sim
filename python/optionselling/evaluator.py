"""Step 11: entry evaluator: "should I take this order?"

For a proposed order (a built strategy, selling or buying) a Monte Carlo move simulator
draws spot paths over the holding period, from bootstrapped daily returns or from the
GARCH recursion fitted in step 6 (falls raise volatility more than rises). Each
path is revalued step by step, exited at the SL or the target when touched, and gives:

* probability of profit, of hitting the SL and of reaching the target, expected value after costs,
  worst case and tail loss (Cvar: the mean of the worst 5 percent), margin used and
  risk-reward (planned target over SL, and the ratio of the average simulated win to loss).
* Buy mode adds the probability of moving past the breakeven within the holding window,
  the premium at risk, the best and worst cases from the scenario grid, and the premium paid against
  the implied move and the forecast move.

Checks: IV versus the forecast, regime fit (step 8), distance from chain walls (step 4), the event
calendar and time to expiry. With a step 7 fall-response table, a session that is falling adds a
Fall response check (what volatility and VIX usually do next) and widens the bootstrapped moves by
the usual volatility multiple. With a step 9 premium model, the predicted IV change adds a Premium
model check (a premium that is expected to fall is a reason not to buy). Hard rules are always applied and never overridden by a model:
maximum loss per trade, maximum loss per day, maximum margin use, and no new trades before
configured major events. The verdict is take or skip, with the numbers and the reasons.
"""
from __future__ import annotations

import math
from dataclasses import asdict, dataclass, field
from datetime import date, datetime, timedelta

import numpy as np

from .analyzer import density_levels
from .clock import market_zone, localize, trading_days, session_bounds
from .config import DEFAULT, Settings
from .costs import CostModel
from .edge import forecast_move_points
from .fall_response import FallRules, band_of, session_move_pct
from .model import Kind, finite
from .pricing import IV_POINT, PricedChain, atm_iv, implied_move, black_76_value_array
from .strategies import (
    DIRECT,
    INVERSE,
    Leg,
    ExitRules,
    StrategyBuild,
    extremes,
    margin_estimate,
    payoff_today,
    exit_levels,
    side_of,
)
from .volatility import TRADING_DAYS_PER_YEAR, fit_cached, log_returns

SESSION_HOURS = 6.25
CARRY = ("btst", "swing")


@dataclass(frozen=True)
class HardRules:
    capital: float = 1_000_000.0
    max_loss_per_trade: float = 20_000.0
    max_loss_per_day: float = 30_000.0
    max_margin_use: float = 0.5           # share of capital tied up as margin, open trades plus this one
    event_blackout_hours: float = 24.0      # no new trades this long before a configured major event
    min_event_importance: int = 3


@dataclass(frozen=True)
class EvaluatorSettings:
    paths: int = 2000
    steps_per_session: int = 4
    method: str = "bootstrap"               # or "garch"
    return_window: int = 60                 # days of returns to bootstrap from
    max_prob_sl: float = 0.4             # selling only
    min_ev: float = 0.0
    tail: float = 0.95
    premium_sl_pct: float = 0.35
    target_r: float = 1.0
    require_profit_ge_loss: bool = True
    seed: int = 11


@dataclass
class Check:
    name: str
    status: str      # pass | warn | fail
    detail: str


@dataclass
class EntryVerdict:
    take: bool
    side: str
    holding: str
    numbers: dict
    checks: list = field(default_factory=list)
    breaches: list = field(default_factory=list)
    reasons: list = field(default_factory=list)

    def summary(self) -> dict:
        return {"take": self.take, "side": self.side, "holding": self.holding, "numbers": self.numbers,
                "checks": [asdict(c) for c in self.checks], "breaches": list(self.breaches),
                "reasons": list(self.reasons)}


# --------------------------------------------------------------------------------------------
# Monte Carlo move simulator
# --------------------------------------------------------------------------------------------


def holding_sessions(b: StrategyBuild, now: datetime, holding: str, cfg: Settings = DEFAULT) -> float:
    """Sessions to simulate: selling trades to expiry; buying intraday to today's close;
    BTST to the next morning; swing for three more sessions."""
    open_dt, close_dt = session_bounds(now.date(), cfg)
    rest = min(max((close_dt - now).total_seconds() / 3600.0 / SESSION_HOURS, 0.0), 1.0)
    if side_of(b) == "buying":
        if holding == "btst":
            return rest + 0.25
        if holding == "swing":
            return rest + 3.0
        return max(rest, 0.05)
    later = trading_days(now.date() + timedelta(days=1), b.expiry) if b.expiry > now.date() else []
    return rest + len(later)


def _returns_pool(bars, window: int) -> np.ndarray:
    r = log_returns(bars[-(window + 1):]) if len(bars) > 2 else np.array([])
    return r - r.mean() if len(r) else r


def simulate_spot(spot: float, sessions: float, bars, settings: EvaluatorSettings, rng,
                    scale: float = 1.0) -> tuple[np.ndarray, np.ndarray]:
    """(levels, step_years): spot levels per path and step, and the calendar time each step uses.
    `scale` widens bootstrapped moves (a fall-response multiple); the recursion already reacts to falls."""
    steps = max(1, int(math.ceil(sessions * settings.steps_per_session)))
    frac = sessions / steps                       # fraction of a session per step
    day_years = 1.0 / 365.0
    step_years = np.full(steps, frac * day_years)  # a session plus its night is about one calendar day
    n = settings.paths
    if settings.method == "garch":
        model = fit_cached("gjr_garch", bars)
        p = model.params
        vol = np.full(n, model.next_vol)
        moves = np.empty((n, steps))
        day_ret = np.zeros(n)
        filled = 0.0
        for j in range(steps):
            moves[:, j] = rng.standard_normal(n) * np.sqrt(vol * frac)
            day_ret += moves[:, j]
            filled += frac
            if filled >= 1.0 - 1e-9:
                vol = p.omega + (p.alpha + p.lean * (day_ret < 0)) * day_ret ** 2 + p.beta * vol
                day_ret[:] = 0.0
                filled = 0.0
    else:
        pool = _returns_pool(bars, settings.return_window)
        if len(pool) < 5:
            raise ValueError("need at least 5 daily returns to bootstrap")
        moves = rng.choice(pool, size=(n, steps)) * math.sqrt(frac) * max(scale, 1.0)
    levels = spot * np.exp(np.cumsum(moves, axis=1))
    return levels, step_years


def _path_values(b: StrategyBuild, levels: np.ndarray, taus: np.ndarray, ratio: float, rate: float, ivs) -> np.ndarray:
    total = np.zeros_like(levels)
    for c, iv in zip(b.legs, ivs):
        qty = c.side * c.units * b.multiple
        vals = black_76_value_array(levels * ratio, c.strike, taus[None, :], iv, rate, c.kind)
        total += qty * (vals - c.entry)
    return total


# --------------------------------------------------------------------------------------------
# Evaluation
# --------------------------------------------------------------------------------------------


def _events_within(events, now: datetime, hours: float, min_importance: int, cfg: Settings):
    zone = market_zone(cfg)
    for ev in events or ():
        at = datetime.combine(ev.day, ev.at or cfg.market_open, zone)
        if ev.importance >= min_importance and now < at <= now + timedelta(hours=hours):
            return ev, (at - now).total_seconds() / 3600.0
    return None, None


def evaluate_entry(b: StrategyBuild, priced: PricedChain, bars, now: datetime | None = None, holding: str = "intraday",
                    cfg: Settings = DEFAULT, settings: EvaluatorSettings | None = None, hard: HardRules | None = None,
                    regime: str | None = None, sigma_forecast: float | None = None, events=(), book: dict | None = None,
                    costs: CostModel | None = None, news=(), news_rules=None, fall_table=None,
                    fall_rules: FallRules | None = None, premium_model=None) -> EntryVerdict:
    """Take or skip for one proposed order, with the numbers, the checks, any hard-rule breaches and the reasons.

    fall_table: a step 7 FallResponseTable; premium_model: a step 9 PremiumModel (both optional).

    book: {"realized_today": P and L realized today, "open_loss": loss on open trades (positive),
           "open_margin": margin tied up by open trades}.
    """
    settings = settings or EvaluatorSettings()
    hard = hard or HardRules()
    costs = costs or CostModel.from_settings(cfg)
    book = book or {}
    now = localize(now or priced.now, cfg)
    side = side_of(b)
    expiry = b.expiry
    spot = priced.frame.spot
    tau = priced.taus[expiry]
    ratio = priced.futures[expiry] / spot
    rate = priced.rate
    ivs = []
    for c in b.legs:
        iv = priced.current_iv(c.expiry, c.strike, c.kind)
        ivs.append(iv if finite(iv) else c.entry_iv)
    trip = costs.round_trip(b.legs, b.multiple)
    premium_paid = max(-b.net_premium(), 0.0)

    if side == "buying":
        risk_r = settings.premium_sl_pct * premium_paid
        sl, target = -risk_r, settings.target_r * risk_r
    else:
        levels = exit_levels(b, cfg)
        sl, target = levels.sl_gd, levels.target_gd

    sessions = holding_sessions(b, now, holding, cfg)
    fall_rules = fall_rules or FallRules()
    fall, fall_k, fall_scale = None, 1, 1.0
    if fall_table is not None:
        move = session_move_pct(bars, spot, now.date())
        if band_of(move) is not None:
            fall_k = min(max(int(math.ceil(sessions)), 1), 5)
            fall = fall_table.lookup(move, regime)
            mult = fall.vol_median(fall_k)
            if fall_rules.scale_paths and settings.method == "bootstrap" and finite(mult) and mult > 1.0:
                fall_scale = mult
    rng = np.random.default_rng(settings.seed)
    paths, step_years = simulate_spot(spot, sessions, bars, settings, rng, fall_scale)
    taus = np.maximum(tau - np.cumsum(step_years), 0.0)
    gd = _path_values(b, paths, taus, ratio, rate, ivs) - trip

    hit_sl = gd <= sl
    hit_target = gd >= target
    first_sl = np.where(hit_sl.any(axis=1), hit_sl.argmax(axis=1), gd.shape[1])
    first_target = np.where(hit_target.any(axis=1), hit_target.argmax(axis=1), gd.shape[1])
    stop_at = np.minimum(np.minimum(first_sl, first_target), gd.shape[1] - 1)
    final = gd[np.arange(len(gd)), stop_at]
    sl_hit = first_sl < first_target
    target_hit = first_target < first_sl
    worst_k = max(1, int(round(len(final) * (1 - settings.tail))))
    tail_loss = float(np.sort(final)[:worst_k].mean())
    wins, losses = final[final > 0], final[final <= 0]

    if side == "selling":
        margin_used = margin_estimate(b, spot, tau, rate, cfg).total
    else:
        margin_used = premium_paid
    mp, ml = extremes(b)
    window_days = sessions * (24.0 / 24.0)
    numbers = {
        "paths": int(len(final)),
        "sessions": sessions,
        "method": settings.method,
        "prob_profit": float(np.mean(final > 0)),
        "prob_sl": float(np.mean(sl_hit)),
        "prob_target": float(np.mean(target_hit)),
        "expected_value": float(final.mean()),
        "median": float(np.median(final)),
        "best_case": float(final.max()),
        "worst_case": float(final.min()),
        "tail_loss": tail_loss,
        "margin_used": margin_used,
        "max_profit": mp if finite(mp) else None,
        "max_loss": ml if finite(ml) else None,
        "sl_gd": sl,
        "target_gd": target,
        "planned_risk_reward": target / abs(sl) if sl else math.nan,
        "win_loss_ratio": float(wins.mean() / abs(losses.mean())) if len(wins) and len(losses) and losses.mean() else math.nan,
        "costs": trip,
    }

    # Buy mode extras.
    if side == "buying":
        sigma = sigma_forecast if sigma_forecast is not None else _recent_sigma(bars)
        grid = []
        for days in (0.0, window_days):
            for shift in (-0.02, 0.0, 0.02):
                vals = payoff_today(b, [spot * (1 + m / 100) for m in (-3, -2, -1, 0, 1, 2, 3)], tau, rate,
                                     lambda c, _l=dict(zip(map(id, b.legs), ivs)): _l[id(c)], iv_shift=shift,
                                     futures_ratio=ratio, days_ahead=days)
                grid.extend(vals.tolist())
        numbers.update({
            "prob_past_balance_in_window": float(np.mean((gd >= 0).any(axis=1))),
            "premium_paid": premium_paid,
            "premium_at_risk": premium_paid if holding in CARRY else risk_r,
            "scenario_best": float(max(grid)) - trip,
            "scenario_worst": float(min(grid)) - trip,
            "implied_move": implied_move(priced, expiry, window_days)["points"],
            "forecast_move": forecast_move_points(spot, sigma, window_days) if finite(sigma) else math.nan,
        })

    checks = _checks(b, priced, side, holding, regime, sigma_forecast if sigma_forecast is not None else _recent_sigma(bars),
                     events, now, sessions, cfg, hard)
    if news:
        checks.append(_news_check(news, now, news_rules))
    if fall is not None:
        numbers["fall_response"] = dict(fall.summary(), sessions=fall_k, path_scale=fall_scale)
        checks.append(_fall_check(fall, side, b.defined_risk, fall_k, fall_rules))
    if premium_model is not None:
        iv_change = _premium_model_numbers(premium_model, b, priced, bars, regime, now, cfg)
        if iv_change is not None:
            numbers["premium_model"] = iv_change
            checks.append(_premium_model_check(iv_change, side, premium_paid, premium_model))
    breaches = _hard_rules(b, side, holding, numbers, book, events, now, cfg, hard, premium_paid, trip)

    reasons = list(breaches)
    loss_mag = math.inf if ml == -math.inf else abs(ml)
    if settings.require_profit_ge_loss and loss_mag > mp:
        loss_str = "unbounded" if not finite(ml) else f"{loss_mag:,.0f}"
        profit_str = "unbounded" if not finite(mp) else f"{mp:,.0f}"
        reasons.append(f"max loss ({loss_str}) is greater than max profit ({profit_str})")
    if numbers["expected_value"] <= settings.min_ev:
        reasons.append(f"expected value after costs is {numbers['expected_value']:,.0f}")
    # Buyers lose often and win big: judge them by expectancy, not by how often the SL is touched.
    if side == "selling" and numbers["prob_sl"] > settings.max_prob_sl:
        reasons.append(f"chance of hitting the SL is {numbers['prob_sl']:.0%}")
    reasons += [f"{c.name}: {c.detail}" for c in checks if c.status == "fail"]
    take = not reasons
    if take:
        reasons.append(f"expected value {numbers['expected_value']:,.0f} after costs, {numbers['prob_profit']:.0%} chance "
                       f"of profit, {numbers['prob_sl']:.0%} of the SL, tail loss {numbers['tail_loss']:,.0f}")
        reasons += [f"{c.name}: {c.detail}" for c in checks if c.status == "warn"]
    return EntryVerdict(take, side, holding, numbers, checks, breaches, reasons)


def _recent_sigma(bars, window: int = 20) -> float:
    r = log_returns(bars[-(window + 1):]) if len(bars) > 2 else np.array([])
    return float(np.sqrt(np.mean(r * r) * TRADING_DAYS_PER_YEAR)) if len(r) else math.nan


def _checks(b, priced, side, holding, regime, sigma, events, now, sessions, cfg, hard) -> list[Check]:
    expiry = b.expiry
    out: list[Check] = []
    iv = atm_iv(priced, expiry)
    if finite(iv) and finite(sigma):
        gap = iv - sigma
        rich = gap > 0.005
        cheap = gap < -0.005
        if side == "selling":
            status = "pass" if rich else "warn"
            detail = f"IV {iv:.1%} vs forecast {sigma:.1%} ({'rich: suits sellers' if rich else 'not rich'})"
        else:
            status = "pass" if not rich else "warn"
            detail = f"IV {iv:.1%} vs forecast {sigma:.1%} ({'cheap: suits buyers' if cheap else 'rich: premium priced in' if rich else 'fair'})"
        out.append(Check("IV vs forecast", status, detail))
    if regime:
        if side == "selling":
            status = {"calm": "pass", "trending": "warn"}.get(regime, "warn" if b.defined_risk else "fail")
            detail = {"calm": "calm regime suits selling", "trending": "trending regime: prefer a credit spread in the trend"}.get(
                regime, "stressed regime: defined risk only" if b.defined_risk else "stressed regime: no open-risk selling")
        else:
            status = "warn" if regime == "calm" else "pass"
            detail = "calm regime: a sideways market with no catalyst suggests no buy" if regime == "calm" else f"{regime} regime suits buying"
        out.append(Check("Regime fit", status, detail))
    levels = density_levels(priced.frame, expiry)
    wall, trough = levels.get("call_wall"), levels.get("put_wall")
    if finite(wall) and finite(trough):
        if side == "selling":
            inside = [c for c in b.legs if c.side == INVERSE and
                      ((c.kind is Kind.UPPER and c.strike < wall) or (c.kind is Kind.LOWER and c.strike > trough))]
            out.append(Check("Chain walls", "warn" if inside else "pass",
                             "issued strikes inside the call wall and trough" if inside
                             else "issued strikes at or beyond the call wall and trough"))
        else:
            ups = [c for c in b.legs if c.side == DIRECT and c.kind is Kind.UPPER]
            downs = [c for c in b.legs if c.side == DIRECT and c.kind is Kind.LOWER]
            blocked = (ups and priced.frame.spot < wall < max(c.strike for c in ups) + max(c.entry for c in ups)) or \
                      (downs and min(c.strike for c in downs) - max(c.entry for c in downs) < trough < priced.frame.spot)
            out.append(Check("Chain walls", "warn" if blocked else "pass",
                             "a call wall or trough stands before the breakeven" if blocked
                             else "no call wall or trough before the breakeven"))
    window_end = now + timedelta(days=sessions)
    ev, _ = _events_within(events, now, (window_end - now).total_seconds() / 3600.0, hard.min_event_importance, cfg)
    out.append(Check("Event calendar", "warn" if ev else "pass",
                     f"{ev.title} on {ev.day} falls inside the holding window" if ev else "no major event in the window"))
    days_left = priced.taus[expiry] * 365.0
    if side == "selling":
        status = "warn" if days_left < 0.5 else "pass"
        detail = f"{days_left:.1f} days to expiry" + (": gamma risk is high" if status == "warn" else "")
    else:
        need = sessions + (2.0 if holding in CARRY else 0.0)
        status = "warn" if days_left < need else "pass"
        detail = f"{days_left:.1f} days to expiry" + (" is too close for this hold" if status == "warn" else "")
    out.append(Check("Time to expiry", status, detail))
    return out


def _news_check(news, now: datetime, rules=None) -> Check:
    """Step 15: news can only turn a take into a skip. A major headline in the window fails the check."""
    from .news import NewsRules, news_features

    rules = rules or NewsRules()
    f = news_features(news, now, rules)
    latest = f["latest_major"]
    if latest:
        ago = (now - datetime.fromisoformat(latest["ts"])).total_seconds() / 60.0
        return Check("News", "fail", f"major headline {ago:.0f} min ago ({latest['topic']}, sentiment {latest['sentiment']:+.2f}): "
                                     f"{latest['headline'][:90]}; no new trades on news")
    if f["count"] and f["min_sentiment"] <= -rules.min_sentiment:
        return Check("News", "warn", f"{f['count']} headlines in the last {rules.window_hours:g} h, the most adverse "
                                     f"at {f['min_sentiment']:+.2f}")
    return Check("News", "pass", f"{f['count']} headlines in the last {rules.window_hours:g} h, none major")


def _fall_check(fall, side: str, defined_risk: bool, sessions: int, rules: FallRules) -> Check:
    """Step 7: what usually follows a fall like today's. Selling is warned (open risk can fail);
    buyers are told when the usual reaction suits them or works against them."""
    mult, vix = fall.vol_median(sessions), fall.vix_median()
    text = fall.text(sessions)
    if not (finite(mult) or finite(vix)):
        return Check("Fall response", "pass", text)
    rising = (finite(mult) and mult >= rules.warn_multiple) or (finite(vix) and vix >= rules.vix_warn_points)
    if side == "selling":
        if finite(mult) and mult >= rules.fail_multiple and not defined_risk:
            return Check("Fall response", "fail", text + ": no open-risk selling")
        if rising:
            return Check("Fall response", "warn", text + (": defined risk only" if not defined_risk else ""))
        return Check("Fall response", "pass", text + ": no strong reaction expected")
    if finite(vix) and vix <= -rules.vix_warn_points:
        return Check("Fall response", "warn", text + ": IV usually eases, the premium may fall")
    return Check("Fall response", "pass", text + (": volatility usually rises, suits buyers" if rising else ""))


def _premium_model_numbers(model, b, priced, bars, regime, now, cfg) -> dict | None:
    """Step 9: predicted IV change of each leg over the model's step, and what it does to the
    trade's value with the spot unchanged (vega times the change)."""
    try:
        preds = model.predict_legs(b.legs, priced, bars, regime=regime, now=now, cfg=cfg)
    except ValueError:
        return None
    if not preds:
        return None
    value_change = 0.0
    used = []
    for c, pred in zip(b.legs, preds):
        if pred is None:
            continue
        p = priced.row(c.expiry, c.strike, c.kind)
        sens = p.sens if p is not None else None
        if sens is None or not finite(pred):
            continue
        # vega is per IV point; the prediction is in IV units.
        value_change += c.side * c.units * b.multiple * sens.vega * pred / IV_POINT
        used.append({"strike": c.strike, "kind": c.kind.value, "side": c.side, "iv_change": pred})
    if not used:
        return None
    direct = [u["iv_change"] for u in used if u["side"] == DIRECT]
    return {"legs": used, "value_change": value_change, "step_sessions": model.ahead,
            "mean_iv_change": float(np.mean([u["iv_change"] for u in used])),
            "direct_iv_change": float(np.mean(direct)) if direct else math.nan}


def _premium_model_check(numbers: dict, side: str, premium_paid: float, model) -> Check:
    change = numbers["value_change"]
    iv_pts = numbers["mean_iv_change"] / IV_POINT
    step = model.ahead
    span = f"next {step} session{'s' if step > 1 else ''}"
    if side == "buying":
        share = change / premium_paid if premium_paid > 0 else math.nan
        text = f"IV {iv_pts:+.2f} pts over the {span}: premium {change:+,.0f} with the spot unchanged"
        if finite(share) and share <= -model.fail_share:
            return Check("Premium model", "fail", text + f" ({share:.1%} of the premium paid): premium expected to fall")
        if finite(share) and share <= -model.warn_share:
            return Check("Premium model", "warn", text + f" ({share:.1%} of the premium paid)")
        return Check("Premium model", "pass", text)
    text = f"IV {iv_pts:+.2f} pts over the {span}: trade value {change:+,.0f} with the spot unchanged"
    return Check("Premium model", "warn" if change < 0 else "pass", text)


def _hard_rules(b, side, holding, numbers, book, events, now, cfg, hard, premium_paid, trip) -> list[str]:
    breaches = []
    if side == "buying" and holding in CARRY:
        planned = premium_paid + trip                      # a gap can skip the SL
    else:
        planned = max(abs(numbers["sl_gd"]), abs(min(numbers["tail_loss"], 0.0)))
    numbers["planned_loss"] = planned
    if planned > hard.max_loss_per_trade:
        breaches.append(f"maximum loss per trade: planned {planned:,.0f} is above {hard.max_loss_per_trade:,.0f}")
    day_loss = max(-book.get("realized_today", 0.0), 0.0) + max(book.get("open_loss", 0.0), 0.0) + planned
    if day_loss > hard.max_loss_per_day:
        breaches.append(f"maximum loss per day: {day_loss:,.0f} with this trade is above {hard.max_loss_per_day:,.0f}")
    use = (book.get("open_margin", 0.0) + numbers["margin_used"]) / hard.capital
    if use > hard.max_margin_use:
        breaches.append(f"maximum margin use: {use:.0%} of capital is above {hard.max_margin_use:.0%}")
    ev, hours = _events_within(events, now, hard.event_blackout_hours, hard.min_event_importance, cfg)
    if ev is not None:
        breaches.append(f"no new trades before {ev.title} on {ev.day} ({hours:.0f} hours away)")
    return breaches


# --------------------------------------------------------------------------------------------
# Review against how trades ended
# --------------------------------------------------------------------------------------------


def review_verdicts(pairs) -> dict:
    """pairs of (took: bool, final P and L). Do the verdicts line up with how the trades ended?"""
    take = [gd for took, gd in pairs if took]
    skip = [gd for took, gd in pairs if not took]

    def stats(xs):
        if not xs:
            return {"trades": 0, "expectancy": math.nan, "win_rate": math.nan}
        return {"trades": len(xs), "expectancy": float(np.mean(xs)), "win_rate": float(np.mean([x > 0 for x in xs]))}

    agree = [(took and gd > 0) or (not took and gd <= 0) for took, gd in pairs]
    return {"take": stats(take), "skip": stats(skip), "agreement": float(np.mean(agree)) if agree else math.nan,
            "trades": len(pairs)}


def build_from_legs(legs: list[dict], multiple: int, key: str = "stored", title: str = "Stored trade",
                          spot: float = math.nan, futures: float = math.nan) -> StrategyBuild:
    comps = [Leg(Kind.parse(c["kind"]), float(c["strike"]), date.fromisoformat(str(c["expiry"])[:10]),
                       DIRECT if c["side"] in ("direct", 1, "1") else INVERSE, int(c["units"]), float(c["entry"]),
                       float(c.get("entry_iv") or math.nan)) for c in legs]
    return StrategyBuild(key, title, comps, multiple, ExitRules(0.5, 0.5, 30), False, spot, futures)


def review_simulator_trades(store, bars, cfg: Settings = DEFAULT, settings: EvaluatorSettings | None = None,
                          hard: HardRules | None = None) -> dict:
    """Re-evaluate every exited simulator trade in the store at its entry and compare with how it ended."""
    from .pricing import price_chain

    rows = store.conn.execute("SELECT * FROM sim_trades WHERE status = 'exited'").fetchall()
    pairs, details = [], []
    for r in rows:
        opened = datetime.fromisoformat(r["opened_local"])
        hit = store.replay_chain(opened)
        if hit is None:
            continue
        import json

        priced = price_chain(hit.frame, cfg, opened)
        state = json.loads(r["market_state"] or "{}")
        b = build_from_legs(json.loads(r["legs"]), cfg.unit_multiple, r["strategy"], r["strategy"],
                                  hit.frame.spot, priced.futures.get(date.fromisoformat(json.loads(r["legs"])[0]["expiry"][:10]), math.nan))
        if b.expiry not in priced.taus:
            continue
        past_bars = [x for x in bars if x["day"] < opened.date().isoformat()]
        if len(past_bars) < 10:
            continue
        v = evaluate_entry(b, priced, past_bars, opened, state.get("holding", "intraday"), cfg, settings, hard)
        pairs.append((v.take, float(r["gd"])))
        details.append({"trade_id": r["trade_id"], "take": v.take, "gd": float(r["gd"]),
                        "expected_value": v.numbers["expected_value"]})
    out = review_verdicts(pairs)
    out["details"] = details
    return out
