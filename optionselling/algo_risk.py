"""The algo's risk book: how much it may risk, how often it may trade, and when it must stop.

The limits are the user's (12 Dec 2026): capital up to Rs 2.5 lakh, at most 3 intraday trades a day plus 1
BTST, and no minimum (a day or a week with no trade is fine). The rest are defaults taken from published
retail risk guidance, to be approved or changed by the user, not advice:

* risk per trade 1% of capital at the stop (guides range 0.5-2%; Rs 2,500 on Rs 2.5 lakh);
* daily loss limit 3% (stop for the day), weekly 6%, and a pause for review after a 10% fall from the
  equity peak;
* a bought option needs a planned reward at least 1.5 times its risk; a 40-50% win rate can then still pay;
* the premium paid for one trade at most 25% of capital; margin for one sold option at most 60%.

`check` says whether a planned trade may be opened now and why not; `lots` sizes it so the loss at its stop
stays within the risk per trade.
"""
from __future__ import annotations

import math
from dataclasses import asdict, dataclass, field
from datetime import date, datetime, timedelta


@dataclass(frozen=True)
class RiskLimits:
    capital: float = 250_000.0
    risk_per_trade: float = 0.01
    max_daily_loss: float = 0.03
    max_weekly_loss: float = 0.06
    pause_drawdown: float = 0.10
    max_intraday_trades: int = 3
    max_btst_trades: int = 1
    min_reward_risk: float = 1.5
    max_premium_share: float = 0.25
    max_margin_share: float = 0.60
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
    style: str                       # intraday, btst or swing
    side: int                        # +1 long Nifty, -1 short
    buying: bool                     # buying the option (True) or selling it
    premium: float                   # option price now
    loss_per_unit: float             # premium lost per option if the stop is hit
    gain_per_unit: float             # premium gained per option at the target (0 when there is no target)
    lot_size: int = 65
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
        risk_budget = lim.risk_per_trade * min(self.equity(), lim.capital)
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
        if plan.style == "btst" or plan.style == "swing":
            if self.opened_today.get("overnight", 0) >= lim.max_btst_trades:
                return False, "today's BTST trade is already used"
        elif self.opened_today.get("intraday", 0) >= lim.max_intraday_trades:
            return False, f"already {lim.max_intraday_trades} intraday trades today"
        if self.open_styles:
            return False, "a position is already open"
        if plan.buying and plan.gain_per_unit > 0 and plan.reward_risk < lim.min_reward_risk:
            return False, f"reward {plan.reward_risk:.2f}x the risk (needs {lim.min_reward_risk:g}x)"
        if plan.expected_r <= 0:
            return False, "no proven edge: this source has not been profitable out of sample"
        if self.lots(plan) < 1:
            return False, "one lot would risk more than the risk per trade"
        return True, ""

    def opened(self, plan: TradePlan, now: datetime) -> None:
        self._roll(now)
        key = "overnight" if plan.style in ("btst", "swing") else "intraday"
        self.opened_today[key] = self.opened_today.get(key, 0) + 1
        self.open_styles.append(plan.style)

    def closed_trade(self, style: str, net: float, when: datetime) -> None:
        if style in self.open_styles:
            self.open_styles.remove(style)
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
