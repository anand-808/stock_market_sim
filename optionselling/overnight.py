"""Step 14: overnight (BTST) decision.

Shortly before the close, every trade that would be held overnight gets a plan for the night:

* sold (selling) trades: hold, hedge (add a protective leg beyond an issued strike) or exit;
* bought trades: hold, book part or exit.

Inputs: gap risk from the gap distribution model (historical overnight moves conditioned on regime, the
strength of the close, a scheduled event in the next session, a weekend or holiday break and the lean of
the global cues, GIFT Nifty and US market close), rescaled to today's VIX; VIX level and change; the next
session's event calendar; current P and L; margin; and time to expiry.

How: the trade is revalued at the next open for every gap in the conditioned sample. The spot moves by
the gap, the expiry is a night nearer (theta is counted in calendar time, so weekends weigh more),
IV rises after a fall and falls after a passed event. Sellers compare the premium kept by holding (the
mean change, theta included) with the tail loss of a gap and the chance of gapping through the
SL, which cannot protect a trade while the market is shut. Buyers compare the cost of one more night
(theta and lost IV) with the chance and size of a favourable gap; their loss is capped at the premium
by construction.
"""
from __future__ import annotations

import math
from dataclasses import asdict, dataclass, field
from datetime import datetime, time, timedelta

import numpy as np

from .carry import GapModel, close_strength, cue_lean, strength_bin
from .clock import market_zone, next_operating_day, session_bounds, tau_years
from .config import DEFAULT, Settings
from .costs import CostModel
from .model import Kind, finite
from .pricing import PricedChain, black_76_value, black_76_value_array
from .buyer import CARRY_HOLDINGS
from .strategies import DIRECT, INVERSE, Leg

ACTIONS = {"selling": ("hold", "hedge", "exit"), "buying": ("hold", "book_part", "exit")}


@dataclass(frozen=True)
class OvernightRules:
    decide_at: time = time(15, 10)        # decision time, before the pre-close
    tail_q: float = 0.05                  # tail loss = mean of the worst 5 percent of gaps
    # Sellers
    max_through_sl: float = 0.20       # chance of a gap straight through the SL
    tail_sl_multiple: float = 2.0      # tail loss allowed, in units of the planned loss at SL
    min_hold_ev: float = 0.0              # premium kept by holding (mean change) must reach this
    no_naked_hold_into_event: bool = True # a major event next session: hedge or exit
    hedge_steps: int = 4                 # protective leg this many strikes beyond the issued strike
    vix_jump_points: float = 3.0           # VIX up this much today halves the SL-gap allowance
    max_margin_share: float = 0.5       # open margin over capital above this: no naked hold
    # Buyers
    buyer_min_ev: float = 0.0
    book_fraction: float = 0.5
    min_fav_prob: float = 0.35
    favourable_pct: float = 0.25          # a gap counts as favourable beyond this many percent
    # Revaluation
    iv_rise_per_pct_fall: float = 0.005   # IV up half a point for each percent the spot gaps down
    night_iv_drop: float = 0.002          # IV lost on an ordinary night
    event_iv_drop: float = 0.02           # IV lost after a major event that has passed
    cue_band: float = 0.001
    min_records: int = 15

    def __post_init__(self) -> None:
        if not 0 < self.tail_q < 0.5:
            raise ValueError("tail_q must be between 0 and 0.5")
        if not 0 < self.book_fraction < 1:
            raise ValueError("book_fraction must be between 0 and 1")


@dataclass
class OvernightDecision:
    trade_id: str
    side: str
    action: str
    reasons: list
    numbers: dict = field(default_factory=dict)
    hedge: list = field(default_factory=list)      # legs to add for an hedge
    book_fraction: float = 0.0

    def summary(self) -> dict:
        out = asdict(self)
        out["hedge"] = [c.to_dict() for c in self.hedge]
        return out


# --------------------------------------------------------------------------------------------
# Revaluation at the next open
# --------------------------------------------------------------------------------------------


def next_open(now: datetime, cfg: Settings = DEFAULT, holidays=frozenset()) -> datetime:
    day = next_operating_day(now.date(), holidays)
    return session_bounds(day, cfg)[0] + timedelta(minutes=cfg.post_open_minutes)


def _tau(c, priced: PricedChain, now: datetime, cfg: Settings) -> float:
    return priced.taus[c.expiry] if c.expiry in priced.taus else tau_years(now, c.expiry, cfg)


def _iv(c, priced: PricedChain) -> float:
    iv = priced.current_iv(c.expiry, c.strike, c.kind)
    return iv if finite(iv) else c.entry_iv


def overnight_change(legs, units, multiple: int, priced: PricedChain, now: datetime, gaps: np.ndarray,
                     night_days: float, iv_shift: np.ndarray | float, cfg: Settings = DEFAULT) -> np.ndarray:
    """Change in value (currency) of the open legs from now to the next open, one per gap."""
    gaps = np.asarray(gaps, dtype=float)
    spot, rate = priced.frame.spot, priced.rate
    out = np.zeros_like(gaps)
    shift = np.broadcast_to(np.asarray(iv_shift, dtype=float), gaps.shape)
    for c, u in zip(legs, units):
        if u <= 0:
            continue
        tau0 = _tau(c, priced, now, cfg)
        tau1 = tau0 - night_days / cfg.year_days
        iv0 = _iv(c, priced)
        v0 = black_76_value(spot * math.exp(rate * tau0), c.strike, tau0, iv0, rate, c.kind)
        a1 = spot * np.exp(gaps)
        v1 = black_76_value_array(a1 * math.exp(rate * max(tau1, 0.0)), c.strike, max(tau1, 0.0),
                                   np.maximum(iv0 + shift, 0.03), rate, c.kind)
        out += c.side * u * multiple * (v1 - v0)
    return out


def _tail(x: np.ndarray, q: float) -> float:
    k = max(1, int(round(len(x) * q)))
    return float(np.sort(x)[:k].mean())


def _exit_cost(pos, priced: PricedChain, now: datetime, costs: CostModel, cfg: Settings) -> float:
    total = 0.0
    for c, u in zip(pos.build.legs, pos.units_open):
        if u <= 0:
            continue
        row = priced.row(c.expiry, c.strike, c.kind)
        px = row.market_value if row is not None and finite(row.market_value) else black_76_value(
            priced.frame.spot * math.exp(priced.rate * _tau(c, priced, now, cfg)), c.strike, _tau(c, priced, now, cfg),
            _iv(c, priced), priced.rate, c.kind)
        options = u * pos.build.multiple
        total += costs.order_cost(px, options) + abs(costs.fill(px, buying=c.side == INVERSE) - px) * options
    return total


def protective_legs(pos, priced: PricedChain, steps: int = 4) -> list[Leg]:
    """A bought leg `steps` strikes beyond each issued strike that has no protection yet,
    priced at the ask (the touch) for the same units."""
    out = []
    comps = [(c, u) for c, u in zip(pos.build.legs, pos.units_open) if u > 0]
    step = priced.strike_step(pos.build.expiry) if hasattr(priced, "strike_step") else None
    strikes = sorted({r.strike for r in priced.rows_of(pos.build.expiry)})
    if len(strikes) < 2:
        return out
    step = step or min(b - a for a, b in zip(strikes, strikes[1:]))
    for c, u in comps:
        if c.side != INVERSE:
            continue
        beyond = (lambda n: n > c.strike) if c.kind is Kind.UPPER else (lambda n: n < c.strike)
        if any(d.side == DIRECT and d.kind is c.kind and beyond(d.strike) for d, du in comps if du > 0):
            continue
        aim = c.strike + (steps if c.kind is Kind.UPPER else -steps) * step
        strike = min(strikes, key=lambda n: abs(n - aim))
        if not beyond(strike):
            continue
        row = priced.row(pos.build.expiry, strike, c.kind)
        if row is None:
            continue
        price = row.row.ask if finite(row.row.ask) and row.row.ask > 0 else row.market_value
        if not (finite(price) and price > 0):
            continue
        out.append(Leg(c.kind, strike, pos.build.expiry, DIRECT, u, price, _iv_row(row)))
    return out


def _iv_row(row) -> float:
    return row.iv if finite(row.iv) else row.curve_iv


# --------------------------------------------------------------------------------------------
# Decision
# --------------------------------------------------------------------------------------------


def _event_in(events, start: datetime, end: datetime, cfg: Settings, min_importance: int = 3):
    zone = market_zone(cfg)
    for ev in events or ():
        if ev.importance < min_importance:
            continue
        at = datetime.combine(ev.day, ev.at or cfg.market_open, zone)
        if start < at <= end:
            return ev
    return None


def overnight_decision(pos, priced: PricedChain, now: datetime, gap_model: GapModel, bars, today: dict | None = None,
                       events=(), holidays=frozenset(), cues: dict | None = None, regime: str | None = None,
                       rules: OvernightRules | None = None, cfg: Settings = DEFAULT, costs: CostModel | None = None,
                       book: dict | None = None, capital: float | None = None, news_alert: str | None = None
                       ) -> OvernightDecision:
    """Plan for one trade for the coming night. `cues` are today's {"gift_nifty", "us_close"};
    `news_alert` is the title of a major headline today (step 15), treated like an event."""
    rules = rules or OvernightRules()
    costs = costs or CostModel.from_settings(cfg)
    side = pos.family
    expiry = pos.build.expiry
    nxt_open = next_open(now, cfg, holidays)
    night_days = (nxt_open - now).total_seconds() / 86400.0
    if session_bounds(expiry, cfg)[1] <= nxt_open:
        return OvernightDecision(pos.trade_id, side, "none", ["the expiry is today: no night to plan"])
    if side == "buying" and pos.holding not in CARRY_HOLDINGS:
        return OvernightDecision(pos.trade_id, side, "none", ["intraday trade: exited by the session close"])

    # Gap risk, conditioned on regime, the close, events, the break and the cues.
    today = today or {}
    strength = strength_bin(close_strength(today)) if today.get("high") is not None else "mid"
    event_next = _event_in(events, now, session_bounds(nxt_open.date(), cfg)[1], cfg)
    event_passed = _event_in(events, session_bounds(now.date(), cfg)[0] - timedelta(seconds=1), now, cfg)
    long_break = (nxt_open.date() - now.date()).days > 1
    us_change = None
    if cues and cues.get("us_close") and bars and bars[-1].get("us_close"):
        us_change = math.log(cues["us_close"] / bars[-1]["us_close"])
    lean = cue_lean((cues or {}).get("gift_nifty"), priced.frame.spot, us_change, rules.cue_band) if cues else None
    vix_now = priced.frame.vix
    vix_prev = next((float(b["vix_close"]) for b in reversed(bars or []) if b.get("vix_close")), math.nan)
    vix_change = vix_now - vix_prev if finite(vix_prev) else math.nan
    gaps, basis = gap_model.scaled_sample(vix_now, regime=regime or "calm", strength=strength, event=event_next is not None,
                                          long_break=long_break, cue=lean, regime_first=True)
    if len(gaps) < rules.min_records:
        return OvernightDecision(pos.trade_id, side, "hold", [f"only {len(gaps)} past gaps: no basis to change the trade"],
                                 {"gaps": int(len(gaps)), "basis": basis})

    iv_shift = rules.iv_rise_per_pct_fall * np.maximum(-gaps * 100.0, 0.0)
    iv_shift = iv_shift - (rules.event_iv_drop if event_passed is not None else rules.night_iv_drop)
    open_comps = [(c, u) for c, u in zip(pos.build.legs, pos.units_open) if u > 0]
    comps, units = [c for c, _ in open_comps], [u for _, u in open_comps]
    mult = pos.build.multiple
    dv = overnight_change(comps, units, mult, priced, now, gaps, night_days, iv_shift, cfg)
    flat = float(overnight_change(comps, units, mult, priced, now, np.zeros(1), night_days,
                                  -(rules.event_iv_drop if event_passed is not None else rules.night_iv_drop), cfg)[0])
    gd = pos.last_mark.gd if pos.last_mark is not None else 0.0
    direction = pos.direction or 0
    signed = gaps * (direction if direction else 1)
    fav = rules.favourable_pct / 100.0
    numbers = {
        "gaps": int(len(gaps)), "basis": basis, "night_hours": round(night_days * 24.0, 2), "regime": regime,
        "close_strength": strength, "event_next": event_next.title if event_next else None,
        "event_passed": event_passed.title if event_passed else None, "long_break": long_break, "cue": lean,
        "vix": vix_now, "vix_change": vix_change, "gd": gd, "sl_gd": pos.sl_gd,
        "ev": float(dv.mean()), "decay_night": flat, "tail": _tail(dv, rules.tail_q),
        "best": float(dv.max()), "worst": float(dv.min()),
        "through_sl": float(np.mean(gd + dv <= pos.sl_gd)),
        "prob_favourable": float(np.mean((np.abs(gaps) if not direction else signed) >= fav)),
        "prob_adverse": float(np.mean(signed <= -fav)) if direction else math.nan,
        "gap_sd_pct": float(np.std(gaps) * 100.0),
        "days_to_expiry": round(_tau(comps[0], priced, now, cfg) * cfg.year_days, 2) if comps else math.nan,
    }
    if side == "selling":
        return _seller(pos, priced, now, gaps, dv, numbers, night_days, iv_shift, rules, cfg, costs, event_next,
                         news_alert, book, capital)
    return _buyer(pos, dv, numbers, rules)


def _seller(pos, priced, now, gaps, dv, numbers, night_days, iv_shift, rules, cfg, costs, event_next, news_alert,
              book, capital) -> OvernightDecision:
    planned = abs(pos.original_sl_gd) or abs(pos.sl_gd) or 1.0
    max_through = rules.max_through_sl
    reasons = []
    if finite(numbers["vix_change"]) and numbers["vix_change"] >= rules.vix_jump_points:
        max_through *= 0.5
        reasons.append(f"VIX up {numbers['vix_change']:.1f} points today: half the SL-gap allowance")
    tail_limit = rules.tail_sl_multiple * planned
    wings = protective_legs(pos, priced, rules.hedge_steps)
    naked = bool(wings)                    # some issued leg has no protection beyond it
    blockers = []
    if naked and event_next is not None and rules.no_naked_hold_into_event:
        blockers.append(f"major event next session: {event_next.title}")
    if naked and news_alert:
        blockers.append(f"major headline today: {news_alert}")
    if book and capital and book.get("open_margin", 0.0) / capital > rules.max_margin_share:
        blockers.append(f"open margin is {book['open_margin'] / capital:.0%} of the capital")
    exit_cost = _exit_cost(pos, priced, now, costs, cfg)
    numbers.update({"tail_limit": -tail_limit, "max_through_sl": max_through, "exit_cost": exit_cost})

    def passes(through, tail, ev):
        return through <= max_through and tail >= -tail_limit and ev >= rules.min_hold_ev

    if not blockers and passes(numbers["through_sl"], numbers["tail"], numbers["ev"]):
        return OvernightDecision(pos.trade_id, "selling", "hold", reasons + [
            f"hold: keeps {numbers['ev']:,.0f} on average (theta {numbers['decay_night']:,.0f}), tail loss "
            f"{numbers['tail']:,.0f} within {-tail_limit:,.0f}, {numbers['through_sl']:.0%} chance of gapping "
            f"through the SL"], numbers)
    why = blockers or [f"holding: tail loss {numbers['tail']:,.0f} against {-tail_limit:,.0f} allowed, "
                       f"{numbers['through_sl']:.0%} chance of gapping through the SL, mean {numbers['ev']:,.0f}"]
    if wings:
        wing_dv = overnight_change(wings, [w.units for w in wings], pos.build.multiple, priced, now, gaps, night_days,
                                   iv_shift, cfg)
        entry = 0.0
        for w in wings:
            tau = _tau(w, priced, now, cfg)
            model = black_76_value(priced.frame.spot * math.exp(priced.rate * tau), w.strike, tau, _iv(w, priced),
                                    priced.rate, w.kind)
            options = w.units * pos.build.multiple
            paid = costs.fill(w.entry, buying=True)
            entry += (paid - model) * options + costs.order_cost(paid, options)
        both = dv + wing_dv - entry
        gd = numbers["gd"]
        off = {"ev": float(both.mean()), "tail": _tail(both, rules.tail_q),
               "through_sl": float(np.mean(gd + both <= pos.sl_gd)), "entry_cost": entry,
               "legs": [f"{w.kind.value} {w.strike:,.0f}" for w in wings]}
        numbers["hedge"] = off
        if off["through_sl"] <= max_through and off["tail"] >= -tail_limit and off["ev"] >= -exit_cost:
            return OvernightDecision(pos.trade_id, "selling", "hedge", reasons + why + [
                f"hedge with {', '.join(off['legs'])}: tail loss {off['tail']:,.0f}, "
                f"{off['through_sl']:.0%} through the SL, mean {off['ev']:,.0f} after {entry:,.0f} to put it on"],
                numbers, hedge=wings)
        why.append(f"an hedge still leaves tail loss {off['tail']:,.0f} and {off['through_sl']:.0%} through the SL"
                   if off["ev"] >= -exit_cost else f"an hedge costs more than releasing ({off['ev']:,.0f})")
    return OvernightDecision(pos.trade_id, "selling", "exit", reasons + why + [
        f"exit before the close for about {exit_cost:,.0f} in costs"], numbers)


def _buyer(pos, dv, numbers, rules) -> OvernightDecision:
    gd, ev = numbers["gd"], numbers["ev"]
    cost = -numbers["decay_night"]
    if ev >= rules.buyer_min_ev:
        return OvernightDecision(pos.trade_id, "buying", "hold", [
            f"hold: mean change {ev:,.0f} after the night's cost of {cost:,.0f} (theta and IV), "
            f"{numbers['prob_favourable']:.0%} chance of a favourable gap; the loss is capped at the premium"], numbers)
    can_book = any(u >= 2 for u in pos.units_open)
    if gd > 0 and can_book and numbers["prob_favourable"] >= rules.min_fav_prob:
        return OvernightDecision(pos.trade_id, "buying", "book_part", [
            f"book {rules.book_fraction:.0%}: the night costs {cost:,.0f} and the mean change is {ev:,.0f}, but there is a "
            f"{numbers['prob_favourable']:.0%} chance of a favourable gap and the trade is {gd:,.0f} in profit"], numbers,
            book_fraction=rules.book_fraction)
    return OvernightDecision(pos.trade_id, "buying", "exit", [
        f"exit: the night costs {cost:,.0f} and the mean change is {ev:,.0f} with "
        f"{numbers['prob_favourable']:.0%} chance of a favourable gap"], numbers)


def apply_decision(sim, d: OvernightDecision, priced: PricedChain, now: datetime) -> None:
    """Carry out a plan through the simulator; every plan is journaled with its reasons."""
    pos = sim.positions.get(d.trade_id)
    if pos is None or pos.status != "open" or d.action == "none":
        return
    sim.note("overnight_plan", d.trade_id, now, plan=d.action, reason=d.reasons[-1],
             numbers={k: v for k, v in d.numbers.items() if not isinstance(v, dict)})
    if d.action == "exit":
        sim.exit(d.trade_id, "overnight", priced, now)
    elif d.action == "book_part":
        sim.book(d.trade_id, d.book_fraction, "overnight_book", priced, now)
    elif d.action == "hedge" and d.hedge:
        sim.add_legs(d.trade_id, d.hedge, "overnight_hedge", priced, now)


# --------------------------------------------------------------------------------------------
# Harness planner
# --------------------------------------------------------------------------------------------


class OvernightPlanner:
    """Makes and applies the overnight plan once a session in the backtester or the paper.
    The gap model is refitted every `refit_every` sessions on completed sessions only."""

    def __init__(self, rules: OvernightRules | None = None, cfg: Settings = DEFAULT, refit_every: int = 20,
                 warmup: int = 30, cues: dict | None = None, capital: float | None = None, model_bars: int = 60,
                 regime_refit_every: int = 40):
        self.rules = rules or OvernightRules()
        self.cfg = cfg
        self.refit_every = refit_every
        self.warmup = warmup
        self.cues = cues or {}
        self.capital = capital
        self.model_bars = model_bars
        self.regime_refit_every = regime_refit_every
        self._model: GapModel | None = None
        self._fit_at = -10 ** 6
        self._regime_model = None
        self._regime_fit_at = -10 ** 6
        self.decisions: list[OvernightDecision] = []

    def regimes(self, bars) -> dict:
        """{day: regime} for every completed session: the step 8 model (filtered, so no look-ahead) once
        `model_bars` sessions exist, the simple rules before that."""
        from .volatility import rule_regime

        if len(bars) < self.model_bars:
            return rule_regime(bars) if len(bars) > 1 else {}
        from .regime import HiddenMarkovModel, regime_observations

        days, X = regime_observations(bars)
        if self._regime_model is None or self._regime_fit_at + self.regime_refit_every <= len(bars):
            try:
                self._regime_model = HiddenMarkovModel(seed=0).fit(X)
                self._regime_fit_at = len(bars)
            except (ValueError, np.linalg.LinAlgError):
                return rule_regime(bars)
        probs = self._regime_model.regime_probabilities(self._regime_model.filter(X))
        return {d: max(p, key=p.get) for d, p in zip(days, probs)}

    def model(self, bars, events=(), holidays=frozenset()) -> tuple[GapModel, dict]:
        regimes = self.regimes(bars)
        if self._model is None or self._fit_at + self.refit_every <= len(bars):
            self._model = GapModel(self.rules.min_records).fit(bars, regimes, events, holidays, self.cues)
            self._fit_at = len(bars)
        return self._model, regimes

    def decide(self, sim, priced: PricedChain, now: datetime, bars, today: dict | None = None, events=(),
               holidays=frozenset(), book: dict | None = None, news_alert: str | None = None) -> list[OvernightDecision]:
        if len(bars) < self.warmup or not sim.open_positions():
            return []
        model, _ = self.model(bars, events, holidays)
        with_today = list(bars) + ([dict(today)] if today else [])
        regime = self.regimes(with_today).get(with_today[-1]["day"], "calm") if len(with_today) > 1 else "calm"
        cues = self.cues.get(now.date().isoformat())
        out = []
        for pos in list(sim.open_positions()):
            out.append(overnight_decision(pos, priced, now, model, bars, today, events, holidays, cues, regime,
                                          self.rules, self.cfg, sim.costs, book, self.capital, news_alert))
        return out

    def decide_and_apply(self, sim, priced: PricedChain, now: datetime, bars, today: dict | None = None, events=(),
            holidays=frozenset(), book: dict | None = None, news_alert: str | None = None) -> list[OvernightDecision]:
        made = self.decide(sim, priced, now, bars, today, events, holidays, book, news_alert)
        for d in made:
            apply_decision(sim, d, priced, now)
        self.decisions += made
        return made
