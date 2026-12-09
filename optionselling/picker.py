"""Step 12: strategy picker.

Chooses which strategies fit the current situation. Rules first: the regime (step 8), the IV gap
against the volatility forecast (step 6) and the chain levels (step 4) map to ranked candidates.
The same situation, the same output and the same harness builder serve both sides; the evaluator
(step 11) can re-rank the candidates afterwards.

Selling:
* High IV and a sideways market: short strangle or iron condor.
* Trending market: a credit spread set in the trend direction.
* Stressed market: defined-risk structures, or no trade.

Buying:
* Clear trend with IV at or below its forecast: long call or long put in the trend direction.
* Scheduled event with high IV: an outlay set (it limits the IV crush), or no buy.
* Sideways market with no catalyst: no buy.
* After a sharp fall: long put or bear put spread, but not once IV has already spiked.

"No trade" is always a candidate with its own score, so the picker can say so.
"""
from __future__ import annotations

import math
from dataclasses import asdict, dataclass, field
from datetime import datetime, timedelta

import numpy as np

from .analyzer import density_levels
from .clock import market_zone
from .config import DEFAULT, Settings
from .pricing import PricedChain, atm_iv
from .strategies import FULL_LIBRARY, build, pick_expiry
from .volatility import (FORECASTERS, GJRGARCHForecaster, BaselineForecaster, log_returns, realized,
                          rule_regime, variance_risk_premium)

NO_TRADE = "no_trade"
SIDES = ("selling", "buying")


@dataclass(frozen=True)
class PickerRules:
    trend_days: int = 5                # trend measured over this many sessions ...
    trend_z: float = 1.0               # ... has a direction when the move is this many standard moves
    strong_trend_z: float = 2.0        # ... and counts as a trend on its own (without a trending regime) from here
    sd_days: int = 60                  # window for the daily standard move
    sharp_fall_sd: float = 2.0         # a session (or today so far) down this many daily moves
    iv_spike_points: float = 3.0       # VIX up this many points over the last few sessions
    spike_days: int = 5
    iv_band: float = 0.01              # IV gap within this is fair (0.01 = one point)
    event_hours: float = 24.0
    min_event_importance: int = 3
    forecaster: str = "gjr_garch"


@dataclass
class Situation:
    day: str
    spot: float
    regime: str
    regime_probability: float
    regime_source: str                  # model | rules | given
    trend: int                         # +1 up, -1 down, 0 none
    trend_z: float
    strong_trend: bool
    iv: float
    forecast: float
    iv_gap: float
    iv_verdict: str                    # rich | fair | cheap
    call_wall: float
    put_wall: float
    inside_range: bool
    event: str | None
    sharp_fall: bool
    iv_spiked: bool
    notes: list = field(default_factory=list)
    headline: str | None = None        # latest major headline in the news window (step 15)

    @property
    def sideways(self) -> bool:
        return self.regime == "calm" and not self.strong_trend

    @property
    def directional(self) -> bool:
        """A trend worth acting on: a trending regime, or a strong move on its own."""
        return self.trend != 0 and (self.regime == "trending" or self.strong_trend)


@dataclass
class Candidate:
    key: str
    title: str
    side: str
    score: float
    reasons: list
    defined_risk: bool = True
    evaluation: dict | None = None


@dataclass
class Pick:
    side: str
    situation: Situation
    candidates: list

    def top(self) -> Candidate:
        return self.candidates[0]

    def to_dict(self) -> dict:
        return {"side": self.side, "situation": asdict(self.situation),
                "candidates": [asdict(c) for c in self.candidates]}


# --------------------------------------------------------------------------------------------
# Situation
# --------------------------------------------------------------------------------------------


def _regime_from(bars, regime, model=None) -> tuple[str, float, str]:
    if regime is not None:
        if isinstance(regime, str):
            return regime, math.nan, "given"
        return regime.regime, regime.probability, "model"
    if model is not None:
        from .regime import regime_observations

        _, X = regime_observations(bars)
        if len(X):
            probs = model.regime_probabilities(model.filter(X))[-1]
            name = max(probs, key=probs.get)
            return name, float(probs[name]), "model"
    if len(bars) >= 75:
        from .regime import regime_model_cached

        try:
            fitted, _, X = regime_model_cached(bars)
            probs = fitted.regime_probabilities(fitted.filter(X))[-1]
            name = max(probs, key=probs.get)
            return name, float(probs[name]), "model"
        except (ValueError, np.linalg.LinAlgError):
            pass
    rules = rule_regime(bars) if len(bars) > 1 else {}
    return (rules.get(bars[-1]["day"], "calm") if bars else "calm"), math.nan, "rules"


def sessions_to_expiry(priced: PricedChain) -> int:
    expiry = priced.nearest_expiry()
    return max(1, int(round(priced.taus[expiry] * 365.0 * 5 / 7))) if expiry is not None else 1


def _forecast(bars, expiry_sessions: int, name: str) -> float:
    try:
        return float(FORECASTERS[name]().fit(bars).forecast(max(expiry_sessions, 1)))
    except (ValueError, ArithmeticError, np.linalg.LinAlgError, KeyError):
        return realized(bars, min(20, max(len(bars) - 1, 2)), "close") if len(bars) > 3 else math.nan


def _event_ahead(events, now: datetime, rules: PickerRules, cfg: Settings):
    zone = market_zone(cfg)
    for ev in events or ():
        if ev.importance < rules.min_event_importance:
            continue
        at = datetime.combine(ev.day, ev.at or cfg.market_open, zone)
        if now <= at <= now + timedelta(hours=rules.event_hours):
            return ev.title
    return None


def situation(priced: PricedChain, bars, now: datetime | None = None, events=(), today: dict | None = None,
              regime=None, regime_model=None, forecast: float | None = None, rules: PickerRules | None = None,
              cfg: Settings = DEFAULT, news=()) -> Situation:
    """Regime, trend, IV gap, chain levels, events and recent shocks, from completed sessions
    (`bars`) and the current snapshot only."""
    rules = rules or PickerRules()
    now = now or priced.now
    expiry = priced.nearest_expiry()
    spot = priced.frame.spot
    notes = []
    regime_name, regime_p, source = _regime_from(bars, regime, regime_model)

    closes = np.array([float(b["close"]) for b in bars]) if bars else np.array([])
    rets = log_returns(bars) if len(bars) > 1 else np.array([])
    sd = float(np.std(rets[-rules.sd_days:])) if len(rets) >= 5 else math.nan
    trend_z = math.nan
    if len(closes) > rules.trend_days and sd > 0:
        trend_z = math.log(closes[-1] / closes[-1 - rules.trend_days]) / (sd * math.sqrt(rules.trend_days))
    trend = int(np.sign(trend_z)) if math.isfinite(trend_z) and abs(trend_z) >= rules.trend_z else 0
    if regime_name == "trending" and trend == 0 and math.isfinite(trend_z) and trend_z != 0:
        trend = int(np.sign(trend_z))
        notes.append("trend direction taken from a weaker move because the regime is trending")

    sharp_fall = False
    if sd > 0:
        if len(rets) and rets[-1] < -rules.sharp_fall_sd * sd:
            sharp_fall = True
        if len(closes) and math.log(spot / closes[-1]) < -rules.sharp_fall_sd * sd:
            sharp_fall = True

    vixs = [float(b["vix_close"]) for b in bars[-rules.spike_days:] if b.get("vix_close")]
    iv_spiked = bool(vixs) and priced.frame.vix - min(vixs) >= rules.iv_spike_points

    iv = atm_iv(priced, expiry) if expiry is not None else math.nan
    if forecast is None:
        forecast = _forecast(bars, sessions_to_expiry(priced), rules.forecaster) if len(bars) >= 10 else math.nan
    if math.isfinite(iv) and math.isfinite(forecast):
        gap = variance_risk_premium(iv, forecast, rules.iv_band)
        iv_gap, iv_verdict = gap.gap, gap.verdict
    else:
        iv_gap, iv_verdict = math.nan, "fair"
        notes.append("IV gap unknown: no forecast yet")

    levels = density_levels(priced.frame, expiry) if expiry is not None else {}
    wall, trough = levels.get("call_wall", math.nan), levels.get("put_wall", math.nan)
    inside = bool(math.isfinite(wall) and math.isfinite(trough) and trough < spot < wall)
    return Situation(
        day=now.date().isoformat(), spot=spot, regime=regime_name, regime_probability=regime_p, regime_source=source,
        trend=trend, trend_z=trend_z,
        strong_trend=bool(math.isfinite(trend_z) and abs(trend_z) >= rules.strong_trend_z), iv=iv, forecast=forecast, iv_gap=iv_gap, iv_verdict=iv_verdict,
        call_wall=wall, put_wall=trough, inside_range=inside, event=_event_ahead(events, now, rules, cfg),
        sharp_fall=sharp_fall, iv_spiked=iv_spiked, notes=notes, headline=_headline(news, now),
    )


def _headline(news, now: datetime) -> str | None:
    if not news:
        return None
    from .news import news_features

    latest = news_features(news, now)["latest_major"]
    return latest["headline"] if latest else None


# --------------------------------------------------------------------------------------------
# Candidates
# --------------------------------------------------------------------------------------------


class _Board:
    def __init__(self, side: str):
        self.side = side
        self.items: dict[str, Candidate] = {}

    def add(self, key: str, score: float, reason: str) -> None:
        c = self.items.get(key)
        if c is None:
            t = FULL_LIBRARY.get(key)
            title = t.title if t is not None else "No trade"
            defined = t.defined_risk if t is not None else True
            self.items[key] = Candidate(key, title, self.side, score, [reason], defined)
        else:
            c.score = max(c.score, score)
            c.reasons.append(reason)

    def nudge(self, key: str, change: float, reason: str) -> None:
        if key in self.items:
            self.items[key].score += change
            self.items[key].reasons.append(reason)

    def ranked(self) -> list[Candidate]:
        out = sorted(self.items.values(), key=lambda c: (-c.score, c.key != NO_TRADE))
        for c in out:
            c.score = round(min(max(c.score, 0.0), 1.0), 3)
        return out


def _direction_word(trend: int) -> str:
    return "up" if trend > 0 else "down"


def _selling(s: Situation) -> list[Candidate]:
    b = _Board("selling")
    rich = s.iv_verdict == "rich"
    cheap = s.iv_verdict == "cheap"
    if s.regime == "stressed":
        if cheap:
            b.add(NO_TRADE, 0.85, "stressed market and IV below its forecast: the premium does not cover the moves")
            b.add("iron_condor", 0.45, "stressed market: only defined risk")
        else:
            b.add("iron_condor", 0.7, "stressed market: defined risk only")
            b.add("iron_butterfly", 0.6, "stressed market: defined risk only")
            b.add(NO_TRADE, 0.6, "stressed market: standing aside is a fair choice")
    elif s.directional:
        key = "bull_put_spread" if s.trend > 0 else "bear_call_spread"
        b.add(key, 0.8, f"trending {_direction_word(s.trend)}: credit spread set in the trend direction")
        b.add("iron_condor", 0.45, "trending market: a balanced structure only with defined risk")
        b.add(NO_TRADE, 0.3, "trend may fade or reverse")
        if cheap:
            b.nudge(key, -0.2, "IV below its forecast: thin premium")
            b.nudge(NO_TRADE, 0.3, "IV below its forecast")
    else:
        if cheap:
            b.add(NO_TRADE, 0.7, "sideways but IV below its forecast: premium too thin")
            b.add("iron_condor", 0.5, "sideways with defined risk")
        else:
            why = "high IV and a sideways market" if rich else "sideways market, IV near its forecast"
            b.add("short_strangle", 0.8 if rich else 0.6, why)
            b.add("iron_condor", 0.75 if rich else 0.6, why + ", defined risk")
            b.add("iron_butterfly", 0.5, why + ", defined risk, tighter")
            b.add("short_straddle", 0.45, why + ", ATM strikes, open risk")
            b.add(NO_TRADE, 0.25, "no trade is always possible")
    # Chain levels.
    for key in ("short_strangle", "iron_condor", "iron_butterfly", "short_straddle"):
        if s.inside_range:
            b.nudge(key, 0.05, "spot inside the put wall and wall")
        elif math.isfinite(s.call_wall):
            b.nudge(key, -0.1, "spot outside the put wall and wall")
    if math.isfinite(s.put_wall) and s.put_wall < s.spot:
        b.nudge("bull_put_spread", 0.05, f"put wall {s.put_wall:,.0f} below the spot backs the issued lower")
    if math.isfinite(s.call_wall) and s.call_wall > s.spot:
        b.nudge("bear_call_spread", 0.05, f"call wall {s.call_wall:,.0f} above the spot backs the issued upper")
    if rich:
        for key in list(b.items):
            if key != NO_TRADE:
                b.nudge(key, 0.05, f"IV {s.iv_gap * 100:+.1f} points over its forecast")
    # Events: prefer defined risk or nothing.
    if s.event:
        b.add(NO_TRADE, 0.7, f"major event ahead: {s.event}")
        for key, c in list(b.items.items()):
            if key != NO_TRADE and not c.defined_risk:
                b.nudge(key, -0.3, "open risk before a major event")
    _news_first(b, s)
    return b.ranked()


def _news_first(b: "_Board", s: Situation) -> None:
    """News only reduces risk: a major headline puts no trade first and never adds a candidate."""
    if s.headline:
        b.add(NO_TRADE, 1.0, f"major headline: {s.headline[:80]}")


def _buying(s: Situation) -> list[Candidate]:
    b = _Board("buying")
    rich = s.iv_verdict == "rich"
    iv_ok = s.iv_verdict in ("cheap", "fair") and not (math.isfinite(s.iv_gap) and s.iv_gap > 0)
    direction = s.trend
    clear = s.directional
    if s.sharp_fall:
        if s.iv_spiked:
            b.add(NO_TRADE, 0.75, "sharp fall but IV has already spiked: buying now pays for the fear")
        else:
            b.add("long_put", 0.7, "sharp fall with IV not yet spiked")
    if clear:
        fwd = "long_call" if direction > 0 else "long_put"
        if iv_ok:
            b.add(fwd, 0.8, f"clear trend {_direction_word(direction)} with IV at or below its forecast")
        else:
            b.add(NO_TRADE, 0.55, "IV above its forecast")
            b.add(fwd, 0.45, f"clear trend {_direction_word(direction)}, IV above its forecast")
    if s.event:
        if rich:
            b.add(NO_TRADE, 0.7, f"event ahead ({s.event}) with high IV: avoid buying expensive options")
        elif iv_ok:
            b.add("long_strangle", 0.5, f"event ahead ({s.event}) with IV at or below its forecast: both directions")
            b.add(NO_TRADE, 0.45, "event payoff unknown")
    if s.sideways and not s.event and not s.sharp_fall:
        b.add(NO_TRADE, 0.85, "sideways market with no catalyst: no buy")
    if not b.items:
        if s.regime == "stressed" and s.iv_verdict == "cheap":
            b.add("long_strangle", 0.55, "stressed market with IV below its forecast: both directions")
            b.add(NO_TRADE, 0.5, "no direction")
        else:
            b.add(NO_TRADE, 0.7, "no clear trend, catalyst or shock")
    if rich:
        for key in ("long_call", "long_put", "long_strangle"):
            b.nudge(key, -0.1, f"IV {s.iv_gap * 100:+.1f} points over its forecast")
    _news_first(b, s)
    return b.ranked()


def candidates_for(s: Situation, side: str) -> list[Candidate]:
    if side not in SIDES:
        raise ValueError(f"side must be one of {SIDES}")
    return _selling(s) if side == "selling" else _buying(s)


def pick(priced: PricedChain, bars, side: str = "selling", now: datetime | None = None, events=(),
         today: dict | None = None, regime=None, regime_model=None, forecast: float | None = None,
         rules: PickerRules | None = None, cfg: Settings = DEFAULT, news=()) -> Pick:
    s = situation(priced, bars, now, events, today, regime, regime_model, forecast, rules, cfg, news)
    return Pick(side, s, candidates_for(s, side))


# --------------------------------------------------------------------------------------------
# Optional ranking by the evaluator
# --------------------------------------------------------------------------------------------


def rank_with_evaluator(p: Pick, priced: PricedChain, bars, now: datetime | None = None, holding: str = "intraday",
                        cfg: Settings = DEFAULT, settings=None, events=(), book: dict | None = None, top: int = 4) -> Pick:
    """Re-rank the leading candidates by the step 11 evaluator: takes before skips, then the rule
    score weighted by expected value per unit of tail loss. No trade stays where the rules put it
    unless every evaluated candidate is a skip, in which case it moves to the top."""
    from .evaluator import EvaluatorSettings, evaluate_entry

    settings = settings or EvaluatorSettings(paths=400)
    evaluated = []
    for c in p.candidates[:top]:
        if c.key == NO_TRADE:
            continue
        template = FULL_LIBRARY[c.key]
        expiry = pick_expiry(priced, template.expiry_rule) if template.expiry_rule else priced.nearest_expiry()
        try:
            b = build(template, priced, expiry, cfg=cfg)
            v = evaluate_entry(b, priced, bars, now, holding, cfg, settings, regime=p.situation.regime, events=events,
                                book=book)
        except ValueError as err:
            c.evaluation = {"take": False, "reasons": [str(err)]}
            continue
        n = v.numbers
        edge = n["expected_value"] / max(abs(n["tail_loss"]), 1.0)
        c.evaluation = {"take": v.take, "expected_value": n["expected_value"], "prob_profit": n["prob_profit"],
                        "tail_loss": n["tail_loss"], "edge": edge, "reasons": v.reasons[:3]}
        evaluated.append(c)
    if not evaluated:
        return p

    def rank_key(c: Candidate):
        e = c.evaluation
        if c.key == NO_TRADE:
            return (0 if not any(x.evaluation["take"] for x in evaluated) else 1, -c.score)
        if e is None:
            return (2, -c.score)
        return (0 if e["take"] else 2, -(c.score + 0.5 * math.tanh(e.get("edge", 0.0))))

    return Pick(p.side, p.situation, sorted(p.candidates, key=rank_key))


# --------------------------------------------------------------------------------------------
# Harness builder
# --------------------------------------------------------------------------------------------


def picker_builder(side: str = "selling", cfg: Settings = DEFAULT, rules: PickerRules | None = None, warmup: int = 30,
                   regime_source: str = "model", model_bars: int = 60, refit_every: int = 20, regime_refit_every: int = 40,
                   units: int = 1):
    """Harness builder that places the picker's top candidate each entry, or skips when it says no trade
    (every pick is kept on `builder.picks`).
    Uses completed sessions only (no look-ahead): the regime model is refitted every `regime_refit_every`
    sessions once `model_bars` sessions exist and the forecaster every `refit_every`; both are
    brought up to date on every session in between."""
    if side not in SIDES:
        raise ValueError(f"side must be one of {SIDES}")
    if regime_source not in ("model", "rules"):
        raise ValueError("regime_source must be model or rules")
    rules = rules or PickerRules()

    def builder(priced, ctx):
        bars = ctx["bars"]
        if len(bars) < warmup:
            return "warming up"
        model = None
        if regime_source == "model" and len(bars) >= model_bars:
            from .regime import HiddenMarkovModel, regime_observations

            if ctx.get("_picker_fit_at", -10 ** 6) + regime_refit_every <= len(bars):
                _, X = regime_observations(bars)
                try:
                    ctx["_picker_model"] = HiddenMarkovModel(seed=0).fit(X)
                except (ValueError, np.linalg.LinAlgError):
                    ctx["_picker_model"] = None
                ctx["_picker_fit_at"] = len(bars)
            model = ctx.get("_picker_model")
        regime = None if model is not None else (rule_regime(bars).get(bars[-1]["day"], "calm"))
        forecast = None
        sessions = sessions_to_expiry(priced)
        if rules.forecaster == "gjr_garch" and len(bars) > 60:
            # Refit the parameters every `refit_every` sessions, bring the variance up to date every session.
            if ctx.get("_picker_fc_at", -10 ** 6) + refit_every <= len(bars):
                try:
                    ctx["_picker_fc"] = GJRGARCHForecaster().fit(bars)
                    ctx["_picker_fc_at"] = len(bars)
                except (ValueError, ArithmeticError, np.linalg.LinAlgError):
                    pass
            fc = ctx.get("_picker_fc")
            if fc is not None:
                forecast = float(fc.refilter(bars).forecast(sessions))
        elif rules.forecaster != "gjr_garch":
            forecast = _forecast(bars, sessions, rules.forecaster)
        if forecast is None or not math.isfinite(forecast):
            forecast = float(BaselineForecaster().fit(bars).forecast(sessions))   # cheap until the fit is ready
        p = pick(priced, bars, side, ctx["ts"], ctx.get("events", ()), ctx.get("today"), regime=regime,
                 regime_model=model, forecast=forecast, rules=rules, cfg=cfg)
        builder.picks.append(p)
        top = p.top()
        if top.key == NO_TRADE:
            return f"no trade: {top.reasons[0]}"
        template = FULL_LIBRARY[top.key]
        expiry = pick_expiry(priced, template.expiry_rule) if template.expiry_rule else priced.nearest_expiry()
        try:
            b = build(template, priced, expiry, units=units, fill="touch", cfg=cfg)
        except ValueError as err:
            return str(err)
        return {"build": b, "holding": "intraday"}

    builder.picks = []   # every pick made, for review on past days
    return builder


def pick_view(priced: PricedChain, bars, side: str, now: datetime | None = None, events=(),
              evaluate: bool = False, cfg: Settings = DEFAULT, book: dict | None = None, news=()) -> dict | None:
    """Picker panel for the desk: the situation and ranked candidates for one side."""
    if not bars or len(bars) < 10 or priced.nearest_expiry() is None:
        return None
    rules = PickerRules()
    from .volatility import fit_cached

    try:
        forecast = float(fit_cached(rules.forecaster, bars).forecast(sessions_to_expiry(priced)))
    except (ValueError, np.linalg.LinAlgError):
        forecast = None
    p = pick(priced, bars, side, now, events, forecast=forecast, rules=rules, cfg=cfg, news=news)
    if evaluate:
        p = rank_with_evaluator(p, priced, bars, now, cfg=cfg, events=events, book=book)
    out = p.to_dict()
    out["evaluated"] = evaluate
    return _clean(out)


def _clean(x):
    if isinstance(x, float):
        return x if math.isfinite(x) else None
    if isinstance(x, dict):
        return {k: _clean(v) for k, v in x.items()}
    if isinstance(x, (list, tuple)):
        return [_clean(v) for v in x]
    if isinstance(x, (np.floating, np.integer)):
        return _clean(float(x))
    if isinstance(x, np.bool_):
        return bool(x)
    return x
