"""Steps 20 and 24: buyer exits, risk limits and sizing.

A bought position has a capped loss (the premium paid) but theta works against it every
day. evaluate_buyer_exits() turns the step 20 rules into actions that the simulator applies
through the same exit path as selling trades:

* Premium SL: the simulator's SL sits at a set percent of the premium paid; an optional
  underlying level also exits, whichever comes first.
* Target and booking: book part at a multiple of R (R = planned loss at SL), move SL to cost.
* Trail: after the first target, trail SL under the highest P and L reached, or under a recent
  low (or high) of the underlying.
* Time stop: exit if the underlying has not moved as expected within the window.
* Theta budget: exit when one more day of theta costs more than a set share of
  the open profit.
* Expiry rules (intraday trades close the same session), event rules and the next-morning gap
  plan for carry trades.

RiskBook enforces the step 24 hard limits. No model can override them: place() in the simulator
checks them for every buy and there is no switch to skip the check.
"""
from __future__ import annotations

import math
from dataclasses import dataclass, field
from datetime import datetime, timedelta

from .clock import market_zone, next_operating_day, session_bounds
from .config import DEFAULT, Settings
from .costs import CostModel

CARRY_HOLDINGS = ("btst", "swing")
GAP_PLANS = ("hold_for_target", "exit_early")


class LimitBreach(Exception):
    """A new buy was refused by a hard limit."""

    def __init__(self, reasons: list[str], units_allowed: int = 0):
        super().__init__("; ".join(reasons))
        self.reasons = list(reasons)
        self.units_allowed = units_allowed


class GuardrailError(ValueError):
    """An SL change that would widen beyond the plan, or remove the SL."""


@dataclass(frozen=True)
class Action:
    kind: str        # exit | book | sl | underlying_sl | milestone
    reason: str
    value: float | None = None


@dataclass(frozen=True)
class BuyerExitRules:
    premium_sl_pct: float = 0.35          # exit when the position loses this share of the premium paid
    underlying_sl: float | None = None   # or when the spot crosses this level against the trade
    book_at_r: float = 1.0                  # book part at this multiple of R
    book_fraction: float = 0.5              # share of units booked at the first target
    trail_pct: float = 0.3                  # after the first target, SL keeps (1 - trail_pct) of the wall P and L
    trail_on_underlying: bool = False       # also trail an underlying level under the recent low (or over the high)
    trail_lookback: int = 3                 # marks used for that recent low or high
    time_stop_minutes: int = 60             # intraday window for the expected move
    time_stop_sessions: int = 2             # carry trades: by this session
    expected_move_points: float = 0.0       # favourable spot move that counts as "moved as expected"
    decay_vs_profit_fraction: float = 0.5     # carry trades: exit when a day of theta exceeds this share of open profit
    closing_buffer_minutes: int = 15        # every position exits this long before close on expiry day
    planned_final_day: bool = False         # carry trades may be held into the final day only when planned
    event_exit: bool = True              # exit or reduce before scheduled events
    event_window_hours: float = 18.0
    min_event_importance: int = 3
    gap_plan: str = "hold_for_target"         # carry trades: next-morning plan fixed at entry
    gap_exit_minutes: int = 20           # with "exit_early": exit this long after the next open

    def __post_init__(self) -> None:
        if not 0 < self.premium_sl_pct <= 1:
            raise ValueError("premium_sl_pct must be in (0, 1]")
        if self.gap_plan not in GAP_PLANS:
            raise ValueError(f"gap_plan must be one of {GAP_PLANS}")


def _moved(pos, spot: float, expected: float) -> bool:
    move = spot - pos.spot_at_entry
    signed = move * pos.direction if pos.direction else abs(move)
    return signed >= expected if expected > 0 else signed > 0


def _event_ahead(events, now: datetime, hours: float, min_importance: int, cfg: Settings):
    zone = market_zone(cfg)
    for ev in events or ():
        if ev.importance < min_importance:
            continue
        at = datetime.combine(ev.day, ev.at or cfg.market_open, zone)
        if now < at <= now + timedelta(hours=hours):
            return ev
    return None


def evaluate_buyer_exits(pos, mark, now: datetime, cfg: Settings = DEFAULT, events=(),
                               holidays=frozenset()) -> list[Action]:
    """Step 20 rules for one bought position at one mark. Pure: returns actions, changes nothing."""
    r = pos.buyer_rules
    if r is None:
        return []
    acts: list[Action] = []
    carry = pos.holding in CARRY_HOLDINGS
    expiry = pos.build.expiry
    open_dt, close_dt = session_bounds(now.date(), cfg)
    closing = now >= close_dt - timedelta(minutes=r.closing_buffer_minutes)

    # Expiry rules.
    if now.date() >= expiry and (closing or carry and not r.planned_final_day):
        return [Action("exit", "expiry_close" if now.date() >= expiry and closing else "final_day")]
    if carry and not r.planned_final_day and closing and next_operating_day(now.date(), holidays) >= expiry:
        return [Action("exit", "final_day")]
    if not carry and closing:
        return [Action("exit", "intraday_close")]  # an intraday trade never stays overnight

    # Event rules: IV usually falls after the event even when the move is right.
    if r.event_exit and _event_ahead(events, now, r.event_window_hours, r.min_event_importance, cfg):
        if sum(pos.units_open) >= 2 and not pos.event_reduced:
            acts += [Action("book", "event_reduce", 0.5), Action("milestone", "event_reduced")]
        else:
            return [Action("exit", "event")]

    # Gap plan for carry trades, fixed at entry.
    if (carry and r.gap_plan == "exit_early" and now.date() > pos.opened_at.date()
            and now >= open_dt + timedelta(minutes=r.gap_exit_minutes)):
        return acts + [Action("exit", "gap_plan")]

    # Underlying SL, whichever comes first with the premium SL.
    if pos.underlying_sl is not None:
        crossed = mark.spot <= pos.underlying_sl if pos.direction >= 0 else mark.spot >= pos.underlying_sl
        if crossed:
            return acts + [Action("exit", "underlying_sl")]

    # Target and booking, then trail.
    risk = r.premium_sl_pct * pos.premium_paid
    if not pos.first_target_hit and risk > 0 and mark.gd >= r.book_at_r * risk:
        acts += [Action("book", "target_book", r.book_fraction), Action("milestone", "first_target"),
                 Action("sl", "sl_to_cost", 0.0)]
    elif pos.first_target_hit:
        wall = max(pos.wall_gd, mark.gd)
        if wall > 0:
            candidate = wall * (1.0 - r.trail_pct)
            if candidate > pos.sl_gd:
                acts.append(Action("sl", "trail", candidate))
        if r.trail_on_underlying and len(pos.spot_marks) >= 2:
            recent = list(pos.spot_marks)[-r.trail_lookback:]
            level = min(recent) if pos.direction >= 0 else max(recent)
            current = pos.underlying_sl
            if current is None or (level > current if pos.direction >= 0 else level < current):
                acts.append(Action("underlying_sl", "trail_underlying", level))

    # Time stop.
    if not pos.first_target_hit and not _moved(pos, mark.spot, r.expected_move_points):
        if not carry and now - pos.opened_at >= timedelta(minutes=r.time_stop_minutes):
            return acts + [Action("exit", "time_stop")]
        if carry and mark.sessions_held >= r.time_stop_sessions:
            return acts + [Action("exit", "time_stop")]

    # Theta budget for carry trades.
    if carry and mark.gd > 0 and max(0.0, -mark.decay_per_day) > r.decay_vs_profit_fraction * mark.gd:
        return acts + [Action("exit", "decay_budget")]
    return acts


# --------------------------------------------------------------------------------------------
# Step 24: risk limits and sizing
# --------------------------------------------------------------------------------------------


@dataclass(frozen=True)
class RiskLimits:
    capital: float = 1_000_000.0
    risk_per_trade_pct: float = 0.01          # planned loss per trade capped at this share of capital
    max_premium_per_trade: float = 15_000.0
    max_premium_per_day: float = 30_000.0
    max_premium_per_week: float = 75_000.0
    max_open_carry_trades: int = 2
    max_open_risk_pct: float = 0.02         # all Nifty positions move together: one combined bet
    daily_loss_limit: float = 10_000.0
    weekly_loss_limit: float = 25_000.0
    streak_length: int = 3                  # cut size after this many losses in a row
    streak_size_factor: float = 0.5
    cooloff_minutes: int = 60               # no new buy this long after an SL is hit


@dataclass
class Verdict:
    allowed: bool
    units: int
    risk_per_unit: float
    reasons: list[str] = field(default_factory=list)


def trade_metrics(results: list[dict]) -> dict:
    """Win rate, average win, average loss, expectancy after costs, longest losing streak,
    maximum drawdown and theta paid, from closed trades ({"gd", "decay_paid"})."""
    gds = [float(r["gd"]) for r in results]
    n = len(gds)
    if not n:
        return {"trades": 0, "win_rate": math.nan, "avg_win": math.nan, "avg_loss": math.nan, "expectancy": math.nan,
                "longest_losing_streak": 0, "max_drawdown": 0.0, "decay_paid": 0.0}
    wins = [g for g in gds if g > 0]
    losses = [g for g in gds if g <= 0]
    longest = streak = 0
    for g in gds:
        streak = streak + 1 if g <= 0 else 0
        longest = max(longest, streak)
    wall = cum = drawdown = 0.0
    for g in gds:
        cum += g
        wall = max(wall, cum)
        drawdown = max(drawdown, wall - cum)
    return {
        "trades": n,
        "win_rate": len(wins) / n,
        "avg_win": sum(wins) / len(wins) if wins else 0.0,
        "avg_loss": sum(losses) / len(losses) if losses else 0.0,
        "expectancy": sum(gds) / n,
        "longest_losing_streak": longest,
        "max_drawdown": drawdown,
        "decay_paid": sum(float(r.get("decay_paid", 0.0)) for r in results),
    }


class RiskBook:
    """Hard limits for buying trades, enforced in the simulator and available to the evaluator."""

    def __init__(self, limits: RiskLimits | None = None, cfg: Settings = DEFAULT, costs: CostModel | None = None):
        self.limits = limits or RiskLimits()
        self.cfg = cfg
        self.costs = costs or CostModel.from_settings(cfg)
        self.opens: list[dict] = []
        self.closed: list[dict] = []
        self.last_sl_hit: datetime | None = None

    # ---- sizing ------------------------------------------------------------------------------

    def losing_streak(self) -> int:
        streak = 0
        for r in reversed(self.closed):
            if r["gd"] > 0:
                break
            streak += 1
        return streak

    def size_factor(self) -> float:
        return self.limits.streak_size_factor if self.losing_streak() >= self.limits.streak_length else 1.0

    def risk_of(self, build, holding: str, sl_pct: float) -> float:
        """Planned loss at SL; for carry trades the full premium, since a gap can skip the SL."""
        paid = max(-build.net_premium(), 0.0)
        share = 1.0 if holding in CARRY_HOLDINGS else sl_pct
        return paid * share + self.costs.round_trip(build.legs, build.multiple)

    def risk_per_unit(self, build, holding: str, sl_pct: float) -> float:
        sets = max(1, min(c.units for c in build.legs))
        return self.risk_of(build, holding, sl_pct) / sets

    def max_units(self, build, holding: str, sl_pct: float) -> int:
        cap = self.limits.risk_per_trade_pct * self.limits.capital * self.size_factor()
        per_unit = self.risk_per_unit(build, holding, sl_pct)
        return int(cap // per_unit) if per_unit > 0 else 0

    # ---- checks ------------------------------------------------------------------------------

    def _same_day(self, a: datetime, b: datetime) -> bool:
        return a.date() == b.date()

    def _same_week(self, a: datetime, b: datetime) -> bool:
        return a.isocalendar()[:2] == b.isocalendar()[:2]

    def realized(self, now: datetime, week: bool = False) -> float:
        match = self._same_week if week else self._same_day
        return sum(r["gd"] for r in self.closed if match(r["ts"], now))

    def premium_used(self, now: datetime, week: bool = False) -> float:
        match = self._same_week if week else self._same_day
        return sum(o["premium"] for o in self.opens if match(o["ts"], now))

    def open_risk(self, open_positions) -> float:
        total = 0.0
        for p in open_positions:
            if p.family != "buying":
                continue
            share = 1.0 if p.holding in CARRY_HOLDINGS else (p.buyer_rules.premium_sl_pct if p.buyer_rules else 1.0)
            total += p.open_premium_paid() * share
        return total

    def check(self, build, holding: str, now: datetime, open_positions, sl_pct: float) -> Verdict:
        lim = self.limits
        reasons: list[str] = []
        units = min(c.units for c in build.legs)
        per_unit = self.risk_per_unit(build, holding, sl_pct)
        allowed_units = self.max_units(build, holding, sl_pct)
        paid = max(-build.net_premium(), 0.0)

        if self.realized(now) <= -lim.daily_loss_limit:
            reasons.append("daily loss limit reached")
        if self.realized(now, week=True) <= -lim.weekly_loss_limit:
            reasons.append("weekly loss limit reached")
        if self.last_sl_hit is not None and now < self.last_sl_hit + timedelta(minutes=lim.cooloff_minutes):
            reasons.append("cool-off after an SL hit")
        if paid > lim.max_premium_per_trade:
            reasons.append(f"premium {paid:,.0f} above the per-trade maximum {lim.max_premium_per_trade:,.0f}")
        if self.premium_used(now) + paid > lim.max_premium_per_day:
            reasons.append("daily premium maximum reached")
        if self.premium_used(now, week=True) + paid > lim.max_premium_per_week:
            reasons.append("weekly premium maximum reached")
        if holding in CARRY_HOLDINGS:
            open_carry = sum(1 for p in open_positions if p.family == "buying" and p.holding in CARRY_HOLDINGS)
            if open_carry >= lim.max_open_carry_trades:
                reasons.append("maximum open carry trades reached")
        if self.open_risk(open_positions) + self.risk_of(build, holding, sl_pct) > lim.max_open_risk_pct * lim.capital:
            reasons.append("combined open risk on Nifty above its limit")
        direction = _direction_of(build)
        for p in open_positions:
            if p.family != "buying" or p.direction != direction or p.last_mark is None:
                continue
            move = p.last_mark.spot - p.spot_at_entry
            against = move * direction < 0 if direction else abs(move) == 0
            if against and p.last_mark.gd < -p.costs_paid:
                reasons.append("no averaging down: an open buy in the same direction has moved into loss")
                break
        if allowed_units < 1:
            reasons.append("risk per unit is above the per-trade risk cap")
        elif units > allowed_units:
            reasons.append(f"size above the risk cap: at most {allowed_units} units")
        return Verdict(not reasons, allowed_units, per_unit, reasons)

    # ---- bookkeeping -------------------------------------------------------------------------

    def record_open(self, pos, now: datetime) -> None:
        self.opens.append({"trade_id": pos.trade_id, "ts": now, "premium": pos.premium_paid})

    def record_close(self, pos, now: datetime) -> None:
        sl_hit = pos.exit_reason in ("sl", "premium_sl", "underlying_sl")
        self.closed.append({
            "trade_id": pos.trade_id, "ts": now, "gd": pos.final_gd, "sl_hit": sl_hit,
            "decay_paid": max(0.0, -pos.decay_accrued), "holding": pos.holding,
        })
        if sl_hit:
            self.last_sl_hit = now

    def metrics(self) -> dict:
        return trade_metrics(self.closed)

    def status(self, now: datetime, open_positions) -> dict:
        lim = self.limits
        cool = None
        if self.last_sl_hit is not None:
            left = (self.last_sl_hit + timedelta(minutes=lim.cooloff_minutes) - now).total_seconds() / 60
            cool = max(0.0, left)
        return {
            "limits": lim.__dict__,
            "realized_day": self.realized(now),
            "realized_week": self.realized(now, week=True),
            "premium_day": self.premium_used(now),
            "premium_week": self.premium_used(now, week=True),
            "open_carry_trades": sum(1 for p in open_positions if p.family == "buying" and p.holding in CARRY_HOLDINGS),
            "open_risk": self.open_risk(open_positions),
            "losing_streak": self.losing_streak(),
            "size_factor": self.size_factor(),
            "cooloff_minutes_left": cool,
            "metrics": self.metrics(),
        }


def _direction_of(build) -> int:
    """+1 when the structure profits as the spot rises, -1 when it profits as it falls, 0 when two-sided.

    Compares the payoff at expiry well above and well below the strikes, so it works for single
    legs, outlay sets, straddles and custom structures alike.
    """
    from .strategies import payoff_at_expiry

    strikes = [c.strike for c in build.legs]
    width = max(max(strikes) - min(strikes), 0.01 * max(strikes))
    lo, hi = min(strikes) - 2 * width, max(strikes) + 2 * width
    f_lo, f_hi = payoff_at_expiry(build, [lo, hi])
    diff = f_hi - f_lo
    if abs(diff) <= 0.25 * max(abs(f_hi), abs(f_lo), 1e-9):
        return 0
    return 1 if diff > 0 else -1


direction_of = _direction_of
