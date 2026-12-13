"""The algo's risk book: how much it may risk, how often it may trade, and when it must stop.

The limits are the user's (12 Dec 2026): capital up to Rs 2.5 lakh; at most 3 trades a day, intraday and
multi-day together, of which only one multi-day position may be open at a time; one BTST a day on top; every
trade planned with a reward at least twice its risk; and no minimum (a day or a week with no trade is fine).
An intraday trade, a multi-day position and a BTST may be open together, one of each. The rest are defaults
taken from published retail risk guidance, to be approved or changed by the user, not advice:

* risk per trade at the stop: 1% of capital intraday (Rs 2,500 on Rs 2.5 lakh), 2% for BTST and multi-day
  trades, whose stops are a day's range wide (guides range 0.5-2%);
* daily loss limit 3% (stop for the day), weekly 6%, and a pause for review after a 10% fall from the
  equity peak;
* the premium paid for one trade at most 25% of capital; margin for one trade at most 60%, and for everything
  open together at most all of it.

`check` says whether a planned trade may be opened now and why not; `lots` sizes it so the loss at its stop
stays within the risk per trade.
"""
from __future__ import annotations

import math
from dataclasses import asdict, dataclass, field
from datetime import date, datetime, timedelta

from .underlyings import ACTIVE as _ACTIVE

_LOT = _ACTIVE.lot


@dataclass(frozen=True)
class RiskLimits:
    capital: float = 250_000.0
    risk_per_trade: float = 0.01
    max_daily_loss: float = 0.03
    max_weekly_loss: float = 0.06
    pause_drawdown: float = 0.10
    max_intraday_trades: int = 3     # trades a day other than the BTST: intraday and multi-day together
    max_btst_trades: int = 1
    max_multiday_open: int = 1       # multi-day positions open at once
    max_intraday_open: int = 1       # intraday positions open at once
    max_btst_open: int = 1           # BTST positions open at once
    min_reward_risk: float = 2.0     # planned reward : risk of every trade
    risk_per_trade_overnight: float = 0.02
    max_premium_share: float = 0.25
    max_margin_share: float = 0.60
    max_total_margin_share: float = 1.0
    max_lots: int = 10
    event_before_minutes: int = 60   # no new trade from this long before a high-importance event (RBI, Fed, Budget)
    event_after_minutes: int = 30    # ... until this long after it; nor one that would be held through it
    event_min_importance: int = 3    # 3 = high only; 2 adds medium events

    def to_dict(self) -> dict:
        return asdict(self)


@dataclass(frozen=True)
class TradePlan:
    """One candidate trade as the decision engine sees it."""
    source: str                      # the rule or model proposing it
    style: str                       # intraday, btst or swing (multi-day)
    side: int                        # +1 long Nifty, -1 short
    buying: bool                     # buying the option (True) or selling it
    premium: float                   # option price now
    loss_per_unit: float             # premium lost per option if the stop is hit
    gain_per_unit: float             # premium gained per option at the target (0 when there is no target)
    lot_size: int = _LOT
    margin_per_lot: float = 0.0      # for sold options
    expected_r: float = 0.0          # out-of-sample mean R of this source (the edge it has shown)
    until: datetime | None = None    # planned exit (time exit or last day of a swing), naive market time

    @property
    def reward_risk(self) -> float:
        return self.gain_per_unit / self.loss_per_unit if self.loss_per_unit > 0 else 0.0


@dataclass(frozen=True)
class EventTime:
    """A calendar event at its market time (naive, like the engine's clock)."""
    at: datetime
    title: str
    importance: int = 3


def event_block(events, now: datetime, until: datetime | None, lim: RiskLimits) -> str | None:
    """Why an event stops a new trade now, or None: inside the window around a high-importance event, or the
    event falls before the trade's planned exit (it would be held through it)."""
    for ev in events or ():
        if ev.importance < lim.event_min_importance:
            continue
        lo = ev.at - timedelta(minutes=lim.event_before_minutes)
        hi = ev.at + timedelta(minutes=lim.event_after_minutes)
        if lo <= now <= hi:
            return f"event blackout: {ev.title} at {ev.at:%d %b %H:%M}"
        if until is not None and now < ev.at <= until:
            return f"would be held through {ev.title} ({ev.at:%d %b %H:%M})"
    return None


@dataclass
class ClosedTrade:
    day: date
    net: float
    style: str


@dataclass
class AlgoRiskBook:
    limits: RiskLimits = field(default_factory=RiskLimits)
    closed: list[ClosedTrade] = field(default_factory=list)
    open_styles: list[str] = field(default_factory=list)
    open_margins: list[float] = field(default_factory=list)
    opened_today: dict[str, int] = field(default_factory=dict)
    today: date | None = None
    peak: float = 0.0

    def _roll(self, now: datetime) -> None:
        if self.today != now.date():
            self.today = now.date()
            self.opened_today = {}

    def equity(self) -> float:
        return self.limits.capital + sum(t.net for t in self.closed)

    def pnl_since(self, start: date) -> float:
        return sum(t.net for t in self.closed if t.day >= start)

    def lots(self, plan: TradePlan) -> int:
        """Lots so the loss at the stop stays within the risk per trade (0 when even one lot is too much)."""
        lim = self.limits
        share = lim.risk_per_trade_overnight if plan.style in ("btst", "swing") else lim.risk_per_trade
        risk_budget = share * min(self.equity(), lim.capital)
        per_lot = plan.loss_per_unit * plan.lot_size
        if per_lot <= 0:
            return 0
        n = math.floor(risk_budget / per_lot)
        if plan.buying and plan.premium > 0:
            n = min(n, math.floor(lim.max_premium_share * lim.capital / (plan.premium * plan.lot_size)))
        if not plan.buying and plan.margin_per_lot > 0:
            n = min(n, math.floor(lim.max_margin_share * lim.capital / plan.margin_per_lot))
        return max(0, min(n, lim.max_lots))

    def check(self, plan: TradePlan, now: datetime, events=()) -> tuple[bool, str]:
        """May this trade be opened now? (True, "") or (False, the reason)."""
        self._roll(now)
        lim = self.limits
        cap = lim.capital
        if self.pnl_since(now.date()) <= -lim.max_daily_loss * cap:
            return False, f"daily loss limit reached ({100 * lim.max_daily_loss:g}% of capital)"
        week_start = now.date() - timedelta(days=now.weekday())
        if self.pnl_since(week_start) <= -lim.max_weekly_loss * cap:
            return False, f"weekly loss limit reached ({100 * lim.max_weekly_loss:g}% of capital)"
        eq = self.equity()
        self.peak = max(self.peak, eq, cap)
        if eq <= self.peak * (1 - lim.pause_drawdown):
            return False, f"down {100 * lim.pause_drawdown:g}% from the peak: paused for review"
        blocked = event_block(events, now, plan.until, lim)
        if blocked:
            return False, blocked
        if plan.style == "btst":
            if self.opened_today.get("overnight", 0) >= lim.max_btst_trades:
                return False, "today's BTST trade is already used"
            if self.open_styles.count("btst") >= lim.max_btst_open:
                return False, "a BTST position is already open"
        else:
            if self.opened_today.get("intraday", 0) >= lim.max_intraday_trades:
                return False, f"already {lim.max_intraday_trades} trades today"
            if plan.style == "swing" and self.open_styles.count("swing") >= lim.max_multiday_open:
                return False, "a multi-day position is already open"
            if plan.style == "intraday" and self.open_styles.count("intraday") >= lim.max_intraday_open:
                return False, "an intraday position is already open"
        if plan.gain_per_unit <= 0:
            return False, "no target: every trade needs a planned reward"
        if plan.reward_risk < lim.min_reward_risk - 1e-9:
            return False, f"reward {plan.reward_risk:.2f}x the risk (needs {lim.min_reward_risk:g}x)"
        if plan.expected_r <= 0:
            return False, "no proven edge: this source has not been profitable out of sample"
        n = self.lots(plan)
        if n < 1:
            return False, "one lot would risk more than the risk per trade"
        need = n * (plan.margin_per_lot if not plan.buying or plan.margin_per_lot > 0 else plan.premium * plan.lot_size)
        if sum(self.open_margins) + need > lim.max_total_margin_share * lim.capital:
            return False, "not enough margin left with the open positions"
        return True, ""

    def opened(self, plan: TradePlan, now: datetime, lots: int | None = None) -> None:
        """Count a trade opened now. Day counters: "intraday" holds the day's trades other than the BTST
        (intraday and multi-day), "overnight" the BTST."""
        self._roll(now)
        key = "overnight" if plan.style == "btst" else "intraday"
        self.opened_today[key] = self.opened_today.get(key, 0) + 1
        self.open_styles.append(plan.style)
        n = self.lots(plan) if lots is None else lots
        per = plan.margin_per_lot if (not plan.buying or plan.margin_per_lot > 0) else plan.premium * plan.lot_size
        self.open_margins.append(n * per)

    def closed_trade(self, style: str, net: float, when: datetime) -> None:
        if style in self.open_styles:
            k = self.open_styles.index(style)
            self.open_styles.pop(k)
            if k < len(self.open_margins):
                self.open_margins.pop(k)
        self.closed.append(ClosedTrade(when.date(), net, style))
        self.peak = max(self.peak, self.equity())


def choose(plans: list[TradePlan], book: AlgoRiskBook, now: datetime,
           events=()) -> tuple[TradePlan | None, list[tuple[str, str]]]:
    """The best plan the risk book allows (highest proven edge, then reward to risk), or None with the reasons
    each candidate was turned down. None is a normal answer: no trade today."""
    reasons = []
    allowed = []
    for p in plans:
        ok, why = book.check(p, now, events)
        if ok:
            allowed.append(p)
        else:
            reasons.append((p.source, why))
    if not allowed:
        return None, reasons
    allowed.sort(key=lambda p: (p.expected_r, p.reward_risk), reverse=True)
    return allowed[0], reasons
