"""Golden data for the strat crate (strategies, buyer, edge, carry, exits).

Run from the repository root:  python3 -I python/golden/gen_strat.py [out.json]
Writes rust/golden/data/strat.json by default. Inputs made by other modules (SyntheticFeed frames, synthetic
daily bars, simulator positions and marks, the fall-response table) are stored compactly so the Rust tests read
the same inputs. The simulator is only used here to make realistic positions: every call it makes to the exit
rules and to the risk book is recorded with its inputs and Python's answer, and the Rust tests replay them."""
import dataclasses
import json
import math
import random
import sys
from collections import deque
from dataclasses import replace
from datetime import date, datetime, time, timedelta
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "python"))

import numpy as np  # noqa: E402

import optionselling.simulator as simmod  # noqa: E402
from optionselling import buyer as by  # noqa: E402
from optionselling import calibration  # noqa: E402
from optionselling import carry as ca  # noqa: E402
from optionselling import edge as ed  # noqa: E402
from optionselling import exits as ex  # noqa: E402
from optionselling import strategies as st  # noqa: E402
from optionselling.clock import is_operating_day, market_zone  # noqa: E402
from optionselling.config import DEFAULT  # noqa: E402
from optionselling.costs import CostModel  # noqa: E402
from optionselling.fall_response import FallResponseTable, FallRules  # noqa: E402
from optionselling.feeds import SyntheticFeed  # noqa: E402
from optionselling.model import ChainFrame, Event, Kind  # noqa: E402
from optionselling.pricing import price_chain  # noqa: E402
from optionselling.trained import history_bars  # noqa: E402
from optionselling.volatility import rule_regime, synthetic_daily_bars  # noqa: E402

cfg = DEFAULT
Z = market_zone(cfg)


def clean(o):
    """JSON-ready copy: NaN and infinities become None, dataclasses dicts, dates ISO text."""
    if isinstance(o, bool) or o is None or isinstance(o, str):
        return o
    if isinstance(o, (int, np.integer)):
        return int(o)
    if isinstance(o, (float, np.floating)):
        x = float(o)
        return x if math.isfinite(x) else None
    if isinstance(o, Kind):
        return o.value
    if isinstance(o, (datetime, date, time)):
        return o.isoformat()
    if dataclasses.is_dataclass(o) and not isinstance(o, type):
        return {f.name: clean(getattr(o, f.name)) for f in dataclasses.fields(o)}
    if isinstance(o, dict):
        return {(k.isoformat() if isinstance(k, date) else k.value if isinstance(k, Kind) else str(k)): clean(v)
                for k, v in o.items()}
    if isinstance(o, np.ndarray):
        return [clean(x) for x in o.tolist()]
    if isinstance(o, (list, tuple, deque, set, frozenset)):
        return [clean(x) for x in o]
    raise TypeError(type(o))


def compact_frame(f: ChainFrame) -> dict:
    expiries = sorted({r.expiry for r in f.rows})
    rows = [[expiries.index(r.expiry), r.strike, r.kind.value, r.ltp, r.bid, r.ask, r.bid_qty, r.ask_qty, r.volume, r.oi,
             r.iv] for r in f.rows]
    return clean({"ts": f.ts.isoformat(), "spot": f.spot, "futures": f.futures, "vix": f.vix, "source": f.source,
                  "expiries": [e.isoformat() for e in expiries], "rows": rows})


def bar_json(b: dict) -> dict:
    return clean({"day": b["day"], "open": b["open"], "high": b["high"], "low": b["low"], "close": b["close"],
                  "vix_close": b.get("vix_close"), "source": b.get("source", "")})


def event_json(e: Event) -> dict:
    return clean({"day": e.day, "category": e.category, "title": e.title, "importance": e.importance, "at": e.at,
                  "source": e.source})


def act_json(a) -> list:
    return clean([a.kind, a.reason, a.value])


def pos_json(p) -> dict:
    levels = p.levels_at_entry or {}
    return clean({
        "trade_id": p.trade_id, "build": p.build.to_dict(), "family": p.family, "holding": p.holding,
        "opened_at": p.opened_at, "spot_at_entry": p.spot_at_entry, "direction": p.direction, "sl_gd": p.sl_gd,
        "buyer_rules": p.buyer_rules, "units_open": list(p.units_open), "costs_paid": p.costs_paid,
        "premium_paid": p.premium_paid, "underlying_sl": p.underlying_sl, "wall_gd": p.wall_gd,
        "first_target_hit": p.first_target_hit, "event_reduced": p.event_reduced, "decay_accrued": p.decay_accrued,
        "last_mark": p.last_mark, "spot_marks": list(p.spot_marks), "call_wall": levels.get("call_wall"),
        "put_wall": levels.get("put_wall"), "vix_at_entry": p.vix_at_entry, "max_profit_at_entry": p.max_profit_at_entry,
        "flags": dict(p.flags), "exit_reason": p.exit_reason, "final_gd": p.final_gd})


out: dict = {"inputs": {}, "golden": {}}
G = out["golden"]
I = out["inputs"]
FRAMES: dict = {}
I["frames"] = FRAMES


def frame_key(when: datetime, spot: float, seed: int = 3, vix: float = 13.0, expiries="sim") -> str:
    return f"{when.isoformat()}|{float(spot)!r}|{seed}|{float(vix)!r}|{expiries}"


SIM_EXPIRIES = [date(2026, 12, 2), date(2026, 12, 9)]
_PRICED: dict = {}


def priced_at(when, spot, seed=3, vix=13.0, expiries="sim"):
    """conftest.priced_at (expiries "sim"), or the feed's own expiries ("auto"); the frame is stored by its key."""
    key = frame_key(when, spot, seed, vix, expiries)
    if key not in _PRICED:
        feed = SyntheticFeed(spot=spot, vix=vix, expiries=SIM_EXPIRIES if expiries == "sim" else None, move_spot=False,
                             seed=seed, cfg=cfg)
        frame = feed.fetch_frame(when)
        FRAMES[key] = compact_frame(frame)
        _PRICED[key] = price_chain(frame, cfg, when)
    return _PRICED[key]


def at(month, day, hh, mm, year=2026):
    return datetime(year, month, day, hh, mm, tzinfo=Z)


session_day = date(2026, 11, 30)
while not is_operating_day(session_day):
    session_day += timedelta(days=1)
now = datetime.combine(session_day, time(10, 30), Z)
frame = SyntheticFeed(seed=11, move_spot=False, cfg=cfg).fetch_frame(now)
priced = price_chain(frame, cfg, now)
I["now"] = now.isoformat()
I["frame"] = compact_frame(frame)
t0 = at(11, 30, 10, 0)
p0 = priced_at(t0, 24000)
I["t0"] = t0.isoformat()
I["p0"] = frame_key(t0, 24000)

# ------------------------------------------------------------------------------------------------
# Strategies
# ------------------------------------------------------------------------------------------------
G["templates"] = {k: st.template_to_dict(t) for k, t in st.FULL_LIBRARY.items()}
G["library_keys"] = {"LIBRARY": list(st.LIBRARY), "BUYING_LIBRARY": list(st.BUYING_LIBRARY), "MORE_LIBRARY": list(st.MORE_LIBRARY),
                     "EXTRA_LIBRARY": list(st.EXTRA_LIBRARY), "FULL_LIBRARY": list(st.FULL_LIBRARY),
                     "CORE_KEYS": list(st.CORE_KEYS)}
G["strategy_info"] = {k: list(v) for k, v in st.STRATEGY_INFO.items()}
G["single_legs"] = [st.template_to_dict(st.make_single_leg(k, d)) for k in (Kind.UPPER, Kind.LOWER) for d in (0.1, -0.3)]
variants = {}
for key in ("long_call", "long_straddle", "short_strangle", "iron_condor", "bull_call_spread"):
    t = st.FULL_LIBRARY[key]
    for style in ("atm", "itm", "otm"):
        variants[f"{key}|style|{style}"] = st.template_to_dict(st.with_strike_style(t, style))
    for holding, sessions in (("intraday", None), ("btst", None), ("swing", None), ("swing", 5)):
        variants[f"{key}|holding|{holding}|{sessions}"] = st.template_to_dict(st.with_holding(t, holding, sessions))
G["template_variants"] = variants

errors = {}


def err_of(fn):
    try:
        fn()
        return None
    except (ValueError, KeyError) as e:
        return str(e)


errors["rule_sideways"] = err_of(lambda: st.StrikeRule("sideways"))
errors["rule_steps_from"] = err_of(lambda: st.StrikeRule("steps_from", 2))
errors["rule_level"] = err_of(lambda: st.StrikeRule.at_chain_level("somewhere"))
errors["leg_side"] = err_of(lambda: st.LegSpec(Kind.UPPER, 0, st.StrikeRule.central()))
errors["leg_ratio"] = err_of(lambda: st.LegSpec(Kind.UPPER, 1, st.StrikeRule.central(), 0))
errors["style"] = err_of(lambda: st.with_strike_style(st.BUYING_LIBRARY["long_call"], "anywhere"))
errors["units"] = err_of(lambda: st.build(st.LIBRARY["short_straddle"], priced, units=0))
errors["fill"] = err_of(lambda: st.build(st.LIBRARY["short_straddle"], priced, fill="best"))
errors["expiry_rule"] = err_of(lambda: st.ExpiryRule("weekly"))
errors["buyer_rules_sl"] = err_of(lambda: by.BuyerExitRules(premium_sl_pct=0))
errors["buyer_rules_gap"] = err_of(lambda: by.BuyerExitRules(gap_plan="sometimes"))
errors["exit_rules_event"] = err_of(lambda: ex.ExitManagerRules(event_action="widen"))
errors["exit_rules_wall"] = err_of(lambda: ex.ExitManagerRules(wall_break="sometimes"))
G["errors"] = errors

# Builds and descriptions on several chains.
fri = at(12, 4, 15, 10)
STRAT_CHAINS = {
    "frame": priced,
    "p0": p0,
    "high": priced_at(at(12, 1, 11, 15), 24310, seed=5, vix=18.5),
    "fri": priced_at(fri, 23880, seed=6, vix=12.0, expiries="auto"),
}
I["strat_chains"] = {k: (None if k == "frame" else next(kk for kk, v in _PRICED.items() if v is p)) for k, p in STRAT_CHAINS.items()}
GRID_FRACTIONS = (0.9, 0.95, 0.98, 0.995, 1.0, 1.004, 1.02, 1.05, 1.12)
cfg2 = replace(cfg, scan_move_pct=0.08, scan_iv_shift=0.06, extreme_move_multiple=2.5, extreme_weight=0.5, exposure_pct=0.03,
               unit_multiple=65, fee_per_order=25.0, levy_pct=0.0012, slippage_points=0.1)
I["cfg2"] = {"scan_move_pct": 0.08, "scan_iv_shift": 0.06, "extreme_move_multiple": 2.5, "extreme_weight": 0.5,
             "exposure_pct": 0.03, "unit_multiple": 65, "fee_per_order": 25.0, "levy_pct": 0.0012, "slippage_points": 0.1}


def build_case(t, p, expiry=None, units=1, multiple=None, fill="mid", c=cfg):
    try:
        b = st.build(t, p, expiry, units, multiple, fill, c)
    except ValueError as e:
        return {"error": str(e)}, None
    return {"build": b.to_dict()}, b


def other_margins(b, p):
    """Margin at the build's own expiry under two more settings (spot and time to expiry moved)."""
    tau, spot = p.taus[b.expiry], p.frame.spot
    return [clean(st.margin_estimate(b, spot * 1.02, tau * 0.7, p.rate, cfg)),
            clean(st.margin_estimate(b, spot * 0.98, tau * 1.5, p.rate, cfg2))]


builds = {}
for name, p in STRAT_CHAINS.items():
    live = [h for h in p.expiries() if p.taus[h] > 0]
    for key, t in st.FULL_LIBRARY.items():
        case, b = build_case(t, p)
        if b is not None:
            case["describe"] = clean(st.describe(b, p, cfg))
            case["direction"] = by.direction_of(b)
            case["side"] = st.side_of(b)
            if name in ("frame", "high"):
                expiry = b.expiry
                tau, spot, fwd = p.taus[expiry], p.frame.spot, p.futures[expiry]
                grid = [fwd * x for x in GRID_FRACTIONS]
                case["grid"] = grid
                case["payoff_expiry"] = clean(st.payoff_at_expiry(b, grid))
                case["payoff_today"] = clean(st.payoff_today(b, grid, tau, p.rate))
                case["payoff_shift"] = clean(st.payoff_today(b, grid, tau, p.rate, iv_shift=0.02, futures_ratio=1.001))
                case["payoff_after"] = clean(st.payoff_after(b, grid, 1.5, tau, p.rate))
                case["payoff_live_iv"] = clean(st.payoff_today(
                    b, grid, tau, p.rate, iv_for=lambda c: p.current_iv(c.expiry, c.strike, c.kind) * 1.05))
                margins = []
                for c_, s_mult, t_mult in ((cfg, 1.0, 1.0), (cfg, 1.03, 0.5), (cfg2, 0.97, 1.0), (cfg2, 1.0, 3.0)):
                    margins.append(clean(st.margin_estimate(b, spot * s_mult, tau * t_mult, p.rate, c_)))
                case["margins"] = margins
                case["cost_estimate_cfg2"] = clean(st.cost_estimate(b, CostModel.from_settings(cfg2)))
            else:
                expiry = b.expiry
                tau, fwd = p.taus[expiry], p.futures[expiry]
                grid = [fwd * x for x in GRID_FRACTIONS[::2]]
                case["grid"] = grid
                case["payoff_expiry"] = clean(st.payoff_at_expiry(b, grid))
                case["payoff_today"] = clean(st.payoff_today(b, grid, tau, p.rate))
                case["margins"] = other_margins(b, p)
        builds[f"{name}|{key}|first"] = case
        if len(live) > 1 and name in ("frame", "fri"):
            case, b = build_case(t, p, live[1], units=2, fill="touch")
            if b is not None:
                case["describe"] = clean(st.describe(b, p, cfg))
                case["margins"] = other_margins(b, p)
            builds[f"{name}|{key}|second_touch_2"] = case
        if name == "high":
            case, b = build_case(t, p, None, units=3, multiple=None, fill="ltp", c=cfg2)
            if b is not None:
                case["describe"] = clean(st.describe(b, p, cfg2))
                case["margins"] = other_margins(b, p)
            builds[f"{name}|{key}|ltp_cfg2"] = case
G["builds"] = builds

# Strike rules of every mode.
rules = {
    "points_up": (Kind.UPPER, st.StrikeRule.by_distance_points(210)),
    "points_down": (Kind.LOWER, st.StrikeRule.by_distance_points(-330)),
    "pct": (Kind.LOWER, st.StrikeRule.by_distance_pct(-0.012)),
    "steps": (Kind.UPPER, st.StrikeRule.by_steps(3)),
    "wall": (Kind.UPPER, st.StrikeRule.at_chain_level("call_wall")),
    "trough": (Kind.LOWER, st.StrikeRule.at_chain_level("put_wall")),
    "delta": (Kind.LOWER, st.StrikeRule.by_delta(-0.33)),
    "central": (Kind.UPPER, st.StrikeRule.central()),
}
rule_cases = {}
for name, p in STRAT_CHAINS.items():
    for rname, (kind, rule) in rules.items():
        t = st.StrategyTemplate("t", "t", (st.LegSpec(kind, st.INVERSE, rule),
                                           st.LegSpec(kind, st.DIRECT, st.StrikeRule.steps_from(0, 2 if kind is Kind.UPPER else -2))),
                                st.LIBRARY["short_straddle"].exit, True)
        case, _ = build_case(t, p)
        case["template"] = st.template_to_dict(t)
        rule_cases[f"{name}|{rname}"] = case
G["strike_rules"] = rule_cases

pick = {}
for name, p in STRAT_CHAINS.items():
    for holding, sessions, avoid in (("intraday", 0, 2), ("btst", 1, 2), ("swing", 3, 2), ("swing", 5, 2), ("swing", 2, 7)):
        pick[f"{name}|{holding}|{sessions}|{avoid}"] = clean(st.pick_expiry(p, st.ExpiryRule(holding, sessions, avoid)))
    pick[f"{name}|none"] = clean(st.pick_expiry(p, None))
G["pick_expiry"] = pick

# Hand-made builds (tests/test_strategies.py).
H = date(2026, 12, 2)


def mk(legs, key="custom", defined=False):
    return st.StrategyBuild(key, key, legs, 75, st.LIBRARY["short_straddle"].exit, defined, 24000.0, 24010.0)


def comp(kind, strike, side, entry, units=1, iv=0.13):
    return st.Leg(kind, strike, H, side, units, entry, iv)


hand = {
    "straddle": mk([comp(Kind.UPPER, 24100, st.INVERSE, 120.0), comp(Kind.LOWER, 24100, st.INVERSE, 110.0)]),
    "condor": mk([comp(Kind.UPPER, 24300, st.INVERSE, 40.0), comp(Kind.UPPER, 24500, st.DIRECT, 10.0),
                  comp(Kind.LOWER, 23700, st.INVERSE, 45.0), comp(Kind.LOWER, 23500, st.DIRECT, 12.0)], defined=True),
    "ratio": mk([comp(Kind.UPPER, 24000, st.DIRECT, 130.0, 2), comp(Kind.UPPER, 24200, st.INVERSE, 60.0, 3)]),
    "held": mk([comp(Kind.UPPER, 24000, st.DIRECT, 100.0), comp(Kind.LOWER, 24000, st.DIRECT, 95.0)]),
    "put": mk([comp(Kind.LOWER, 23750, st.INVERSE, 20.0)]),
    "flat": mk([comp(Kind.UPPER, 24000, st.DIRECT, 100.0), comp(Kind.UPPER, 24000, st.INVERSE, 100.0)]),
}
hand_out = {}
grid = list(np.arange(23525.0, 24700.0, 50.0))
for name, b in hand.items():
    e = {"build": b.to_dict(), "net_premium": b.net_premium(), "grid": grid,
         "payoff_expiry": clean(st.payoff_at_expiry(b, grid)),
         "payoff_today": clean(st.payoff_today(b, grid, 0.01, 0.065)),
         "payoff_tiny": clean(st.payoff_today(b, grid, 1e-9, 0.065, futures_ratio=1.0)),
         "net_greeks": clean(st.net_greeks(b, 24010.0, 0.01, 0.065)),
         "cost_estimate": clean(st.cost_estimate(b)),
         "direction": by.direction_of(b),
         "margin": clean(st.margin_estimate(b, 24000.0, 0.01, 0.065, cfg))}
    for fname, fn in (("extremes", st.extremes), ("breakevens", st.breakevens)):
        try:
            e[fname] = clean(fn(b))
        except ValueError as err:
            e[fname] = {"error": str(err)}
    try:
        e["exit_levels"] = clean(st.exit_levels(b, cfg))
    except ValueError as err:
        e["exit_levels"] = {"error": str(err)}
    hand_out[name] = e
G["hand_builds"] = hand_out

# ------------------------------------------------------------------------------------------------
# Edge
# ------------------------------------------------------------------------------------------------
G["forecast_move"] = [[s, sg, w, ed.forecast_move_points(s, sg, w)] for s in (24000.0, 51234.5) for sg in (0.0, 0.13, 0.4)
                      for w in (0.0, 0.25, 1.0, 3.5)]
edge_events = [Event(day=now.date(), category="rbi", title="Policy", importance=3, at="14:00"),
               Event(day=now.date() + timedelta(days=1), category="fed", title="FOMC", importance=3, at="23:30"),
               Event(day=now.date(), category="results", title="Minor", importance=1, at="13:00")]
I["edge_events"] = [event_json(e) for e in edge_events]


def move_model(p, w):
    return ed.forecast_move_points(p.frame.spot, 0.2, w) * 1.1


edge_cases = []
for name in ("frame", "high", "fri"):
    p = STRAT_CHAINS[name]
    live = [h for h in p.expiries() if p.taus[h] > 0]
    for expiry in live[:2]:
        centre = p.central_strike(expiry)
        step = p.frame.strike_step(expiry)
        for kind in (Kind.UPPER, Kind.LOWER):
            for k in (-4, 0, 3):
                strike = centre + k * step
                for window, sigma in ((1.0, 0.13), (0.25, 0.05), (3.0, 0.4)):
                    for opts in ("plain", "events", "history", "model", "units"):
                        kw = {}
                        if opts == "events":
                            kw = {"events": edge_events}
                        elif opts == "history":
                            kw = {"iv_history": [0.10, 0.11, 0.12, 0.2, 0.15, 0.09], "band": 0.2, "crush_pct": 0.3}
                        elif opts == "model":
                            kw = {"move_model": move_model, "min_event_importance": 1, "events": edge_events}
                        elif opts == "units":
                            kw = {"units": 3, "costs": CostModel.from_settings(cfg2)}
                        if opts != "plain" and (k != 0 or window != 1.0) and opts != "events":
                            continue
                        try:
                            v = clean(ed.edge_check(p, kind, strike, expiry, window, sigma, cfg, **kw).__dict__)
                        except ValueError as e:
                            v = {"error": str(e)}
                        edge_cases.append({"chain": name, "kind": kind.value, "strike": strike, "expiry": expiry.isoformat(),
                                           "window": window, "sigma": sigma, "opts": opts, "out": v})
G["edge_checks"] = edge_cases
scans = {}
for name in ("frame", "high", "fri"):
    p = STRAT_CHAINS[name]
    scans[f"{name}|all"] = clean([e.__dict__ for e in ed.scan_edges(p, 1.0, 0.13)])
    expiry = p.nearest_expiry()
    scans[f"{name}|history"] = clean([e.__dict__ for e in ed.scan_edges(
        p, 1.0, 0.13, expiries=[expiry], iv_history=[0.10, 0.11, 0.12, 0.2], events=edge_events)])
    scans[f"{name}|styles"] = clean([e.__dict__ for e in ed.scan_edges(p, 0.5, 0.2, styles=("otm",), kinds=(Kind.LOWER,))])
G["scan_edges"] = scans

# ------------------------------------------------------------------------------------------------
# Recording the simulator's calls to the exit rules and the risk book
# ------------------------------------------------------------------------------------------------
BUYER_LOG: list = []
EXIT_LOG: list = []
_orig_be = simmod.evaluate_buyer_exits


def rec_be(pos, m, when, c=DEFAULT, events=(), holidays=frozenset()):
    entry = {"pos": pos_json(pos), "mark": clean(m), "now": when.isoformat(), "events": [event_json(e) for e in events or ()],
             "holidays": sorted(d.isoformat() for d in holidays)}
    acts = _orig_be(pos, m, when, c, events, holidays)
    entry["out"] = [act_json(a) for a in acts]
    BUYER_LOG.append(entry)
    return acts


simmod.evaluate_buyer_exits = rec_be
FALL_TABLES: dict = {}
_orig_em = ex.ExitManager.evaluate


def rec_em(self, pos, mark, p, when, events=(), holidays=frozenset()):
    table = None
    if self.fall_table is not None:
        table = next(k for k, v in FALL_TABLES.items() if v is self.fall_table)
    entry = {"rules": clean(self.rules), "fall_table": table, "fall_rules": clean(self.fall_rules), "regime": self.regime,
             "last_spot": clean(self._last_spot), "pos": pos_json(pos), "mark": clean(mark), "vix": clean(p.frame.vix),
             "now": when.isoformat(), "events": [event_json(e) for e in events or ()],
             "holidays": sorted(d.isoformat() for d in holidays)}
    acts = _orig_em(self, pos, mark, p, when, events, holidays)
    entry["out"] = [act_json(a) for a in acts]
    entry["last_spot_after"] = clean(self._last_spot)
    EXIT_LOG.append(entry)
    return acts


ex.ExitManager.evaluate = rec_em
BOOKS: list = []


class RecBook(by.RiskBook):
    """RiskBook that logs every call the simulator makes, with the status after it."""

    def __init__(self, limits=None, c=DEFAULT, costs=None, name=""):
        super().__init__(limits, c, costs)
        self.log = {"name": name, "limits": clean(self.limits.__dict__), "ops": []}
        BOOKS.append(self.log)

    def _status(self, when, open_positions):
        return clean(self.status(when, open_positions))

    def check(self, build, holding, when, open_positions, sl_pct):
        v = super().check(build, holding, when, open_positions, sl_pct)
        self.log["ops"].append({"op": "check", "build": build.to_dict(), "holding": holding, "now": when.isoformat(),
                                "open": [pos_json(p) for p in open_positions], "sl_pct": sl_pct, "out": clean(v.__dict__),
                                "probe": self.probe(build, holding, sl_pct),
                                "status": self._status(when, open_positions)})
        return v

    def probe(self, build, holding, sl_pct):
        return clean({"risk_of": self.risk_of(build, holding, sl_pct), "per_unit": self.risk_per_unit(build, holding, sl_pct),
                      "max_units": self.max_units(build, holding, sl_pct), "streak": self.losing_streak(),
                      "size_factor": self.size_factor()})

    def record_open(self, pos, when):
        super().record_open(pos, when)
        self.log["ops"].append({"op": "open", "pos": pos_json(pos), "now": when.isoformat()})

    def record_close(self, pos, when):
        super().record_close(pos, when)
        self.log["ops"].append({"op": "close", "pos": pos_json(pos), "now": when.isoformat(),
                                "status": self._status(when, [])})

    def set_limits(self, limits):
        self.limits = limits
        self.log["ops"].append({"op": "limits", "limits": clean(limits.__dict__)})


Simulator = simmod.Simulator


def place(c, key="long_call", units=1, holding="intraday", p=None, when=None, **rules):
    sim = Simulator(c)
    p = p or p0
    pos = sim.place(st.build(st.BUYING_LIBRARY[key], p, units=units), p, when or t0, holding=holding,
                    buyer_rules=by.BuyerExitRules(**rules))
    return sim, pos


def mark_at(sim, when, spot, events=(), **kw):
    sim.mark(priced_at(when, spot, **kw), when, events=events)


# Positions for the ported unit tests (placed at t0 on p0, as the Python tests do).
POSITIONS: dict = {}
I["positions"] = POSITIONS
POSITIONS["long_call"] = pos_json(place(cfg)[1])
POSITIONS["long_call_btst"] = pos_json(place(cfg, holding="btst")[1])
POSITIONS["long_call_btst_decay"] = pos_json(place(cfg, holding="btst", decay_vs_profit_fraction=0.5)[1])
_sim = Simulator(cfg)
POSITIONS["short_strangle"] = pos_json(_sim.place(st.build(st.LIBRARY["short_strangle"], p0), p0, t0))
_sim = Simulator(cfg)
_first = _sim.place(st.build(st.BUYING_LIBRARY["long_call"], p0), p0, t0)
_sim.mark(priced_at(t0 + timedelta(minutes=10), 23950), t0 + timedelta(minutes=10))
POSITIONS["long_call_marked_23950"] = pos_json(_first)
BUYER_LOG.clear()

# test_buyer scenarios through the simulator
sim, pos = place(cfg)
mark_at(sim, t0 + timedelta(minutes=20), 23900)
sim, pos = place(cfg, underlying_sl=23960)
mark_at(sim, t0 + timedelta(minutes=10), 23950)
sim, pos = place(cfg, units=2)
for minutes, spot in ((40, 24150), (50, 24300), (60, 24050)):
    mark_at(sim, t0 + timedelta(minutes=minutes), spot)
sim, pos = place(cfg, units=2, trail_on_underlying=True, trail_lookback=2)
for minutes, spot in ((40, 24150), (45, 24200), (50, 24250), (55, 24180)):
    mark_at(sim, t0 + timedelta(minutes=minutes), spot)
sim, pos = place(cfg, time_stop_minutes=60)
mark_at(sim, t0 + timedelta(minutes=61), 24000)
sim, pos = place(cfg, holding="btst", time_stop_sessions=2, decay_vs_profit_fraction=10)
mark_at(sim, at(11, 30, 15, 0), 23990)
mark_at(sim, at(12, 1, 10, 0), 23995)
event = Event(day=t0.date(), category="rbi", title="Policy", importance=3, at="13:00")
sim, pos = place(cfg, units=2)
mark_at(sim, t0 + timedelta(hours=1), 24050, events=[event])
sim, pos = place(cfg, holding="btst", gap_plan="exit_early", gap_exit_minutes=20, time_stop_sessions=5,
                 decay_vs_profit_fraction=10)
mark_at(sim, at(12, 1, 9, 20), 24100)
mark_at(sim, at(12, 1, 9, 36), 24100)
# a long put, a straddle and a swing carry over several sessions with events and a holiday
hol = frozenset({date(2026, 12, 3)})
rng = random.Random(42)
for key, holding, units, extra in (("long_put", "intraday", 2, {}), ("long_straddle", "btst", 1, {"gap_plan": "exit_early"}),
                                   ("long_call", "swing", 3, {"time_stop_sessions": 4, "expected_move_points": 120.0}),
                                   ("long_strangle", "btst", 2, {"planned_final_day": True, "book_fraction": 0.34}),
                                   ("long_put", "swing", 2, {"trail_on_underlying": True, "event_window_hours": 30.0})):
    sim = Simulator(cfg, holidays=hol)
    pos = sim.place(st.build(st.BUYING_LIBRARY[key], p0, units=units), p0, t0, holding=holding,
                    buyer_rules=by.BuyerExitRules(**extra))
    spot = 24000.0
    when = t0
    evs = [Event(day=date(2026, 12, 2), category="fed", title="FOMC", importance=3, at="23:30"),
           Event(day=date(2026, 12, 4), category="rbi", title="RBI", importance=3)]
    for step in range(16):
        when = when + timedelta(minutes=rng.choice((15, 45, 90, 240, 1080)))
        if when.time() > time(15, 30) or when.time() < time(9, 15):
            day = when.date() + timedelta(days=1)
            while not is_operating_day(day) or day in hol:
                day += timedelta(days=1)
            when = datetime.combine(day, time(9, 15), Z) + timedelta(minutes=rng.choice((2, 10, 25, 50)))
        spot *= math.exp(rng.gauss(0.0, 0.0015))
        if pos.status != "open":
            break
        mark_at(sim, when, round(spot, 2), events=evs, seed=rng.randrange(1, 9))

# Direct calls (test_buyer): marks replaced by hand.
DIRECT_BUYER: list = []


def direct_be(pos, m, when, events=(), holidays=frozenset()):
    rec_be(pos, m, when, cfg, events, holidays)


sim, pos = place(cfg, holding="btst", decay_vs_profit_fraction=0.5)
m = replace(pos.last_mark, gd=500.0, decay_per_day=-400.0, spot=24100, sessions_held=1)
direct_be(pos, m, t0 + timedelta(hours=1))
direct_be(pos, replace(m, decay_per_day=-100.0), t0 + timedelta(hours=1))
sim, pos = place(cfg)
m = replace(pos.last_mark, spot=24100)
for w in (at(11, 30, 15, 20), at(12, 2, 15, 20), at(11, 30, 15, 10)):
    direct_be(pos, m, w)
_, carry = place(cfg, holding="btst")
m2 = replace(carry.last_mark, spot=24100)
for w in (at(11, 30, 15, 20), at(12, 1, 15, 20)):
    direct_be(carry, m2, w)
planned = replace(carry, buyer_rules=replace(carry.buyer_rules, planned_final_day=True))
direct_be(planned, m2, at(12, 1, 15, 20))
_, one = place(cfg)
m = replace(one.last_mark, spot=24050)
small = Event(day=event.day, category="results", title="Minor", importance=1, at="10:00")
direct_be(one, m, t0 + timedelta(hours=1), events=[event])
direct_be(one, m, t0 + timedelta(hours=1), events=[small])
direct_be(one, m, t0 + timedelta(hours=1), events=[Event(day=event.day, category="rbi", title="Untimed", importance=3)])

# test_limits scenarios through the simulator, with the book recorded.
book = RecBook(by.RiskLimits(capital=1_000_000, risk_per_trade_pct=0.01), cfg, name="sizing")
b = st.build(st.BUYING_LIBRARY["long_call"], p0)
for holding in ("intraday", "btst", "swing"):
    book.log["ops"].append({"op": "probe", "build": b.to_dict(), "holding": holding, "sl_pct": 0.35,
                            "out": book.probe(b, holding, 0.35)})


def upper(p, units=1):
    return st.build(st.BUYING_LIBRARY["long_call"], p, units=units)


def try_place(sim, b, p, when, holding="intraday", **kw):
    try:
        return sim.place(b, p, when, holding=holding, **kw)
    except by.LimitBreach:
        return None


sim = Simulator(cfg, risk=RecBook(by.RiskLimits(risk_per_trade_pct=0.005), cfg, name="above_cap"))
try_place(sim, upper(p0, units=5), p0, t0)
try_place(sim, upper(p0, units=1), p0, t0)
sim = Simulator(cfg, risk=RecBook(by.RiskLimits(max_premium_per_trade=5_000), cfg, name="per_trade"))
try_place(sim, upper(p0), p0, t0)
sim = Simulator(cfg, risk=RecBook(by.RiskLimits(max_premium_per_day=12_000, risk_per_trade_pct=0.05, max_open_risk_pct=1.0),
                                  cfg, name="per_day"))
try_place(sim, upper(p0), p0, t0)
try_place(sim, st.build(st.BUYING_LIBRARY["long_put"], p0), p0, t0)
sim = Simulator(cfg, risk=RecBook(by.RiskLimits(max_open_carry_trades=1, risk_per_trade_pct=0.05, max_premium_per_day=1e9,
                                                max_premium_per_week=1e9, max_open_risk_pct=1.0), cfg, name="carry"))
try_place(sim, upper(p0), p0, t0, holding="btst")
try_place(sim, st.build(st.BUYING_LIBRARY["long_put"], p0), p0, t0, holding="swing")
try_place(sim, st.build(st.BUYING_LIBRARY["long_put"], p0), p0, t0, holding="intraday")
sim = Simulator(cfg, risk=RecBook(by.RiskLimits(max_open_risk_pct=0.004, risk_per_trade_pct=0.05, max_premium_per_day=1e9,
                                                max_premium_per_week=1e9), cfg, name="open_risk"))
try_place(sim, upper(p0), p0, t0)
try_place(sim, st.build(st.BUYING_LIBRARY["long_put"], p0), p0, t0)
sim = Simulator(cfg, risk=RecBook(by.RiskLimits(risk_per_trade_pct=0.05, max_premium_per_day=1e9, max_premium_per_week=1e9,
                                                max_open_risk_pct=1.0), cfg, name="averaging"))
try_place(sim, upper(p0), p0, t0)
t = t0 + timedelta(minutes=10)
p1 = priced_at(t, 23950)
sim.mark(p1, t)
try_place(sim, upper(p1), p1, t)
try_place(sim, st.build(st.BUYING_LIBRARY["long_put"], p1), p1, t)
try_place(sim, st.build(st.BUYING_LIBRARY["long_straddle"], p1), p1, t)
limits = by.RiskLimits(daily_loss_limit=8_000, cooloff_minutes=0, risk_per_trade_pct=0.05, max_premium_per_day=1e9,
                       max_premium_per_week=1e9, max_open_risk_pct=1.0)
sim = Simulator(cfg, risk=RecBook(limits, cfg, name="losses"))
when = t0
for _ in range(10):
    p = priced_at(when, 24000)
    if try_place(sim, upper(p), p, when) is None:
        break
    when += timedelta(minutes=10)
    sim.mark(priced_at(when, 23850), when)
    when += timedelta(minutes=1)
limits = by.RiskLimits(cooloff_minutes=60, risk_per_trade_pct=0.05, max_premium_per_day=1e9, max_premium_per_week=1e9,
                       max_open_risk_pct=1.0, daily_loss_limit=1e9, weekly_loss_limit=1e9, streak_length=3)
sim = Simulator(cfg, risk=RecBook(limits, cfg, name="streak"))
try_place(sim, upper(p0), p0, t0)
t = t0 + timedelta(minutes=10)
sim.mark(priced_at(t, 23850), t)
try_place(sim, upper(p0), p0, t + timedelta(minutes=5))
sim.risk.set_limits(replace(limits, cooloff_minutes=0))
for i in range(3):
    t += timedelta(minutes=5)
    p = priced_at(t, 24000)
    try_place(sim, upper(p), p, t)
    t += timedelta(minutes=10)
    sim.mark(priced_at(t, 23850 if i < 2 else 24200), t)
sim.risk.log["ops"].append({"op": "probe", "build": upper(p0).to_dict(), "holding": "intraday", "sl_pct": 0.35,
                            "out": sim.risk.probe(upper(p0), "intraday", 0.35)})
# week boundary: losses on Friday count for the week until Sunday, not on Monday
limits = by.RiskLimits(weekly_loss_limit=5_000, daily_loss_limit=1e9, cooloff_minutes=0, risk_per_trade_pct=0.05,
                       max_premium_per_day=1e9, max_premium_per_week=1e9, max_open_risk_pct=1.0)
sim = Simulator(cfg, risk=RecBook(limits, cfg, name="week"))
for day_, spot_ in ((at(12, 3, 10, 0), 24000), (at(12, 4, 11, 0), 24000), (at(12, 7, 10, 0), 24000)):
    p = priced_at(day_, spot_, expiries="auto")
    pos = try_place(sim, upper(p, units=3), p, day_)
    if pos is not None:
        w = day_ + timedelta(minutes=30)
        sim.mark(priced_at(w, spot_ - 180, expiries="auto"), w)

# Exit manager: tests/test_exits.py and test_fall_response.py, then managed simulator runs.
long_bars = synthetic_daily_bars(date(2018, 1, 1), 1500, seed=11)
FALL_TABLES["long"] = FallResponseTable.from_bars(long_bars)
I["fall_table"] = FALL_TABLES["long"].to_dict()
sim = Simulator(cfg)
strangle = sim.place(st.build(st.LIBRARY["short_strangle"], p0), p0, t0)
pos = strangle
mgr = ex.ExitManager(cfg=cfg)
mgr.evaluate(pos, pos.last_mark, p0, at(12, 2, 14, 50))
mgr.evaluate(pos, pos.last_mark, p0, at(12, 2, 14, 30))
mgr = ex.ExitManager(cfg=cfg)
mgr.evaluate(pos, pos.last_mark, p0, at(12, 1, 10, 0))
mgr.evaluate(pos, pos.last_mark, p0, at(12, 1, 16, 0))
pos.flags["near_expiry"] = True
mgr.evaluate(pos, pos.last_mark, p0, at(12, 1, 16, 30))
pos.flags.pop("near_expiry")
mgr = ex.ExitManager(cfg=cfg)
mgr.evaluate(pos, replace(pos.last_mark, open_value=pos.last_mark.open_value * 0.4), p0, t0 + timedelta(hours=1))
mgr = ex.ExitManager(ex.ExitManagerRules(cost_after_decay=1.0), cfg)
for share in (0.3, 0.6, 0.95):
    mgr.evaluate(pos, replace(pos.last_mark, gd=share * pos.max_profit_at_entry), p0, t0 + timedelta(hours=1))
w = t0 + timedelta(hours=1)
pev = Event(day=t0.date(), category="rbi", title="Policy", importance=3, at="15:00")
minor = Event(day=t0.date(), category="results", title="Minor", importance=1, at="15:00")
later = Event(day=t0.date() + timedelta(days=3), category="rbi", title="Later", importance=3)
ex.ExitManager(cfg=cfg).evaluate(pos, pos.last_mark, p0, w, events=[pev])
ex.ExitManager(cfg=cfg).evaluate(pos, pos.last_mark, p0, w, events=[minor])
ex.ExitManager(ex.ExitManagerRules(event_action="exit"), cfg).evaluate(pos, pos.last_mark, p0, w, [pev])
ex.ExitManager(ex.ExitManagerRules(event_action="hedge"), cfg).evaluate(pos, pos.last_mark, p0, w, [pev])
ex.ExitManager(cfg=cfg).evaluate(pos, pos.last_mark, p0, w, events=[later])
mgr = ex.ExitManager(cfg=cfg)
for v in (13.5, 15.5, 17.5):
    mgr.evaluate(pos, pos.last_mark, priced_at(w, 24000, vix=v), w)
wall, trough = pos.levels_at_entry["call_wall"], pos.levels_at_entry["put_wall"]
for spot in (wall + 10, wall - 10, trough - 10):
    ex.ExitManager(cfg=cfg).evaluate(pos, replace(pos.last_mark, spot=spot), p0, w)
for mode in ("tighten", "off"):
    ex.ExitManager(ex.ExitManagerRules(wall_break=mode), cfg).evaluate(pos, replace(pos.last_mark, spot=wall + 10), p0, w)
rules_fall = ex.ExitManagerRules(wall_break="off", cost_after_decay=1.0)
fallen = replace(pos.last_mark, spot=pos.last_mark.spot * 0.978)
yesterday = t0 - timedelta(days=3)
mgr = ex.ExitManager(rules_fall, cfg, fall_table=FALL_TABLES["long"])
mgr.evaluate(pos, replace(pos.last_mark, ts=yesterday), p0, yesterday)
mgr.evaluate(pos, fallen, p0, w)
pos.flags["fall_tightened"] = True
mgr.evaluate(pos, fallen, p0, w)
pos.flags.pop("fall_tightened")
mgr.regime = "volatile"
mgr.evaluate(pos, replace(fallen, spot=pos.last_mark.spot * 0.965), p0, w)
mgr.regime = "calm"
mgr.evaluate(pos, replace(fallen, spot=pos.last_mark.spot * 0.985), p0, w)
exm = ex.ExitManager(rules_fall, cfg, fall_table=FALL_TABLES["long"], fall_rules=FallRules(exit_multiple=1.1))
exm.note_close(yesterday.date(), pos.last_mark.spot)
exm.evaluate(pos, fallen, p0, w)
exm.evaluate(pos, replace(pos.last_mark, spot=pos.last_mark.spot * 0.998), p0, w)
without = ex.ExitManager(rules_fall, cfg)
without.note_close(yesterday.date(), pos.last_mark.spot)
without.evaluate(pos, fallen, p0, w)
# a manager that sees many days (the remembered closes are trimmed to the last 10)
mgr = ex.ExitManager(rules_fall, cfg, fall_table=FALL_TABLES["long"], fall_rules=FallRules(vix_warn_points=0.5))
day_ = date(2026, 11, 2)
spot = 24000.0
for k in range(16):
    while not is_operating_day(day_):
        day_ += timedelta(days=1)
    spot *= (0.97 if k % 5 == 4 else 1.003)
    mgr.evaluate(pos, replace(pos.last_mark, spot=spot), p0, datetime.combine(day_, time(14, 0), Z))
    day_ += timedelta(days=1)
_, bought = place(cfg)
ex.ExitManager(cfg=cfg).evaluate(bought, replace(bought.last_mark, spot=24050), p0, w)
# managed simulator runs on several selling strategies
for key, rules_ in (("short_strangle", ex.ExitManagerRules(wall_break="off")), ("iron_condor", ex.ExitManagerRules()),
                    ("short_straddle", ex.ExitManagerRules(event_action="hedge", wall_break="tighten")),
                    ("bull_put_spread", ex.ExitManagerRules(tighten_days=2.0, lock_at=0.3, vix_tighten_points=0.5))):
    if key not in st.FULL_LIBRARY:
        continue
    sim = Simulator(cfg, exit_manager=ex.ExitManager(rules_, cfg, fall_table=FALL_TABLES["long"]))
    pos = sim.place(st.build(st.FULL_LIBRARY[key], p0), p0, t0)
    when, spot, vix = t0, 24000.0, 13.0
    evs = [pev, Event(day=date(2026, 12, 1), category="fed", title="FOMC", importance=3, at="23:30")]
    for step in range(14):
        when += timedelta(minutes=rng.choice((30, 75, 150, 1200)))
        if when.time() > time(15, 30) or when.time() < time(9, 15):
            d2 = when.date() + timedelta(days=1)
            while not is_operating_day(d2):
                d2 += timedelta(days=1)
            when = datetime.combine(d2, time(9, 20), Z)
        spot *= math.exp(rng.gauss(0.0, 0.005))
        vix += rng.gauss(0.0, 0.6)
        if pos.status != "open":
            break
        mark_at(sim, when, round(spot, 2), events=evs, vix=round(vix, 2), seed=rng.randrange(1, 9))

G["buyer_exits"] = BUYER_LOG
G["exit_manager"] = EXIT_LOG
G["risk_books"] = BOOKS
G["trade_metrics"] = [
    {"in": res, "out": clean(by.trade_metrics([{"gd": g, "decay_paid": d} for g, d in res]))}
    for res in ([], [[500.0, 10.0], [-100.0, 10.0], [-200.0, 10.0], [-150.0, 10.0], [900.0, 10.0], [-50.0, 10.0]],
                [[0.0, 0.0], [-1.5, 2.0], [3.25, 0.5]], [[-10.0, 1.0]] * 4, [[float(x), 0.1 * x] for x in range(-5, 7)])]

# ------------------------------------------------------------------------------------------------
# Carry
# ------------------------------------------------------------------------------------------------
raw = synthetic_daily_bars(date(2025, 1, 6), 200, seed=5)
scale_ = 24000.0 / raw[-1]["close"]
bars = [dict(b, open=b["open"] * scale_, high=b["high"] * scale_, low=b["low"] * scale_, close=b["close"] * scale_) for b in raw]
for k, level in enumerate((23820, 23860, 23900, 23950, 23990)):
    bars[-5 + k] = dict(bars[-5 + k], open=level - 20, high=level + 30, low=level - 40, close=level)
I["carry_bars"] = [bar_json(b) for b in bars]
bars2 = synthetic_daily_bars(date(2023, 3, 1), 420, seed=9, long_trade_vol=0.18)
I["carry_bars2"] = [bar_json(b) for b in bars2]
real = history_bars()
regimes = rule_regime(bars)
regimes2 = rule_regime(bars2)
G["carry_regimes"] = {"bars": dict(regimes), "bars2": dict(regimes2)}
cues = {}
crng = random.Random(5)
us = 5800.0
for b in bars2:
    if crng.random() < 0.85:
        us *= math.exp(crng.gauss(0.0, 0.01))
        cue = {"us_close": round(us, 2)}
        if crng.random() < 0.6:
            cue["gift_nifty"] = round(b["close"] * math.exp(crng.gauss(0.0, 0.003)), 2)
        cues[b["day"]] = cue
I["cues"] = cues
fit_events = [Event(day=bars2[k]["day"], category=("fed" if k % 2 else "rbi"), title=f"E{k}", importance=3 if k % 3 else 2,
                    at=(time(23, 30) if k % 2 else (time(8, 0) if k % 4 == 0 else None))) for k in range(5, 400, 17)]
I["fit_events"] = [event_json(e) for e in fit_events]

G["close_strength"] = [[h, lo, c, ca.close_strength({"high": h, "low": lo, "close": c})]
                       for h, lo, c in ((110, 100, 109), (100, 100, 100), (24100, 23900, 23950), (5, 6, 5.5))]
G["strength_bin"] = [[s, ca.strength_bin(s)] for s in (0.0, 1 / 3, 0.34, 0.5, 2 / 3, 0.67, 1.0)]
G["cue_lean"] = [clean([g, s, u, ca.cue_lean(g, s, u)]) for g, s, u in
                 ((24100.0, 24000.0, None), (23900.0, 24000.0, None), (24010.0, 24000.0, None), (None, 24000.0, -0.02),
                  (None, 24000.0, None), (None, 24000.0, 0.004), (24030.0, 0.0, 0.01), (float("nan"), 24000.0, 0.006))]
days = ["2024-06-03", "2024-06-04", "2024-06-05", "2024-06-07", "2024-06-10"]
gx_events = [Event(day="2024-06-04", category="other", title="results", importance=3, at=time(8, 0)),
             Event(day="2024-06-07", category="rbi", title="rbi", importance=3, at=time(10, 0)),
             Event(day="2024-06-07", category="fed", title="fomc", importance=3, at=time(23, 30)),
             Event(day="2024-06-05", category="global", title="minor", importance=2, at=time(23, 30)),
             Event(day="2024-06-06", category="budget", title="untimed", importance=3),
             Event(day="2024-06-10", category="fed", title="late", importance=3, at=time(23, 30)),
             Event(day="2024-06-02", category="other", title="early", importance=3, at=time(7, 0))]
I["gx_events"] = [event_json(e) for e in gx_events]
G["gap_exposed_opens"] = {"days": days, "out": sorted(d.isoformat() for d in ca.gap_exposed_opens(gx_events, days))}


def gaps_summary(gaps, label, full):
    g = [float(x) for x in gaps]
    e = {"n": len(g), "label": label, "sum": math.fsum(g) if g else 0.0, "head": clean(g[:3]), "tail": clean(g[-3:])}
    if full:
        e["gaps"] = clean(g)
    return e


CONDS = [dict(regime=r, strength=s, event=e, long_break=lb, cue=c)
         for r in ("calm", "trending") for s in ("weak", "mid", "strong") for e in (False, True)
         for lb in (False, True) for c in (None, "up")] + [
    dict(regime="stressed", strength=s, event=False, long_break=lb, cue=c) for s in ("weak", "strong")
    for lb in (False, True) for c in (None, "down")]


def model_golden(m, full, vix_list=(None, 18.0)):
    e = {"n": m.n, "min_count": m.min_count, "recent": m.recent, "use_event": m.use_event, "use_cue": m.use_cue,
         "records_head": clean(m.records[:3]), "records_tail": clean(m.records[-3:])}
    e["records_sum"] = clean([math.fsum(r["gap"] for r in m.records), math.fsum(r["intraday"] for r in m.records)])
    if full:
        e["records"] = clean(m.records)
    cond = []
    for c in CONDS:
        gaps, label = m.conditional(**c)
        row = {"cond": clean(c), "conditional": gaps_summary(gaps, label, full and c["cue"] is None)}
        recs, label2 = m.conditional_records(**c, regime_first=True)
        row["regime_first"] = gaps_summary([r["gap"] for r in recs], label2, False)
        row["first_events"] = sum(1 for r in recs if r["event"])
        for vx in vix_list:
            s, lab = m.scaled_sample(vx, **c, regime_first=bool(c["long_break"]))
            row[f"scaled_{vx}"] = gaps_summary(s, lab, False)
        row["odds"] = [clean(m.probabilities(d, th, **c)) for d, th in ((1, 0.0025), (-1, 0.001))]
        cond.append(row)
    e["cond"] = cond
    e["intraday"] = gaps_summary(m.intraday_moves(), "", full)
    e["all_gaps"] = gaps_summary(m.all_gaps(), "", full)
    return e


gm_fit = ca.GapModel(min_count=15).fit(bars)
G["gap_fit_plain"] = model_golden(gm_fit, True)
gm_fit2 = ca.GapModel(min_count=12, recent=300).fit(bars2, regimes2, fit_events, cues=cues)
G["gap_fit_full"] = model_golden(gm_fit2, False)
gm_noev = ca.GapModel(min_count=10, use_event=False, use_cue=False).fit(bars2, regimes2, fit_events, cues=cues)
G["gap_fit_noevent"] = model_golden(gm_noev, False)
trained = ca.trained_gap_model(real)
G["gap_trained"] = model_golden(trained, False, vix_list=(None, 13.0, 21.5))
cut = [b for b in real if b["day"] <= "2019-06-30"]
G["gap_trained_cut"] = {"n": ca.trained_gap_model(cut).n}
extra = dict(real[-1], day="2099-01-05", open=real[-1]["close"] * 1.01, close=real[-1]["close"] * 1.02)
I["real_extra"] = bar_json(extra)
G["gap_trained_longer"] = model_golden(ca.trained_gap_model(real + [extra], regimes={"2026-12-10": "volatile"}), False)
G["gap_for"] = {"synthetic": ca.gap_model_for(bars2).n, "real": ca.gap_model_for(real).n,
                "trained_none_synthetic": ca.trained_gap_model(bars2) is None}
calibration.set_scale("gap", 1.3)
G["gap_calibrated"] = model_golden(gm_fit, False)
calibration.set_scale("gap", None)

# hand-made models (tests/test_overnight.py, tests/test_trained.py)
hand_models = {}


def overnight_gap_model(sd_pct, mean_pct=0.0, n=80, regime="calm", seed=1, vix=13.0):
    r = random.Random(seed)
    m = ca.GapModel()
    m.records = [{"gap": r.gauss(mean_pct, sd_pct) / 100.0, "intraday": 0.0, "regime": regime, "strength": "mid",
                  "event": False, "long_break": False, "cue": None, "vix": vix} for _ in range(n)]
    return m


m = ca.GapModel()
m.records = overnight_gap_model(0.2, regime="calm").records + overnight_gap_model(2.0, regime="stressed", seed=2).records
for r in m.records[:10]:
    r["strength"] = "strong"
I["overnight_records"] = clean(m.records)

# carry decisions
def strong_today(spot):
    return {"day": "today", "open": spot * 0.995, "high": spot * 1.0005, "low": spot * 0.994, "close": spot}


def decision(name, p, bs, today, when, rules_=None, **kw):
    d = ca.carry_decision(p, bs, today, when, cfg, rules_, **kw)
    e = d.summary()
    e["build"] = d.build.to_dict() if d.build else None
    e["buyer_rules"] = clean(d.buyer_rules)
    carry_out[name] = clean(e)


carry_out: dict = {}
Q = dict(paths=200)
spot0 = priced.frame.spot
mid = {"day": "today", "open": 24000, "high": 24100, "low": 23900, "close": spot0}
I["carry_today"] = {"mid": mid, "strong": strong_today(spot0)}
ev1 = Event(day=now.date() + timedelta(days=1), category="rbi", title="Policy", importance=3)
tonight = Event(day=now.date(), category="fed", title="FOMC", importance=3, at=time(23, 30))
I["carry_events"] = [event_json(ev1), event_json(tonight)]
decision("no_direction", priced, bars, mid, now, ca.CarryRules(**Q))
decision("event_skip", priced, bars, strong_today(spot0), now, ca.CarryRules(**Q), events=[ev1])
decision("event_allowed", priced, bars, strong_today(spot0), now, ca.CarryRules(allow_event=True, min_ev_points=-1e9, **Q), events=[ev1])
decision("tonight_allowed", priced, bars, strong_today(spot0), now, ca.CarryRules(allow_event=True, min_ev_points=-1e9, **Q),
         events=[tonight])
decision("carry", priced, bars, strong_today(spot0), now, ca.CarryRules(min_ev_points=-1e9, default_units=2, **Q))
decision("high_vix", priced, bars, strong_today(spot0), now, ca.CarryRules(min_ev_points=-1e9, default_units=2, vix_high=10.0, **Q))
decision("tiny_risk", priced, bars, strong_today(spot0), now, ca.CarryRules(min_ev_points=-1e9, **Q),
         risk=by.RiskBook(by.RiskLimits(capital=50_000, risk_per_trade_pct=0.01)))
rb = by.RiskBook(by.RiskLimits(risk_per_trade_pct=0.05, max_premium_per_trade=30_000, max_premium_per_day=60_000,
                               max_premium_per_week=300_000))
decision("with_risk", priced, bars, strong_today(spot0), now, ca.CarryRules(min_ev_points=-1e9, **Q), risk=rb)
decision("premium_cap", priced, bars, strong_today(spot0), now, ca.CarryRules(min_ev_points=-1e9, **Q),
         risk=by.RiskBook(by.RiskLimits(max_premium_per_trade=500)))
decision("decay", priced, bars, strong_today(spot0), now, ca.CarryRules(max_decay_share=1e-6, **Q))
decision("ev", priced, bars, strong_today(spot0), now, ca.CarryRules(min_ev_points=1e9, **Q))
decision("swing", priced, bars, strong_today(spot0), now, ca.CarryRules(max_sessions=3, min_ev_points=-1e9, max_decay_share=1e9, **Q))
fri_p = priced_at(fri, 24000)
I["carry_fri"] = frame_key(fri, 24000)
decision("friday", fri_p, bars, strong_today(24000), fri, ca.CarryRules(min_ev_points=-1e9, **Q))
decision("friday_swing", fri_p, bars, strong_today(24000), fri,
         ca.CarryRules(max_sessions=2, min_ev_points=-1e9, max_decay_share=1e9, styles=("atm", "otm"), **Q))
weak = {"day": "today", "open": spot0 * 1.004, "high": spot0 * 1.005, "low": spot0 * 0.9995, "close": spot0}
I["carry_today"]["weak"] = weak
down_bars = [dict(b, close=b["close"] * (1.0 + 0.002 * k)) for k, b in enumerate(bars[-10:])]
I["carry_down_bars"] = [bar_json(b) for b in down_bars]
decision("weak_trend_up", priced, bars, weak, now, ca.CarryRules(min_ev_points=-1e9, **Q))
decision("bearish", priced, bars[:-10] + down_bars, weak, now, ca.CarryRules(min_ev_points=-1e9, **Q))
decision("signal_down", priced, bars, mid, now, ca.CarryRules(min_ev_points=-1e9, **Q),
         signal={"signal": "down", "p_up": 0.31, "p_down": 0.58})
decision("signal_flat", priced, bars, strong_today(spot0), now, ca.CarryRules(min_ev_points=-1e9, **Q),
         signal={"signal": "flat", "p_up": 0.4, "p_down": 0.4})
decision("regimes", priced, bars, strong_today(spot0), now, ca.CarryRules(min_ev_points=-1e9, **Q), regimes=regimes)
decision("given_model", priced, bars, strong_today(spot0), now, ca.CarryRules(min_ev_points=-1e9, **Q), gap_model=gm_fit2)
short_bars = bars[-15:]
decision("short_history", priced, short_bars, strong_today(spot0), now, ca.CarryRules(**Q))
decision("holiday", priced, bars, strong_today(spot0), now, ca.CarryRules(min_ev_points=-1e9, **Q),
         holidays=frozenset({now.date() + timedelta(days=1)}))
calibration.set_scale("gap", 1.25)
decision("calibrated", priced, bars, strong_today(spot0), now, ca.CarryRules(min_ev_points=-1e9, **Q))
calibration.set_scale("gap", None)
# the desk's path: the real history with the trained gap model
real_when = at(12, 11, 15, 10)
real_p = priced_at(real_when, 25723.3, seed=4, vix=14.5, expiries="auto")
I["carry_real"] = frame_key(real_when, 25723.3, 4, 14.5, "auto")
I["carry_real_today"] = strong_today(25723.3)
real_regimes = rule_regime(real)
desk_events = [Event(day=date(2026, 12, 16), category="fed", title="FOMC", importance=3, at=time(23, 30))]
I["desk_events"] = [event_json(e) for e in desk_events]
for sessions in (1, 3):
    decision(f"desk_{sessions}", real_p, real, strong_today(25723.3), real_when,
             ca.CarryRules(max_sessions=sessions, paths=400), gap_model=ca.gap_model_cached(real), events=desk_events,
             regimes=real_regimes)
decision("desk_wide", real_p, real, strong_today(25723.3), real_when,
         ca.CarryRules(max_sessions=2, paths=300, max_decay_share=1e9, min_ev_points=-1e9), gap_model=ca.gap_model_cached(real),
         regimes=real_regimes)
decision("desk_trained", real_p, real, strong_today(25723.3), real_when,
         ca.CarryRules(min_ev_points=-1e9, max_decay_share=1e9, paths=300),
         events=desk_events)
G["carry_decisions"] = carry_out

# carry EV directly
evs_ = []
for kind, strike, sessions, seed in ((Kind.UPPER, 24000.0, 1, 7), (Kind.LOWER, 23900.0, 3, 9), (Kind.UPPER, 24300.0, 5, 1)):
    g1 = [x for x in gm_fit.conditional(strength="strong")[0]]
    evs_.append({"kind": kind.value, "strike": strike, "sessions": sessions, "seed": seed,
                 "out": clean(ca._carry_ev(kind, strike, 24000.0, 1.0008, 6 / 365, 0.14, 0.065, 120.0, 1.7, np.array(g1),
                                           gm_fit.all_gaps(), gm_fit.intraday_moves(), 0.75, sessions, 0.35, 1.0, 150, seed))})
G["carry_ev"] = evs_

# builders
builder_out = []
bld = ca.carry_rule_builder(cfg, ca.CarryRules(paths=150))
ctx: dict = {"events": [], "holidays": frozenset()}
signal_days = {61: {"signal": "up", "p_up": 0.6, "p_down": 0.2}}
for k in (20, 35, 36, 37, 60, 61, 100, 140, 199):
    today_b = bars[k]
    ts = datetime.combine(date.fromisoformat(today_b["day"]), time(15, 10), Z)
    p = priced_at(ts, round(today_b["close"], 2), seed=k % 7 + 1, vix=13.0 + (k % 9) * 0.7, expiries="auto")
    ctx.update(bars=bars[:k], today=dict(today_b, day="today"), ts=ts)
    sig = signal_days.get(k)
    if sig is not None:
        bld2 = ca.carry_rule_builder(cfg, ca.CarryRules(paths=150), signal_for=lambda _p, _c, s=sig: s)
        ctx2 = dict(ctx)
        r = bld2(p, ctx2)
    else:
        r = bld(p, ctx)
    entry = {"k": k, "frame": frame_key(ts, round(today_b["close"], 2), k % 7 + 1, 13.0 + (k % 9) * 0.7, "auto"),
             "signal": sig}
    entry["out"] = r if isinstance(r, str) else {"build": r["build"].to_dict(), "holding": r["holding"],
                                                 "buyer_rules": clean(r["buyer_rules"])}
    lc = (ctx2 if sig is not None else ctx).get("last_carry")
    entry["summary"] = clean(lc.summary()) if lc is not None and k >= 30 else None
    ev_builder = ca.every_close_builder(cfg)
    r2 = ev_builder(p, ctx)
    entry["every_close"] = r2 if isinstance(r2, str) else {"build": r2["build"].to_dict(), "holding": r2["holding"],
                                                           "buyer_rules": clean(r2["buyer_rules"])}
    builder_out.append(entry)
G["builders"] = builder_out
G["every_close_rules"] = clean(ca.EVERY_CLOSE_RULES)

path = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "rust" / "golden" / "data" / "strat.json"
path.write_text(json.dumps(out, separators=(",", ":"), allow_nan=False))
print(f"wrote {path} ({path.stat().st_size / 1e6:.2f} MB): {len(FRAMES)} frames, {len(BUYER_LOG)} buyer calls, "
      f"{len(EXIT_LOG)} exit manager calls, {len(BOOKS)} risk books, {len(builds)} builds")
