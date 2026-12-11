"""Suggest the best strategies now: all of the library, ranked for this minute's market.

The picker (step 12) has hand-written rules for a few strategies. This ranks every strategy in the
library the same way, from what each one is exposed to rather than from its name:

1. Profile. Each strategy is built at today's prices and revalued for a 1% move up and down, a one-point
   rise in IV and one day passing. That gives its exposure to direction, to volatility, to a big move either way
   and to time decay, in rupees for a typical day's shock, plus whether its risk is capped.
2. Fit. Those exposures are scored against the situation the picker reads from the other models: the regime
   (hidden Markov model), the trend, IV against the GJR-GARCH forecast, the chain walls, a major event ahead,
   a sharp fall and an IV spike, a major headline, the days to expiry and the time left in the session.
   Every point added or taken away comes with its reason.
3. Evaluate. The ten front-runners go through the entry evaluator (step 11) with the fall-response table and the
   premium model, as the trade generator uses it: Monte Carlo paths from recent moves, exits at the stop and the
   target, costs, and the hard rules. Its expected value per unit of tail loss moves the rank (tanh of it against
   the fit, the generator's weighting); one that breaks a hard rule goes behind every other. Its own take or skip
   is kept in the result but does not gate, because its "max loss above max profit" rule turns down every credit
   trade.
4. No trade. The picker's own no-trade case (both sides), a major headline, or no front-runner with a positive
   expected value after costs says that standing aside is best; the three are still shown.

Strategies with the same payoff at expiry (a short call condor and a short put condor, say) are shown once.

5. Trained ranker (step 25, optionselling.ranker). When trained/ranker.json passed its walk-forward check, the
   six core credit trades it expects to make money lead in its order, with its expected result, and it decides
   standing aside; the rules rank everything else.
"""
from __future__ import annotations

import math
from dataclasses import asdict, dataclass, field
from datetime import datetime

import numpy as np

from .clock import localize, session_bounds
from .config import DEFAULT, Settings
from .model import finite
from .picker import NO_TRADE, PickerRules, Situation, candidates_for, sessions_to_expiry, situation
from .pricing import PricedChain
from .strategies import (
    FULL_LIBRARY,
    STRATEGY_INFO,
    StrategyBuild,
    build,
    extremes,
    payoff_at_expiry,
    payoff_today,
    pick_expiry,
)

TOP = 3
EVALUATE = 10              # front-runners sent to the evaluator
LATE_MINUTES = 45          # an intraday buy this close to the close has little session left
EVALUATOR_WEIGHT = 1.0     # the generator's weighting: tanh(edge) against half the fit


@dataclass
class Profile:
    """Rupees, per the built units, for a typical move over the time the trade is held."""
    delta: float           # P and L for a typical rise less one for a typical fall, halved (at the exit; one and two
                           # moves averaged, two scaled to one)
    vega: float            # P and L for IV one point higher, now
    gamma: float           # P and L for a typical move either way, beyond the straight line (at the exit)
    theta: float           # P and L for one day passing, nothing else moving
    defined_risk: bool
    net_premium: float
    max_loss: float | None

    @property
    def scale(self) -> float:
        return abs(self.delta) + abs(self.vega) + abs(self.gamma) + 1e-9

    @property
    def direction(self) -> float:
        """-1 (short Nifty) .. +1 (long Nifty); a spread that is mostly direction counts in full."""
        return max(min(1.4 * self.delta / self.scale, 1.0), -1.0)

    @property
    def volatility(self) -> float:
        """-1 (short volatility: gains when IV is too high for the moves that come) .. +1 (long volatility)."""
        return max(min((self.vega + self.gamma) / self.scale, 1.0), -1.0)

    @property
    def big_move(self) -> float:
        """-1 (loses on a big move either way) .. +1 (gains on one)."""
        return self.gamma / self.scale


def holding_view(family: str, sessions_left: int, sigma: float) -> tuple[float, float]:
    """(typical move as a fraction, calendar days) over the time a trade is held: a buy for the session,
    a sale to expiry (at most a week)."""
    sessions = 1.0 if family == "buying" else float(min(max(sessions_left, 1), 5))
    sigma = sigma if finite(sigma) and sigma > 0 else 0.15
    return max(sigma * math.sqrt(sessions / 252.0), 0.004), (0.25 if family == "buying" else sessions * 7.0 / 5.0)


def profile(b: StrategyBuild, priced: PricedChain, move: float = 0.01, days: float = 0.0) -> Profile:
    expiry = b.expiry
    spot = priced.frame.spot
    tau = priced.taus[expiry]
    ratio = priced.futures[expiry] / spot

    def iv_for(c):
        iv = priced.current_iv(c.expiry, c.strike, c.kind)
        return iv if finite(iv) else c.entry_iv

    left = tau * 365.0
    # one and two typical moves, so a wide flat middle does not hide what the wings do
    grid = [spot * (1 - 2 * move), spot * (1 - move), spot, spot * (1 + move), spot * (1 + 2 * move)]
    x = payoff_today(b, grid, tau, priced.rate, iv_for, futures_ratio=ratio, days_ahead=min(days, left))
    now = payoff_today(b, [spot], tau, priced.rate, iv_for, futures_ratio=ratio)
    up_iv = payoff_today(b, [spot], tau, priced.rate, iv_for, iv_shift=0.01, futures_ratio=ratio)
    later = payoff_today(b, [spot], tau, priced.rate, iv_for, futures_ratio=ratio, days_ahead=min(1.0, left))
    _, ml = extremes(b)
    delta = ((x[3] - x[1]) / 2.0 + (x[4] - x[0]) / 4.0) / 2.0
    gamma = ((x[3] + x[1] - 2 * x[2]) / 2.0 + (x[4] + x[0] - 2 * x[2]) / 8.0) / 2.0
    return Profile(delta=float(delta), vega=float(up_iv[0] - now[0]), gamma=float(gamma), theta=float(later[0] - now[0]),
                   defined_risk=bool(math.isfinite(ml) and ml > -1e6), net_premium=float(b.net_premium()),
                   max_loss=float(ml) if math.isfinite(ml) else None)


@dataclass
class Fit:
    score: float
    reasons: list = field(default_factory=list)     # (points, text), largest first

    def add(self, points: float, text: str) -> None:
        if abs(points) >= 0.005:
            self.score += points
            self.reasons.append((round(points, 3), text))


def _session_left(now: datetime, cfg: Settings) -> float:
    """Minutes left in today's session (0 when closed)."""
    open_dt, close_dt = session_bounds(now.date(), cfg)
    if now < open_dt:
        return (close_dt - open_dt).total_seconds() / 60.0
    return max((close_dt - now).total_seconds() / 60.0, 0.0)


def fit(p: Profile, s: Situation, family: str, sessions_left: int, minutes_left: float) -> Fit:
    """How well a strategy's exposures suit the situation: 0.5 is neutral, each reason moves it."""
    f = Fit(0.5)
    d, v, g = p.direction, p.volatility, p.big_move
    # Direction.
    if s.directional:
        k = min(abs(s.trend_z) / 2.0, 1.0) if finite(s.trend_z) else 0.5
        word = "up" if s.trend > 0 else "down"
        pts = 0.35 * k * s.trend * d
        if pts > 0:
            f.add(pts, f"leans with the trend {word}")
        else:
            f.add(pts, f"leans against the trend {word}")
        if abs(d) < 0.3 and (g < 0 or v < 0):
            f.add(-0.2 * k, "a trending market can run through a range trade")
    else:
        f.add(-0.2 * abs(d), "no clear trend for a directional bet")
        if s.regime == "calm" and g < 0:
            f.add(-0.1 * g, "sideways, calm market suits a range trade")
    # IV against its forecast.
    if finite(s.iv_gap):
        gap = max(min(s.iv_gap / 0.03, 1.0), -1.0)
        pts = -0.3 * gap * v
        if s.iv_verdict == "rich":
            f.add(pts, f"IV {s.iv_gap * 100:+.1f} points over its forecast " + ("favours selling volatility" if v < 0 else "makes options dear to buy"))
        elif s.iv_verdict == "cheap":
            f.add(pts, f"IV {s.iv_gap * 100:+.1f} points under its forecast " + ("favours buying volatility" if v > 0 else "pays little to sell"))
    # Regime.
    if s.regime == "stressed":
        if not p.defined_risk:
            f.add(-0.25, "stressed market: open risk")
        if v > 0:
            f.add(0.1 * v, "stressed market: long volatility")
    elif s.regime == "calm" and g > 0:
        f.add(-0.1 * g, "calm market: moves may be too small to pay for a long-gamma trade")
    # Chain walls.
    if g < 0 and abs(d) < 0.3 and finite(s.call_wall):
        if s.inside_range:
            f.add(0.05, f"spot inside the put wall {s.put_wall:,.0f} and wall {s.call_wall:,.0f}")
        else:
            f.add(-0.1, "spot outside the put wall and wall")
    # Event ahead.
    if s.event:
        if not p.defined_risk:
            f.add(-0.3, f"open risk before {s.event}")
        if v > 0:
            if s.iv_verdict == "rich":
                f.add(-0.15, f"{s.event} ahead with IV already high: the IV crush after it hurts")
            else:
                f.add(0.1, f"{s.event} ahead with IV not yet high: a move either way can pay")
    # Shocks.
    if s.sharp_fall:
        if s.iv_spiked:
            if v > 0:
                f.add(-0.15, "after a sharp fall IV has already spiked: buying pays for the fear")
        elif d < 0:
            f.add(0.15 * -d, "sharp fall with IV not yet spiked")
        if d > 0 and not p.defined_risk:
            f.add(-0.15, "open risk on the long side after a sharp fall")
    # Time: days to expiry and the session clock.
    if sessions_left <= 1:
        if g < 0 and not p.defined_risk:
            f.add(-0.15, "expiry is close: open short gamma swings hard")
        if p.theta < 0 and p.net_premium < 0:
            f.add(-0.1, "expiry is close: bought time value melts fast")
    elif sessions_left >= 4 and p.theta > 0 and g < 0:
        f.add(-0.03, "several sessions to expiry: time decay is slow yet")
    if family == "buying" and minutes_left < LATE_MINUTES:
        f.add(-0.3, f"only {minutes_left:.0f} minutes of the session left for an intraday buy")
    # Risk.
    if not p.defined_risk:
        f.add(-0.1, "open risk: the loss is not capped")
    f.score = min(max(f.score, 0.0), 1.0)
    f.reasons.sort(key=lambda r: -abs(r[0]))
    return f


@dataclass
class Suggestion:
    key: str
    title: str
    family: str
    outlook: str
    about: str
    fit: float
    score: float
    take: bool | None
    reasons: list
    numbers: dict
    exposure: dict
    same_as: list = field(default_factory=list)
    blocked: list = field(default_factory=list)
    evaluated: bool = False
    expected_pct: float | None = None   # the history-trained ranker's expected result, % of capital


def _same_payoff(b1: StrategyBuild, b2: StrategyBuild, spot: float) -> bool:
    grid = np.linspace(spot * 0.85, spot * 1.15, 61)
    a, c = payoff_at_expiry(b1, grid), payoff_at_expiry(b2, grid)
    tol = 0.02 * max(float(np.max(np.abs(a))), float(np.max(np.abs(c))), 1.0)
    return bool(np.max(np.abs(a - c)) <= tol)


def suggest(priced: PricedChain, bars, now: datetime | None = None, events=(), news=(), cfg: Settings = DEFAULT,
            templates: dict | None = None, book: dict | None = None, top: int = TOP, evaluate: int = EVALUATE,
            paths: int = 400, forecast: float | None = None, regime=None, rules: PickerRules | None = None,
            fall_table=None, premium_model=None, ranker=None, today: dict | None = None) -> dict:
    """The best `top` strategies now across the whole library, both sides, with the no-trade verdict.

    Rank: fit plus tanh of the evaluator's edge (expected value after costs per unit of tail loss), as the trade
    generator weighs them. A hard-rule breach (loss limits, margin, the event blackout) puts a strategy behind
    every other; the evaluator's own take or skip is kept but does not gate (see the module notes).

    With the history-trained ranker (`ranker`: None loads optionselling/trained/ranker.json for the stored Nifty
    history when its validation allows, False turns it off) the six core credit trades it expects to make money
    lead, in its order, and it decides standing aside; `today` is the session's open, high and low so far."""
    from .evaluator import EvaluatorSettings, evaluate_entry

    now = localize(now or priced.now, cfg)
    templates = templates or {}
    s = situation(priced, bars, now, events, forecast=forecast, regime=regime, rules=rules, cfg=cfg, news=news)
    sessions_left = sessions_to_expiry(priced)
    minutes_left = _session_left(now, cfg)

    rows = []
    for key, default in FULL_LIBRARY.items():
        template, units = templates.get(key, (default, 1))
        expiry = pick_expiry(priced, template.expiry_rule) if template.expiry_rule else priced.nearest_expiry()
        try:
            b = build(template, priced, expiry or priced.nearest_expiry(), units=units, cfg=cfg)
            p = profile(b, priced, *holding_view(template.family, sessions_left, s.forecast))
        except (ValueError, KeyError):
            continue
        rows.append((key, template, b, p, fit(p, s, template.family, sessions_left, minutes_left)))
    rows.sort(key=lambda r: -r[4].score)

    # One of each payoff: the best-fitting name keeps the place, the others are listed with it.
    kept, same = [], {}
    for r in rows:
        twin = next((k for k in kept if _same_payoff(k[2], r[2], priced.frame.spot)), None)
        if twin is None:
            kept.append(r)
            same[r[0]] = []
        else:
            same[twin[0]].append(r[1].title)

    expected = _model_expectations(rows, priced, bars, now, events, sessions_left, cfg, ranker, today)
    if expected:
        order = [k for k in expected if not k.startswith("_")]   # the model's own order breaks ties
        kept.sort(key=lambda r: (r[0] not in expected or expected[r[0]] <= expected["_min_edge"],
                                 -round(expected.get(r[0], 0.0), 6), order.index(r[0]) if r[0] in order else 99))

    if bars and evaluate:
        from .fall_response import fall_table_cached
        from .premium_model import trained_premium_model

        fall_table = fall_table if fall_table is not None else fall_table_cached(bars)
        premium_model = premium_model if premium_model is not None else trained_premium_model(bars)
    out = []
    for i, (key, template, b, p, f) in enumerate(kept):
        numbers, take, blocked, notes = {}, None, [], []
        score = f.score
        if i < evaluate and bars:
            try:
                v = evaluate_entry(b, priced, bars, now, "intraday", cfg, EvaluatorSettings(paths=paths),
                                   regime=s.regime, events=events, book=book, news=news, fall_table=fall_table,
                                   premium_model=premium_model)
            except (ValueError, KeyError) as err:
                blocked = [str(err)]
            else:
                n = v.numbers
                edge = n["expected_value"] / max(abs(n["tail_loss"]), 1.0)
                take, blocked = bool(v.take), list(v.breaches)
                numbers = {k: n.get(k) for k in ("prob_profit", "expected_value", "tail_loss", "margin_used",
                                                  "max_profit", "max_loss", "costs")}
                numbers["edge"] = edge
                score = f.score + EVALUATOR_WEIGHT * math.tanh(edge)
                ev = n["expected_value"]
                notes.append({"points": round(EVALUATOR_WEIGHT * math.tanh(edge), 3),
                              "text": f"simulated: {n['prob_profit'] * 100:.0f}% chance of profit, expected "
                                      f"{'+' if ev >= 0 else '−'}\u2060₹{abs(ev):,.0f} after costs"})
        outlook, about = STRATEGY_INFO.get(key, ("neutral", ""))
        reasons = [{"points": pts, "text": text} for pts, text in f.reasons[:5]] + notes
        model_pct = expected[key] * 100 if expected and key in expected else None
        reasons += [{"points": None, "text": f"blocked: {x}"} for x in blocked]
        out.append(Suggestion(
            key=key, title=template.title, family=template.family, outlook=outlook, about=about,
            fit=round(f.score, 3), score=round(score, 3), take=take, reasons=reasons, numbers=numbers,
            exposure={"direction": round(p.direction, 2), "volatility": round(p.volatility, 2),
                      "big_move": round(p.big_move, 2), "theta": round(p.theta, 0),
                      "defined_risk": p.defined_risk, "net_premium": round(p.net_premium, 0)},
            same_as=same.get(key, []), blocked=blocked, evaluated=bool(numbers),
            expected_pct=None if model_pct is None else round(model_pct, 2)))

    if expected:
        edge = expected["_min_edge"] * 100
        out.sort(key=lambda x: (bool(x.blocked), not (x.expected_pct is not None and x.expected_pct > edge),
                                -round(expected.get(x.key, 0.0), 6), order.index(x.key) if x.key in order else 99,
                                not x.evaluated, -x.score))
    else:
        out.sort(key=lambda x: (bool(x.blocked), not x.evaluated, -x.score))

    # Standing aside: the picker's no-trade case on both sides, a headline, or no front-runner worth it.
    aside = []
    side_scores = {}
    for side in ("selling", "buying"):
        nt = next((c for c in candidates_for(s, side) if c.key == NO_TRADE), None)
        side_scores[side] = nt.score if nt else 0.0
        if nt and nt.score >= 0.7:
            aside.append(f"{side}: {nt.reasons[0]}")
    no_trade_score = min(side_scores.values()) if side_scores else 0.0
    if s.headline:
        no_trade_score = 1.0
        aside.insert(0, f"major headline: {s.headline[:80]}")
    usable = [x for x in out if x.evaluated and not x.blocked]
    nothing_pays = False
    if expected:
        edge = expected["_min_edge"] * 100
        liked = [x for x in out if x.expected_pct is not None and x.expected_pct > edge]
        if not liked:
            nothing_pays = True
            aside.append("the history-trained model expects none of the six core credit trades to make money now")
        elif all(x.blocked for x in liked):
            nothing_pays = True
            aside.append("every trade the history-trained model likes breaks a hard rule")
    elif out and not usable:
        nothing_pays = True
        aside.append("every front-runner breaks a hard rule")
    elif usable and all((x.numbers.get("expected_value") or 0) <= 0 for x in usable):
        nothing_pays = True
        aside.append("no front-runner has a positive expected value after costs")
    if nothing_pays:
        no_trade_score = max(no_trade_score, 0.9)
    best = out[0] if out else None
    if expected:   # the model's gate is what was validated; the picker's own no-trade case is shown, not used
        stand_aside = bool(best is None or nothing_pays or s.headline)
    else:
        stand_aside = bool(best is None or nothing_pays or s.headline or no_trade_score >= best.score)

    return {
        "at": now.isoformat(timespec="minutes"),
        "situation": asdict(s),
        "time": {"sessions_to_expiry": sessions_left, "minutes_left": round(minutes_left)},
        "no_trade": {"best": stand_aside, "score": round(no_trade_score, 3), "reasons": aside},
        "top": [asdict(x) for x in out[:top]],
        "next": [{"key": x.key, "title": x.title, "family": x.family, "score": x.score} for x in out[top:top + 5]],
        "considered": len(rows),
        "shown_once": sum(len(v) for v in same.values()),
        "evaluated": sum(1 for x in out if x.evaluated),
        "ranked_by": "model" if expected else "rules",
        "model": _model_info() if expected else None,
    }


def _model_expectations(rows, priced, bars, now, events, sessions_left, cfg, ranker, today) -> dict:
    """{key: expected result as a share of capital} for the core credit trades among `rows` in the model's order
    (which breaks ties, as in its validation), plus "_min_edge";
    empty when there is no usable model, the history is not the stored Nifty history, the features cannot be
    formed, or the nearest expiry is today (the model learnt from trades opened at a close and held to the next
    weekly expiry)."""
    from .ranker import capital_of, live_features, strategy_features, trained_ranker
    from .volatility import is_real_history

    if ranker is False or not bars:
        return {}
    if ranker is None:
        if not is_real_history(bars):
            return {}
        ranker = trained_ranker()
    expiry = priced.nearest_expiry()
    if ranker is None or expiry is None or expiry <= now.date():
        return {}
    feats = live_features(bars, priced.frame.spot, priced.frame.vix, now, expiry, sessions_left, events, today)
    if feats is None:
        return {}
    model_rows = []
    for key, template, b, _, _ in sorted(rows, key=lambda r: ranker.keys.index(r[0]) if r[0] in ranker.keys else 99):
        if key not in ranker.keys or b.expiry != expiry:
            continue
        p = profile(b, priced, *holding_view(template.family, sessions_left, feats["rv20"]))
        capital = capital_of(b, priced.frame.spot, priced.taus[expiry], priced.rate, cfg)
        row = {"key": key, **{k: feats[k] for k in feats if not k.startswith("_")}}
        row.update(strategy_features(b, p, capital, template.family, priced.frame.spot))
        model_rows.append(row)
    if not model_rows:
        return {}
    pred = ranker.predict(model_rows)
    out = {r["key"]: float(v) for r, v in zip(model_rows, pred) if finite(float(v))}
    return dict(out, _min_edge=ranker.min_edge) if out else {}


def _model_info() -> dict:
    from .ranker import _TRAINED

    raw = _TRAINED.get("info") or {}
    sm = raw.get("samples") or {}
    val = raw.get("validation") or {}
    syn = val.get("synthetic") or {}
    real = val.get("real") or {}
    return {"trained_at": raw.get("trained_at"), "first_day": sm.get("first_day"), "last_day": sm.get("last_day"),
            "keys": list(sm.get("ranked") or ()), "years": syn.get("years"),
            "beats_rules_years": (syn.get("gate_beats_years") or {}).get("rules"),
            "beats_straddle_years": (syn.get("gate_beats_years") or {}).get("short_straddle"),
            "mean_per_sd": {k: (v or {}).get("mean_per_sd") for k, v in (syn.get("overall") or {}).items()},
            "real_mean_per_sd": {k: (v or {}).get("mean_per_sd") for k, v in (real.get("overall") or {}).items()},
            "real_days": ((real.get("overall") or {}).get("model_gate") or {}).get("days")}
