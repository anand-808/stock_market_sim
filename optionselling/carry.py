"""Step 23: carry trade decision (BTST and swing).

A BTST is bought in the last part of the session and exited the next morning; a swing
trade is held for 2 to 5 sessions. carry_decision() answers "carry or skip" near the close:

* Direction from the step 21 move signal when it is clear, otherwise from simple rules (how strong
  the close is within the day's range, with the recent trend).
* GapModel: historical overnight moves conditioned on regime, the strength of the close, a scheduled
  event the next day and a weekend or holiday break, relaxing the conditions when a bucket is thin.
  It gives the chances of a favourable gap, an adverse gap and a flat open.
* Expected value of holding one night, two nights, or until the target (paths that step through
  each open and close with the SL and target), after theta and costs, for ITM and
  ATM strikes on expiries with enough days left.
* Output: carry or skip, with strike, expiry, quantity, SL, target, the next-morning plan for each
  size of gap and the reasons.

Rules: no carry trade into a scheduled event unless allowed; no buy the day before expiry for a
multi-day hold (and keep the last days clear); weekends and holidays are counted in calendar days by
the pricing engine, and their gaps are drawn from long-break history; size is cut when VIX is high.
"""
from __future__ import annotations

import math
import random
from dataclasses import dataclass, field, replace
from datetime import date, datetime

import numpy as np

from .clock import market_zone, next_operating_day, session_bounds
from .config import DEFAULT, Settings
from .costs import CostModel
from .model import Kind, finite
from .pricing import PricedChain, holding_decay_cost, black_76_value
from .buyer import BuyerExitRules, RiskBook
from .strategies import DIRECT, STRIKE_STYLES, Leg, ExitRules, StrategyBuild

STRENGTH_EDGES = (1 / 3, 2 / 3)


def close_strength(bar: dict) -> float:
    """Where the close (or the latest price) sits between the day's low (0) and high (1)."""
    hi, lo = float(bar["high"]), float(bar["low"])
    return (float(bar["close"]) - lo) / (hi - lo) if hi > lo else 0.5


def strength_bin(strength: float) -> str:
    if strength < STRENGTH_EDGES[0]:
        return "weak"
    if strength > STRENGTH_EDGES[1]:
        return "strong"
    return "mid"


def cue_lean(gift_nifty: float | None, spot: float, us_change: float | None = None, band: float = 0.001) -> str | None:
    """Lean of the global cues at the decision: the GIFT Nifty against the spot, else the last
    US market close change. None when no cue is known."""
    if gift_nifty is not None and finite(gift_nifty) and spot > 0:
        markup = gift_nifty / spot - 1.0
        return "up" if markup > band else "down" if markup < -band else "flat"
    if us_change is not None and finite(us_change):
        return "up" if us_change > 5 * band else "down" if us_change < -5 * band else "flat"
    return None


def gap_exposed_opens(events, days) -> set[date]:
    """The opens (among `days`) a scheduled important event can move. An event after the close (an FOMC decision at
    23:30 IST) moves the next session's open; one before the open (election counting from 08:00) that day's open;
    one inside the session (RBI policy, the Budget) comes after the open, so no gap. Without a time: its own day."""
    import bisect

    ds = sorted({date.fromisoformat(str(d)[:10]) for d in days})
    out: set[date] = set()
    for e in events or ():
        if e.importance < 3:
            continue
        if e.at is None:
            out.add(e.day)
            continue
        if e.at >= DEFAULT.market_close:
            j = bisect.bisect_right(ds, e.day)
        elif e.at < DEFAULT.market_open:
            j = bisect.bisect_left(ds, e.day)
        else:
            continue
        if j < len(ds):
            out.add(ds[j])
    return out


class GapModel:
    """Overnight gaps (log open over previous close) with their conditions."""

    def __init__(self, min_count: int = 15, recent: int | None = None, use_event: bool = True, use_cue: bool = True):
        self.min_count = min_count
        self.recent = recent     # draw from the last `recent` nights only (None: all); see trained gap.json
        self.use_event = use_event   # condition on event nights / the global cue (the trained file says which helped)
        self.use_cue = use_cue
        self.records: list[dict] = []

    def fit(self, bars, regimes: dict | None = None, events=(), holidays=frozenset(), cues: dict | None = None) -> "GapModel":
        """`cues` ({day: {"gift_nifty", "us_close"}}, optional) adds the cue lean at each close; the
        closing VIX is kept when the bars carry it, so gaps can be rescaled to today's VIX."""
        important = gap_exposed_opens(events, [b["day"] for b in bars])
        cues = cues or {}
        self.records = []
        prev_us = None
        for prev, cur in zip(bars, bars[1:]):
            d_prev, d_cur = date.fromisoformat(prev["day"]), date.fromisoformat(cur["day"])
            cue = cues.get(prev["day"]) or {}
            us = cue.get("us_close")
            us_change = math.log(us / prev_us) if us and prev_us else None
            prev_us = us or prev_us
            vix = prev.get("vix_close")
            self.records.append({
                "gap": math.log(cur["open"] / prev["close"]),
                "intraday": math.log(cur["close"] / cur["open"]),
                "regime": (regimes or {}).get(prev["day"], "calm"),
                "strength": strength_bin(close_strength(prev)),
                "event": d_cur in important,
                "long_break": (d_cur - d_prev).days > 1,
                "cue": cue_lean(cue.get("gift_nifty"), float(prev["close"]), us_change) if cue else None,
                "vix": float(vix) if vix else math.nan,
            })
        return self

    @property
    def n(self) -> int:
        return len(self.records)

    def conditional(self, regime: str = "calm", strength: str = "mid", event: bool = False,
                    long_break: bool = False, cue: str | None = None, calibrate: bool = True) -> tuple[np.ndarray, str]:
        """Gaps for the closest bucket with at least `min_count` records, widened by the track record's
        calibration unless `calibrate` is False."""
        recs, label = self.conditional_records(regime, strength, event, long_break, cue)
        gaps, label = self._calibrated(np.array([r["gap"] for r in recs]), label, calibrate)
        return gaps, label

    @staticmethod
    def _calibrated(gaps: np.ndarray, label: str, calibrate: bool) -> tuple[np.ndarray, str]:
        from .calibration import scale, widen

        s = scale("gap") if calibrate else 1.0
        if s != 1.0 and len(gaps):
            return widen(gaps, s), label + f", range ×{s:.2f} from the track record"
        return gaps, label

    def conditional_records(self, regime: str = "calm", strength: str = "mid", event: bool = False,
                            long_break: bool = False, cue: str | None = None,
                            regime_first: bool = False) -> tuple[list[dict], str]:
        """Records of the closest bucket with at least `min_count` of them. With `regime_first` the regime is
        the last condition to be relaxed (the overnight decision); otherwise the close strength is. A condition the
        model does not use (use_event, use_cue) is ignored."""
        if not self.use_event:
            event = False
        if not self.use_cue:
            cue = None
        layers = []
        if cue is not None:
            layers += [
                ("regime, cue, event, break", lambda r: r["regime"] == regime and r["cue"] == cue and r["event"] == event
                 and r["long_break"] == long_break),
                ("cue, event, break", lambda r: r["cue"] == cue and r["event"] == event and r["long_break"] == long_break),
            ]
        if regime_first:
            layers += [
                ("regime, close strength, event, break", lambda r: r["regime"] == regime and r["strength"] == strength
                 and r["event"] == event and r["long_break"] == long_break),
                ("regime, event, break", lambda r: r["regime"] == regime and r["event"] == event
                 and r["long_break"] == long_break),
                ("regime, break", lambda r: r["regime"] == regime and r["long_break"] == long_break),
                ("regime", lambda r: r["regime"] == regime),
            ]
        layers += [
            ("regime, close strength, event, break", lambda r: r["regime"] == regime and r["strength"] == strength
             and r["event"] == event and r["long_break"] == long_break),
            ("close strength, event, break", lambda r: r["strength"] == strength and r["event"] == event
             and r["long_break"] == long_break),
            ("close strength, break", lambda r: r["strength"] == strength and r["long_break"] == long_break),
            ("close strength", lambda r: r["strength"] == strength),
            ("all", lambda r: True),
        ]
        pool = self.records[-self.recent:] if self.recent else self.records
        if not self.use_event:
            pool = [{**r, "event": False} for r in pool]
        for label, keep in layers:
            recs = [r for r in pool if keep(r)]
            if len(recs) >= self.min_count or label == "all":
                return recs, label
        return [], "none"

    def scaled_sample(self, vix_now: float | None = None, calibrate: bool = True, **cond) -> tuple[np.ndarray, str]:
        """Conditioned gaps, each rescaled by today's VIX over the VIX at its own close when both are known, then
        widened by the track record's calibration unless `calibrate` is False."""
        recs, label = self.conditional_records(**cond)
        gaps = np.array([r["gap"] for r in recs])
        if vix_now is not None and finite(vix_now) and vix_now > 0 and len(recs):
            vix = np.array([r["vix"] for r in recs])
            ok = np.isfinite(vix) & (vix > 0)
            if ok.mean() >= 0.8:
                gaps = np.where(ok, gaps * vix_now / np.where(ok, vix, 1.0), gaps)
                label += ", scaled to today's VIX"
        return self._calibrated(gaps, label, calibrate)

    def probabilities(self, direction: int, threshold: float, **cond) -> dict:
        gaps, basis = self.conditional(**cond)   # calibrated
        if not len(gaps):
            return {"favourable": math.nan, "adverse": math.nan, "flat": math.nan, "n": 0, "basis": basis}
        signed = gaps * (direction or 1)
        fav, adv = float(np.mean(signed >= threshold)), float(np.mean(signed <= -threshold))
        return {"favourable": fav, "adverse": adv, "flat": 1.0 - fav - adv, "mean": float(np.mean(signed)),
                "sd": float(np.std(gaps)), "n": int(len(gaps)), "basis": basis}

    def intraday_moves(self) -> np.ndarray:
        return np.array([r["intraday"] for r in self.records])

    def all_gaps(self, calibrate: bool = True) -> np.ndarray:
        return self._calibrated(np.array([r["gap"] for r in self.records]), "", calibrate)[0]


# Nifty's index open is only a real auction price from the pre-open session NSE started in late 2010:
# before 2011 about 35-50% of opens equal the previous close, which would hide most overnight risk.
GAP_HISTORY_START = "2011-01-01"


def trained_gap_model(bars, min_count: int = 15, regimes: dict | None = None, events=(), holidays=frozenset(),
                      cues: dict | None = None) -> "GapModel | None":
    """The gap records trained on the real Nifty history (optionselling/trained/gap.json), plus the nights after
    its last day taken from `bars`; None when there is no trained file or `bars` is not real history."""
    from .volatility import is_real_history

    if not is_real_history(bars):
        return None
    from .trained import load_model_json

    raw = load_model_json("gap")
    if not raw:
        return None
    used = raw.get("conditions_used") or {}
    model = GapModel(min_count, raw.get("recent_nights"), bool(used.get("event")), bool(used.get("cue")))
    # Only the nights `bars` has reached: a history cut at an earlier day (the track record's replay) must not see
    # the gaps after it.
    last = str(bars[-1]["day"])[:10]
    model.records = [{**r, "vix": r["vix"] if r.get("vix") is not None else math.nan} for r in raw["records"]
                     if str(r["day"])[:10] <= last]
    newer = [b for b in bars if b["day"] >= raw["records_last_day"]]
    if len(newer) >= 2:
        model.records += GapModel(min_count).fit(newer, regimes, events, holidays, cues).records
    return model


def gap_model_for(bars, regimes: dict | None = None, events=(), holidays=frozenset(), cues: dict | None = None,
                  min_count: int = 15) -> "GapModel":
    """The trained gap model on the real history, otherwise a fit on `bars` (from 2011 for real history)."""
    trained = trained_gap_model(bars, min_count, regimes, events, holidays, cues)
    if trained is not None:
        return trained
    from .volatility import is_real_history

    if is_real_history(bars):
        bars = [b for b in bars if b["day"] >= GAP_HISTORY_START] or bars
    return GapModel(min_count).fit(bars, regimes, events, holidays, cues)


_GAP_CACHE: dict = {}


def gap_model_cached(bars, regimes: dict | None = None) -> GapModel:
    """Gap model for a history, reused while the same bars list is passed again."""
    key = (id(bars), len(bars), bars[-1]["day"] if bars else None)
    model = _GAP_CACHE.get(key)
    if model is None:
        model = gap_model_for(bars, regimes)
        if len(_GAP_CACHE) > 16:
            _GAP_CACHE.clear()
        _GAP_CACHE[key] = model
    return model


@dataclass(frozen=True)
class CarryRules:
    max_sessions: int = 1                 # 1 = BTST; 2 to 5 = swing trade
    direction_min_strength: float = 0.65  # close strength for a bullish read (1 - this for bearish)
    allow_event: bool = False
    min_days_after_hold: float = 2.0      # keep the last days before expiry clear
    max_decay_share: float = 0.5          # decay over the hold against the expected favourable move value
    min_ev_points: float = 0.0
    vix_high: float = 18.0
    high_vix_size_factor: float = 0.5
    gap_threshold_pct: float = 0.25       # favourable / adverse boundary for the next-morning plan
    flat_wait_minutes: int = 20
    premium_sl_pct: float = 0.35
    target_r: float = 1.0
    styles: tuple = ("itm", "atm")
    default_units: int = 1
    paths: int = 1500
    seed: int = 7

    @property
    def holding(self) -> str:
        return "btst" if self.max_sessions <= 1 else "swing"


@dataclass
class CarryDecision:
    carry: bool
    holding: str
    direction: int = 0
    kind: str | None = None
    strike: float | None = None
    expiry: date | None = None
    units: int = 0
    premium: float | None = None
    sl_gd: float | None = None
    target_gd: float | None = None
    ev: dict = field(default_factory=dict)
    gap_odds: dict = field(default_factory=dict)
    morning_plan: list = field(default_factory=list)
    size_factor: float = 1.0
    build: StrategyBuild | None = None
    buyer_rules: BuyerExitRules | None = None
    candidates: list = field(default_factory=list)
    reasons: list = field(default_factory=list)

    def summary(self) -> dict:
        out = {k: v for k, v in self.__dict__.items() if k not in ("build", "buyer_rules")}
        out["expiry"] = self.expiry.isoformat() if self.expiry else None
        return out


def _skip(rules: CarryRules, reasons: list[str], **extra) -> CarryDecision:
    return CarryDecision(False, rules.holding, reasons=reasons, **extra)


def _carry_ev(kind: Kind, strike: float, spot: float, ratio: float, tau: float, iv: float, rate: float, premium: float,
              cost_points: float, first_gaps: np.ndarray, later_gaps: np.ndarray, intraday: np.ndarray,
              first_night_days: float, sessions: int, sl_pct: float, target_r: float, paths: int, seed: int) -> dict:
    """Expected value per option (price points, after theta and costs) of holding one night, two
    nights, or until the target within `sessions` sessions, from bootstrapped gaps and intraday moves."""
    need = premium + cost_points

    def value(s, t):
        return black_76_value(s * ratio, strike, max(t, 0.0), iv, rate, kind)

    t1 = tau - first_night_days / 365.0
    one = float(np.mean([value(spot * math.exp(g), t1) for g in first_gaps])) - need
    rng = random.Random(seed)
    target_value = premium * (1 + sl_pct * target_r)
    sl_value = premium * (1 - sl_pct)
    two_vals, target_vals = [], []
    for _ in range(paths):
        s = spot * math.exp(rng.choice(first_gaps))
        t = t1
        # two nights: first open, through the session, second open
        s2 = s * math.exp(rng.choice(intraday)) * math.exp(rng.choice(later_gaps))
        two_vals.append(value(s2, t - 1.0 / 365.0))
        # until the target: check at each open and each close
        out = None
        for k in range(sessions):
            if k > 0:
                s *= math.exp(rng.choice(later_gaps))
                t -= 18.0 / 24.0 / 365.0
            v = value(s, t)
            if v >= target_value or v <= sl_value:
                out = v
                break
            s *= math.exp(rng.choice(intraday))
            t -= 6.25 / 24.0 / 365.0
            v = value(s, t)
            if v >= target_value or v <= sl_value or k == sessions - 1:
                out = v
                break
        target_vals.append(out)
    return {"one_night": one, "two_nights": float(np.mean(two_vals)) - need,
            "until_target": float(np.mean(target_vals)) - need}


def carry_decision(priced: PricedChain, bars: list[dict], today: dict, now: datetime, cfg: Settings = DEFAULT,
                   rules: CarryRules | None = None, signal: dict | None = None, gap_model: GapModel | None = None,
                   regimes: dict | None = None, events=(), holidays=frozenset(), risk: RiskBook | None = None,
                   costs: CostModel | None = None) -> CarryDecision:
    """Carry or skip near the close, with strike, expiry, quantity, SL, target and next-morning plan."""
    rules = rules or CarryRules()
    costs = costs or CostModel.from_settings(cfg)
    reasons: list[str] = []
    spot = priced.frame.spot
    strength = close_strength(today)

    # Direction: the step 21 signal when clear, otherwise the close and the trend.
    if signal and signal.get("signal") in ("up", "down"):
        direction = 1 if signal["signal"] == "up" else -1
        reasons.append(f"move signal {signal['signal']} (P up {signal.get('p_up', math.nan):.2f}, "
                       f"P down {signal.get('p_down', math.nan):.2f})")
    else:
        trend = math.log(spot / bars[-5]["close"]) if len(bars) >= 5 else 0.0
        if strength >= rules.direction_min_strength and trend >= 0:
            direction = 1
        elif strength <= 1 - rules.direction_min_strength and trend <= 0:
            direction = -1
        else:
            return _skip(rules, [f"no clear direction: close strength {strength:.2f}, 5-day trend {trend * 100:+.2f}%"])
        reasons.append(f"close strength {strength:.2f} with a 5-day trend of {trend * 100:+.2f}%")

    # Event and calendar rules.
    nxt = next_operating_day(now.date(), holidays)
    last_day = nxt
    for _ in range(rules.max_sessions - 1):
        last_day = next_operating_day(last_day, holidays)
    # Events from now to the close of the last session held, by their time: an FOMC decision tonight (23:30 IST, dated
    # today) counts; one already past does not. An event without a time is taken at the open.
    window_end = session_bounds(last_day, cfg)[1]
    ahead = [e for e in events or () if e.importance >= 3
             and now < datetime.combine(e.day, e.at or cfg.market_open, market_zone(cfg)) <= window_end]
    if ahead and not rules.allow_event:
        return _skip(rules, reasons + [f"scheduled event ahead: {ahead[0].title} on {ahead[0].day}"], direction=direction)
    long_break = (nxt - now.date()).days > 1
    if long_break:
        reasons.append(f"{(nxt - now.date()).days - 1} non-operating day(s) ahead: theta is counted in calendar "
                       "days and the gap is drawn from long-break history")

    gm = gap_model or gap_model_for(bars, regimes, events, holidays)
    if gm.n < 20:
        return _skip(rules, reasons + ["not enough history for the gap model"], direction=direction)
    regime = (regimes or {}).get(bars[-1]["day"], "calm") if bars else "calm"
    cond = {"regime": regime, "strength": strength_bin(strength),
            "event": nxt in gap_exposed_opens(ahead, [now.date(), nxt]), "long_break": long_break}
    first_gaps, basis = gm.conditional(**cond)
    threshold = rules.gap_threshold_pct / 100.0
    odds = gm.probabilities(direction, threshold, **cond)
    reasons.append(f"gap odds from {odds['n']} nights ({basis}): favourable {odds['favourable'] * 100:.0f}%, "
                   f"adverse {odds['adverse'] * 100:.0f}%, flat {odds['flat'] * 100:.0f}%")

    open_next = session_bounds(nxt, cfg)[0]
    first_night_days = max((open_next - now).total_seconds() / 86400.0, 0.0)
    hold_days = first_night_days + (rules.max_sessions - 1)
    kind = Kind.UPPER if direction > 0 else Kind.LOWER
    mult = cfg.unit_multiple
    exp_gap = float(np.mean(np.abs(first_gaps))) * spot
    candidates = []
    for expiry in [h for h in priced.expiries() if priced.taus[h] > 0]:
        days_left = priced.taus[expiry] * 365.0
        if days_left < hold_days + rules.min_days_after_hold:
            continue
        ratio = priced.futures[expiry] / spot
        for style in rules.styles:
            row = priced.nearest_delta(expiry, kind, direction * STRIKE_STYLES[style])
            if row is None or row.sens is None:
                continue
            premium = row.row.ask if finite(row.row.ask) and row.row.ask > 0 else row.market_value
            if risk is not None and premium * mult > risk.limits.max_premium_per_trade:
                continue  # a single unit would already break the per-trade premium maximum
            iv = row.iv if finite(row.iv) else row.curve_iv
            cost_points = 2 * costs.order_cost(premium, mult) / mult + 2 * costs.slippage_points
            decay = holding_decay_cost(kind, row.strike, priced.futures[expiry], priced.taus[expiry], iv, priced.rate,
                                       hold_days)
            move_value = abs(row.sens.delta) * exp_gap
            share = decay / move_value if move_value > 0 else math.inf
            ev = _carry_ev(kind, row.strike, spot, ratio, priced.taus[expiry], iv, priced.rate, premium, cost_points,
                           first_gaps, gm.all_gaps(), gm.intraday_moves(), first_night_days, rules.max_sessions,
                           rules.premium_sl_pct, rules.target_r, rules.paths, rules.seed)
            candidates.append({"style": style, "expiry": expiry, "strike": row.strike, "premium": premium, "iv": iv,
                               "cost_points": cost_points, "decay": decay, "decay_share": share, "ev": ev,
                               "delta": row.sens.delta})
    if not candidates:
        why = "no expiry leaves enough days after the hold"
        if risk is not None:
            why += ", or every candidate's premium is above the per-trade maximum"
        return _skip(rules, reasons + [why], direction=direction)
    usable = [c for c in candidates if c["decay_share"] <= rules.max_decay_share]
    if not usable:
        return _skip(rules, reasons + ["theta over the hold is too large against the expected move"],
                     direction=direction, candidates=candidates)
    key = "one_night" if rules.max_sessions <= 1 else "until_target"
    best = max(usable, key=lambda c: c["ev"][key])
    if best["ev"][key] <= rules.min_ev_points:
        return _skip(rules, reasons + [f"expected value after theta and costs is {best['ev'][key]:,.1f} points per option"],
                     direction=direction, candidates=candidates, ev=best["ev"], gap_odds=odds)

    comp = Leg(kind, best["strike"], best["expiry"], DIRECT, 1, best["premium"], best["iv"])
    one = StrategyBuild("carry_trade", f"{rules.holding.title()} futures {'upper' if direction > 0 else 'lower'}", [comp],
                        mult, ExitRules(rules.premium_sl_pct, rules.premium_sl_pct * rules.target_r, 15), True,
                        spot, priced.futures[best["expiry"]], now)
    size_factor = rules.high_vix_size_factor if finite(priced.frame.vix) and priced.frame.vix >= rules.vix_high else 1.0
    if size_factor < 1:
        reasons.append(f"VIX {priced.frame.vix:.1f} is high: premiums are expensive, size cut to {size_factor:.0%}")
    if risk is not None:
        unit_premium = best["premium"] * mult
        lim = risk.limits
        units = min(risk.max_units(one, rules.holding, rules.premium_sl_pct),
                    int(lim.max_premium_per_trade // unit_premium),
                    int(max(lim.max_premium_per_day - risk.premium_used(now), 0.0) // unit_premium),
                    int(max(lim.max_premium_per_week - risk.premium_used(now, week=True), 0.0) // unit_premium))
    else:
        units = rules.default_units
    units = int(units * size_factor)
    if units < 1:
        return _skip(rules, reasons + ["size rounds to zero under the risk cap (a gap can cost the full premium)"],
                     direction=direction, candidates=candidates, ev=best["ev"], gap_odds=odds)
    b = replace(one, legs=[replace(comp, units=units)])
    paid = best["premium"] * units * mult
    risk_r = rules.premium_sl_pct * paid
    pct = rules.gap_threshold_pct
    plan = [
        {"gap": f"favourable, {pct:.2f}% or more", "chance": odds["favourable"],
         "action": "book half at the open, move SL to cost and trail the rest" if units >= 2
         else "exit at the target if the open reaches it, otherwise move SL to cost and trail"},
        {"gap": "flat", "chance": odds["flat"],
         "action": f"hold {rules.flat_wait_minutes} minutes; exit if it has not moved in the expected direction"},
        {"gap": f"adverse, {pct:.2f}% or more", "chance": odds["adverse"],
         "action": "exit in the first 15 to 30 minutes; an SL that gapped through fills at the open"},
    ]
    buyer_rules = BuyerExitRules(
        premium_sl_pct=rules.premium_sl_pct, book_at_r=rules.target_r,
        gap_plan="exit_early" if rules.max_sessions <= 1 else "hold_for_target",
        gap_exit_minutes=rules.flat_wait_minutes, time_stop_sessions=rules.max_sessions + 1,
        decay_vs_profit_fraction=0.5,
    )
    reasons.append(f"{best['style']} strike {best['strike']:,.0f} on {best['expiry']}: expected value "
                   f"{best['ev'][key]:+,.1f} points per option, theta {best['decay']:.1f} points over the hold")
    return CarryDecision(
        carry=True, holding=rules.holding, direction=direction, kind=kind.value, strike=best["strike"],
        expiry=best["expiry"], units=units, premium=best["premium"], sl_gd=-risk_r, target_gd=rules.target_r * risk_r,
        ev=best["ev"], gap_odds=odds, morning_plan=plan, size_factor=size_factor, build=b,
        buyer_rules=buyer_rules, candidates=candidates, reasons=reasons,
    )


# --------------------------------------------------------------------------------------------
# Backtest builders (step 10 harness): the carry rule and the baseline it has to beat
# --------------------------------------------------------------------------------------------

EVERY_CLOSE_RULES = BuyerExitRules(gap_plan="exit_early", gap_exit_minutes=20, time_stop_sessions=2,
                                         decay_vs_profit_fraction=0.5)


def carry_rule_builder(cfg: Settings = DEFAULT, rules: CarryRules | None = None, warmup: int = 30, refit_every: int = 20,
                       signal_for=None):
    """Harness builder that carries only when carry_decision says so. `signal_for(priced, ctx)` can
    supply a step 21 move signal; without it the direction comes from the close and the trend."""
    from .volatility import rule_regime

    rules = rules or CarryRules(paths=400)

    def builder(priced, ctx):
        bars = ctx["bars"]
        if len(bars) < warmup:
            return "warming up"
        if ctx.get("_gap_at", -10 ** 6) + refit_every <= len(bars):
            ctx["_regimes"] = rule_regime(bars)
            ctx["_gap"] = gap_model_for(bars, ctx["_regimes"], ctx.get("events", ()), ctx.get("holidays", frozenset()))
            ctx["_gap_at"] = len(bars)
        signal = signal_for(priced, ctx) if signal_for is not None else None
        sim = ctx.get("sim")
        d = carry_decision(priced, bars, ctx["today"], ctx["ts"], cfg, rules, signal=signal, gap_model=ctx["_gap"],
                           regimes=ctx["_regimes"], events=ctx.get("events", ()), holidays=ctx.get("holidays", frozenset()),
                           risk=sim.risk if sim is not None else None)
        ctx["last_carry"] = d
        if not d.carry:
            return d.reasons[-1]
        return {"build": d.build, "holding": d.holding, "buyer_rules": d.buyer_rules}

    return builder


def every_close_builder(cfg: Settings = DEFAULT, warmup: int = 30, holding: str = "btst"):
    """Baseline: buy a ATM option at every close in the direction of the day's move."""
    from .strategies import BUYING_LIBRARY, build, pick_expiry, with_holding

    def builder(priced, ctx):
        if len(ctx["bars"]) < warmup:
            return "warming up"
        t = ctx["today"]
        key = "long_call" if t["close"] >= t["open"] else "long_put"
        template = with_holding(BUYING_LIBRARY[key], holding)
        expiry = pick_expiry(priced, template.expiry_rule)
        return {"build": build(template, priced, expiry, fill="touch", cfg=cfg), "holding": holding,
                "buyer_rules": EVERY_CLOSE_RULES}

    return builder
