"""Desk view: one JSON-ready dict per snapshot for the local UI.

Trades the pricing engine, the chain analyzer and every strategy in the library on a frame and
returns plain values (NaN and infinities become None) so the page can render without any
further computation. Accepts the page's inputs: settings overrides, edited strategy templates
(units, exit rules, strike-rule values) and a custom strategy typed in leg by leg.
Selling and buying templates go through the same views.
"""
from __future__ import annotations

import dataclasses
import math
import threading
from collections import OrderedDict
from datetime import date, datetime

import numpy as np

from .analyzer import CAUTION, analyze, summary_text
from .config import DEFAULT, Settings
from .model import Kind, ChainFrame, finite
from .carry import CarryRules, carry_decision, gap_model_cached
from .edge import scan_edges
from .evaluator import EvaluatorSettings, evaluate_entry
from .fall_response import fall_table_cached
from .premium_model import trained_premium_model
from .regime import regime_view
from .pricing import PricedChain, atm_iv, implied_move, percentile_rank, price_chain, black_76_value
from .picker import _clean as _picker_clean
from .picker import pick_view
from .suggest import suggest
from .volatility import fit_cached, forecast_report
from .strategies import (
    DIRECT,
    FULL_LIBRARY,
    INVERSE,
    LIBRARY,
    STRATEGY_INFO,
    Leg,
    ExitRules,
    StrategyBuild,
    StrategyTemplate,
    build,
    describe,
    extremes,
    payoff_after,
    payoff_at_expiry,
    payoff_today,
    pick_expiry,
    side_of,
    template_from_dict,
    template_to_dict,
)

TABLE_MOVES_PCT = (-3, -2, -1, 0, 1, 2, 3)
CUSTOM_KEY = "custom"
CUSTOM_TITLE = "Custom strategy"
MAX_CUSTOM_LEGS = 12

# Settings the page may override: (type, lowest, highest).
SETTING_LIMITS = {
    "unit_multiple": (int, 1, 100_000),
    "carry_rate": (float, 0.0, 0.5),
    "scan_move_pct": (float, 0.005, 0.5),
    "exposure_pct": (float, 0.0, 0.5),
    "fee_per_order": (float, 0.0, 1000.0),
    "levy_pct": (float, 0.0, 0.05),
    "slippage_points": (float, 0.0, 50.0),
}

EXIT_LIMITS = {
    "sl_multiple": (float, 0.01, 20.0),
    "target_fraction": (float, 0.01, 1.0),
    "time_exit_minutes": (int, 0, 600),
}


def jsonable(value):
    """Recursively convert to JSON-safe values: NaN/inf -> None, dates -> ISO, dataclasses -> dicts."""
    if dataclasses.is_dataclass(value) and not isinstance(value, type):
        return jsonable(dataclasses.asdict(value))
    if isinstance(value, dict):
        return {str(k): jsonable(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [jsonable(v) for v in value]
    if isinstance(value, np.ndarray):
        return [jsonable(v) for v in value.tolist()]
    if isinstance(value, (np.floating, np.integer)):
        value = value.item()
    if isinstance(value, bool) or value is None or isinstance(value, str):
        return value
    if isinstance(value, int):
        return value
    if isinstance(value, float):
        return value if math.isfinite(value) else None
    if isinstance(value, (datetime, date)):
        return value.isoformat()
    return str(value)


# --------------------------------------------------------------------------------------------
# Input parsing
# --------------------------------------------------------------------------------------------


def _bounded(name: str, raw, kind, lo, hi):
    try:
        value = kind(float(raw))
    except (TypeError, ValueError):
        raise ValueError(f"{name} must be a number") from None
    if not (lo <= value <= hi):
        raise ValueError(f"{name} must be between {lo:g} and {hi:g}")
    return value


def settings_with(cfg: Settings, overrides: dict | None) -> Settings:
    """Copy of cfg with whitelisted, range-checked overrides from the page."""
    changes = {}
    for name, raw in (overrides or {}).items():
        if raw is None or raw == "":
            continue
        if name not in SETTING_LIMITS:
            raise ValueError(f"unknown setting {name}")
        changes[name] = _bounded(name, raw, *SETTING_LIMITS[name])
    return dataclasses.replace(cfg, **changes) if changes else cfg


def _exit_from(raw: dict | None, fallback: ExitRules) -> ExitRules:
    values = dataclasses.asdict(fallback)
    for name, raw_value in (raw or {}).items():
        if name in EXIT_LIMITS and raw_value not in (None, ""):
            values[name] = _bounded(name.replace("_", " "), raw_value, *EXIT_LIMITS[name])
    return ExitRules(**values)


def parse_template_overrides(raw: dict | None) -> dict[str, tuple[StrategyTemplate, int]]:
    """{key: template dict (+ "units")} from the page -> {key: (StrategyTemplate, units)}."""
    out: dict[str, tuple[StrategyTemplate, int]] = {}
    for key, spec in (raw or {}).items():
        if key not in FULL_LIBRARY:
            raise ValueError(f"unknown strategy {key}")
        if not isinstance(spec, dict):
            raise ValueError(f"strategy {key} must be an object")
        data = dict(spec)
        units = int(_bounded("units", data.pop("units", 1), int, 1, 1000))
        default = FULL_LIBRARY[key]
        data["key"] = key
        data.setdefault("title", default.title)
        data.setdefault("defined_risk", default.defined_risk)
        data.setdefault("family", default.family)
        try:
            template = template_from_dict(data)
        except (KeyError, TypeError) as err:
            raise ValueError(f"strategy {key} is malformed: {err}") from None
        template = dataclasses.replace(template, exit=_exit_from(data.get("exit"), default.exit))
        out[key] = (template, units)
    return out


# --------------------------------------------------------------------------------------------
# Strategy views
# --------------------------------------------------------------------------------------------


def _iv_now(priced: PricedChain):
    def iv_for(c: Leg) -> float:
        current = priced.current_iv(c.expiry, c.strike, c.kind)
        return current if finite(current) else c.entry_iv
    return iv_for


def strategy_view(b: StrategyBuild, priced: PricedChain, cfg: Settings, span_pct: float = 0.04,
                  points: int = 121, after_days: float = 1.0) -> dict:
    """describe() plus the payoff curves (at expiry, today, after N days) and the payoff table."""
    expiry = b.expiry
    spot = priced.frame.spot
    ratio = priced.futures[expiry] / spot
    tau = priced.taus[expiry]
    iv_for = _iv_now(priced)
    desc = describe(b, priced, cfg)
    grid = spot * (1.0 + np.linspace(-span_pct, span_pct, points))
    table_grid = [spot * (1 + m / 100) for m in TABLE_MOVES_PCT]
    desc["curve"] = {  # rounded to the paisa: 61 strategies' curves go out with every view
        "prices": _rounded(grid),
        "at_expiry": _rounded(payoff_at_expiry(b, grid)),
        "today": _rounded(payoff_today(b, grid, tau, priced.rate, iv_for, futures_ratio=ratio)),
        "after": _rounded(payoff_after(b, grid, after_days, tau, priced.rate, iv_for, futures_ratio=ratio)),
        "after_days": after_days,
    }
    desc["table"] = [
        {"move_pct": m, "price": x, "at_expiry": h, "today": t, "after": a}
        for m, x, h, t, a in zip(
            TABLE_MOVES_PCT,
            table_grid,
            payoff_at_expiry(b, table_grid),
            payoff_today(b, table_grid, tau, priced.rate, iv_for, futures_ratio=ratio),
            payoff_after(b, table_grid, after_days, tau, priced.rate, iv_for, futures_ratio=ratio),
        )
    ]
    return desc


def _library_view(key: str, template: StrategyTemplate, units: int, priced: PricedChain, expiry: date,
                  cfg: Settings, edited: bool, after_days: float = 1.0) -> dict:
    try:
        if template.expiry_rule is not None:
            expiry = pick_expiry(priced, template.expiry_rule) or expiry
        b = build(template, priced, expiry, units=units, cfg=cfg)
        view = strategy_view(b, priced, cfg, after_days=after_days)
        view["icon"] = payoff_icon(b, priced.frame.spot)
    except ValueError as err:
        view = {"key": key, "title": template.title, "error": str(err)}
    view["edited"] = edited
    view["units"] = units
    view["family"] = template.family
    view["outlook"], view["about"] = STRATEGY_INFO.get(key, ("neutral", ""))
    return view


def payoff_icon(b: StrategyBuild, spot: float, points: int = 41) -> dict:
    """The strategy's own payoff at expiry, for its icon on the page: from the built legs and today's prices, over
    a range that shows every strike with room on both sides (so the shape, not the scale, is what you see)."""
    strikes = [c.strike for c in b.legs]
    reach = max(max(abs(k - spot) for k in strikes), spot * 0.004) * 1.8 + spot * 0.003
    grid = np.linspace(spot - reach, spot + reach, points)
    return {"prices": _rounded(grid, 1), "pnl": _rounded(payoff_at_expiry(b, grid), 1), "spot": spot}


def _rounded(values, places: int = 2) -> list[float]:
    """Numbers for the page, cut to what a chart can show (keeps the JSON small)."""
    return [round(float(v), places) for v in values]


def custom_build(spec: dict, priced: PricedChain, expiry: date, cfg: Settings) -> StrategyBuild:
    """A strategy typed in by hand: legs with kind, side, strike, units and optional entry."""
    raw_legs = spec.get("legs") or []
    if not raw_legs:
        raise ValueError("add at least one leg")
    if len(raw_legs) > MAX_CUSTOM_LEGS:
        raise ValueError(f"at most {MAX_CUSTOM_LEGS} legs")
    fwd = priced.futures[expiry]
    tau = priced.taus[expiry]
    curve = priced.curves.get(expiry)
    fallback_iv = priced.frame.vix / 100.0 if finite(priced.frame.vix) else 0.15
    legs = []
    for i, raw in enumerate(raw_legs, start=1):
        kind = Kind.parse(raw.get("kind", "U"))
        side_raw = str(raw.get("side", "inverse")).casefold()
        if side_raw not in ("inverse", "direct", "-1", "1"):
            raise ValueError(f"leg {i}: side must be inverse or direct")
        side = INVERSE if side_raw in ("inverse", "-1") else DIRECT
        strike = _bounded(f"leg {i} strike", raw.get("strike"), float, 1e-6, 1e9)
        units = _bounded(f"leg {i} units", raw.get("units", 1), int, 1, 1000)
        row = priced.row(expiry, strike, kind)
        iv = priced.current_iv(expiry, strike, kind)
        if not finite(iv):
            iv = curve.iv_at(strike) if curve is not None else fallback_iv
        entry_raw = raw.get("entry")
        if entry_raw in (None, ""):
            if row is not None and finite(row.market_value) and row.market_value > 0:
                entry = row.market_value
            else:
                entry = black_76_value(fwd, strike, tau, iv, priced.rate, kind)
        else:
            entry = _bounded(f"leg {i} entry", entry_raw, float, 0.0, 1e9)
        legs.append(Leg(kind, strike, expiry, side, int(units), float(entry), iv))
    exit = _exit_from(spec.get("exit"), LIBRARY["short_straddle"].exit)
    b = StrategyBuild(CUSTOM_KEY, CUSTOM_TITLE, legs, cfg.unit_multiple, exit, False,
                      priced.frame.spot, fwd, priced.now)
    b.defined_risk = finite(extremes(b)[1])
    return b


def _custom_view(spec: dict, priced: PricedChain, expiry: date, cfg: Settings, after_days: float = 1.0) -> dict:
    try:
        b = custom_build(spec, priced, expiry, cfg)
        view = strategy_view(b, priced, cfg, after_days=after_days)
        view["family"] = side_of(b)
        view["icon"] = payoff_icon(b, priced.frame.spot)
    except ValueError as err:
        view = {"key": CUSTOM_KEY, "title": CUSTOM_TITLE, "error": str(err), "family": "custom"}
    view["edited"] = True
    return view


# --------------------------------------------------------------------------------------------
# Full desk view
# --------------------------------------------------------------------------------------------


def _option_cell(priced, expiry, strike, kind, activity) -> dict | None:
    p = priced.row(expiry, strike, kind)
    if p is None:
        return None
    prefix = "upper" if kind is Kind.UPPER else "lower"
    s = p.sens
    return {
        "value": p.market_value,
        "ltp": p.row.ltp,
        "bid": p.row.bid,
        "ask": p.row.ask,
        "bid_qty": p.row.bid_qty,
        "ask_qty": p.row.ask_qty,
        "iv": p.iv,
        "curve_iv": p.curve_iv,
        "gap": p.gap,
        "delta": s.delta if s else None,
        "gamma": s.gamma if s else None,
        "theta": s.theta if s else None,
        "vega": s.vega if s else None,
        "oi": p.row.oi,
        "volume": p.row.volume,
        "oi_change": getattr(activity, f"{prefix}_oi_change") if activity else None,
        "label": getattr(activity, f"{prefix}_label") if activity else None,
    }


def _volatility_view(priced: PricedChain, expiry: date, bars, window_days: float, cfg: Settings, events) -> dict | None:
    """Step 6 forecast and IV gap, and step 22 edge verdicts for buying candidates."""
    if not bars or len(bars) < 60:
        return None
    window_days = float(_bounded("holding window", window_days, float, 0.05, 30.0))
    iv = atm_iv(priced, expiry)
    report = forecast_report(bars, iv=iv, days_to_expiry=priced.taus[expiry] * 365.0)
    sessions = max(1, int(round(window_days * 5 / 7)))
    try:
        sigma = fit_cached(report["model"], bars).forecast(sessions)
    except ValueError:
        sigma = report["to_expiry"]
    history = [float(b["vix_close"]) / 100.0 for b in bars if b.get("vix_close")]
    edges = scan_edges(priced, window_days, sigma, cfg, expiries=[expiry], iv_history=history, events=events)
    report.update({
        "iv": iv,
        "iv_percentile": percentile_rank(iv, history) if history else None,
        "window_days": window_days,
        "window_sigma": sigma,
        "bars": len(bars),
        "edges": [e.__dict__ for e in edges],
    })
    return report


def _carry_view(priced: PricedChain, ctx: dict | None, cfg: Settings, events) -> dict | None:
    """Step 23 carry or skip for the current snapshot (rule-based direction)."""
    if not ctx or not ctx.get("bars") or len(ctx["bars"]) < 30 or not ctx.get("today"):
        return None
    sessions = int(_bounded("carry sessions", ctx.get("sessions", 1), int, 1, 5))
    rules = CarryRules(max_sessions=sessions, paths=400)
    bars = ctx["bars"]
    decision = carry_decision(priced, bars, ctx["today"], priced.now, cfg, rules, gap_model=gap_model_cached(bars),
                              events=events, holidays=ctx.get("holidays", frozenset()))
    out = decision.summary()
    out["sessions"] = sessions
    out["candidates"] = [{k: v for k, v in c.items()} for c in decision.candidates]
    return out


def build_for(key: str, priced: PricedChain, expiry: date, cfg: Settings, templates: dict | None = None,
              custom: dict | None = None, holding: str = "intraday") -> StrategyBuild:
    """The build the desk shows for a strategy key (edited template, library default or the custom one)."""
    from .strategies import with_holding

    if key == CUSTOM_KEY:
        if not custom:
            raise ValueError("the custom strategy has no legs yet")
        return custom_build(custom, priced, expiry, cfg)
    if key not in FULL_LIBRARY:
        raise ValueError(f"unknown strategy {key}")
    template, units = (templates or {}).get(key, (FULL_LIBRARY[key], 1))
    if template.family == "buying":
        template = with_holding(template, holding)
    if template.expiry_rule is not None:
        expiry = pick_expiry(priced, template.expiry_rule) or expiry
    return build(template, priced, expiry, units=units, cfg=cfg)


def _evaluation_view(priced: PricedChain, expiry: date, ctx: dict | None, templates, custom, cfg: Settings, events,
                     regime: str | None) -> dict | None:
    """Step 11 verdict for the selected strategy."""
    if not ctx or not ctx.get("key") or not ctx.get("bars") or len(ctx["bars"]) < 12:
        return None
    holding = ctx.get("holding", "intraday")
    try:
        b = build_for(ctx["key"], priced, expiry, cfg, templates, custom, holding)
    except ValueError as err:
        return {"key": ctx["key"], "error": str(err)}
    holding = holding if side_of(b) == "buying" else "intraday"
    fall_table = ctx.get("fall_table") or fall_table_cached(ctx["bars"])
    verdict = evaluate_entry(b, priced, ctx["bars"], priced.now, holding, cfg,
                              EvaluatorSettings(paths=ctx.get("paths", 1000)), ctx.get("hard"), regime=regime,
                              events=events, book=ctx.get("book"), news=ctx.get("news") or (),
                              fall_table=fall_table,
                              premium_model=ctx.get("premium_model") or trained_premium_model(ctx["bars"]))
    out = verdict.summary()
    out.update({"key": ctx["key"], "title": b.title, "regime": regime})
    return out


def _picks_view(priced: PricedChain, ctx: dict | None, cfg: Settings, events, templates: dict | None = None
                ) -> dict | None:
    """Step 12 candidates for both sides (ranked by the evaluator when asked), and the best three of the whole
    library now when the page asks for suggestions."""
    if not ctx or not ctx.get("bars"):
        return None
    out = {"rank": bool(ctx.get("rank"))}
    for side in ("selling", "buying"):
        out[side] = pick_view(priced, ctx["bars"], side, priced.now, events, evaluate=bool(ctx.get("rank")), cfg=cfg,
                              book=ctx.get("book"), news=ctx.get("news") or ())
    if ctx.get("suggest"):
        out["suggest"] = suggest_view(priced, ctx["bars"], events, cfg, templates, ctx.get("book"), ctx.get("news") or (),
                                      ctx.get("today"))
    return out if out["selling"] or out["buying"] or out.get("suggest") else None


def suggest_view(priced: PricedChain, bars, events, cfg: Settings, templates: dict | None = None,
                 book: dict | None = None, news=(), today: dict | None = None) -> dict:
    """The best three strategies of the whole library now (optionselling.suggest)."""
    if not bars or len(bars) < 10:
        return {"error": "needs at least 10 days of history"}
    from .picker import PickerRules, sessions_to_expiry
    from .volatility import fit_cached

    rules = PickerRules()
    try:
        forecast = float(fit_cached(rules.forecaster, bars).forecast(sessions_to_expiry(priced)))
    except (ValueError, ArithmeticError, np.linalg.LinAlgError):
        forecast = None
    try:
        return _picker_clean(suggest(priced, bars, priced.now, events, news, cfg, templates, book, forecast=forecast,
                                     rules=rules, today=today))
    except (ValueError, KeyError, ArithmeticError) as err:
        return {"error": f"{type(err).__name__}: {err}"}


def news_view(items, events, now: datetime, cfg: Settings, sl=None, limit: int = 20) -> dict:
    """Step 15 panel: recent headlines with their scores, news features, the calendar and any pause."""
    from .news import NewsRules, calendar_features, is_major, news_features

    rules = sl.rules if sl is not None else NewsRules()
    recent = sorted((i for i in items or () if i.ts <= now), key=lambda i: i.ts, reverse=True)[:limit]
    return jsonable({
        "items": [dict(i.to_dict(), major=is_major(i, rules)) for i in recent],
        "features": news_features(items, now, rules),
        "calendar": calendar_features(events, now, cfg),
        "paused_until": sl.paused_until if sl is not None and sl.paused(now) else None,
        "alerts": list(reversed(sl.alerts[-5:])) if sl is not None else [],
        "rules": dataclasses.asdict(rules),
    })


# ---- the slow half of the view, kept between refreshes -------------------------------------------------------------
# The strategy library, picks, evaluation, volatility, carry and regime sections take most of a view's time (hundreds
# of ms of Python on a small cloud server) and the page asks for the view every few seconds. A caller that knows when
# its chain really changed passes `heavy_key` (for example the time of the broker's last chain snapshot); while that
# key and every page input stay the same, those sections are reused and only the chain table, spot and features are
# worked out again. Without a key (tests, stored history, the phone build) nothing is cached.
HEAVY_CACHE_SIZE = 8
_HEAVY_CACHE: OrderedDict = OrderedDict()
_HEAVY_LOCK = threading.Lock()


def _stamp(value):
    """A small hashable stand-in for an input: daily bars by size and ends, other values by their repr."""
    if isinstance(value, dict):
        return tuple(sorted((str(k), _stamp(v)) for k, v in value.items()))
    if isinstance(value, (list, tuple)):
        if value and isinstance(value[0], dict) and "day" in value[0] and "close" in value[0]:
            first, last = value[0], value[-1]
            return ("bars", len(value), str(first.get("day")), first.get("close"), str(last.get("day")),
                    last.get("close"))
        return tuple(_stamp(v) for v in value)
    return repr(value)


def clear_heavy_cache() -> None:
    with _HEAVY_LOCK:
        _HEAVY_CACHE.clear()


def desk_view(frame: ChainFrame, cfg: Settings = DEFAULT, prev: ChainFrame | None = None,
              now: datetime | None = None, templates: dict | None = None, custom: dict | None = None,
              strikes_each_side: int = 12, after_days: float = 1.0, volatility_bars=None,
              edge_window_days: float = 1.0, events=(), carry_context: dict | None = None,
              evaluation_context: dict | None = None, pick_context: dict | None = None,
              chain_expiry: date | None = None, heavy_key=None) -> dict:
    """Everything the desk page shows for one snapshot, with the page's inputs applied.
    chain_expiry picks the option chain's expiry (default: the nearest, as the rest of the page).
    heavy_key: reuse the slow sections while it and the inputs are unchanged (see HEAVY_CACHE_SIZE above)."""
    priced = price_chain(frame, cfg, now)
    expiry = priced.nearest_expiry()
    if expiry is None:
        raise ValueError("frame has no live expiry")
    feats = analyze(frame, expiry=expiry, prev=prev, priced=priced, cfg=cfg)
    step = feats.strike_step
    center = priced.central_strike(expiry)
    templates = templates or {}

    strikes = [n for n in frame.strikes(expiry) if abs(n - center) <= strikes_each_side * step + 1e-9]
    if chain_expiry is None or chain_expiry == expiry or chain_expiry not in priced.expiries():
        chain_expiry, chain_feats, chain_center, chain_strikes = expiry, feats, center, strikes
    else:
        chain_feats = analyze(frame, expiry=chain_expiry, prev=prev, priced=priced, cfg=cfg)
        chain_center = priced.central_strike(chain_expiry)
        chain_step = chain_feats.strike_step
        chain_strikes = [n for n in frame.strikes(chain_expiry)
                         if abs(n - chain_center) <= strikes_each_side * chain_step + 1e-9]
    chain_activity = {a.strike: a for a in chain_feats.activity}
    chain = [
        {
            "strike": strike,
            "upper": _option_cell(priced, chain_expiry, strike, Kind.UPPER, chain_activity.get(strike)),
            "lower": _option_cell(priced, chain_expiry, strike, Kind.LOWER, chain_activity.get(strike)),
        }
        for strike in chain_strikes
    ]

    curve = priced.curves.get(expiry)
    curve_view = None
    if curve is not None and strikes:
        dense = np.linspace(strikes[0], strikes[-1], 81)
        curve_view = {
            "degree": curve.degree,
            "points_used": curve.points,
            "rmse": curve.rmse,
            "line": [{"strike": float(n), "iv": curve.iv_at(float(n))} for n in dense],
        }

    after_days = float(_bounded("after days", after_days, float, 0.0, 60.0))
    cache_key = None
    heavy = None
    if heavy_key is not None:
        cache_key = (_stamp(heavy_key), repr(cfg), expiry, _stamp(templates), _stamp(custom), after_days,
                     _stamp(volatility_bars), _stamp(edge_window_days), _stamp(list(events or ())),
                     _stamp(carry_context), _stamp(evaluation_context), _stamp(pick_context))
        with _HEAVY_LOCK:
            heavy = _HEAVY_CACHE.get(cache_key)
            if heavy is not None:
                _HEAVY_CACHE.move_to_end(cache_key)
    if heavy is None:
        strategies = []
        for key, default in FULL_LIBRARY.items():
            template, units = templates.get(key, (default, 1))
            strategies.append(_library_view(key, template, units, priced, expiry, cfg, key in templates, after_days))
        if custom:
            strategies.append(_custom_view(custom, priced, expiry, cfg, after_days))

        volatility = _volatility_view(priced, expiry, volatility_bars, edge_window_days, cfg, events)
        carry = _carry_view(priced, carry_context, cfg, events)
        regime = regime_view(volatility_bars) if volatility_bars else None
        evaluation = _evaluation_view(priced, expiry, evaluation_context, templates, custom, cfg, events,
                                      regime["regime"] if regime else None)
        picks = _picks_view(priced, pick_context, cfg, events, templates)
        heavy = jsonable({"volatility": volatility, "carry": carry, "regime": regime, "evaluation": evaluation,
                          "picks": picks, "strategies": strategies})
        if cache_key is not None:
            with _HEAVY_LOCK:
                _HEAVY_CACHE[cache_key] = heavy
                while len(_HEAVY_CACHE) > HEAVY_CACHE_SIZE:
                    _HEAVY_CACHE.popitem(last=False)

    view = jsonable({
        "ts": frame.ts,
        "source": frame.source,
        "spot": frame.spot,
        "prev_spot": prev.spot if prev is not None else None,
        "vix": frame.vix,
        "prev_vix": prev.vix if prev is not None else None,
        "futures": priced.futures[expiry],
        "expiry": expiry,
        "expiries": priced.expiries(),
        "days_to_expiry": feats.days_to_expiry,
        "strike_step": step,
        "central_strike": center,
        "quoted_strikes": frame.strikes(expiry),
        "features": feats.as_dict(),
        "top_walls": feats.top_walls,
        "top_troughs": feats.top_troughs,
        "buildup_counts": feats.buildup_counts,
        "has_prev": prev is not None,
        "summary": summary_text(feats),
        "caution": CAUTION,
        "chain": chain,
        "chain_expiry": chain_expiry,
        "chain_days_to_expiry": chain_feats.days_to_expiry,
        "chain_central_strike": chain_center,
        "chain_futures": priced.futures[chain_expiry],
        "chain_walls": {name: (info.strike if info else None)
                        for name, info in (("call_wall", chain_feats.call_wall), ("put_wall", chain_feats.put_wall))},
        "curve": curve_view,
        "templates": [template_to_dict(t) for t in FULL_LIBRARY.values()],
        "implied_move": implied_move(priced, expiry),
        "implied_move_day": implied_move(priced, expiry, window_days=1.0),
        "after_days": after_days,
        "settings": {name: getattr(cfg, name) for name in SETTING_LIMITS},
        "unit_multiple": cfg.unit_multiple,
    })
    # Cached sections are shared between views (nothing changes them after this); each view gets its own top level.
    view.update({k: (dict(v) if isinstance(v, dict) else list(v) if isinstance(v, list) else v) for k, v in heavy.items()})
    return view
