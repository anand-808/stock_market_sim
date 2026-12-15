"""Step 13: exit manager.

Changes SL and target dynamically during a trade, rules only (no ML). At each cycle it returns the
actions for one position: a tighter SL, a new target, a exit, or an alert. The simulator
applies them through its guardrails and journals every one with its reason.

Selling trades:
* Time rules: tighten SL as expiry approaches, exit before a fixed time on expiry day,
  move SL to cost once a set share of the premium has decayed.
* Profit lock: trail SL once a share of the maximum profit is reached.
* Event rules: before scheduled events, tighten SL, suggest an hedge, or exit.
* Volatility and chain rules: widen nothing; tighten or exit when VIX spikes by a set amount or
  when the call wall (or trough) that stood at entry breaks.
* Fall rule (step 7, only with a fall-response table): when the session is down by at least the
  smallest fall band from the previous close, read what usually follows such a fall in the current
  regime: tighten the SL once when the next session's volatility or VIX usually rises, exit when
  the next session's volatility usually trades far above its level. Previous closes are the last
  spot seen on each earlier day, or given with note_close().

Bought trades go through this same manager: their exits are the step 20 rules.

Guardrails: SL is only ever tightened here (widening needs an explicit rule and limit, which this
manager never proposes) and is never removed.
"""
from __future__ import annotations

import math
from dataclasses import dataclass
from datetime import date, datetime, timedelta

from .clock import market_zone, session_bounds
from .config import DEFAULT, Settings
from .fall_response import FallRules, band_of
from .model import Kind, finite
from .buyer import Action, evaluate_buyer_exits
from .strategies import INVERSE

EVENT_ACTIONS = ("tighten", "exit", "hedge")


@dataclass(frozen=True)
class ExitManagerRules:
    # Time rules
    tighten_days: float = 1.0                # within this many days of expiry ...
    tighten_keep: float = 0.5                # ... the SL keeps this share of its distance from cost
    exit_before_close_minutes: int = 45   # exit this long before the close on expiry day
    cost_after_decay: float = 0.5            # move SL to cost once this share of the premium has decayed
    # Profit lock
    lock_at: float = 0.5                     # once P and L reaches this share of the maximum profit ...
    lock_keep: float = 0.5                   # ... the SL trails to keep this share of the wall P and L
    # Event rules
    event_window_hours: float = 24.0
    min_event_importance: int = 3
    event_action: str = "tighten"
    event_keep: float = 0.5
    # Volatility and chain rules
    vix_tighten_points: float = 2.0           # VIX up this much since entry: tighten
    vix_exit_points: float = 4.0           # VIX up this much since entry: exit
    vix_keep: float = 0.5
    wall_break: str = "exit"              # "exit", "tighten" or "off"

    def __post_init__(self) -> None:
        if self.event_action not in EVENT_ACTIONS:
            raise ValueError(f"event_action must be one of {EVENT_ACTIONS}")
        if self.wall_break not in ("exit", "tighten", "off"):
            raise ValueError("wall_break must be exit, tighten or off")


class ExitManager:
    """One cycle of exit rules for any position; bought trades use the step 20 rules."""

    def __init__(self, rules: ExitManagerRules | None = None, cfg: Settings = DEFAULT, fall_table=None,
                 fall_rules: FallRules | None = None):
        self.rules = rules or ExitManagerRules()
        self.cfg = cfg
        self.fall_table = fall_table          # step 7 FallResponseTable, optional
        self.fall_rules = fall_rules or FallRules()
        self.regime: str | None = None         # current regime for the fall lookup, set by the caller
        self._last_spot: dict[date, float] = {}

    def note_close(self, day: date, close: float) -> None:
        """Give a previous session's close (for trades whose earlier sessions this manager did not see)."""
        if finite(close) and close > 0:
            self._last_spot[day] = float(close)

    def _seen(self, now: datetime, spot: float) -> None:
        if finite(spot) and spot > 0:
            self._last_spot[now.date()] = float(spot)
            if len(self._last_spot) > 12:
                for day in sorted(self._last_spot)[:-10]:
                    del self._last_spot[day]

    def fall_now(self, now: datetime, spot: float):
        """The table's reading for today's move from the previous close, or None when it is not a fall."""
        if self.fall_table is None:
            return None
        earlier = [d for d in self._last_spot if d < now.date()]
        if not earlier or not finite(spot):
            return None
        move = (spot / self._last_spot[max(earlier)] - 1.0) * 100.0
        if band_of(move) is None:
            return None
        return self.fall_table.lookup(move, self.regime)

    def evaluate(self, pos, mark, priced, now: datetime, events=(), holidays=frozenset()) -> list[Action]:
        self._seen(now, getattr(mark, "spot", math.nan))
        if pos.buyer_rules is not None:
            return evaluate_buyer_exits(pos, mark, now, self.cfg, events, holidays)
        return self._selling(pos, mark, priced, now, events)

    # ---- selling -----------------------------------------------------------------------------

    def _tighter(self, pos, level: float, reason: str, acts: list[Action]) -> None:
        if level > pos.sl_gd + 1e-9 and all(not (a.kind == "sl" and a.value >= level) for a in acts):
            acts[:] = [a for a in acts if a.kind != "sl"] + [Action("sl", reason, level)]

    def _selling(self, pos, mark, priced, now: datetime, events) -> list[Action]:
        r = self.rules
        acts: list[Action] = []
        expiry = pos.build.expiry
        close_dt = session_bounds(expiry, self.cfg)[1]

        # Time rules.
        if now.date() == expiry and now >= close_dt - timedelta(minutes=r.exit_before_close_minutes):
            return [Action("exit", "exit_time")]
        days_left = (close_dt - now).total_seconds() / 86400.0
        if days_left <= r.tighten_days and not pos.flags.get("near_expiry"):
            self._tighter(pos, pos.sl_gd * r.tighten_keep, "near_expiry", acts)
            acts.append(Action("flag", "near_expiry"))
        received = -sum(c.side * u * pos.build.multiple * c.entry
                        for c, u in zip(pos.build.legs, pos.units_open) if u > 0)
        if received > 0 and not pos.flags.get("decayed"):
            decayed = 1.0 - max(-mark.open_value, 0.0) / received
            if decayed >= r.cost_after_decay:
                self._tighter(pos, 0.0, "sl_to_cost_after_decay", acts)
                acts.append(Action("flag", "decayed"))

        # Profit lock.
        max_profit = pos.max_profit_at_entry
        if finite(max_profit) and max_profit > 0:
            wall = max(pos.wall_gd, mark.gd)
            if wall >= r.lock_at * max_profit:
                self._tighter(pos, wall * r.lock_keep, "profit_lock", acts)

        # Event rules.
        ev = self._event_ahead(events, now)
        if ev is not None:
            if r.event_action == "exit":
                return [Action("exit", "event")]
            if r.event_action == "hedge" and not pos.flags.get("hedge_suggested"):
                acts += [Action("alert", f"hedge suggested before {ev.title}: buy a wing beyond the issued strikes"),
                         Action("flag", "hedge_suggested")]
            if not pos.flags.get("event_tightened"):
                self._tighter(pos, pos.sl_gd * r.event_keep, f"event_ahead: {ev.title}", acts)
                acts.append(Action("flag", "event_tightened"))

        # Volatility and chain rules: widen nothing.
        vix_now, vix_then = priced.frame.vix, pos.vix_at_entry
        if finite(vix_now) and finite(vix_then):
            rise = vix_now - vix_then
            if rise >= r.vix_exit_points:
                return [Action("exit", "vix_spike")]
            if rise >= r.vix_tighten_points and not pos.flags.get("vix_tightened"):
                self._tighter(pos, pos.sl_gd * r.vix_keep, "vix_rise", acts)
                acts.append(Action("flag", "vix_tightened"))
        fall = self.fall_now(now, mark.spot)
        if fall is not None:
            pcr = self.fall_rules
            mult, vix_next = fall.vol_median(1), fall.vix_median()
            if finite(mult) and mult >= pcr.exit_multiple:
                return [Action("exit", "fall_response")]
            rising = (finite(mult) and mult >= pcr.tighten_multiple) or (finite(vix_next) and vix_next >= pcr.vix_warn_points)
            if rising and not pos.flags.get("fall_tightened"):
                self._tighter(pos, pos.sl_gd * pcr.keep, "fall_response", acts)
                acts.append(Action("flag", "fall_tightened"))
        if r.wall_break != "off" and self._wall_broken(pos, mark.spot):
            if r.wall_break == "exit":
                return [Action("exit", "wall_break")]
            if not pos.flags.get("wall_tightened"):
                self._tighter(pos, pos.sl_gd * 0.5, "wall_break", acts)
                acts.append(Action("flag", "wall_tightened"))
        return acts

    def _event_ahead(self, events, now: datetime):
        zone = market_zone(self.cfg)
        for ev in events or ():
            if ev.importance < self.rules.min_event_importance:
                continue
            at = datetime.combine(ev.day, ev.at or self.cfg.market_open, zone)
            if now < at <= now + timedelta(hours=self.rules.event_window_hours):
                return ev
        return None

    @staticmethod
    def _wall_broken(pos, spot: float) -> bool:
        levels = pos.levels_at_entry or {}
        wall, trough = levels.get("call_wall"), levels.get("put_wall")
        issued = [c for c in pos.build.legs if c.side == INVERSE]
        up = any(c.kind is Kind.UPPER for c in issued)
        down = any(c.kind is Kind.LOWER for c in issued)
        broke_up = up and finite(wall) and wall > pos.spot_at_entry and spot > wall
        broke_down = down and finite(trough) and trough < pos.spot_at_entry and spot < trough
        return bool(broke_up or broke_down)
