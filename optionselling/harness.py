"""Step 10: backtester.

Replays strategies and rules over history before they are trusted, for selling and buying alike
(both go through the same simulator):

* History: stored snapshots (intraday from our own logs, end-of-day from NSE imports) or
  synthetic sessions; priced once and reused by every plan.
* Plan: a strategy template plus entry rules (times of day, an optional filter), holding type,
  exit rules, size and fill mode. Fills default to the touch (bid / ask), plus slippage,
  brokerage and taxes, so the wide gaps of far OTM strikes are not hidden.
* Carry trades: positions held overnight are marked at the next session's first snapshot, so a
  SL that gaps through fills at the open, and every night held pays its theta (calendar
  days, weekends and holidays included).
* Walk-forward splits with a final untouched period, walk-forward selection between plans, results by
  regime (rule-based baseline until step 8), by tag (for example a step 22 verdict), and a
  comparison of two rule sets on the same history.
"""
from __future__ import annotations

import math
from dataclasses import dataclass, field, replace
from datetime import date, datetime, time, timedelta

import numpy as np

from .clock import capture_grid, is_operating_day
from .config import DEFAULT, Settings
from .costs import CostModel
from .feeds import SyntheticFeed
from .pricing import price_chain
from .buyer import LimitBreach, BuyerExitRules, RiskBook, RiskLimits, trade_metrics
from .simulator import SafeExitRule, Simulator
from .strategies import StrategyTemplate, build, pick_expiry, with_holding
from .telemetry import SESSION_KINDS


# --------------------------------------------------------------------------------------------
# History
# --------------------------------------------------------------------------------------------

# Synthetic regimes: VIX level, realized volatility as a share of VIX, and a daily drift in units of
# the day's volatility (its sign is drawn per trending episode).
REGIME_PARAMS = {
    "calm": {"vix": 11.0, "ratio": 0.6, "drift": 0.0},
    "trending": {"vix": 14.0, "ratio": 0.85, "drift": 0.7},
    "stressed": {"vix": 24.0, "ratio": 1.8, "drift": 0.0},
}


def synthetic_regime_path(days: int, seed: int = 1, persistence: float = 0.93, start: str = "calm") -> list[str]:
    """A persistent sequence of calm, trending and stressed days: each day keeps its regime with a set probability."""
    import random

    rng = random.Random(seed)
    names = list(REGIME_PARAMS)
    out, cur = [], start
    for _ in range(days):
        out.append(cur)
        if rng.random() > persistence:
            cur = rng.choice([n for n in names if n != cur])
    return out


@dataclass(frozen=True)
class Shock:
    """An event move in a synthetic history. `size` is in daily standard moves (signed); `at` None is
    an overnight gap at the open. VIX points are added before the event and after it (negative = crush);
    moves are `after_ratio` times larger for `after_hours` afterwards, and `follow_share` of the move
    comes after the first jump, spread over those hours (news keeps moving the market for a while)."""
    size: float
    at: time | None = None
    vix_before: float = 0.0
    vix_after: float = 0.0
    after_ratio: float = 1.0
    after_hours: float = 2.0
    follow_share: float = 0.0
    category: str = "global"
    title: str = "Event"
    scheduled: bool = True
    importance: int = 3


def synthetic_shocks(days: int, seed: int = 1, every: int = 8, size: float = 3.0, overnight_share: float = 0.5,
                     scheduled_share: float = 0.6, at: time = time(12, 30)) -> dict[int, Shock]:
    """Random event days, about one in `every` sessions: some overnight gaps, some intraday jumps;
    a share of them scheduled (on the event calendar) and the rest surprises."""
    import random

    rng = random.Random(seed + 503)
    out = {}
    for i in range(10, days):
        if rng.random() >= 1.0 / every:
            continue
        sign = rng.choice((1.0, -1.0))
        overnight = rng.random() < overnight_share
        scheduled = rng.random() < scheduled_share
        out[i] = Shock(size=sign * size * rng.uniform(0.7, 1.3), at=None if overnight else at,
                       vix_before=1.5 if scheduled and not overnight else 0.0,
                       vix_after=-1.5 if scheduled else 2.0, after_ratio=2.0, after_hours=3.0, follow_share=0.4,
                       category=rng.choice(("rbi", "fed", "budget", "global")) if scheduled else "global",
                       title=f"{'Scheduled' if scheduled else 'Surprise'} event {i}", scheduled=scheduled)
    return out


def shock_events(history, shocks: dict[int, Shock], cfg: Settings = DEFAULT) -> list:
    """Event calendar items for the scheduled shocks of a synthetic history."""
    from .model import Event

    days = sorted({ts.date() for ts, _ in history})
    out = []
    for i, sh in sorted(shocks.items()):
        if sh.scheduled and i < len(days):
            out.append(Event(day=days[i], category=sh.category, title=sh.title, importance=sh.importance,
                             at=sh.at or cfg.market_open, source="synthetic"))
    return out


def synthetic_history(start: date, days: int, cfg: Settings = DEFAULT, interval_minutes: int = 15, seed: int = 7,
                      spot: float = 24000.0, vix: float = 13.0, realized_ratio: float = 0.75, strikes_each_side: int = 12,
                      holidays=frozenset(), ratio_by_day=None, gap_bias: float = 0.0,
                      regime_path: list[str] | None = None, shocks: dict | None = None) -> list[tuple[datetime, object]]:
    """Snapshots over `days` trading days from a synthetic market whose realized volatility
    is `realized_ratio` of its VIX (below one: IV rich; above one: IV cheap). `ratio_by_day(i)` can
    change that ratio per operating day to mix IV-rich and IV-cheap stretches. `gap_bias` makes the
    overnight gap lean with the previous close's strength (where it sat in the day's range): zero
    keeps a pure random walk, one moves the next open by half a day's volatility for a top close.
    `regime_path` (one regime name per operating day, see synthetic_regime_path) sets VIX, realized volatility
    and drift per day, so a regime model can be checked against the true regimes. `shocks` ({operating-day
    index: Shock}) adds event moves: an overnight gap when the shock has no time, otherwise a jump at that
    time with VIX raised before it, VIX crushed after it and stronger moves for a while afterwards."""
    feed = SyntheticFeed(spot=spot, vix=vix, strikes_each_side=strikes_each_side, seed=seed, move_spot=True,
                         expiry_base=start, realized_ratio=realized_ratio, cfg=cfg)
    step_cfg = replace(cfg, capture_interval_minutes=interval_minutes)
    out = []
    day = start
    taken = 0
    sign, last_regime = 1.0, None
    import random as _random

    rng = _random.Random(seed + 101)
    while taken < days:
        if is_operating_day(day, holidays):
            if ratio_by_day is not None:
                feed.realized_ratio = ratio_by_day(taken)
            slots = capture_grid(day, step_cfg)
            per_slot_drift = 0.0
            if regime_path is not None:
                regime_now = regime_path[min(taken, len(regime_path) - 1)]
                params = REGIME_PARAMS[regime_now]
                feed.vix = params["vix"]
                feed.realized_ratio = params["ratio"]
                if regime_now == "trending" and last_regime != "trending":
                    sign = rng.choice((1.0, -1.0))
                last_regime = regime_now
                daily_sd = params["vix"] / 100.0 * params["ratio"] / math.sqrt(252.0)
                per_slot_drift = sign * params["drift"] * daily_sd / max(len(slots), 1)
            shock = (shocks or {}).get(taken)
            base_vix, base_ratio = feed.vix, feed.realized_ratio
            if shock is not None:
                daily_sd = feed.vix / 100.0 * feed.realized_ratio / math.sqrt(252.0)
                if shock.at is None:              # overnight: the session opens with the gap
                    feed.pending_drift += shock.size * (1.0 - shock.follow_share) * daily_sd
                    feed.vix = base_vix + shock.vix_after
                    feed.realized_ratio = base_ratio * shock.after_ratio
                else:
                    feed.vix = base_vix + shock.vix_before
            day_spots = []
            jumped = False
            for slot in slots:
                if per_slot_drift:
                    feed.pending_drift += per_slot_drift
                if shock is not None and shock.at is not None:
                    hit = datetime.combine(day, shock.at, slot.tzinfo)
                    if hit <= slot and not jumped:
                        feed.pending_drift += shock.size * (1.0 - shock.follow_share) * daily_sd
                        feed.vix = base_vix + shock.vix_after
                        feed.realized_ratio = base_ratio * shock.after_ratio
                        jumped = True
                    elif jumped and slot >= hit + timedelta(hours=shock.after_hours):
                        feed.realized_ratio = base_ratio
                elif shock is not None and slot >= slots[0] + timedelta(hours=shock.after_hours):
                    feed.realized_ratio = base_ratio
                if shock is not None and shock.follow_share:
                    start = slots[0] if shock.at is None else datetime.combine(day, shock.at, slot.tzinfo)
                    if start < slot <= start + timedelta(hours=shock.after_hours) and (shock.at is None or jumped):
                        per = step_cfg.capture_interval_minutes / 60.0 / shock.after_hours
                        feed.pending_drift += shock.size * shock.follow_share * per * daily_sd
                frame = feed.fetch_frame(slot)
                out.append((slot, frame))
                day_spots.append(frame.spot)
            if shock is not None:
                feed.vix, feed.realized_ratio = base_vix, base_ratio
            taken += 1
            if gap_bias and len(day_spots) > 1:
                hi, lo = max(day_spots), min(day_spots)
                strength = (day_spots[-1] - lo) / (hi - lo) if hi > lo else 0.5
                daily_sd = vix / 100.0 * feed.realized_ratio / math.sqrt(252.0)
                feed.pending_drift = gap_bias * (strength - 0.5) * daily_sd
        day += timedelta(days=1)
    return out


def _bar_path(bar: dict, n: int, rng, noise: float = 1.0) -> list[float]:
    """Spot levels at n captures through one real daily bar: opens at the open, touches the low and
    the high (the low first on an up day, the high first on a down day) and ends at the close. Each
    stretch is a Brownian bridge whose step size comes from the day's high-low range (scaled by `noise`),
    kept inside that range."""
    o, h, l, c = (float(bar[k]) for k in ("open", "high", "low", "close"))
    h, l = max(h, o, c), min(l, o, c)
    if n == 1:
        return [c]
    first, second = (l, h) if c >= o else (h, l)
    i1 = max(1, min(n - 3, int(round(rng.uniform(0.1, 0.45) * (n - 1)))))
    i2 = max(i1 + 1, min(n - 2, int(round(rng.uniform(0.55, 0.9) * (n - 1)))))
    marks = [(0, o), (i1, first), (i2, second), (n - 1, c)]
    day_sd = math.log(h / l) / (2.0 * math.sqrt(math.log(2.0))) if h > l > 0 else 0.0   # range-based daily move
    step_sd = noise * day_sd / math.sqrt(n - 1)
    out = [o]
    for (ia, va), (ib, vb) in zip(marks, marks[1:]):
        m = ib - ia
        walk = [0.0]
        for _ in range(m):
            walk.append(walk[-1] + rng.gauss(0.0, step_sd))
        for j in range(1, m + 1):
            base = math.log(va) + (math.log(vb) - math.log(va)) * j / m
            bridge = walk[j] - walk[-1] * j / m
            out.append(min(max(math.exp(base + bridge), l), h))
    return out


def bar_history(bars, cfg: Settings = DEFAULT, interval_minutes: int = 15, seed: int = 7, strikes_each_side: int = 16,
                vix: float = 13.0, strike_step: float = 50.0, noise: float = 1.0) -> list[tuple[datetime, object]]:
    """Snapshots built from real daily bars: the spot follows each day's open, low, high and close
    (which extreme comes first and the path in between are drawn with `seed`) and the chain is priced at the real
    closing VIX, moved linearly from the previous close through the session. Option prices come from the
    synthetic market's IV smile, so this tests exit rules on real moves and real VIX levels,
    not on real quotes. Days without a VIX close keep the previous one."""
    import random as _random

    bars = sorted((b for b in bars if all(b.get(k) is not None and math.isfinite(float(b[k]))
                                          for k in ("open", "high", "low", "close"))), key=lambda b: b["day"])
    if not bars:
        raise ValueError("no complete daily bars")
    rng = _random.Random(seed)
    start = date.fromisoformat(bars[0]["day"])
    feed = SyntheticFeed(spot=float(bars[0]["open"]), vix=vix, strikes_each_side=strikes_each_side, strike_step=strike_step,
                         move_spot=False, seed=seed, expiry_base=start, cfg=cfg)
    step_cfg = replace(cfg, capture_interval_minutes=interval_minutes)
    out = []
    prev_vix = None
    for bar in bars:
        day = date.fromisoformat(bar["day"])
        slots = capture_grid(day, step_cfg)
        close_vix = bar.get("vix_close")
        close_vix = float(close_vix) if close_vix is not None and math.isfinite(float(close_vix)) else (prev_vix or vix)
        open_vix = prev_vix if prev_vix is not None else close_vix
        for i, (slot, level) in enumerate(zip(slots, _bar_path(bar, len(slots), rng, noise))):
            feed.spot = level
            feed.vix = open_vix + (close_vix - open_vix) * (i / max(len(slots) - 1, 1))
            out.append((slot, feed.fetch_frame(slot)))
        prev_vix = close_vix
    return out


def store_history(store, start: datetime, end: datetime, kinds: tuple[str, ...] = SESSION_KINDS + ("eod",)):
    """Stored snapshots sorted by time (our own intraday logs and end-of-day captures)."""
    frames = [store.load_frame(c["capture_id"]) for c in store.captures_between(start, end, kinds=kinds)]
    return [(f.ts, f) for f in frames]


def price_history(history, cfg: Settings = DEFAULT) -> list[tuple[datetime, object]]:
    out = []
    for ts, frame in history:
        try:
            priced = price_chain(frame, cfg, ts)
        except ValueError:
            continue
        if priced.nearest_expiry() is not None:
            out.append((ts, priced))
    return out


def bars_from_history(priced_history) -> list[dict]:
    """Daily open, high, low and close of the spot (and the closing VIX) from a history's snapshots."""
    days: dict[date, list[float]] = {}
    vixs: dict[date, float] = {}
    for ts, item in priced_history:
        frame = getattr(item, "frame", item)
        days.setdefault(ts.date(), []).append(frame.spot)
        vixs[ts.date()] = frame.vix
    return [{"day": d.isoformat(), "open": v[0], "high": max(v), "low": min(v), "close": v[-1], "vix_close": vixs[d]}
            for d, v in sorted(days.items())]


# --------------------------------------------------------------------------------------------
# Plans and results
# --------------------------------------------------------------------------------------------


@dataclass(frozen=True)
class Plan:
    name: str
    template: StrategyTemplate
    entry_times: tuple[time, ...] = (time(10, 0),)
    holding: str = "intraday"
    units: int = 1
    fill: str = "touch"
    safe_exit: SafeExitRule | None = None
    buyer_rules: BuyerExitRules | None = None
    max_open: int = 1
    entry_filter: object = None   # function(priced, ctx) -> True to take, anything else is the skip reason
    tag: object = None             # function(priced, build, ctx) -> label kept with the trade
    builder: object = None         # function(priced, ctx) -> {"build", "holding", "buyer_rules"} or a skip reason


@dataclass
class TradeRecord:
    trade_id: str
    plan: str
    family: str
    holding: str
    day: date
    opened_at: datetime
    exited_at: datetime | None
    reason: str | None
    gd: float
    costs: float
    decay_paid: float
    premium_paid: float
    tag: object = None
    regime: str | None = None

    def as_metric(self) -> dict:
        return {"gd": self.gd, "decay_paid": self.decay_paid}


@dataclass
class HarnessResult:
    plan: str
    trades: list[TradeRecord]
    refused: list[dict] = field(default_factory=list)
    skipped: list[dict] = field(default_factory=list)
    days: list[date] = field(default_factory=list)
    overnight: list[dict] = field(default_factory=list)            # P and L change of each trade over each night
    overnight_decisions: list[dict] = field(default_factory=list)  # step 14 plans, when a planner is used
    news_alerts: list[dict] = field(default_factory=list)          # step 15 alerts, when a news sl is used

    def overnight_metrics(self, family: str | None = None) -> dict:
        """Nights held, total overnight loss (positive number), profit, net and the worst night."""
        moves = [m["change"] for m in self.overnight if family is None or m["family"] == family]
        losses = [-x for x in moves if x < 0]
        profits = [x for x in moves if x > 0]
        return {"nights": len(moves), "loss": float(sum(losses)), "profit": float(sum(profits)),
                "net": float(sum(moves)), "worst": float(min(moves)) if moves else math.nan,
                "worst_5pct": float(np.mean(np.sort(moves)[:max(1, len(moves) // 20)])) if moves else math.nan}

    def metrics(self, trades: list[TradeRecord] | None = None) -> dict:
        chosen = self.trades if trades is None else trades
        m = trade_metrics([r.as_metric() for r in chosen])
        m["costs"] = sum(r.costs for r in chosen)
        m["gd_total"] = sum(r.gd for r in chosen)
        return m

    def by(self, attr: str) -> dict:
        groups: dict = {}
        for r in self.trades:
            groups.setdefault(getattr(r, attr), []).append(r)
        return {k: self.metrics(v) for k, v in groups.items()}

    def by_split(self, splits, reveal_final: bool = False) -> dict:
        """Metrics per walk-forward split. The final period stays untouched unless asked for."""
        out = {}
        for label, first, last in splits:
            if label == "final" and not reveal_final:
                out[label] = "untouched"
                continue
            out[label] = self.metrics([r for r in self.trades if first <= r.day <= last])
        return out

    def risk_adjusted(self, trades: list[TradeRecord] | None = None) -> dict:
        """Mean P and L per trade over its spread, tail loss (mean of the worst 5 percent), max drawdown."""
        import numpy as np

        xs = np.array([r.gd for r in (self.trades if trades is None else trades)])
        if len(xs) < 2:
            return {"trades": len(xs), "ratio": math.nan, "tail": math.nan, "max_drawdown": math.nan, "mean": math.nan}
        k = max(1, int(round(len(xs) * 0.05)))
        cum = np.cumsum(xs)
        drawdown = float(np.max(np.maximum.accumulate(np.concatenate([[0.0], cum]))[1:] - cum)) if len(cum) else 0.0
        return {"trades": len(xs), "mean": float(xs.mean()), "ratio": float(xs.mean() / xs.std(ddof=1)) if xs.std(ddof=1) else math.nan,
                "tail": float(np.sort(xs)[:k].mean()), "max_drawdown": drawdown}

    def reasons(self) -> dict:
        counts: dict = {}
        for r in self.trades:
            counts[r.reason] = counts.get(r.reason, 0) + 1
        return counts


def walk_forward_splits(days: list[date], folds: int = 3, final_fraction: float = 0.2) -> list[tuple[str, date, date]]:
    """Consecutive folds over the first part of the history, then a final untouched period."""
    days = sorted(set(days))
    if len(days) < folds + 1:
        raise ValueError("not enough days for the requested folds")
    n_final = max(1, int(round(len(days) * final_fraction)))
    body = days[: len(days) - n_final]
    size = max(1, len(body) // folds)
    out = []
    for i in range(folds):
        first = body[i * size]
        last = body[-1] if i == folds - 1 else body[(i + 1) * size - 1]
        out.append((f"fold{i + 1}", first, last))
    out.append(("final", days[len(days) - n_final], days[-1]))
    return out


# --------------------------------------------------------------------------------------------
# Backtest
# --------------------------------------------------------------------------------------------


def _carry_template(plan: Plan) -> StrategyTemplate:
    if plan.template.family == "buying" or plan.holding != "intraday":
        return with_holding(plan.template, plan.holding)
    return plan.template


def backtest(plan: Plan, priced_history, cfg: Settings = DEFAULT, costs: CostModel | None = None,
                risk_limits: RiskLimits | None = None, events=(), holidays=frozenset(), regimes: dict | None = None,
                context: dict | None = None, exit_manager=None, overnight=None, news=None,
                on_capture=None) -> HarnessResult:
    """Trade one plan over a priced history through the shared simulator, costs always included.
    `on_capture(sim, priced, ts)` trades after the marks at every snapshot (a builder may carry its
    own as `builder.on_capture`, as the step 16 generator does for its daily loss limit)."""
    if not priced_history:
        raise ValueError("empty history")
    costs = costs or CostModel.from_settings(cfg)
    risk = RiskBook(risk_limits, cfg, costs) if risk_limits is not None else None
    sim = Simulator(cfg, costs=costs, risk=risk, holidays=holidays, touch_fills=plan.fill == "touch",
                    exit_manager=exit_manager)
    template = _carry_template(plan)
    taken: set = set()
    tags: dict = {}
    days_seen: list[date] = []
    result = HarnessResult(plan.name, [])
    ctx = dict(context or {})
    closes: list[float] = []
    bars: list[dict] = []
    today: dict = {}
    last_spot = math.nan  # the previous capture's spot, set at the end of each pass
    planned_days: set = set()
    hook = on_capture or getattr(plan.builder, "on_capture", None)
    for ts, priced in priced_history:
        day = ts.date()
        spot = priced.frame.spot
        at_close: dict = {}
        if not days_seen or days_seen[-1] != day:
            if days_seen:
                closes.append(last_spot)
                bars.append(dict(today))
                at_close = {p.trade_id: p.last_mark.gd for p in sim.open_positions() if p.last_mark is not None}
            days_seen.append(day)
            today = {"day": day.isoformat(), "open": spot, "high": spot, "low": spot, "close": spot}
        today.update(high=max(today["high"], spot), low=min(today["low"], spot), close=spot, vix_close=priced.frame.vix)
        last_spot = spot
        if news is not None:  # step 15: headlines that have arrived tighten risk before the trades are marked
            result.news_alerts += news.on_capture(sim, priced, ts)
        sim.mark(priced, ts, events)
        for trade_id, before in at_close.items():
            pos = sim.positions[trade_id]
            after = pos.last_mark.gd if pos.status == "open" else pos.final_gd
            result.overnight.append({"trade_id": trade_id, "night_of": days_seen[-2].isoformat(), "family": pos.family,
                                     "change": after - before})
        if overnight is not None and day not in planned_days and ts.time() >= overnight.rules.decide_at \
                and is_operating_day(day, holidays):
            planned_days.add(day)
            alert = news.alert_today(ts) if news is not None else None
            made = overnight.decide_and_apply(sim, priced, ts, list(bars), dict(today), events, holidays, news_alert=alert)
            result.overnight_decisions += [d.summary() for d in made if d.action != "none"]
        if hook is not None:
            hook(sim, priced, ts)
        for at in plan.entry_times:
            key = (day, at)
            if key in taken or ts < datetime.combine(day, at, ts.tzinfo):
                continue
            taken.add(key)
            if not is_operating_day(day, holidays):
                continue
            if len(sim.open_positions()) >= plan.max_open:
                result.skipped.append({"ts": ts, "reason": "maximum open positions"})
                continue
            if news is not None and news.paused(ts):
                result.skipped.append({"ts": ts, "reason": "news pause: no new trades after a major headline"})
                continue
            ctx.update({"ts": ts, "day": day, "closes": list(closes), "bars": list(bars), "today": dict(today),
                        "sim": sim, "plan": plan, "holidays": holidays, "events": events})
            if plan.entry_filter is not None:
                verdict = plan.entry_filter(priced, ctx)
                if verdict is not True:
                    result.skipped.append({"ts": ts, "reason": verdict or "filter"})
                    continue
            holding, rules = plan.holding, plan.buyer_rules
            if plan.builder is not None:
                made = plan.builder(priced, ctx)
                if not isinstance(made, dict):
                    result.skipped.append({"ts": ts, "reason": made or "builder"})
                    continue
                b = made["build"]
                holding = made.get("holding", holding)
                rules = made.get("buyer_rules", rules)
            else:
                expiry = pick_expiry(priced, template.expiry_rule) if template.expiry_rule else priced.nearest_expiry()
                try:
                    b = build(template, priced, expiry, units=plan.units, fill=plan.fill, cfg=cfg)
                except ValueError as err:
                    result.skipped.append({"ts": ts, "reason": str(err)})
                    continue
            try:
                pos = sim.place(b, priced, ts, holding=holding, safe_exit=plan.safe_exit, buyer_rules=rules)
            except LimitBreach as err:
                result.refused.append({"ts": ts, "reasons": err.reasons})
                continue
            tags[pos.trade_id] = plan.tag(priced, b, ctx) if plan.tag is not None else None
    last_ts, last_priced = priced_history[-1]
    for pos in sim.open_positions():
        sim.exit(pos.trade_id, "end_of_history", last_priced, last_ts)
    for pos in sim.positions.values():
        if pos.status != "exited":
            continue
        result.trades.append(TradeRecord(
            trade_id=pos.trade_id, plan=plan.name, family=pos.family, holding=pos.holding, day=pos.opened_at.date(),
            opened_at=pos.opened_at, exited_at=pos.exited_at, reason=pos.exit_reason, gd=pos.final_gd,
            costs=pos.costs_paid, decay_paid=max(0.0, -pos.decay_accrued), premium_paid=pos.premium_paid,
            tag=tags.get(pos.trade_id),
            regime=(regimes or {}).get(pos.opened_at.date().isoformat()) if regimes is not None else None,
        ))
    result.days = days_seen
    return result


def compare_plans(plans: list[Plan], priced_history, **kwargs) -> dict[str, HarnessResult]:
    return {p.name: backtest(p, priced_history, **kwargs) for p in plans}


def walk_forward_choice(plans: list[Plan], priced_history, splits, key: str = "expectancy", **kwargs) -> list[dict]:
    """For each fold after the first, choose the plan that was best on the folds before it and
    report how that choice did on the fold itself. The final period stays untouched."""
    results = compare_plans(plans, priced_history, **kwargs)
    folds = [s for s in splits if s[0] != "final"]
    out = []
    for i in range(1, len(folds)):
        first, last = folds[0][1], folds[i - 1][2]
        scored = []
        for name, res in results.items():
            m = res.metrics([r for r in res.trades if first <= r.day <= last])
            value = m.get(key)
            scored.append((value if value is not None and not (isinstance(value, float) and math.isnan(value)) else -math.inf, name))
        best = max(scored)[1]
        label, f_first, f_last = folds[i]
        chosen = results[best]
        out.append({"fold": label, "chosen": best,
                    "metrics": chosen.metrics([r for r in chosen.trades if f_first <= r.day <= f_last])})
    return out


def fixed_buyer_rules(premium_sl_pct: float = 0.35, target_r: float = 1.0) -> BuyerExitRules:
    """A fixed SL and target for buyers (no booking, trail, time stop, decay or event rules),
    the baseline that the step 20 rule set has to beat."""
    return BuyerExitRules(premium_sl_pct=premium_sl_pct, book_at_r=target_r, book_fraction=1.0,
                                time_stop_minutes=10 ** 6, time_stop_sessions=10 ** 6, decay_vs_profit_fraction=1e9,
                                event_exit=False)


EXIT_CASES = (("intraday", time(10, 0)), ("btst", time(15, 10)))


def compare_exit_rules(worlds, cfg: Settings = DEFAULT, rules: BuyerExitRules | None = None,
                          baseline: BuyerExitRules | None = None,
                          strategies: tuple[str, ...] = ("long_call", "long_put"),
                          cases=EXIT_CASES, folds: int = 3, reveal_final: bool = False,
                          win_share: float = 2 / 3) -> dict:
    """Step 20 done-when on history: the buyer exit rules (`rules`, the step 20 set by default)
    against a fixed SL and target (`baseline`), for each buying strategy, holding and world.

    `worlds` is a list of (label, priced_history); several drawn paths over the same daily bars, or one
    stored history. Per holding the rule set beats the baseline when its mean expectancy is higher, it
    wins in at least `win_share` of the world and strategy cases, and its mean drawdown is no worse.
    Walk-forward folds are reported per case; the final period stays untouched unless `reveal_final`."""
    from .strategies import BUYING_LIBRARY

    rules = rules or BuyerExitRules()
    baseline = baseline or fixed_buyer_rules()
    sides = {"rules": rules, "baseline": baseline}
    out: dict = {"holding_types": {}, "worlds": [label for label, _ in worlds]}
    for holding, at in cases:
        rows = []
        reasons = {name: {} for name in sides}
        for label, priced in worlds:
            if not priced:
                continue
            days = sorted({ts.date() for ts, _ in priced})
            splits = walk_forward_splits(days, folds) if len(days) > folds else None
            for key in strategies:
                row = {"world": label, "strategy": key}
                for name, chosen in sides.items():
                    res = backtest(Plan(f"{key} {name}", BUYING_LIBRARY[key], entry_times=(at,),
                                           holding=holding, buyer_rules=chosen), priced, cfg)
                    m = res.metrics()
                    row[name] = {"trades": m["trades"], "expectancy": m["expectancy"], "gd_total": m["gd_total"],
                                 "win_rate": m["win_rate"], "max_drawdown": m["max_drawdown"]}
                    row[f"{name}_folds"] = res.by_split(splits, reveal_final) if splits else {}
                    for reason, count in res.reasons().items():
                        reasons[name][reason] = reasons[name].get(reason, 0) + count
                rows.append(row)
        out["holding_types"][holding] = _exit_verdict(rows, reasons, win_share)
    return out


def _exit_verdict(rows: list[dict], reasons: dict, win_share: float) -> dict:
    def mean(name, field_):
        xs = [r[name][field_] for r in rows if r[name]["trades"] and math.isfinite(r[name][field_])]
        return float(np.mean(xs)) if xs else math.nan

    scored = [r for r in rows if r["rules"]["trades"] and r["baseline"]["trades"]]
    wins = sum(1 for r in scored if r["rules"]["expectancy"] > r["baseline"]["expectancy"])
    summary = {name: {"expectancy": mean(name, "expectancy"), "gd_total": mean(name, "gd_total"),
                      "win_rate": mean(name, "win_rate"), "max_drawdown": mean(name, "max_drawdown"),
                      "trades": sum(r[name]["trades"] for r in rows), "reasons": reasons[name]}
               for name in ("rules", "baseline")}
    higher = summary["rules"]["expectancy"] > summary["baseline"]["expectancy"]
    often = bool(scored) and wins >= win_share * len(scored)
    drawdown_ok = not summary["rules"]["max_drawdown"] > summary["baseline"]["max_drawdown"]
    beats = bool(scored) and higher and often and drawdown_ok
    why = []
    if not scored:
        why.append("no trades on one side")
    else:
        if not higher:
            why.append("mean expectancy is not higher")
        if not often:
            why.append(f"wins {wins} of {len(scored)} cases, below {win_share:.0%}")
        if not drawdown_ok:
            why.append("mean drawdown is worse")
    return {"cases": rows, "wins": wins, "scored": len(scored), "summary": summary, "beats": beats,
            "why_not": why}


def summary_table(results: dict[str, HarnessResult]) -> list[dict]:
    rows = []
    for name, res in results.items():
        m = res.metrics()
        rows.append({"plan": name, "trades": m["trades"], "win_rate": m["win_rate"], "expectancy": m["expectancy"],
                     "avg_win": m["avg_win"], "avg_loss": m["avg_loss"], "gd_total": m["gd_total"],
                     "costs": m["costs"], "decay_paid": m["decay_paid"], "max_drawdown": m["max_drawdown"],
                     "longest_losing_streak": m["longest_losing_streak"], "refused": len(res.refused)})
    return rows
