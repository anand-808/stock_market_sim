"""Step 5: simulator upgrade, shared by selling and buying trades.

* Multi-leg orders from the strategy library (or typed in by hand), with fill slippage,
  brokerage and taxes on every order.
* Position tracker: live P and L, net Greeks, distance to SL and target, margin used
  (for buyers: the premium paid and the percent of it left), theta per day, distance to the
  nearest breakeven and time held.
* Basic exits for both sides: SL, target, Safe Exit and time exit, plus settlement at
  expiry. Bought positions also go through the step 20 rules (buyer.py), applied by this
  same exit path. SL changes follow the guardrails: tightened freely, never widened beyond
  the original plan, never removed.
* Mode switch: a live broker feed or manual price entry (ManualFeed / FileFeed / SyntheticFeed).
* Trade journal: every action is logged, in memory and in the telemetry store when one is attached.
"""
from __future__ import annotations

import itertools
import logging
import math
from collections import deque
from dataclasses import asdict, dataclass, field, replace
from datetime import datetime

from .analyzer import density_levels
from .clock import localize, now_local, session_index, tau_years
from .config import DEFAULT, Settings
from .costs import CostModel
from .model import finite
from .pricing import PricedChain, Greeks, intrinsic, price_chain, black_76_value
from .buyer import (
    GuardrailError,
    LimitBreach,
    BuyerExitRules,
    RiskBook,
    direction_of,
    evaluate_buyer_exits,
)
from .strategies import (
    DIRECT,
    HOLDINGS,
    StrategyBuild,
    breakevens,
    extremes,
    margin_estimate,
    net_greeks,
    exit_levels,
    side_of,
)

logger = logging.getLogger(__name__)

FEED_MODES = ("live", "manual")
SL_REASONS = ("sl", "premium_sl", "underlying_sl")


@dataclass(frozen=True)
class SafeExitRule:
    """Arms once P and L reaches `arm_fraction` of the target, then exits if P and L falls back to
    `floor_gd` (cost by default)."""

    arm_fraction: float = 0.5
    floor_gd: float = 0.0


@dataclass
class Mark:
    trade_id: str
    ts: datetime
    spot: float
    gd: float
    open_value: float
    premium_paid: float
    premium_left_pct: float
    margin_used: float
    net_greeks: Greeks
    decay_per_day: float
    distance_to_sl: float
    distance_to_target: float
    breakeven_distance: float
    days_held: float
    sessions_held: int


@dataclass
class Position:
    trade_id: str
    build: StrategyBuild
    family: str
    holding: str
    opened_at: datetime
    spot_at_entry: float
    direction: int
    sl_gd: float
    original_sl_gd: float
    target_gd: float
    time_exit: datetime
    safe_exit: SafeExitRule | None
    buyer_rules: BuyerExitRules | None
    units_open: list[int]
    costs_paid: float
    premium_paid: float
    underlying_sl: float | None = None
    realized_gross: float = 0.0
    status: str = "open"
    wall_gd: float = 0.0
    safe_exit_armed: bool = False
    first_target_hit: bool = False
    event_reduced: bool = False
    decay_accrued: float = 0.0
    last_mark: Mark | None = None
    spot_marks: deque = field(default_factory=lambda: deque(maxlen=30))
    levels_at_entry: dict = field(default_factory=dict)   # call wall and trough when placed
    vix_at_entry: float = math.nan
    max_profit_at_entry: float = math.nan
    flags: dict = field(default_factory=dict)              # one-off exit manager rules already applied
    exited_at: datetime | None = None
    exit_reason: str | None = None
    final_gd: float | None = None

    def open_build(self) -> StrategyBuild | None:
        comps = [replace(c, units=u) for c, u in zip(self.build.legs, self.units_open) if u > 0]
        return replace(self.build, legs=comps) if comps else None

    def open_premium_paid(self) -> float:
        b = self.open_build()
        return max(-b.net_premium(), 0.0) if b else 0.0

    def summary(self) -> dict:
        m = self.last_mark
        return {
            "trade_id": self.trade_id,
            "strategy": self.build.title,
            "key": self.build.key,
            "family": self.family,
            "holding": self.holding,
            "status": self.status,
            "opened_at": self.opened_at.isoformat(),
            "units_open": list(self.units_open),
            "legs": [c.to_dict() for c in self.build.legs],
            "premium_paid": self.premium_paid,
            "sl_gd": self.sl_gd,
            "target_gd": self.target_gd,
            "underlying_sl": self.underlying_sl,
            "first_target_hit": self.first_target_hit,
            "safe_exit_armed": self.safe_exit_armed,
            "costs_paid": self.costs_paid,
            "decay_accrued": self.decay_accrued,
            "exit_reason": self.exit_reason,
            "exited_at": self.exited_at.isoformat() if self.exited_at else None,
            "final_gd": self.final_gd,
            "mark": None if m is None else {
                "ts": m.ts.isoformat(), "spot": m.spot, "gd": m.gd, "open_value": m.open_value,
                "premium_left_pct": m.premium_left_pct, "margin_used": m.margin_used,
                "delta": m.net_greeks.delta, "gamma": m.net_greeks.gamma,
                "decay_per_day": m.decay_per_day, "vega": m.net_greeks.vega,
                "distance_to_sl": m.distance_to_sl, "distance_to_target": m.distance_to_target,
                "breakeven_distance": m.breakeven_distance, "days_held": m.days_held,
                "sessions_held": m.sessions_held,
            },
        }


class Simulator:
    def __init__(self, cfg: Settings = DEFAULT, store=None, feed=None, mode: str = "manual",
                 costs: CostModel | None = None, risk: RiskBook | None = None, holidays=frozenset(),
                 touch_fills: bool = False, exit_manager=None):
        if mode not in FEED_MODES:
            raise ValueError(f"mode must be one of {FEED_MODES}")
        self.cfg = cfg
        self.store = store
        self.feed = feed
        self.mode = mode
        self.costs = costs or CostModel.from_settings(cfg)
        self.risk = risk
        self.holidays = holidays
        self.touch_fills = touch_fills  # exit at the bid / ask quote instead of the mid
        self.exit_manager = exit_manager  # step 13: dynamic SL and target for every open trade
        self.positions: dict[str, Position] = {}
        self.actions: list[dict] = []
        self.listeners: list = []   # callables given every journal record (notifications); errors are logged, not raised
        self._ids = itertools.count(1)

    # ---- journal -----------------------------------------------------------------------------

    def _log(self, action: str, trade_id: str | None = None, ts: datetime | None = None, **detail) -> dict:
        ts = localize(ts or now_local(self.cfg), self.cfg)
        record = {"ts": ts.isoformat(), "trade_id": trade_id, "action": action, "detail": detail}
        self.actions.append(record)
        if self.store is not None:
            self.store.log_sim_action(trade_id, action, detail, ts)
        for listen in self.listeners:
            try:
                listen(record)
            except Exception:
                logger.exception("journal listener failed")
        return record

    def note(self, action: str, trade_id: str | None = None, ts: datetime | None = None, **detail) -> dict:
        """Journal a decision made outside the exit rules (an overnight plan, a news alert)."""
        return self._log(action, trade_id, ts, **detail)

    def log_refusal(self, strategy: str, reasons: list[str], ts: datetime | None = None) -> None:
        """Journal a order refused before placement (hard rules or risk limits)."""
        self._log("refused", ts=ts, strategy=strategy, reasons=list(reasons))

    def journal(self, trade_id: str | None = None) -> list[dict]:
        return [a for a in self.actions if trade_id is None or a["trade_id"] == trade_id]

    # ---- feed --------------------------------------------------------------------------------

    def set_feed(self, feed, mode: str, now: datetime | None = None) -> None:
        """Switch between a live broker feed and manual price entry."""
        if mode not in FEED_MODES:
            raise ValueError(f"mode must be one of {FEED_MODES}")
        self.feed = feed
        self.mode = mode
        self._log("mode", ts=now, mode=mode, feed=getattr(feed, "name", type(feed).__name__))

    def snapshot(self, now: datetime | None = None) -> PricedChain:
        if self.feed is None:
            raise ValueError("no feed: set a live feed or manual price entry first")
        now = localize(now or now_local(self.cfg), self.cfg)
        return price_chain(self.feed.fetch_frame(now), self.cfg, now)

    # ---- prices ------------------------------------------------------------------------------

    def _tau(self, expiry, priced: PricedChain, now: datetime) -> float:
        return priced.taus[expiry] if expiry in priced.taus else tau_years(now, expiry, self.cfg)

    def _price(self, c, priced: PricedChain, now: datetime) -> float:
        tau = self._tau(c.expiry, priced, now)
        spot = priced.frame.spot
        if tau <= 0:
            return intrinsic(c.kind, spot, c.strike)
        row = priced.row(c.expiry, c.strike, c.kind)
        if row is not None and finite(row.market_value) and row.market_value > 0:
            return row.market_value
        fwd = priced.futures.get(c.expiry, spot * math.exp(priced.rate * tau))
        curve = priced.curves.get(c.expiry)
        iv = curve.iv_at(c.strike) if curve is not None else c.entry_iv
        return black_76_value(fwd, c.strike, tau, iv, priced.rate, c.kind)

    def _close_price(self, c, priced: PricedChain, now: datetime) -> float:
        """Price to close a leg: the mid, or with touch fills the quote on the closing side
        (sell at the bid, buy back at the ask), so wide far-strike gaps cost what they cost."""
        px = self._price(c, priced, now)
        if not self.touch_fills or self._tau(c.expiry, priced, now) <= 0:
            return px
        row = priced.row(c.expiry, c.strike, c.kind)
        if row is None:
            return px
        quote = row.row.bid if c.side == DIRECT else row.row.ask
        return quote if finite(quote) and quote > 0 else px

    def _fill(self, c, price: float, closing: bool) -> float:
        buying = (c.side == DIRECT) != closing
        return self.costs.fill(price, buying)

    # ---- place -------------------------------------------------------------------------------

    def place(self, build: StrategyBuild, priced: PricedChain, now: datetime | None = None, holding: str = "intraday",
              safe_exit: SafeExitRule | None = None, buyer_rules: BuyerExitRules | None = None,
              trade_id: str | None = None) -> Position:
        """Open a position at the current prices (with slippage and costs). Buys pass the step 24 limits first."""
        now = localize(now or priced.now, self.cfg)
        if holding not in HOLDINGS:
            raise ValueError(f"holding must be one of {HOLDINGS}")
        family = side_of(build)
        if family == "buying":
            buyer_rules = buyer_rules or BuyerExitRules()
            safe_exit = safe_exit  # off unless asked for: buyers trail instead
        else:
            buyer_rules = None
            safe_exit = safe_exit if safe_exit is not None else SafeExitRule()
        comps = [replace(c, entry=self._fill(c, c.entry, closing=False)) for c in build.legs]
        filled = replace(build, legs=comps)
        premium_paid = max(-filled.net_premium(), 0.0)
        if family == "buying" and self.risk is not None:
            verdict = self.risk.check(filled, holding, now, self.open_positions(), buyer_rules.premium_sl_pct)
            if not verdict.allowed:
                self._log("refused", ts=now, strategy=build.key, reasons=verdict.reasons, units_allowed=verdict.units)
                raise LimitBreach(verdict.reasons, verdict.units)
        costs = sum(self.costs.order_cost(c.entry, c.units * filled.multiple) for c in comps)
        levels = exit_levels(filled, self.cfg)
        sl, target = levels.sl_gd, levels.target_gd
        if buyer_rules is not None:
            sl = -buyer_rules.premium_sl_pct * premium_paid
            target = buyer_rules.book_at_r * buyer_rules.premium_sl_pct * premium_paid
        if trade_id is None:
            # A shared SQLite keeps trades from earlier sessions: never reuse one of their ids.
            trade_id = f"R{next(self._ids):04d}"
            while trade_id in self.positions or (self.store is not None and self.store.has_sim_trade(trade_id)):
                trade_id = f"R{next(self._ids):04d}"
        if trade_id in self.positions or (self.store is not None and self.store.has_sim_trade(trade_id)):
            raise ValueError(f"trade {trade_id} already exists")
        pos = Position(
            trade_id=trade_id, build=filled, family=family, holding=holding, opened_at=now,
            spot_at_entry=priced.frame.spot, direction=direction_of(filled), sl_gd=sl,
            original_sl_gd=sl, target_gd=target, time_exit=levels.time_exit, safe_exit=safe_exit,
            buyer_rules=buyer_rules, units_open=[c.units for c in comps], costs_paid=costs,
            premium_paid=premium_paid,
            underlying_sl=buyer_rules.underlying_sl if buyer_rules else None,
        )
        pos.spot_marks.append(priced.frame.spot)
        pos.levels_at_entry = density_levels(priced.frame, filled.expiry)
        pos.vix_at_entry = priced.frame.vix
        pos.max_profit_at_entry = extremes(filled)[0]
        state = {"spot": priced.frame.spot, "vix": priced.frame.vix, "holding": holding, "family": family}
        if self.store is not None:  # stored first, so a failed write leaves no untracked position behind
            self.store.open_sim_trade(trade_id, build.key, [c.to_dict() for c in comps], filled.net_premium(), sl, target,
                                    state, ts=now)
        self.positions[trade_id] = pos
        self._log("place", trade_id, now, strategy=build.key, family=family, holding=holding,
                  legs=[c.to_dict() for c in comps], net_premium=filled.net_premium(), sl=sl, target=target,
                  costs=costs, mode=self.mode)
        if self.risk is not None and family == "buying":
            self.risk.record_open(pos, now)
        pos.last_mark = self._mark(pos, priced, now)
        return pos

    # ---- tracking ----------------------------------------------------------------------------

    def _iv_for(self, priced: PricedChain):
        def iv_for(c):
            iv = priced.current_iv(c.expiry, c.strike, c.kind)
            return iv if finite(iv) else c.entry_iv
        return iv_for

    def _mark(self, pos: Position, priced: PricedChain, now: datetime) -> Mark:
        b = pos.build
        mult = b.multiple
        spot = priced.frame.spot
        open_value = mtm = paid_open = 0.0
        for c, u in zip(b.legs, pos.units_open):
            if u <= 0:
                continue
            px = self._price(c, priced, now)
            open_value += c.side * u * mult * px
            mtm += c.side * u * mult * (px - c.entry)
            paid_open += c.side * u * mult * c.entry
        gd = pos.realized_gross + mtm - pos.costs_paid
        ob = pos.open_build()
        tau = self._tau(b.expiry, priced, now)
        fwd = priced.futures.get(b.expiry, spot * math.exp(priced.rate * tau))
        iv_for = self._iv_for(priced)
        sens = net_greeks(ob, fwd, tau, priced.rate, iv_for, self.cfg.year_days) if ob else Greeks()
        margin = 0.0
        if ob is not None and pos.family == "selling" and tau > 0:
            margin = margin_estimate(ob, spot, tau, priced.rate, self.cfg, iv_for).total
        bps = breakevens(ob) if ob is not None else []
        bp_distance = min((bp - spot for bp in bps), key=abs) if bps else math.nan
        buying = pos.family == "buying"
        return Mark(
            trade_id=pos.trade_id, ts=now, spot=spot, gd=gd, open_value=open_value,
            premium_paid=max(paid_open, 0.0) if buying else 0.0,
            premium_left_pct=open_value / paid_open * 100.0 if buying and paid_open > 0 else math.nan,
            margin_used=margin, net_greeks=sens, decay_per_day=sens.theta,
            distance_to_sl=gd - pos.sl_gd, distance_to_target=pos.target_gd - gd,
            breakeven_distance=bp_distance,
            days_held=(now - pos.opened_at).total_seconds() / 86400.0,
            sessions_held=session_index(pos.opened_at, now, self.holidays),
        )

    def mark(self, priced: PricedChain | None = None, now: datetime | None = None, events=()) -> list[Mark]:
        """Track every open position against the latest snapshot and apply the exits."""
        if priced is None:
            priced = self.snapshot(now)
        now = localize(now or priced.now, self.cfg)
        out = []
        for pos in list(self.open_positions()):
            m = self._mark(pos, priced, now)
            if pos.last_mark is not None:
                elapsed = max((now - pos.last_mark.ts).total_seconds() / 86400.0, 0.0)
                pos.decay_accrued += 0.5 * (pos.last_mark.decay_per_day + m.decay_per_day) * elapsed
            pos.wall_gd = max(pos.wall_gd, m.gd)
            pos.spot_marks.append(m.spot)
            pos.last_mark = m
            self._apply_rules(pos, m, priced, now, events)
            out.append(pos.last_mark)
        return out

    def _apply_rules(self, pos: Position, m: Mark, priced: PricedChain, now: datetime, events) -> None:
        if self.exit_manager is not None:
            actions = self.exit_manager.evaluate(pos, m, priced, now, events, self.holidays)
        elif pos.buyer_rules is not None:
            actions = evaluate_buyer_exits(pos, m, now, self.cfg, events, self.holidays)
        else:
            actions = []
        if actions:
            for act in actions:
                if act.kind == "exit":
                    self.exit(pos.trade_id, act.reason, priced, now)
                    return
                if act.kind == "book":
                    self.book(pos.trade_id, act.value, act.reason, priced, now)
                elif act.kind == "sl":
                    if act.value > pos.sl_gd:  # the manager only ever tightens
                        self.set_sl(pos.trade_id, act.value, act.reason, now)
                elif act.kind == "target":
                    self.set_target(pos.trade_id, act.value, act.reason, now)
                elif act.kind == "underlying_sl":
                    self.set_underlying_sl(pos.trade_id, act.value, act.reason, now)
                elif act.kind == "milestone":
                    setattr(pos, {"first_target": "first_target_hit", "event_reduced": "event_reduced"}[act.reason], True)
                    self._log("milestone", pos.trade_id, now, milestone=act.reason)
                elif act.kind == "flag":
                    pos.flags[act.reason] = True
                elif act.kind == "alert":
                    self._log("alert", pos.trade_id, now, reason=act.reason)
                if pos.status != "open":  # a booking of every unit exits the trade; stop here
                    return
            m = self._mark(pos, priced, now)
            pos.last_mark = m
        reason = self._basic_exit(pos, m, priced, now)
        if reason:
            self.exit(pos.trade_id, reason, priced, now)

    def _basic_exit(self, pos: Position, m: Mark, priced: PricedChain, now: datetime) -> str | None:
        if self._tau(pos.build.expiry, priced, now) <= 0:
            return "expiry"
        if m.gd <= pos.sl_gd:
            if pos.family == "buying":
                return "trail_sl" if pos.first_target_hit else "premium_sl"
            return "sl"
        if pos.buyer_rules is None and m.gd >= pos.target_gd:
            return "target"
        if pos.safe_exit is not None and pos.target_gd > 0:
            if not pos.safe_exit_armed and m.gd >= pos.safe_exit.arm_fraction * pos.target_gd:
                pos.safe_exit_armed = True
                self._log("safe_exit_armed", pos.trade_id, now, gd=m.gd)
            elif pos.safe_exit_armed and m.gd <= pos.safe_exit.floor_gd:
                return "safe_exit"
        if now >= pos.time_exit:
            return "time"
        return None

    # ---- exits and changes ----------------------------------------------------------------

    def _open(self, trade_id: str) -> Position:
        pos = self.positions.get(trade_id)
        if pos is None:
            raise KeyError(trade_id)
        if pos.status != "open":
            raise ValueError(f"trade {trade_id} is {pos.status}")
        return pos

    def exit(self, trade_id: str, reason: str, priced: PricedChain | None = None, now: datetime | None = None) -> Position:
        pos = self._open(trade_id)
        if priced is None:
            priced = self.snapshot(now)
        now = localize(now or priced.now, self.cfg)
        b = pos.build
        mult = b.multiple
        settle = self._tau(b.expiry, priced, now) <= 0
        fills, costs = [], 0.0
        for i, (c, u) in enumerate(zip(b.legs, pos.units_open)):
            if u <= 0:
                continue
            px = self._price(c, priced, now) if settle else self._close_price(c, priced, now)
            fill = px if settle else self._fill(c, px, closing=True)
            pos.realized_gross += c.side * u * mult * (fill - c.entry)
            if not settle:
                costs += self.costs.order_cost(fill, u * mult)
            fills.append({"leg": i, "units": u, "price": px, "fill": fill})
            pos.units_open[i] = 0
        pos.costs_paid += costs
        pos.final_gd = pos.realized_gross - pos.costs_paid
        pos.status = "exited"
        pos.exit_reason = reason
        pos.exited_at = now
        state = {"spot": priced.frame.spot, "vix": priced.frame.vix}
        if self.store is not None:
            self.store.close_sim_trade(trade_id, reason, sum(f["fill"] * f["units"] * mult for f in fills), pos.final_gd,
                                     state, ts=now)
        self._log("exit", trade_id, now, reason=reason, gd=pos.final_gd, fills=fills, costs=costs)
        if self.risk is not None and pos.family == "buying":
            self.risk.record_close(pos, now)
        return pos

    def add_legs(self, trade_id: str, legs: list, reason: str, priced: PricedChain,
                       now: datetime) -> Position:
        """Add legs to an open trade (for example a protective leg as an hedge), filled with
        slippage and costs like any entry. SL and target stay in P and L terms."""
        pos = self._open(trade_id)
        now = localize(now, self.cfg)
        if not legs:
            raise ValueError("nothing to add")
        mult = pos.build.multiple
        comps = [replace(c, entry=self._fill(c, c.entry, closing=False)) for c in legs]
        if any(c.expiry != pos.build.expiry for c in comps):
            raise ValueError("added legs must share the trade's expiry")
        costs = sum(self.costs.order_cost(c.entry, c.units * mult) for c in comps)
        before = len(pos.build.legs)
        pos.build = replace(pos.build, legs=list(pos.build.legs) + comps)
        pos.units_open = list(pos.units_open) + [c.units for c in comps]
        pos.costs_paid += costs
        if self.store is not None:
            self.store.change_sim_trade(trade_id, "legs", before, len(pos.build.legs), reason,
                                      {"spot": priced.frame.spot, "vix": priced.frame.vix}, ts=now)
        self._log("hedge", trade_id, now, reason=reason, legs=[c.to_dict() for c in comps], costs=costs)
        pos.last_mark = self._mark(pos, priced, now)
        return pos

    def book(self, trade_id: str, fraction: float, reason: str, priced: PricedChain, now: datetime) -> int:
        """Exit a share of every leg's open units (rounded down). Returns units booked."""
        pos = self._open(trade_id)
        take = [int(u * fraction) for u in pos.units_open]
        if not any(take):
            self._log("book_skipped", trade_id, now, reason=reason, units_open=list(pos.units_open))
            return 0
        if all(t >= u for t, u in zip(take, pos.units_open)):
            self.exit(trade_id, reason, priced, now)
            return sum(take)
        mult = pos.build.multiple
        booked = []
        for i, (c, k) in enumerate(zip(pos.build.legs, take)):
            if k <= 0:
                continue
            px = self._close_price(c, priced, now)
            fill = self._fill(c, px, closing=True)
            pos.realized_gross += c.side * k * mult * (fill - c.entry)
            pos.costs_paid += self.costs.order_cost(fill, k * mult)
            pos.units_open[i] -= k
            booked.append({"leg": i, "units": k, "fill": fill})
        self._log("book", trade_id, now, reason=reason, booked=booked, units_open=list(pos.units_open))
        return sum(take)

    def set_sl(self, trade_id: str, new_sl: float, reason: str, now: datetime | None = None,
                  widen_rule: str | None = None) -> None:
        """Guardrails: tighten freely; widen only with an explicit rule and never beyond the original
        plan; an SL is never removed."""
        pos = self._open(trade_id)
        if new_sl is None or not finite(new_sl):
            raise GuardrailError("an SL is never removed")
        if new_sl < pos.sl_gd:
            if widen_rule is None:
                raise GuardrailError("SL can only be tightened without an explicit widening rule")
            if new_sl < pos.original_sl_gd:
                raise GuardrailError("SL is never widened beyond the original plan")
        if new_sl == pos.sl_gd:
            return
        old, pos.sl_gd = pos.sl_gd, new_sl
        state = {"spot": pos.last_mark.spot if pos.last_mark else None, "gd": pos.last_mark.gd if pos.last_mark else None}
        if self.store is not None:
            self.store.change_sim_trade(trade_id, "sl", old, new_sl, reason, state, ts=now)
        self._log("sl", trade_id, now, old=old, new=new_sl, reason=reason, widen_rule=widen_rule)

    def set_target(self, trade_id: str, new_target: float, reason: str, now: datetime | None = None) -> None:
        pos = self._open(trade_id)
        old, pos.target_gd = pos.target_gd, new_target
        if self.store is not None:
            self.store.change_sim_trade(trade_id, "target", old, new_target, reason, {}, ts=now)
        self._log("target", trade_id, now, old=old, new=new_target, reason=reason)

    def set_underlying_sl(self, trade_id: str, level: float, reason: str, now: datetime | None = None) -> None:
        """Underlying level that exits the trade; it only ever moves in the trade's favour."""
        pos = self._open(trade_id)
        current = pos.underlying_sl
        if current is not None:
            looser = level < current if pos.direction >= 0 else level > current
            if looser:
                raise GuardrailError("the underlying SL can only be tightened")
        pos.underlying_sl = level
        self._log("underlying_sl", trade_id, now, old=current, new=level, reason=reason)

    def abandon_all(self, reason: str, now: datetime | None = None) -> int:
        """Drop open positions without a fill (for example when the synthetic market is rebuilt)."""
        count = 0
        for pos in self.open_positions():
            pos.status = "abandoned"
            pos.exit_reason = reason
            pos.exited_at = localize(now or now_local(self.cfg), self.cfg)
            self._log("abandon", pos.trade_id, now, reason=reason)
            count += 1
        return count

    # ---- views -------------------------------------------------------------------------------

    def open_positions(self) -> list[Position]:
        return [p for p in self.positions.values() if p.status == "open"]

    def closed_positions(self) -> list[Position]:
        return [p for p in self.positions.values() if p.status == "exited"]

    def state(self, now: datetime | None = None, journal_tail: int = 40) -> dict:
        now = localize(now or now_local(self.cfg), self.cfg)
        positions = sorted(self.positions.values(), key=lambda p: (p.status != "open", p.opened_at), reverse=False)
        return {
            "mode": self.mode,
            "positions": [p.summary() for p in positions],
            "journal": self.actions[-journal_tail:][::-1],
            "risk": self.risk.status(now, self.open_positions()) if self.risk is not None else None,
            "exit_manager": (asdict(self.exit_manager.rules)
                                if self.exit_manager is not None and hasattr(self.exit_manager, "rules") else None),
        }
