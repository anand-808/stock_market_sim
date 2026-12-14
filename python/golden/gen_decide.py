"""Golden data for the decide crate (evaluator, picker, overnight, models_view, track_record).

Run from the repository root:  python3 -I python/golden/gen_decide.py [out.json]
Writes rust/golden/data/decide.json by default. Inputs made by other modules (SyntheticFeed frames, synthetic
daily bars, simulator positions, stored simulator trades) are kept compactly so the Rust tests read the same
inputs; the trained files and the shipped history are read by both sides."""
import dataclasses
import json
import math
import random
import sys
import tempfile
from collections import deque
from datetime import date, datetime, time, timedelta
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "python"))

import numpy as np  # noqa: E402

from optionselling import calibration  # noqa: E402
from optionselling import evaluator as ev  # noqa: E402
from optionselling import models_view as mv  # noqa: E402
from optionselling import overnight as on  # noqa: E402
from optionselling import picker as pk  # noqa: E402
from optionselling import track_record as tr  # noqa: E402
from optionselling.buyer import BuyerExitRules  # noqa: E402
from optionselling.carry import GapModel  # noqa: E402
from optionselling.clock import is_operating_day, market_zone  # noqa: E402
from optionselling.config import DEFAULT  # noqa: E402
from optionselling.costs import CostModel  # noqa: E402
from optionselling.fall_response import FallResponseTable, FallRules  # noqa: E402
from optionselling.feeds import SyntheticFeed  # noqa: E402
from optionselling.model import ChainFrame, Event, Kind  # noqa: E402
from optionselling.news import make_item  # noqa: E402
from optionselling.pricing import price_chain  # noqa: E402
from optionselling.simulator import Simulator  # noqa: E402
from optionselling.strategies import BUYING_LIBRARY, FULL_LIBRARY, LIBRARY, build, pick_expiry, with_holding  # noqa: E402
from optionselling.telemetry import TelemetryStore  # noqa: E402
from optionselling.trained import history_bars, history_events, seed_daily_bars, seed_events_and_cues  # noqa: E402
from optionselling.volatility import synthetic_daily_bars  # noqa: E402

cfg = DEFAULT
Z = market_zone(cfg)
calibration.reset()


def clean(o):
    """JSON-ready copy: NaN and infinities become None, dataclasses dicts, dates ISO text."""
    if isinstance(o, bool) or o is None or isinstance(o, str):
        return o
    if isinstance(o, (int, np.integer)):
        return int(o)
    if isinstance(o, (float, np.floating)):
        x = float(o)
        return x if math.isfinite(x) else None
    if isinstance(o, np.bool_):
        return bool(o)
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


def news_json(n) -> dict:
    return {"ts": n.ts.isoformat(), "headline": n.headline}


out: dict = {"inputs": {}, "golden": {}}
G = out["golden"]
I = out["inputs"]
FRAMES: dict = {}
I["frames"] = FRAMES
_PRICED: dict = {}
SIM_EXPIRIES = [date(2026, 12, 2), date(2026, 12, 9)]


def frame_key(when: datetime, spot: float, seed: int = 3, vix: float = 13.0, expiries="sim") -> str:
    return f"{when.isoformat()}|{float(spot)!r}|{seed}|{float(vix)!r}|{expiries}"


def priced_at(when, spot, seed=3, vix=13.0, expiries="sim"):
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


def summ(fn):
    try:
        return fn()
    except (ValueError, KeyError) as e:
        return {"error": str(e)}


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
decision = at(11, 30, 15, 10)
p_dec = priced_at(decision, 24000)

CHAINS = {
    "frame": (priced, now),
    "p0": (p0, t0),
    "late": (p_dec, decision),
    "high": (priced_at(at(12, 1, 11, 15), 24310, seed=5, vix=18.5), at(12, 1, 11, 15)),
    "fri": (priced_at(at(12, 4, 15, 10), 23880, seed=6, vix=12.0, expiries="auto"), at(12, 4, 15, 10)),
    "open": (priced_at(at(12, 7, 9, 20), 24150, seed=8, vix=15.5, expiries="auto"), at(12, 7, 9, 20)),
    "expiry_day": (priced_at(at(12, 2, 14, 30), 23950, seed=9, vix=14.0), at(12, 2, 14, 30)),
}
I["chains"] = {k: {"frame": (None if k == "frame" else next(kk for kk, v in _PRICED.items() if v is p)),
                   "now": t.isoformat()} for k, (p, t) in CHAINS.items()}

# ---- bars -----------------------------------------------------------------------------------------
raw200 = synthetic_daily_bars(date(2025, 1, 6), 200, seed=3, long_trade_vol=0.10)
scale = 24000.0 / raw200[-1]["close"]
bars_eval = [dict(b, open=b["open"] * scale, high=b["high"] * scale, low=b["low"] * scale, close=b["close"] * scale)
             for b in raw200]
daily_bars = synthetic_daily_bars(date(2025, 1, 1), 160, seed=5)
raw300 = synthetic_daily_bars(date(2025, 1, 6), 300, seed=3, long_trade_vol=0.12)
long_bars = synthetic_daily_bars(date(2018, 1, 1), 1500, seed=11)
I["bars_eval"] = [bar_json(b) for b in bars_eval]
I["daily_bars"] = [bar_json(b) for b in daily_bars]
I["raw300"] = [bar_json(b) for b in raw300]
I["long_bars_check"] = {"n": len(long_bars), "first": bar_json(long_bars[0]), "last": bar_json(long_bars[-1]),
                        "close_sum": float(sum(b["close"] for b in long_bars))}
table = FallResponseTable.from_bars(long_bars)


def scaled(raw, last_close):
    k = last_close / raw[-1]["close"]
    return [dict(b, open=b["open"] * k, high=b["high"] * k, low=b["low"] * k, close=b["close"] * k) for b in raw]


class FixedModel:
    ahead, warn_share, fail_share = 1, 0.03, 0.08

    def __init__(self, change):
        self.change = change

    def predict_legs(self, legs, priced, bars, regime=None, now=None, cfg=None, prev=None):
        return [self.change for _ in legs]


# ------------------------------------------------------------------------------------------------
# Evaluator
# ------------------------------------------------------------------------------------------------
P300 = ev.EvaluatorSettings(paths=300)
VARIANTS = ["garch", "stressed", "calm", "trending", "event", "book", "hard", "news", "fall", "fall_garch", "btst",
            "swing", "premium_up", "premium_down", "sigma", "strict_fall", "loose", "paths2000"]


def variant(name, p, t):
    """keyword arguments and bars of one evaluate_entry variant (mirrored in the Rust test)."""
    kw = {"settings": P300}
    bars = bars_eval
    if name == "garch":
        kw["settings"] = ev.EvaluatorSettings(paths=300, method="garch")
    elif name in ("stressed", "calm", "trending"):
        kw["regime"] = name
    elif name == "event":
        kw["events"] = [Event(day=t.date(), category="rbi", title="Policy", importance=3, at="14:00"),
                        Event(day=t.date() + timedelta(days=1), category="fed", title="Fed", importance=3, at="00:30"),
                        Event(day=t.date(), category="global", title="CPI", importance=2, at="17:30")]
    elif name == "book":
        kw["book"] = {"realized_today": -29000.0, "open_loss": 4000.0, "open_margin": 600000.0}
    elif name == "hard":
        kw["hard"] = ev.HardRules(capital=500000.0, max_loss_per_trade=1000.0, max_margin_use=0.1)
    elif name == "news":
        kw["news"] = [make_item(t - timedelta(minutes=20), "Shares plunge as oil shock hits"),
                      make_item(t - timedelta(minutes=5), "Traders await data")]
    elif name in ("fall", "fall_garch", "strict_fall"):
        bars = scaled(raw300, p.frame.spot / 0.978)
        kw["fall_table"] = table
        if name == "fall_garch":
            kw["settings"] = ev.EvaluatorSettings(paths=300, method="garch")
        if name == "strict_fall":
            kw["fall_rules"] = FallRules(fail_multiple=1.05)
    elif name in ("btst", "swing"):
        kw["holding"] = name
    elif name == "premium_up":
        kw["premium_model"] = FixedModel(0.01)
    elif name == "premium_down":
        kw["premium_model"] = FixedModel(-0.03)
    elif name == "sigma":
        kw["sigma_forecast"] = 0.22
    elif name == "loose":
        kw["settings"] = ev.EvaluatorSettings(paths=300, require_profit_ge_loss=False, return_window=10, max_prob_sl=0.6)
    elif name == "paths2000":
        kw["settings"] = None
    return bars, kw


def eval_case(chain, key, var):
    p, t = CHAINS[chain]
    template = FULL_LIBRARY[key]
    expiry = pick_expiry(p, template.expiry_rule) if template.expiry_rule else p.nearest_expiry()
    try:
        b = build(template, p, expiry, cfg=cfg)
    except ValueError as e:
        return {"error": str(e), "stage": "build"}
    bars, kw = variant(var, p, t)
    try:
        return ev.evaluate_entry(b, p, bars, t, cfg=cfg, **kw).summary()
    except (ValueError, KeyError) as e:
        return {"error": str(e), "stage": "evaluate"}


cases = []
for ci, chain in enumerate(CHAINS):
    for ti, key in enumerate(FULL_LIBRARY):
        cases.append([chain, key, "base"])
        if chain in ("frame", "p0", "high", "fri", "open") or ti % 3 == 0:
            v = VARIANTS[(ti + 5 * ci) % len(VARIANTS)]
            if v == "paths2000" and ti % 4:
                v = "garch"
            cases.append([chain, key, v])
I["eval_cases"] = cases
G["eval_cases"] = [clean(eval_case(*c)) for c in cases]

# The Python tests' own evaluations, with their settings.
FAST = ev.EvaluatorSettings(paths=800)
tests = {}
tests["strangle"] = ev.evaluate_entry(build(LIBRARY["short_strangle"], priced), priced, bars_eval, now, settings=FAST).summary()
tests["long_call"] = ev.evaluate_entry(build(BUYING_LIBRARY["long_call"], priced), priced, bars_eval, now, "intraday",
                                       settings=FAST).summary()
tests["long_call_btst"] = ev.evaluate_entry(build(BUYING_LIBRARY["long_call"], priced), priced, bars_eval, now, "btst",
                                            settings=FAST).summary()
tests["garch500"] = ev.evaluate_entry(build(LIBRARY["short_strangle"], priced), priced, bars_eval, now,
                                      settings=ev.EvaluatorSettings(paths=500, method="garch")).summary()
tests["default_settings"] = ev.evaluate_entry(build(LIBRARY["iron_condor"], priced), priced, bars_eval, now).summary()
tests["news_plain"] = ev.evaluate_entry(build(LIBRARY["iron_condor"], priced), priced, daily_bars, now, regime="calm").summary()
tests["news_quiet"] = ev.evaluate_entry(build(LIBRARY["iron_condor"], priced), priced, daily_bars, now, regime="calm",
                                        news=[make_item(now, "Traders await data")]).summary()
tests["news_loud"] = ev.evaluate_entry(build(LIBRARY["iron_condor"], priced), priced, daily_bars, now, regime="calm",
                                       news=[make_item(now - timedelta(minutes=20), "Shares plunge as oil shock hits")]).summary()
tests["holding_sessions"] = {
    f"{key}|{chain}|{h}": ev.holding_sessions(build(FULL_LIBRARY[key], CHAINS[chain][0]), CHAINS[chain][1], h, cfg)
    for key in ("short_strangle", "long_call") for chain in CHAINS for h in ("intraday", "btst", "swing")}
G["eval_tests"] = clean(tests)
G["review_verdicts"] = clean(ev.review_verdicts([(True, 100), (True, -50), (False, -200), (False, 30)]))
G["review_verdicts_empty"] = clean(ev.review_verdicts([]))
G["review_verdicts_one"] = clean(ev.review_verdicts([(True, 0.0)]))
legs_in = [{"kind": "U", "strike": 24000, "expiry": "2026-12-02", "side": "inverse", "units": 2, "entry": 100.0,
            "entry_iv": 0.13},
           {"kind": "L", "strike": 23500.0, "expiry": "2026-12-02T00:00:00", "side": 1, "units": 1, "entry": 40.5,
            "entry_iv": None}]
G["build_from_legs"] = clean(ev.build_from_legs(legs_in, 75).to_dict())
I["build_from_legs"] = legs_in

# Simulator trade review on a stored trade.
with tempfile.TemporaryDirectory() as tmp:
    store = TelemetryStore(str(Path(tmp) / "trades.db"), cfg)
    store.save_frame(p0.frame)
    sim = Simulator(cfg, store=store)
    pos = sim.place(build(LIBRARY["short_strangle"], p0), p0, t0)
    later = t0 + timedelta(minutes=60)
    p1 = priced_at(later, 24500)
    store.save_frame(p1.frame)
    sim.mark(p1, later)
    bars_rev = synthetic_daily_bars(date(2026, 6, 1), 120, seed=4)
    report = ev.review_simulator_trades(store, bars_rev, cfg, ev.EvaluatorSettings(paths=300))
    cur = store.conn.execute("SELECT * FROM sim_trades")
    cols = [c[0] for c in cur.description]
    I["review"] = {"columns": cols, "rows": [list(r) for r in cur.fetchall()],
                   "frames": [frame_key(t0, 24000), frame_key(later, 24500)], "bars": [bar_json(b) for b in bars_rev]}
    G["review"] = clean(report)
    store.close()

# ------------------------------------------------------------------------------------------------
# Picker
# ------------------------------------------------------------------------------------------------
BASE_SIT = dict(day="2026-11-30", spot=24000.0, regime="calm", regime_probability=0.9, regime_source="given", trend=0,
                trend_z=0.2, strong_trend=False, iv=0.14, forecast=0.11, iv_gap=0.03, iv_verdict="rich",
                call_wall=24300.0, put_wall=23700.0, inside_range=True, event=None, sharp_fall=False, iv_spiked=False)
rng = random.Random(5)
sits = [dict(BASE_SIT)]
for _ in range(140):
    s = dict(BASE_SIT)
    s["regime"] = rng.choice(["calm", "trending", "stressed"])
    s["trend"] = rng.choice([-1, 0, 1])
    s["trend_z"] = round(s["trend"] * rng.uniform(0.0, 3.0) if s["trend"] else rng.uniform(-0.9, 0.9), 3)
    s["strong_trend"] = abs(s["trend_z"]) >= 2.0
    s["iv_verdict"] = rng.choice(["rich", "fair", "cheap"])
    s["iv_gap"] = {"rich": 0.03, "fair": 0.0, "cheap": -0.03}[s["iv_verdict"]] + round(rng.uniform(-0.01, 0.01), 4)
    s["event"] = rng.choice([None, None, "Policy"])
    s["sharp_fall"] = rng.random() < 0.25
    s["iv_spiked"] = rng.random() < 0.25
    s["inside_range"] = rng.random() < 0.7
    if not s["inside_range"]:
        s["spot"] = rng.choice([24400.0, 23600.0])
    if rng.random() < 0.2:
        s["headline"] = "Stocks surge after unexpected policy rate cut"
    sits.append(s)
I["situations"] = sits
G["candidates"] = [{side: [clean(dataclasses.asdict(c)) for c in pk.candidates_for(pk.Situation(**s), side)]
                    for side in pk.SIDES} for s in sits]
G["candidates_error"] = summ(lambda: pk.candidates_for(pk.Situation(**BASE_SIT), "both"))

flag_bars = [dict(b) for b in daily_bars]
flag_bars[-1]["close"] = flag_bars[-2]["close"] * 0.95
for b in flag_bars[-5:]:
    b["vix_close"] = priced.frame.vix - 6.0
I["flag_bars"] = [bar_json(b) for b in flag_bars]
news_surge = [make_item(now - timedelta(minutes=20), "Stocks surge after unexpected policy rate cut")]


class Call:
    def __init__(self, regime, probability):
        self.regime, self.probability = regime, probability


def sit_inputs(name, t):
    """bars and keyword arguments of one situation variant (mirrored in Rust)."""
    if name == "plain":
        return daily_bars, {}
    if name == "short30":
        return daily_bars[:30], {}
    if name == "short8":
        return daily_bars[:8], {}
    if name == "given":
        return daily_bars, {"regime": "stressed"}
    if name == "call":
        return daily_bars, {"regime": Call("trending", 0.7)}
    if name == "flag":
        return flag_bars, {"rules": pk.PickerRules(forecaster="baseline")}
    if name == "events":
        return daily_bars, {"events": [Event(day=t.date() + timedelta(days=1), category="rbi", title="Policy", importance=3,
                                             at="10:00"),
                                       Event(day=t.date(), category="global", title="GDP", importance=3, at="17:30")]}
    if name == "news":
        return daily_bars, {"news": [make_item(t - timedelta(minutes=20), "Stocks surge after unexpected policy rate cut")]}
    if name == "forecast":
        return daily_bars, {"forecast": 0.08}
    if name == "eval_bars":
        return bars_eval, {}
    raise KeyError(name)


SIT_VARIANTS = ["plain", "short30", "short8", "given", "call", "flag", "events", "news", "forecast", "eval_bars"]
G["situations"] = {f"{chain}|{v}": clean(dataclasses.asdict(pk.situation(CHAINS[chain][0], sit_inputs(v, CHAINS[chain][1])[0],
                                                                         CHAINS[chain][1], cfg=cfg,
                                                                         **sit_inputs(v, CHAINS[chain][1])[1])))
                   for chain in CHAINS for v in SIT_VARIANTS}

picks = {}
for chain in ("frame", "p0", "high", "fri"):
    p, t = CHAINS[chain]
    for side in pk.SIDES:
        base = pk.pick(p, daily_bars, side, t, regime="calm", forecast=0.08)
        picks[f"{chain}|{side}|pick"] = base.to_dict()
        picks[f"{chain}|{side}|rank3"] = pk.rank_with_evaluator(pk.pick(p, daily_bars, side, t, regime="calm", forecast=0.08),
                                                                p, daily_bars, t, top=3).to_dict()
        picks[f"{chain}|{side}|news"] = pk.pick(p, daily_bars, side, t, regime="calm", forecast=0.1,
                                                news=[make_item(t - timedelta(minutes=20),
                                                                "Stocks surge after unexpected policy rate cut")]).to_dict()
    picks[f"{chain}|buying|rank_btst"] = pk.rank_with_evaluator(
        pk.pick(p, bars_eval, "buying", t, regime="trending", forecast=0.2), p, bars_eval, t, "btst",
        book={"realized_today": -10000.0}).to_dict()
G["picks"] = clean(picks)

views = {}
for chain in CHAINS:
    p, t = CHAINS[chain]
    for side in pk.SIDES:
        views[f"{chain}|{side}|plain"] = pk.pick_view(p, daily_bars, side, t)
        if chain in ("frame", "late", "fri"):
            views[f"{chain}|{side}|evaluated"] = pk.pick_view(p, daily_bars, side, t, evaluate=True,
                                                              book={"open_margin": 100000.0})
views["frame|selling|short"] = pk.pick_view(priced, daily_bars[:5], "selling", now)
views["frame|selling|eval_bars"] = pk.pick_view(priced, bars_eval, "selling", now, news=news_surge,
                                                events=[Event(day=now.date(), category="rbi", title="Policy",
                                                              importance=3, at="14:00")])
G["pick_views"] = clean(views)

# ------------------------------------------------------------------------------------------------
# Overnight
# ------------------------------------------------------------------------------------------------
LATER = date(2026, 12, 9)


def gm_records(sd_pct, mean_pct=0.0, n=80, regime="calm", seed=1, vix=13.0):
    r = random.Random(seed)
    return [{"gap": r.gauss(mean_pct, sd_pct) / 100.0, "intraday": 0.0, "regime": regime, "strength": "mid",
             "event": False, "long_break": False, "cue": None, "vix": vix} for _ in range(n)]


GAP_MODELS = {
    "quiet": gm_records(0.15),
    "q2": gm_records(0.2),
    "q05": gm_records(0.05),
    "large": gm_records(2.5),
    "large_stressed": gm_records(2.5, regime="stressed"),
    "fav": gm_records(0.3, mean_pct=0.8),
    "part": [{"gap": g / 100.0, "intraday": 0.0, "regime": "calm", "strength": "mid", "event": False, "long_break": False,
              "cue": None, "vix": 13.0} for g in [0.3] * 32 + [-0.5] * 48],
    "few": gm_records(0.5, n=12),
    "mixed": gm_records(0.4, regime="calm", seed=3) + gm_records(1.2, regime="stressed", seed=4)
    + [dict(r, strength="strong", event=True, cue="up") for r in gm_records(0.8, mean_pct=0.3, n=40, seed=5, vix=18.0)],
}
I["gap_models"] = clean(GAP_MODELS)


def gm(name):
    m = GapModel()
    m.records = [dict(r) for r in GAP_MODELS[name]]
    return m


def pos_json(p) -> dict:
    return clean({"trade_id": p.trade_id, "family": p.family, "holding": p.holding, "build": p.build.to_dict(),
                  "units_open": list(p.units_open), "last_gd": p.last_mark.gd if p.last_mark is not None else None,
                  "direction": p.direction, "sl_gd": p.sl_gd, "original_sl_gd": p.original_sl_gd, "status": p.status})


POS = {}
sim = Simulator(cfg)
POS["strangle"] = sim.place(build(LIBRARY["short_strangle"], p0, LATER), p0, t0)
POS["condor"] = sim.place(build(LIBRARY["iron_condor"], p0, LATER), p0, t0)
POS["straddle"] = sim.place(build(LIBRARY["short_straddle"], p0, LATER, units=2), p0, t0)
POS["bull_put"] = sim.place(build(LIBRARY["bull_put_spread"], p0, LATER), p0, t0)
POS["single"] = sim.place(build(LIBRARY["single_leg_sell"], p0, LATER), p0, t0)
POS["expiring"] = sim.place(build(LIBRARY["short_strangle"], p0, date(2026, 12, 2)), p0, t0)
POS["intraday_call"] = sim.place(build(BUYING_LIBRARY["long_call"], p0), p0, t0, holding="intraday")
for holding in ("btst", "swing"):
    template = with_holding(BUYING_LIBRARY["long_call"], holding)
    POS[f"carry_{holding}"] = sim.place(build(template, p0, LATER, units=2), p0, t0, holding=holding,
                                        buyer_rules=BuyerExitRules(time_stop_sessions=4))
template = with_holding(BUYING_LIBRARY["long_put"], "swing")
POS["carry_put"] = sim.place(build(template, p0, LATER, units=3), p0, t0, holding="swing",
                             buyer_rules=BuyerExitRules(time_stop_sessions=4))
template = with_holding(BUYING_LIBRARY["long_straddle"], "btst")
POS["carry_straddle"] = sim.place(build(template, p0, LATER, units=1), p0, t0, holding="btst",
                                  buyer_rules=BuyerExitRules(time_stop_sessions=4))
sim.mark(p_dec, decision)
POS_JSON = {k: pos_json(p) for k, p in POS.items()}
gd2000 = dict(POS_JSON["carry_btst"], last_gd=2000.0)
POS_JSON["carry_gd2000"] = gd2000
I["positions"] = POS_JSON


def night_pos(key):
    if key == "carry_gd2000":
        import copy

        q = copy.copy(POS["carry_btst"])
        q.last_mark = dataclasses.replace(q.last_mark, gd=2000.0)
        return q
    return POS[key]


policy = Event(day=date(2026, 12, 1), category="rbi", title="Policy", importance=3, at="10:00")
today_bar = {"day": "2026-11-30", "open": 23900.0, "high": 24060.0, "low": 23880.0, "close": 24050.0}
weak_bar = {"day": "2026-11-30", "open": 24100.0, "high": 24120.0, "low": 23950.0, "close": 23960.0}
I["night_bars"] = {"today": today_bar, "weak": weak_bar}
I["night_events"] = [event_json(policy), event_json(Event(day=date(2026, 11, 30), category="global", title="CPI", importance=3,
                                                          at="11:00"))]
cpi = Event(day=date(2026, 11, 30), category="global", title="CPI", importance=3, at="11:00")

NIGHT = [
    # [position, chain, gap model, options]
    ["strangle", "late", "quiet", {"regime": "calm"}],
    ["strangle", "late", "large_stressed", {"regime": "stressed"}],
    ["strangle", "late", "large", {"regime": "calm"}],
    ["condor", "late", "large", {"regime": "stressed"}],
    ["strangle", "late", "quiet", {"regime": "calm", "events": ["policy"]}],
    ["strangle", "late", "quiet", {"regime": "calm", "events": ["policy"], "rules": {"no_naked_hold_into_event": False}}],
    ["strangle", "late", "quiet", {"regime": "calm", "news_alert": "Shares plunge"}],
    ["condor", "late", "quiet", {"regime": "calm", "events": ["policy"]}],
    ["carry_btst", "late", "fav", {"regime": "trending"}],
    ["carry_btst", "late", "q05", {"regime": "calm"}],
    ["carry_gd2000", "late", "part", {"regime": "calm"}],
    ["intraday_call", "late", "q2", {}],
    ["expiring", "expiry_day", "q2", {}],
    ["straddle", "late", "mixed", {"regime": "calm", "today": "today", "cues": {"gift_nifty": 24150.0}}],
    ["straddle", "late", "mixed", {"regime": "stressed", "today": "weak", "events": ["cpi"]}],
    ["bull_put", "late", "mixed", {"today": "weak", "cues": {"gift_nifty": 23800.0, "us_close": 5000.0}}],
    ["single", "late", "large", {"regime": "calm", "book": {"open_margin": 900000.0}, "capital": 1000000.0}],
    ["single", "late", "large", {"regime": "calm", "rules": {"tail_sl_multiple": 50.0, "max_through_sl": 0.2}}],
    ["strangle", "late", "few", {"regime": "calm"}],
    ["carry_swing", "late", "mixed", {"regime": "calm", "today": "today"}],
    ["carry_put", "late", "mixed", {"regime": "trending", "today": "weak", "events": ["policy"]}],
    ["carry_straddle", "late", "fav", {"regime": "calm"}],
    ["strangle", "fri", "quiet", {"regime": "calm", "holidays": ["2026-12-07"]}],
    ["carry_swing", "fri", "mixed", {"regime": "calm", "holidays": ["2026-12-07"]}],
    ["strangle", "high", "mixed", {"regime": "calm", "bars": "eval"}],
    ["condor", "high", "large_stressed", {"regime": "stressed", "bars": "eval", "rules": {"tail_q": 0.1}}],
]
I["night_cases"] = NIGHT


def night_kwargs(o):
    kw = {}
    if "regime" in o:
        kw["regime"] = o["regime"]
    if "events" in o:
        kw["events"] = [{"policy": policy, "cpi": cpi}[e] for e in o["events"]]
    if "rules" in o:
        kw["rules"] = on.OvernightRules(**o["rules"])
    if "news_alert" in o:
        kw["news_alert"] = o["news_alert"]
    if "today" in o:
        kw["today"] = {"today": today_bar, "weak": weak_bar}[o["today"]]
    if "cues" in o:
        kw["cues"] = o["cues"]
    if "book" in o:
        kw["book"] = o["book"]
    if "capital" in o:
        kw["capital"] = o["capital"]
    if "holidays" in o:
        kw["holidays"] = frozenset(date.fromisoformat(d) for d in o["holidays"])
    bars = bars_eval if o.get("bars") == "eval" else []
    return bars, kw


night_out = []
for pos_key, chain, model, o in NIGHT:
    p, t = CHAINS[chain]
    bars, kw = night_kwargs(o)
    night_out.append(summ(lambda: on.overnight_decision(night_pos(pos_key), p, t, gm(model), bars, cfg=cfg, **kw).summary()))
G["night"] = clean(night_out)
G["protective_legs"] = clean({f"{k}|{s}": summ(lambda: [c.to_dict() for c in on.protective_legs(POS[k], p_dec, s)])
                              for k in ("strangle", "condor", "straddle", "bull_put", "single", "carry_btst")
                              for s in (1, 2, 4)})
G["next_open"] = clean({f"{t}|{h}": on.next_open(datetime.fromisoformat(t), cfg,
                                                 frozenset(date.fromisoformat(x) for x in h.split(",") if x))
                        for t in ("2026-11-30T15:10:00+05:30", "2026-12-04T15:10:00+05:30", "2026-12-04T08:00:00+05:30",
                                  "2026-12-05T11:00:00+05:30", "2026-12-24T16:00:00+05:30")
                        for h in ("", "2026-12-07", "2026-12-25,2026-12-28")})
G["rules_errors"] = [summ(lambda: on.OvernightRules(tail_q=0.7) and None),
                     summ(lambda: on.OvernightRules(book_fraction=1.0) and None),
                     summ(lambda: on.OvernightRules(book_fraction=0.0) and None),
                     summ(lambda: on.OvernightRules(tail_q=0.0) and None)]
G["overnight_change"] = clean(on.overnight_change(POS["strangle"].build.legs, [1, 1], 75, p_dec, decision,
                                                  np.array([-0.02, -0.005, 0.0, 0.004, 0.015]), 0.75,
                                                  np.array([0.01, 0.0, -0.005, 0.0, 0.002]), cfg))


class RecSim:
    """A simulator stand-in that records what the plan asks of it."""

    def __init__(self, positions):
        self.positions = {p.trade_id: p for p in positions}
        self.costs = CostModel.from_settings(cfg)
        self.calls = []

    def open_positions(self):
        return [p for p in self.positions.values() if p.status == "open"]

    def note(self, kind, trade_id, now, **fields):
        self.calls.append(["note", kind, trade_id, now.isoformat(), clean(fields)])

    def exit(self, trade_id, reason, priced, now):
        self.calls.append(["exit", trade_id, reason, now.isoformat()])

    def book(self, trade_id, fraction, reason, priced, now):
        self.calls.append(["book", trade_id, fraction, reason, now.isoformat()])

    def add_legs(self, trade_id, legs, reason, priced, now):
        self.calls.append(["add_legs", trade_id, [c.to_dict() for c in legs], reason, now.isoformat()])


# Applying plans: every action through a recording simulator.
rec = RecSim([POS[k] for k in ("strangle", "carry_btst", "condor")])
d = on.overnight_decision(POS["strangle"], p_dec, decision, gm("large_stressed"), [], regime="stressed",
                          rules=on.OvernightRules(tail_sl_multiple=50.0, max_through_sl=0.2))
hedged = dataclasses.replace(d, action="hedge", hedge=on.protective_legs(POS["strangle"], p_dec, 4))
for dd in (hedged, dataclasses.replace(d, action="exit"), dataclasses.replace(d, action="none"),
           dataclasses.replace(hedged, hedge=[]),
           dataclasses.replace(d, trade_id=POS["carry_btst"].trade_id, side="buying", action="book_part", book_fraction=0.5),
           dataclasses.replace(d, trade_id="nope", action="exit"),
           dataclasses.replace(d, trade_id=POS["condor"].trade_id, action="hold", reasons=["a", "b"])):
    on.apply_decision(rec, dd, p_dec, decision)
G["apply_base"] = clean(d.summary())
G["apply_calls"] = rec.calls

# The planner on growing history (the harness use).
planner = on.OvernightPlanner(cfg=cfg, cues={"2025-06-10": {"gift_nifty": 24100.0, "us_close": None}})
psim = RecSim([POS[k] for k in ("strangle", "condor", "carry_btst", "carry_put")])
plans = []
for n in (20, 35, 59, 60, 61, 80, 100, 101, 120, 140, 159):
    today = daily_bars[n] if n < len(daily_bars) else None
    made = planner.decide_and_apply(psim, p_dec, decision, daily_bars[:n], today=today,
                                    events=[policy] if n % 2 else (), book={"open_margin": 100000.0})
    plans.append({"n": n, "decisions": [x.summary() for x in made]})
G["planner"] = clean(plans)
G["planner_calls"] = psim.calls
G["planner_regimes"] = clean(on.OvernightPlanner(cfg=cfg).regimes(daily_bars[:100]))
G["planner_regimes_short"] = clean(on.OvernightPlanner(cfg=cfg).regimes(daily_bars[:40]))

# ------------------------------------------------------------------------------------------------
# Models view
# ------------------------------------------------------------------------------------------------
hb = history_bars()
hevents = history_events()
G["model_cards"] = clean(mv.model_cards())
G["runtime_map"] = clean([mv.runtime_map(None), mv.runtime_map({"status": "watching 1 position(s)"})])
AFTER_CLOSE = datetime(2026, 12, 9, 18, 0, tzinfo=Z)
DURING = datetime(2026, 12, 10, 11, 0, tzinfo=Z)
MARKETS = {
    "after_close": dict(bars=len(hb), spot=float(hb[-1]["close"]), vix=14.0, now=AFTER_CLOSE.isoformat()),
    "during": dict(bars=len(hb) - 1, spot=float(hb[-2]["close"]) * 0.995, vix=15.2, now=DURING.isoformat(), events=True),
    "iv": dict(bars=len(hb), spot=float(hb[-1]["close"]), vix=14.0, now=AFTER_CLOSE.isoformat(), iv=0.14,
               expiry="2026-12-16", events=True),
    "raw": dict(bars=len(hb), spot=float(hb[-1]["close"]), vix=14.0, now=AFTER_CLOSE.isoformat(), calibrated=False),
    "fall": dict(bars=len(hb), spot=float(hb[-1]["close"]) * 0.975, vix=19.0, now=AFTER_CLOSE.isoformat(), events=True,
                 holidays=["2026-12-11"]),
    "short": dict(bars=59, spot=24000.0, vix=14.0, now=AFTER_CLOSE.isoformat()),
    "nan": dict(bars=len(hb), spot=None, vix=14.0, now=AFTER_CLOSE.isoformat()),
    "older": dict(bars=len(hb) - 400, spot=float(hb[-401]["close"]), vix=16.0, now=None, events=True),
}
I["markets"] = MARKETS


def market_args(m):
    bars = hb[:m["bars"]]
    t = datetime.fromisoformat(m["now"]) if m["now"] else datetime.combine(date.fromisoformat(bars[-1]["day"]),
                                                                           time(16, 0), Z)
    kw = {}
    if m.get("events"):
        kw["events"] = hevents
    if m.get("iv") is not None:
        kw["iv"] = m["iv"]
    if m.get("expiry"):
        kw["expiry"] = date.fromisoformat(m["expiry"])
    if "calibrated" in m:
        kw["calibrated"] = m["calibrated"]
    if m.get("holidays"):
        kw["holidays"] = frozenset(date.fromisoformat(x) for x in m["holidays"])
    spot = m["spot"] if m["spot"] is not None else math.nan
    return bars, spot, m["vix"], t, kw


MARKET_OUT = {}
for k, m in MARKETS.items():
    bars, spot, vix, t, kw = market_args(m)
    MARKET_OUT[k] = mv.market_now(bars, spot, vix, t, cfg=cfg, **kw)
G["market_now"] = clean(MARKET_OUT)

# Calibrated ranges: the same market with scales set.
calibration.set_scale("gap", 1.4, nights=120)
calibration.set_scale("fall", 1.25, falls=40)
bars, spot, vix, t, kw = market_args(MARKETS["fall"])
G["market_now_scaled"] = clean(mv.market_now(bars, spot, vix, t, cfg=cfg, **kw))
calibration.reset()


class LabLeg:
    def __init__(self, d):
        self.kind = Kind(d["kind"])
        self.strike, self.expiry = d["strike"], date.fromisoformat(d["expiry"])
        self.side, self.units, self.entry, self.entry_iv = d["side"], d["units"], d["entry"], d["entry_iv"]
        self.status, self.exit_price = d["status"], d["exit_price"]


class LabPos:
    def __init__(self, d):
        self.trade_id, self.title, self.status, self.multiple = d["trade_id"], d["title"], d["status"], d["multiple"]
        self.sl_gd, self.target_gd = d["sl_gd"], d["target_gd"]
        self.legs = [LabLeg(x) for x in d["legs"]]
        self.pnl = d["pnl"]


class Lab:
    def __init__(self, spot, positions):
        self.sim_spot = spot
        self.positions = [LabPos(p) for p in positions]

    def _position_pnl(self, pos):
        return pos.pnl


def lab_legs(key, chain, expiry=None, statuses=None):
    p, _ = CHAINS[chain]
    t = FULL_LIBRARY[key]
    b = build(t, p, expiry or (pick_expiry(p, t.expiry_rule) if t.expiry_rule else p.nearest_expiry()))
    legs = []
    for i, c in enumerate(b.legs):
        st = (statuses or {}).get(i, "open")
        legs.append({"kind": c.kind.value, "strike": c.strike, "expiry": c.expiry.isoformat(), "side": c.side,
                     "units": c.units, "entry": c.entry, "entry_iv": c.entry_iv, "status": st,
                     "exit_price": (c.entry * 0.5 if st != "open" else None)})
    return legs, b.multiple


def lab_pos(trade_id, title, key, chain, sl, target, pnl, status="open", expiry=None, statuses=None):
    legs, mult = lab_legs(key, chain, expiry, statuses)
    return {"trade_id": trade_id, "title": title, "status": status, "multiple": mult, "sl_gd": sl, "target_gd": target,
            "legs": legs, "pnl": pnl}


# A chain around the history's last close, so the lab's positions sit near the model's level.
LAB_T = at(12, 10, 11, 0)
lab_chain = priced_at(LAB_T, round(float(hb[-1]["close"]) / 50) * 50, seed=12, vix=14.0, expiries="auto")
CHAINS["lab"] = (lab_chain, LAB_T)
I["chains"]["lab"] = {"frame": frame_key(LAB_T, round(float(hb[-1]["close"]) / 50) * 50, 12, 14.0, "auto"),
                      "now": LAB_T.isoformat()}
LAB_POS = [
    lab_pos("L1", "Iron condor", "iron_condor", "lab", -3000.0, 5000.0, 250.0),
    lab_pos("L2", "Short strangle", "short_strangle", "lab", -4000.0, 6000.0, -820.5),
    lab_pos("L3", "Long call", "long_call", "lab", -1500.0, 3000.0, 410.0),
    lab_pos("L4", "Bull put, one leg closed", "bull_put_spread", "lab", -2000.0, 2500.0, 15.0, statuses={1: "closed"}),
    lab_pos("L5", "Closed", "short_straddle", "lab", -2000.0, 2500.0, 0.0, status="closed"),
    lab_pos("L6", "Straddle next week", "short_straddle", "lab", -500.0, 2500.0, -100.0,
            expiry=sorted(lab_chain.expiries())[-1]),
]
I["lab_positions"] = clean(LAB_POS)
insights = {}
for mk in ("after_close", "during", "iv", "fall", "raw", "short"):
    m = MARKET_OUT[mk]
    for spot_key, spot in (("lab", float(lab_chain.frame.spot)), ("none", math.nan)):
        t = datetime.fromisoformat(MARKETS[mk]["now"])
        insights[f"{mk}|{spot_key}"] = mv.position_insights(Lab(spot, LAB_POS), m, t, cfg)
G["position_insights"] = clean(insights)

# ------------------------------------------------------------------------------------------------
# Track record
# ------------------------------------------------------------------------------------------------
G["models_signature"] = tr.models_signature()
G["training_cutoff"] = tr.training_cutoff()
with tempfile.TemporaryDirectory() as tmp:
    st = TelemetryStore(str(Path(tmp) / "desk.db"), cfg)
    seed_daily_bars(st)
    seed_events_and_cues(st)
    n1 = tr.replay(st, cfg, days=3)
    n2 = tr.replay(st, cfg, days=3)
    rows3 = tr.load(st.conn)
    sbars = st.daily_bars()
    card3 = tr.scorecard(rows3, sbars, tr.training_cutoff())
    real_sig = tr.models_signature
    tr.models_signature = lambda: "retrained"
    n3 = tr.replay(st, cfg, days=2)
    tr.models_signature = real_sig
    rows2 = tr.load(st.conn)
    st.close()
G["replay"] = clean({"written": [n1, n2, n3], "rows3": rows3, "rows2": rows2, "card3": card3})

with tempfile.TemporaryDirectory() as tmp:
    st = TelemetryStore(str(Path(tmp) / "desk.db"), cfg)
    seed_daily_bars(st)
    seed_events_and_cues(st)
    n_long = tr.replay(st, cfg, days=160)
    long_rows = tr.load(st.conn)
    sbars = st.daily_bars()
    st.close()
# A live row next to a replayed one, and a pending one.
long_rows = long_rows + [dict(long_rows[-5], source="live", made_at=long_rows[-5]["made_at"])]
I["track_rows"] = clean(long_rows)
G["track_written"] = n_long
scored = tr.score_rows(long_rows, sbars)
G["score_rows"] = clean(scored)
wf = [dict(s) for s in tr.score_rows(long_rows, sbars)]
G["walk_forward"] = clean({"calibration": tr.walk_forward(wf), "scored": wf})
G["summarize"] = clean(tr.summarize(tr.score_rows(long_rows, sbars)))
G["scorecards"] = clean({c or "none": tr.scorecard(long_rows, sbars, c)
                         for c in (tr.training_cutoff(), long_rows[80]["day"], None)})

# The Python tests' hand-made rows.
tb = [{"day": d, "open": o, "high": max(o, c), "low": min(o, c), "close": c, "vix_close": 15.0, "source": "kite"}
      for d, c, o in [("2026-01-01", 100.0, 100.0), ("2026-01-02", 101.0, 100.6), ("2026-01-05", 99.0, 101.0),
                      ("2026-01-06", 99.5, 99.0)]]
gap = {"next_open": "2026-01-02", "nights": 100, "q": {"q05": -0.5, "q25": -0.2, "q50": 0.0, "q75": 0.2, "q95": 0.5},
       "beyond_half": 0.2, "beyond_one": 0.05}
trows = [
    {"day": "2026-01-01", "source": "replay",
     "payload": {"vix": 15.0, "gap": gap, "regime": {"regime": "calm"},
                 "volatility": {"sigma": 0.15, "sessions": 2, "realized_20": 0.12}}},
    {"day": "2026-01-02", "source": "live", "payload": {"gap": gap}},
    {"day": "2026-01-06", "source": "live", "payload": {"gap": gap}},
]
I["test_rows"] = {"bars": [bar_json(b) for b in tb], "rows": trows}
G["test_rows"] = clean({"scored": tr.score_rows(trows, tb), "summary": tr.summarize(tr.score_rows(trows, tb)),
                        "card": tr.scorecard(trows, tb, cutoff="2026-01-01")})
old = tr.GAP_MIN
tr.GAP_MIN = 5
wf10 = [{"day": f"2026-01-{d:02d}", "source": "replay",
         "gap": {"actual": 0.9, "r90": 1.5, "r50": 3.0, "in90": False, "in50": False}} for d in range(1, 11)]
G["walk_forward_10"] = clean({"calibration": tr.walk_forward(wf10), "scored": wf10})
tr.GAP_MIN = old
G["payloads"] = clean({k: tr.forecast_payload(MARKET_OUT[k]) for k in ("after_close", "fall", "short", "iv")})
fac = {}
for k in (len(hb) - 1, len(hb) - 2, len(hb) - 30, 59, 400):
    p, made = tr.forecast_after_close(hb[:k], cfg, hevents)
    fac[str(k)] = {"payload": p, "made_at": made}
G["forecast_after_close"] = clean(fac)

# ------------------------------------------------------------------------------------------------
path = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "rust" / "golden" / "data" / "decide.json"
path.parent.mkdir(parents=True, exist_ok=True)
text = json.dumps(out, separators=(",", ":"), allow_nan=False)
path.write_text(text)
print(f"wrote {path} ({len(text) / 1e6:.2f} MB), {len(cases)} evaluate cases")
