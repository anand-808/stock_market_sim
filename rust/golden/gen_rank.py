"""Golden data for the rank crate (premium_model, ranker, suggest, algo_credit, desk, generator, training).

Run from the repository root:  python3 -I rust/golden/gen_rank.py [out.json]
Writes rust/golden/data/rank.json by default. Frames made by SyntheticFeed and synthetic daily bars are stored
compactly so the Rust tests read the same inputs; the trained files and the shipped history are read by both."""
import dataclasses
import json
import math
import sqlite3
import sys
import time as _time
from collections import deque
from datetime import date, datetime, time, timedelta
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))

import numpy as np  # noqa: E402

from optionselling import calibration  # noqa: E402
from optionselling import desk as dk  # noqa: E402
from optionselling import premium_model as pm  # noqa: E402
from optionselling import ranker as rk  # noqa: E402
from optionselling import suggest as sg  # noqa: E402
from optionselling.clock import is_operating_day, market_zone  # noqa: E402
from optionselling.config import DEFAULT  # noqa: E402
from optionselling.feeds import SyntheticFeed  # noqa: E402
from optionselling.model import ChainFrame, Event, Kind  # noqa: E402
from optionselling.news import NewsSL, make_item  # noqa: E402
from optionselling.pricing import price_chain  # noqa: E402
from optionselling.strategies import LIBRARY, FULL_LIBRARY, template_to_dict  # noqa: E402
from optionselling.trained import history_bars  # noqa: E402
from optionselling.volatility import synthetic_daily_bars  # noqa: E402

cfg = DEFAULT
Z = market_zone(cfg)
calibration.reset()


def clean(o):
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
    return str(o)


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


def at(month, day, hh, mm, year=2026):
    return datetime(year, month, day, hh, mm, tzinfo=Z)


def next_operating_day(start: date) -> date:
    d = start
    while not is_operating_day(d):
        d += timedelta(days=1)
    return d


def summ(fn):
    try:
        return clean(fn())
    except (ValueError, KeyError, ArithmeticError) as e:
        return {"error": f"{type(e).__name__}: {e}"}


out: dict = {"inputs": {}, "golden": {}, "timing": {}}
G = out["golden"]
I = out["inputs"]
FRAMES: dict = {}
I["frames"] = FRAMES
BARS: dict = {}
I["bars"] = BARS


def frame_of(name: str, when: datetime, **kw) -> ChainFrame:
    frame = SyntheticFeed(cfg=cfg, **kw).fetch_frame(when)
    FRAMES[name] = compact_frame(frame)
    return frame


def feed_frames(prefix: str, times, **kw):
    feed = SyntheticFeed(cfg=cfg, **kw)
    frames = []
    for i, t in enumerate(times):
        f = feed.fetch_frame(t)
        FRAMES[f"{prefix}{i}"] = compact_frame(f)
        frames.append(f)
    return frames


ALL_HISTORY = history_bars()


def real_bars(before: str):
    return [b for b in ALL_HISTORY if b["day"] < before]


SYN300 = synthetic_daily_bars(date(2025, 9, 1), 300, seed=7)
BARS["syn300"] = [bar_json(b) for b in SYN300]
SYN40 = SYN300[-40:]

# ------------------------------------------------------------------------------------------------
# Desk views
# ------------------------------------------------------------------------------------------------
session_day = next_operating_day(date(2026, 11, 30))
now = datetime.combine(session_day, time(10, 30), Z)
I["now"] = now.isoformat()

desk = {}
G["desk"] = desk

# A: the conftest chain, nothing else
fa = frame_of("A", now, seed=11, move_spot=False)
desk["A"] = dk.desk_view(fa, cfg, now=now)

# B: the bench situation (the shipped history, carry, evaluation, picks with suggestions)
nowb = at(12, 1, 10, 30)
fb_prev, fb = feed_frames("B", [nowb - timedelta(minutes=3), nowb], seed=11)
bars_b = real_bars("2026-12-01")
I["B"] = {"bars_before": "2026-12-01", "now": nowb.isoformat()}
today_b = {"day": "2026-12-01", "open": fb.spot, "high": fb.spot * 1.002, "low": fb.spot * 0.997, "close": fb.spot}


def desk_b():
    return dk.desk_view(fb, cfg, prev=fb_prev, now=nowb, volatility_bars=bars_b,
                        carry_context={"bars": bars_b, "today": today_b, "sessions": 1},
                        evaluation_context={"key": "iron_condor", "bars": bars_b},
                        pick_context={"bars": bars_b, "today": today_b, "rank": False, "suggest": True, "news": []})


desk["B"] = desk_b()
ts = []
for _ in range(3):
    t = _time.perf_counter()
    desk_b()
    ts.append(_time.perf_counter() - t)
out["timing"]["desk_view_B_seconds"] = ts

# C: synthetic history, settings, edited templates, a custom strategy, the second expiry's chain, 2 days after
cfg_c = dk.settings_with(cfg, {"unit_multiple": 30, "carry_rate": 0.06, "exposure_pct": 0.03})
nowc = at(12, 2, 11, 15)
fc_prev, fc = feed_frames("C", [nowc - timedelta(minutes=5), nowc], seed=4, spot=51000, vix=18, strike_step=100,
                         strikes_each_side=15)
tpl = template_to_dict(LIBRARY["iron_condor"])
tpl["specs"][1]["rule"]["value"] = 6
tpl["exit"]["sl_multiple"] = 0.8
tpl["units"] = 2
tpl2 = template_to_dict(FULL_LIBRARY["short_strangle"])
tpl2["units"] = 3
raw_templates_c = {"iron_condor": tpl, "short_strangle": tpl2}
templates_c = dk.parse_template_overrides(raw_templates_c)
I["C"] = {"settings": {"unit_multiple": 30, "carry_rate": 0.06, "exposure_pct": 0.03}, "templates": raw_templates_c,
          "now": nowc.isoformat()}
pc = price_chain(fc, cfg_c, nowc)
c_center = pc.central_strike(pc.nearest_expiry())
custom_c = {"legs": [
    {"kind": "L", "side": "inverse", "strike": c_center - 200, "units": 1, "entry": ""},
    {"kind": "L", "side": "direct", "strike": c_center - 600, "units": 1, "entry": 5.5},
    {"kind": "U", "side": "-1", "strike": c_center + 300, "units": 2},
], "exit": {"sl_multiple": 1.0, "target_fraction": 0.6, "time_exit_minutes": 45}}
I["C"]["custom"] = custom_c
events_c = [Event(nowc.date(), "rbi", "Policy decision", 3, time(10, 0)),
            Event(nowc.date() + timedelta(days=1), "global", "Inflation print", 2, time(17, 30))]
I["C"]["events"] = [event_json(e) for e in events_c]
chain_exp_c = pc.expiries()[1]
I["C"]["chain_expiry"] = chain_exp_c.isoformat()
desk["C"] = dk.desk_view(fc, cfg_c, prev=fc_prev, now=nowc, templates=templates_c, custom=custom_c, after_days=2,
                         volatility_bars=SYN300, edge_window_days=3, events=events_c, chain_expiry=chain_exp_c,
                         carry_context={"bars": SYN300, "today": dict(SYN300[-1]), "sessions": 2},
                         evaluation_context={"key": "long_straddle", "holding": "btst", "bars": SYN300, "paths": 300},
                         pick_context={"bars": SYN300, "rank": True, "suggest": True})
I["C"]["today_bar"] = bar_json(SYN300[-1])

# D: late session with news and events, custom key evaluated, a smaller window of strikes
nowd = datetime.combine(session_day, time(15, 10), Z)
fd = frame_of("D", nowd, seed=21, vix=22.0, move_spot=False)
news_d = [make_item(nowd - timedelta(minutes=50), "RBI unexpectedly hikes repo rate, markets slump"),
          make_item(nowd - timedelta(minutes=20), "Government announces record infrastructure spending"),
          make_item(nowd + timedelta(minutes=20), "Later headline that is not out yet")]
I["D"] = {"news": [{"ts": n.ts.isoformat(), "headline": n.headline} for n in news_d], "now": nowd.isoformat()}
events_d = [Event(session_day + timedelta(days=1), "fed", "FOMC decision", 3, time(23, 30))]
I["D"]["events"] = [event_json(e) for e in events_d]
custom_d = {"legs": [{"kind": "U", "side": "inverse", "strike": round(fd.spot / 50) * 50 + 100, "units": 1}]}
I["D"]["custom"] = custom_d
desk["D"] = dk.desk_view(fd, cfg, now=nowd, custom=custom_d, strikes_each_side=6, after_days=0, events=events_d,
                         volatility_bars=SYN40,
                         evaluation_context={"key": "custom", "bars": SYN40, "news": news_d, "paths": 200},
                         pick_context={"bars": SYN40, "news": news_d, "suggest": True})

# E: evaluation errors and an unknown key
desk_e = {}
for name, ctx in (("unknown", {"key": "nope", "bars": SYN40}), ("custom_empty", {"key": "custom", "bars": SYN40}),
                  ("short", {"key": "iron_condor", "bars": SYN40[:5]})):
    v = dk.desk_view(fa, cfg, now=now, evaluation_context=ctx)
    desk_e[name] = v["evaluation"]
G["desk_evaluation_errors"] = desk_e

# News panel


G["news_view"] = {
    "plain": dk.news_view(news_d, events_d, nowd, cfg),
    "limit1": dk.news_view(news_d, events_c + events_d, nowd + timedelta(hours=1), cfg, limit=1),
    "empty": dk.news_view([], [], nowd, cfg),
}

# Settings and templates parsing
G["settings_with"] = {}
for name, raw in {"ok": {"unit_multiple": "30", "carry_rate": 0.06}, "zero": {"unit_multiple": 0},
                  "spare": {"spare": 1}, "text": {"carry_rate": "abc"}, "none": None}.items():
    try:
        s = dk.settings_with(cfg, raw)
        G["settings_with"][name] = {k: getattr(s, k) for k in dk.SETTING_LIMITS}
    except ValueError as e:
        G["settings_with"][name] = {"error": str(e)}
I["settings_cases"] = {"ok": {"unit_multiple": "30", "carry_rate": 0.06}, "zero": {"unit_multiple": 0},
                       "spare": {"spare": 1}, "text": {"carry_rate": "abc"}, "none": None}
TPL_CASES = {"ok": raw_templates_c, "unknown": {"nonexistent": {}}, "not_object": {"iron_condor": 3},
             "units": {"iron_condor": {"units": 0}}, "malformed": {"iron_condor": {"specs": [{"kind": "Q"}]}}}
I["template_cases"] = TPL_CASES
G["templates"] = {}
for name, raw in TPL_CASES.items():
    try:
        parsed = dk.parse_template_overrides(raw)
        G["templates"][name] = {k: [template_to_dict(t), u] for k, (t, u) in parsed.items()}
    except ValueError as e:
        G["templates"][name] = {"error": str(e)}

# custom_build errors
CUSTOM_CASES = {"empty": {"legs": []}, "side": {"legs": [{"kind": "U", "side": "up", "strike": 24000}]},
                "strike": {"legs": [{"kind": "U", "strike": -5}]}, "many": {"legs": [{"kind": "U", "strike": 24000}] * 9},
                "kind": {"legs": [{"kind": "Z", "strike": 24000}]}}
I["custom_cases"] = CUSTOM_CASES
pa = price_chain(fa, cfg, now)
G["custom_build"] = {}
for name, spec in CUSTOM_CASES.items():
    try:
        b = dk.custom_build(spec, pa, pa.nearest_expiry(), cfg)
        G["custom_build"][name] = {"legs": len(b.legs)}
    except ValueError as e:
        G["custom_build"][name] = {"error": str(e)}

G["jsonable"] = dk.jsonable({"a": float("nan"), "b": [float("inf"), 1.5, np.float64(2.0), np.int64(3)],
                             "c": date(2026, 1, 2), "d": datetime(2026, 1, 2, 3, 4, tzinfo=Z), "e": (1, None, True)})

# ------------------------------------------------------------------------------------------------
# Suggestions
# ------------------------------------------------------------------------------------------------
sugg = {}
G["suggest"] = sugg
SUGGEST_CASES = []
for seed, hh, mm, bars_name in ((11, 9, 30, "real"), (4, 11, 0, "real"), (7, 14, 45, "real"), (11, 11, 0, "syn300"),
                                (23, 13, 20, "syn300")):
    when = datetime.combine(session_day, time(hh, mm), Z)
    name = f"s{seed}_{hh}{mm:02d}_{bars_name}"
    f = frame_of(name, when, seed=seed, vix=12.0 + seed % 9, move_spot=False)
    SUGGEST_CASES.append((name, f, when, bars_name))
sugg_t = []
for name, f, when, bars_name in SUGGEST_CASES:
    bars = real_bars(when.date().isoformat()) if bars_name == "real" else SYN300
    p = price_chain(f, cfg, when)
    today = {"open": f.spot * 0.998, "high": f.spot * 1.003, "low": f.spot * 0.995}
    t = _time.perf_counter()
    sugg[name] = dk.suggest_view(p, bars, [], cfg, today=today)
    sugg_t.append(_time.perf_counter() - t)
    sugg[name + "_off"] = dk._picker_clean(sg.suggest(p, bars, when, (), (), cfg, ranker=False, top=4, evaluate=6,
                                                      paths=200))
out["timing"]["suggest_view_seconds"] = sugg_t
I["suggest_cases"] = [{"name": n, "now": w.isoformat(), "bars": b} for n, _, w, b in SUGGEST_CASES]
# settings and templates on suggest
f0, w0 = SUGGEST_CASES[1][1], SUGGEST_CASES[1][2]
p0 = price_chain(f0, cfg_c, w0)
sugg["settings_templates"] = dk.suggest_view(p0, real_bars(w0.date().isoformat()), events_c, cfg_c, templates_c,
                                             None, news_d)
sugg["short_history"] = dk.suggest_view(p0, SYN300[:5], [], cfg)


# ------------------------------------------------------------------------------------------------
# Premium model
# ------------------------------------------------------------------------------------------------
from collections import Counter  # noqa: E402

from optionselling.harness import bars_from_history, price_history  # noqa: E402
from optionselling.strategies import BUYING_LIBRARY, build  # noqa: E402
from optionselling.trained import load_model_json  # noqa: E402

P = {}
G["premium"] = P


def nansum_cols(X):
    return [float(np.nansum(X[:, j])) for j in range(X.shape[1])]


rng = np.random.default_rng(0)
X = rng.normal(size=(4000, 3))
X[rng.random(4000) < 0.2, 1] = np.nan
y = np.where(X[:, 0] > 0.3, 1.0, 0.0) + np.where(np.isnan(X[:, 1]), 0.5, 0.0) + 0.1 * rng.normal(size=4000)
trees = pm.StagedTrees(n_trees=200, learning_rate=0.1, min_leaf=20, seed=1).fit(X, y)
Xt = np.array([[1.0, 0.0, 0.0], [-1.0, 0.0, 0.0], [1.0, np.nan, 0.0], [-1.0, np.nan, 0.0]])
P["trees_steps"] = {"test": trees.predict(Xt), "train": trees.predict(X[:60]), "profit": trees.profit,
                    "trees": len(trees.trees), "base": trees.base, "valid_curve": trees.valid_curve,
                    "roundtrip": pm.StagedTrees.from_dict(trees.to_dict()).predict(Xt)}
rng = np.random.default_rng(1)
X, y = rng.normal(size=(3000, 4)), rng.normal(size=3000)
flat = pm.StagedTrees(seed=2).fit(X, y)
P["trees_flat"] = {"trees": len(flat.trees), "train": flat.predict(X[:60]), "std": float(np.std(flat.predict(X))),
                   "base": flat.base, "profit": flat.profit}
try:
    pm.StagedTrees().fit(X[:50], y[:50])
    P["trees_too_few"] = None
except ValueError as e:
    P["trees_too_few"] = str(e)
# weighted fit
w = np.abs(X[:, 0]) + 0.5
P["trees_weighted"] = pm.StagedTrees(n_trees=40, seed=4, subsample=1.0, refit_all=False).fit(X, y + X[:, 1], w).predict(X[:40])

hist = pm.synthetic_iv_history(date(2024, 1, 1), 320, seed=5)
P["history"] = {"n": len(hist), "frames": [[t.isoformat(), f.spot, f.vix, f.futures, len(f.rows),
                                            float(sum(r.ltp for r in f.rows)),
                                            float(np.nansum([r.iv for r in f.rows]))] for t, f in hist[::7]],
                "frame100": compact_frame(hist[100][1])}
learnable = price_history(hist)
rows = pm.iv_change_rows(learnable)


def rows_summary(r):
    return {"n": len(r), "ahead": r.ahead, "rate": r.rate, "X": r.X[:40], "X_sums": nansum_cols(r.X),
            "y": r.y[:40], "y_sum": float(r.y.sum()), "day_index_sum": int(r.day_index.sum()),
            "day_index": r.day_index[:40], "days": r.days[:3] + r.days[-3:], "n_days": len(r.days),
            "regimes": dict(sorted(Counter(r.regime.tolist()).items())), "dte_sum": float(r.days_to_expiry.sum()),
            "premium": {k: float(np.nansum(v)) for k, v in r.premium.items()}}


P["rows"] = rows_summary(rows)
P["rows2"] = rows_summary(pm.iv_change_rows(learnable, ahead=2))
P["weights"] = {"vega": pm.row_weights(rows, "vega")[:40], "vega2_sum": float(np.nansum(pm.row_weights(rows, "vega2")))}
model = pm.PremiumModel(1, pm.StagedTrees(n_trees=80, seed=3)).fit(rows)
again = pm.PremiumModel.from_dict(json.loads(json.dumps(model.to_dict())))
ts_l, priced_l = learnable[-1]
prev_l = learnable[-2][1]
bars_l = bars_from_history(learnable)
long_call = build(BUYING_LIBRARY["long_call"], priced_l)
P["model"] = {"meta": model.meta, "importance": model.importance(), "importance3": model.importance(3),
              "predict": model.predict(rows.X[:200]), "again": again.predict(rows.X[:200]),
              "chain": model.predict_chain(priced_l, bars_l, regime="calm", prev=prev_l),
              "chain_noregime": model.predict_chain(priced_l, bars_l, expiries=1),
              "legs": model.predict_legs(long_call.legs, priced_l, bars_l, regime="calm")}
P["model_vega2"] = pm.PremiumModel(1, pm.StagedTrees(n_trees=30, seed=3), weighting="vega2").fit(rows).predict(rows.X[:100])
P["walk"] = pm.walk_forward_validation(rows, min_train_sessions=100)
P["walk_small"] = pm.walk_forward_validation(rows, lambda: pm.PremiumModel(rows.ahead, pm.StagedTrees(n_trees=30)),
                                             min_train_sessions=100, block_sessions=20, refit_every=20)
nothing = pm.iv_change_rows(price_history(pm.synthetic_iv_history(date(2024, 1, 1), 320, seed=5, learnable=False)))
P["walk_nothing"] = pm.walk_forward_validation(nothing, min_train_sessions=100)
P["usable_for_desk"] = [pm.usable_for_desk(v) for v in (P["walk"], P["walk_nothing"], {}, {"beats_baseline": True},
                                                       {"beats_baseline": True, "premium": {"improvement_pct": 1.0}})]

# the trained model on many chains of the shipped history
raw_premium = load_model_json("premium")
trained_pm = pm.PremiumModel.from_dict(raw_premium)
TP = {}
P["trained"] = TP
for name, f, when, bars_name in SUGGEST_CASES:
    p = price_chain(f, cfg, when)
    bars = real_bars(when.date().isoformat()) if bars_name == "real" else SYN300
    TP[name] = {"chain": trained_pm.predict_chain(p, bars, regime="calm"),
                "chain_prev": trained_pm.predict_chain(p, bars, regime="stressed", prev=price_chain(fa, cfg, now)),
                "legs": trained_pm.predict_legs(build(LIBRARY["iron_condor"], p).legs, p, bars)}
TP["usable"] = pm.usable_for_desk(raw_premium.get("validation") or {})
TP["desk_model_is_none"] = pm.trained_premium_model(real_bars("2026-12-01")) is None


# ------------------------------------------------------------------------------------------------
# Ranker
# ------------------------------------------------------------------------------------------------
from optionselling.costs import CostModel  # noqa: E402
from optionselling.trained import history_events  # noqa: E402

R = {}
G["ranker"] = R


def weekdays(start: date, n: int) -> list[date]:
    res, d = [], start
    while len(res) < n:
        if d.weekday() < 5:
            res.append(d)
        d += timedelta(days=1)
    return res


days40 = weekdays(date(2024, 7, 1), 40)
holiday40 = [d for d in days40 if d != date(2024, 7, 11)]
later20 = weekdays(date(2025, 9, 1), 20)
R["expiry_index"] = {"days": [rk.expiry_index(days40, t) for t in range(40)],
                     "holiday": [rk.expiry_index(holiday40, t) for t in range(39)],
                     "later": [rk.expiry_index(later20, t) for t in range(20)]}
R["smile_iv"] = [rk.smile_iv(k, 24000.0, v) for k in (22000.0, 23500.0, 24000.0, 24600.0, 27000.0) for v in (9.0, 14.0, 31.0)]

B330 = synthetic_daily_bars(date(2024, 1, 1), 330, seed=7)
BARS["b330"] = [bar_json(b) for b in B330]
LONG330 = synthetic_daily_bars(date(2025, 1, 1), 330, seed=5)
BARS["long330"] = [bar_json(b) for b in LONG330]
events_r = [Event(B330[300]["day"], "rbi", "Policy", 3), Event(B330[310]["day"], "results", "Results", 2),
            Event(B330[318]["day"], "budget", "Budget", 3)]
I["ranker_events"] = [event_json(e) for e in events_r]
table = rk.day_feature_table(B330)
R["table"] = table
R["table_events"] = rk.day_feature_table(B330, events_r)[295:]
t = len(B330) - 10
f = table[t]
day_t = date.fromisoformat(B330[t]["day"])
exp_t = date.fromisoformat(B330[f["_expiry"]]["day"])
at_close = datetime.combine(day_t, cfg.market_close, Z)
R["live"] = {"today": rk.live_features(B330[:t], B330[t]["close"], B330[t]["vix_close"], at_close, exp_t, f["_expiry"] - t,
                                       today=B330[t]),
             "short": rk.live_features(B330[:100], 24000.0, 14.0, at_close, exp_t, 2),
             "rough": rk.live_features(B330[:t], B330[t]["close"], B330[t]["vix_close"], at_close, exp_t, 2, events_r),
             "partial": rk.live_features(B330, 24100.0, 15.5, at_close + timedelta(days=60), exp_t + timedelta(days=60), 3,
                                         today={"open": 24050.0, "high": None, "low": 23900.0})}

day0, exp0 = date(2026, 11, 30), date(2026, 12, 3)
sp = rk.synthetic_priced(24000.0, 14.0, day0, exp0, cfg)
straddle = build(FULL_LIBRARY["short_straddle"], sp, exp0, cfg=cfg)
long_str = build(FULL_LIBRARY["long_straddle"], sp, exp0, cfg=cfg)
costs = CostModel.from_settings(cfg)
calm = [(day0 + timedelta(days=i), 24000.0, 14.0) for i in (1, 2, 3)]
crash = [(day0 + timedelta(days=1), 22800.0, 24.0)] + calm[1:]
k0 = straddle.legs[0].strike
nxt = day0 + timedelta(days=1)
closes = {(nxt.isoformat(), exp0.isoformat(), k0, "CE"): 10.0, (nxt.isoformat(), exp0.isoformat(), k0, "PE"): 20.0}
value = rk.real_value(closes)
mixed_path = [(nxt, 24000.0, 14.0), (nxt + timedelta(days=1), 24000.0, 14.0), (exp0, k0, 14.0)]
I["closes"] = [[list(k), v] for k, v in closes.items()]


def outcome(o):
    return {"pnl": o.pnl, "capital": o.capital, "exit_session": o.exit_session, "reason": o.reason, "ret": o.ret}


R["synthetic_priced"] = {"futures": sp.futures[exp0], "rate": sp.rate, "spot": sp.frame.spot, "rows": len(sp.frame.rows),
                         "ltp_sum": float(sum(r.ltp for r in sp.frame.rows)), "straddle": straddle.to_dict()}
R["manage"] = {"calm": outcome(rk.manage(straddle, "selling", calm, day0, exp0, sp.rate, cfg, costs)),
               "crash": outcome(rk.manage(straddle, "selling", crash, day0, exp0, sp.rate, cfg, costs)),
               "long_crash": outcome(rk.manage(long_str, "buying", crash, day0, exp0, sp.rate, cfg, costs)),
               "smile": outcome(rk.manage(straddle, "selling", mixed_path, day0, exp0, sp.rate, cfg, costs)),
               "mixed": outcome(rk.manage(straddle, "selling", mixed_path, day0, exp0, sp.rate, cfg, costs, value)),
               "value": [value(straddle, nxt, 24000.0, 14.0, 0.0), value(straddle, nxt + timedelta(days=1), 24000.0, 14.0, 0.0),
                         value(straddle, exp0, k0 + 100, 14.0, 0.0)],
               "capital": [rk.capital_of(b, 24000.0, 3 / 365, sp.rate, cfg) for b in (straddle, long_str)]}
tr = next(i for i, x in enumerate(table) if x is not None and i + 10 < len(B330))
R["replay_t"] = tr
R["replay"] = rk.replay_day(B330, tr, table[tr], cfg, keys=rk.CORE + ("long_straddle",))
R["replay_all"] = rk.replay_day(B330, tr + 3, table[tr + 3], cfg)
s_rule = rk.rule_situation(table[tr], B330[tr]["close"], B330[tr]["vix_close"])
R["rule_situation"] = [s_rule.to_dict() if hasattr(s_rule, "to_dict") else dataclasses.asdict(s_rule),
                       dataclasses.asdict(rk.rule_situation(table[tr + 3], 24000.0, 25.0, forecast=0.12))]


def toy_rows(days=60):
    rng = np.random.default_rng(1)
    rows = []
    for i in range(days):
        d = (date(2020, 1, 1) + timedelta(days=i * 7)).isoformat()
        wild = i % 3 == 0
        for j, key in enumerate(rk.CORE):
            r = {f: 0.0 for f in rk.FEATURES}
            r.update(vix_rank=1.0 if wild else 0.1, legs=float(j + 2), rule_fit=float(j), day=d, key=key)
            r["ret"] = -0.2 + rng.normal(0, 0.01) if wild else (0.05 if key == "short_straddle" else 0.01)
            rows.append(r)
        rows.append(dict(rows[-1], key="long_call", ret=0.0, rule_fit=9.0))
    return rows


class Fixed:
    def __init__(self, expected, min_edge=0.0):
        self.expected, self.min_edge, self.keys = expected, min_edge, rk.CORE

    def predict(self, rows):
        return np.array([self.expected.get(r["key"], -1.0) for r in rows])


class Calm(Fixed):
    def predict(self, rows):
        return np.array([0.02 if r["key"] == "short_straddle" and r["vix_rank"] < 0.5 else -0.1 for r in rows])


toy = toy_rows(240)
R["toy_rets"] = [r["ret"] for r in toy[:60]]
saved = dict(rk.TREE_PARAMS)
rk.TREE_PARAMS.update(min_leaf=20, early_stop=0)
try:
    toy_model = rk.Ranker().fit(toy)
finally:
    rk.TREE_PARAMS.clear()
    rk.TREE_PARAMS.update(saved)
picks = rk.day_picks(toy, lambda d: toy_model)
R["toy_model"] = {"predict": toy_model.predict(toy[:40]), "trees": len(toy_model.trees.trees), "picks": picks,
                  "compare": rk.compare(picks)}
calm_picks = rk.day_picks(toy_rows(120), lambda d: Calm({}))
R["calm"] = {"picks": calm_picks, "compare": rk.compare(calm_picks)}
worse = rk.compare(rk.day_picks(toy_rows(120), lambda d: Fixed({"iron_condor": 0.02})))
R["worse"] = worse
real_bad = {"overall": {"model_gate": {"mean_per_sd": 0.0}, "rules": {"mean_per_sd": 0.1}}}
R["usable"] = [rk.usable_for_desk({"synthetic": R["calm"]["compare"]}), rk.usable_for_desk({"synthetic": worse}),
               rk.usable_for_desk({"synthetic": R["calm"]["compare"], "real": real_bad}), rk.usable_for_desk({})]
R["walk_forward"] = rk.walk_forward(toy_rows(400), first_year=2024, say=lambda *a: None)
R["stats"] = [rk._stats([]), rk._stats([0.1, -0.2, 0.0, 0.05]), rk._stats([0.0, 0.0])]

# suggest with stand-in rankers (test_best_for_now_...)
FIX = {"lead": {"iron_condor": 0.03, "bull_put_spread": 0.02, "bear_call_spread": 0.02},
       "tie": {k: 0.01 for k in rk.CORE}, "aside": {k: -0.01 for k in rk.CORE}}
R["suggest"] = {
    "lead": sg.suggest(pa, LONG330, now, cfg=cfg, evaluate=6, ranker=Fixed(FIX["lead"])),
    "tie": sg.suggest(pa, LONG330, now, cfg=cfg, evaluate=6, ranker=Fixed(FIX["tie"])),
    "aside": sg.suggest(pa, LONG330, now, cfg=cfg, evaluate=3, ranker=Fixed(FIX["aside"])),
    "rules": sg.suggest(pa, LONG330, now, cfg=cfg, evaluate=3, ranker=False),
    "short": sg.suggest(pa, LONG330[:200], now, cfg=cfg, evaluate=3, ranker=Fixed({"iron_condor": 0.03})),
    "calm": sg.suggest(pa, LONG330, now, cfg=cfg, evaluate=4, ranker=Calm({}, min_edge=0.01)),
}
R["suggest"] = {k: dk._picker_clean(v) for k, v in R["suggest"].items()}
I["fixed_rankers"] = FIX

# the trained ranker on the shipped history
hist_events = history_events()
hist_table = rk.day_feature_table(ALL_HISTORY, hist_events)
ranker_m = rk.trained_ranker()
picked_t = [t for t in range(len(ALL_HISTORY) - 1, 0, -97) if hist_table[t] is not None and t + 8 < len(ALL_HISTORY)][:4]
R["history_t"] = picked_t
TR = []
for t in picked_t:
    rows_t = rk.replay_day(ALL_HISTORY, t, hist_table[t], cfg, keys=rk.CORE)
    TR.append({"features": hist_table[t], "rows": rows_t,
               "predict": ranker_m.predict(rows_t) if ranker_m and rows_t else None})
R["history"] = TR
R["history_feature_count"] = sum(1 for x in hist_table if x is not None)
R["model_info"] = sg._model_info()


# ------------------------------------------------------------------------------------------------
# Credit shadow (algo_credit)
# ------------------------------------------------------------------------------------------------
from optionselling import algo_credit as ac  # noqa: E402
from optionselling.model import ChainRow  # noqa: E402

A = {}
G["algo_credit"] = A
EXP_A = date(2026, 12, 15)
LEGS_A = [{"kind": "U", "strike": 26000.0, "expiry": EXP_A.isoformat(), "side": -1, "units": 1, "entry": 100.0},
          {"kind": "L", "strike": 26000.0, "expiry": EXP_A.isoformat(), "side": -1, "units": 1, "entry": 90.0}]


def small_frame(d, spot, ce=None, pe=None):
    rows = []
    if ce is not None:
        rows.append(ChainRow(expiry=EXP_A, strike=26000.0, kind=Kind.UPPER, ltp=ce))
    if pe is not None:
        rows.append(ChainRow(expiry=EXP_A, strike=26000.0, kind=Kind.LOWER, ltp=pe))
    return ChainFrame(ts=datetime.combine(d, datetime.min.time()).replace(hour=15, minute=35), spot=spot, rows=rows)


A["legs_value"] = [ac.legs_value(LEGS_A, 65, small_frame(date(2026, 12, 11), 26000, 80, 70), date(2026, 12, 11)),
                   ac.legs_value(LEGS_A, 65, small_frame(date(2026, 12, 11), 26000, 80), date(2026, 12, 11)),
                   ac.legs_value(LEGS_A, 65, small_frame(EXP_A, 26150), EXP_A),
                   ac.legs_value(LEGS_A, 65, small_frame(date(2026, 12, 11), 26000, 0.0, 70), date(2026, 12, 11))]


def sin_bars(d, n=320, spot=26000.0):
    res, x = [], d - timedelta(days=int(n * 1.5))
    while len(res) < n:
        if x.weekday() < 5:
            k = len(res)
            c = spot * (1 + 0.002 * math.sin(k / 7))
            res.append({"day": x.isoformat(), "open": c * 0.999, "high": c * 1.004, "low": c * 0.996, "close": c,
                        "vix_close": 13 + math.sin(k / 11)})
        x += timedelta(days=1)
    return [b for b in res if b["day"] < d.isoformat()]


class FakeRanker:
    min_edge = 0.0

    def __init__(self, values):
        self.values = values

    def predict(self, rows):
        return [self.values.get(r["key"], -1.0) for r in rows]


def dump(c):
    return {"trades": [dict(r) for r in c.execute("SELECT * FROM algo_credit ORDER BY id")],
            "days": [dict(r) for r in c.execute("SELECT * FROM algo_credit_days ORDER BY day")]}


SEQ = [(date(2026, 12, 8), 26000.0, 13.0, {"iron_condor": 0.02, "short_straddle": 0.01}),
       (date(2026, 12, 9), 26180.0, 14.5, {}),
       (date(2026, 12, 10), 25700.0, 18.0, {"short_strangle": 0.03, "bull_put_spread": 0.031}),
       (date(2026, 12, 11), 25900.0, 16.0, "trained"),
       (date(2026, 12, 14), 26050.0, 15.0, {"bear_call_spread": 0.005}),
       (date(2026, 12, 15), 26120.0, 14.0, None)]
I["algo_seq"] = [[d.isoformat(), s_, v, r] for d, s_, v, r in SEQ]
trained_r = rk.Ranker.from_dict(load_model_json("ranker")["model"])
for name, history in (("sin", "sin"), ("real", "real")):
    c = sqlite3.connect(":memory:")
    c.row_factory = sqlite3.Row
    ac.ensure_tables(c)
    steps = []
    for i, (d, spot, vix, rv) in enumerate(SEQ):
        if d == EXP_A:
            fr = small_frame(d, spot)
        else:
            fr = rk.synthetic_priced(spot, vix, d, EXP_A, cfg, seed=i + 3).frame
        closed = ac.score_open(c, d, fr)
        hb = sin_bars(d) if history == "sin" else real_bars(d.isoformat())
        if rv is None:
            res = None
        else:
            rnk = trained_r if rv == "trained" else FakeRanker(rv)
            res = ac.decide(c, d, fr, hb, [], frozenset(), rnk)
        steps.append({"closed": closed, "decision": res})
    A[name] = {"steps": steps, "tables": dump(c), "scoreboard": ac.scoreboard(c)}
c = sqlite3.connect(":memory:")
c.row_factory = sqlite3.Row
ac.ensure_tables(c)
A["no_ranker"] = ac.decide(c, date(2026, 12, 8), rk.synthetic_priced(26000.0, 13.0, date(2026, 12, 8), EXP_A, cfg).frame,
                           sin_bars(date(2026, 12, 8)), [], frozenset(), None)
A["short_history"] = ac.decide(c, date(2026, 12, 9), rk.synthetic_priced(26000.0, 13.0, date(2026, 12, 9), EXP_A, cfg).frame,
                               sin_bars(date(2026, 12, 9))[:100], [], frozenset(), FakeRanker({}))
A["sessions_until"] = [ac.sessions_until(date(2026, 12, 8), EXP_A, frozenset()),
                       ac.sessions_until(date(2026, 12, 8), EXP_A, frozenset({date(2026, 12, 10)})),
                       ac.sessions_until(EXP_A, EXP_A, frozenset())]


# ------------------------------------------------------------------------------------------------
# Trade generator and paper trader
# ------------------------------------------------------------------------------------------------
from optionselling import generator as gn  # noqa: E402
from optionselling.buyer import RiskBook, RiskLimits  # noqa: E402
from optionselling.evaluator import EvaluatorSettings, HardRules  # noqa: E402
from optionselling.harness import Plan, backtest, synthetic_history  # noqa: E402
from optionselling.simulator import Simulator  # noqa: E402

GN = {}
G["generator"] = GN
OPEN_DOOR = EvaluatorSettings(paths=300, min_ev=-1e9, max_prob_sl=1.0, require_profit_ge_loss=False)
GDAY = date(2026, 11, 30)


def gat(d, hh, mm=0):
    return datetime.combine(d, time(hh, mm), Z)


def market(when, seed=7, spot=24000.0, name=None):
    fr = SyntheticFeed(spot=spot, seed=seed, move_spot=False, cfg=cfg).fetch_frame(when)
    if name:
        FRAMES[name] = compact_frame(fr)
    priced = price_chain(fr, cfg, when)
    raw = synthetic_daily_bars(when.date() - timedelta(days=440), 300, seed=seed, long_trade_vol=0.12)
    scale = priced.frame.spot / raw[-1]["close"]
    bars = [dict(b, open=b["open"] * scale, high=b["high"] * scale, low=b["low"] * scale, close=b["close"] * scale)
            for b in raw]
    return priced, bars


def variants_json(vs):
    return [[k, s_, h] for k, s_, h, _ in vs]


GN["variants"] = {"default": variants_json(gn.TradeGenerator().variants()),
                  "named": variants_json(gn.TradeGenerator(gn.GeneratorRules(keys=("bull_call_spread", "iron_condor"))).variants()),
                  "only": variants_json(gn.TradeGenerator(gn.GeneratorRules(sides=("selling",), strike_styles=("atm",))).variants())}
GN["rule_errors"] = {}
for name, kw in {"sizing": {"sizing": "by feel"}, "sides": {"sides": ("both",)}, "keys": {"keys": ("not_a_strategy",)},
                 "risk": {"risk_fraction": 0.5}, "units": {"max_units": 0}, "regime": {"regime_source": "x"},
                 "styles": {"strike_styles": ("wide",)}}.items():
    try:
        gn.GeneratorRules(**kw)
        GN["rule_errors"][name] = None
    except ValueError as e:
        GN["rule_errors"][name] = str(e)
for name, kw in {"stage": {"stage": "live"}, "max_open": {"max_open": 0}, "loss": {"daily_loss_limit": 0.0}}.items():
    try:
        gn.PaperRules(**kw)
        GN["rule_errors"]["paper_" + name] = None
    except ValueError as e:
        GN["rule_errors"]["paper_" + name] = str(e)

gnow = gat(GDAY, 10, 30)
gpriced, gbars = market(gnow, name="gen")
BARS["gen"] = [bar_json(b) for b in gbars]
I["gen_now"] = gnow.isoformat()
gens = {}
GN["generate"] = gens
t0_ = _time.perf_counter()
g_open = gn.TradeGenerator(gn.GeneratorRules(paths=300), cfg, settings=OPEN_DOOR).generate(gpriced, gbars, gnow)
out["timing"]["generate_open_door_seconds"] = _time.perf_counter() - t0_
gens["open_door"] = g_open.summary(show=200)
gens["fixed_fraction"] = gn.TradeGenerator(gn.GeneratorRules(sides=("selling",), sizing="fixed_fraction",
                                                             capital_fraction=0.02, paths=300),
                                           cfg, settings=OPEN_DOOR).generate(gpriced, gbars, gnow).summary(show=200)
g_tight = gn.TradeGenerator(gn.GeneratorRules(paths=300), cfg, hard=HardRules(max_loss_per_trade=50.0),
                            settings=OPEN_DOOR).generate(gpriced, gbars, gnow)
gens["tight"] = dict(g_tight.summary(show=5), reasons=g_tight.no_trade_reasons())
g_warm = gn.TradeGenerator(gn.GeneratorRules(paths=300), cfg, settings=OPEN_DOOR).generate(gpriced, gbars[:5], gnow)
gens["warmup"] = dict(g_warm.summary(), reasons=g_warm.no_trade_reasons())
g_picky = gn.TradeGenerator(gn.GeneratorRules(paths=300, min_score=5.0), cfg, settings=OPEN_DOOR).generate(gpriced, gbars, gnow)
gens["picky"] = dict(g_picky.summary(show=3), reasons=g_picky.no_trade_reasons())
gens["default_rules"] = gn.TradeGenerator(cfg=cfg).generate(gpriced, gbars, gnow).summary(show=200)
gens["model_regime"] = gn.TradeGenerator(gn.GeneratorRules(paths=200, regime_source="model", sides=("buying",)), cfg,
                                         settings=OPEN_DOOR).generate(gpriced, gbars, gnow).summary(show=200)


def trader(stage="proposals", **rules):
    sim = Simulator(cfg, risk=RiskBook(cfg=cfg))
    g_ = gn.TradeGenerator(gn.GeneratorRules(paths=300, min_score=-10.0), cfg, settings=OPEN_DOOR)
    return gn.PaperTrader(sim, g_, gn.PaperRules(stage=stage, **rules))


def trader_state(r):
    return {"decisions": r.decisions, "placed": r.placed, "halted": r.halted,
            "journal": [{k: a[k] for k in ("action", "trade_id", "detail")} for a in r.sim.journal()],
            "open": [p.trade_id for p in r.sim.open_positions()],
            "closed": [[p.trade_id, p.exit_reason, p.final_gd] for p in r.sim.closed_positions()]}


pr10, gbars10 = market(gat(GDAY, 10, 0), name="gen10")
pr930, _ = market(gat(GDAY, 9, 30), name="gen930")
PT = {}
GN["paper"] = PT
# stage A
r = trader("proposals")
a_steps = [r.on_capture(pr10, gat(GDAY, 10, 0), gbars10)]
best = r.propose(pr10, gbars10, gat(GDAY, 10, 0)).best()
PT["a_best"] = [best.key, best.style, best.holding]
a_steps.append(r.approve(pr10, gat(GDAY, 10, 0), gbars10, best.key, best.style, best.holding))
a_steps.append(r.approve(pr10, gat(GDAY, 10, 0), gbars10, "iron_condor", "no such style", "intraday"))
a_steps.append(r.status(gat(GDAY, 10, 1)) if hasattr(r, "status") else None)
PT["stage_a"] = {"steps": a_steps, "state": trader_state(r)}
# stage B
r = trader("paper", max_open=1)
b_steps = [r.on_capture(pr930, gat(GDAY, 9, 30), gbars10), r.on_capture(pr930, gat(GDAY, 10, 0), gbars10),
           r.on_capture(pr930, gat(GDAY, 10, 15), gbars10)]
nxt_d = GDAY + timedelta(days=1)
b_steps.append(r.on_capture(pr930, gat(nxt_d, 10, 0), gbars10) if r.sim.open_positions() else None)
r.set_stage("proposals", gat(nxt_d, 11, 0))
PT["stage_b"] = {"steps": b_steps, "state": trader_state(r), "stage": r.rules.stage}
# daily loss limit
r = trader("proposals", daily_loss_limit=1.0)
best = r.propose(pr10, gbars10, gat(GDAY, 10, 0)).best()
l_steps = [r.approve(pr10, gat(GDAY, 10, 0), gbars10, best.key, best.style, best.holding)]
r.sim.mark(pr10, gat(GDAY, 10, 3))
l_steps.append(r.day_gd(gat(GDAY, 10, 3)))
l_steps.append(r.check_loss(pr10, gat(GDAY, 10, 3)))
l_steps.append(r.blocked(gat(GDAY, 11, 0)))
l_steps.append(r.approve(pr10, gat(GDAY, 11, 0), gbars10, best.key, best.style, best.holding))
l_steps.append(r.blocked(gat(GDAY + timedelta(days=1), 10, 0)))
PT["loss_limit"] = {"steps": l_steps, "state": trader_state(r)}
# kill switch
r = trader("paper", max_open=3)
k_steps = [r.on_capture(pr10, gat(GDAY, 10, 0), gbars10)]
k_steps.append(r.shutdown("feed looks wrong", pr10, gat(GDAY, 10, 6)))
k_steps.append(r.on_capture(pr10, gat(nxt_d, 10, 0), gbars10))
r.resume(gat(nxt_d, 10, 30))
k_steps.append(r.blocked(gat(nxt_d, 10, 30)))
PT["kill_switch"] = {"steps": k_steps, "state": trader_state(r)}

# consistency
replay_rows = [{"trade_id": f"R{i}", "day": f"2026-01-{i + 1:02d}", "key": "iron_condor",
                "gd": (500.0 if i % 3 else -400.0)} for i in range(24)]
worse_rows = [dict(x, gd=x["gd"] - 2500.0) for x in replay_rows]
GN["consistency"] = {"same": gn.consistency(list(replay_rows), replay_rows, sessions=70),
                     "short": gn.consistency(list(replay_rows), replay_rows, sessions=30),
                     "bad": gn.consistency(worse_rows, replay_rows, sessions=70),
                     "fewer": gn.consistency(replay_rows[:8], replay_rows, sessions=70),
                     "empty": gn.consistency([], [], sessions=70),
                     "other_keys": gn.consistency([dict(x, key="short_straddle") for x in replay_rows[:12]], replay_rows,
                                                  sessions=65)}

# the replay harness driven by the generator
ghist = price_history(synthetic_history(date(2026, 1, 5), 4, cfg, interval_minutes=30, seed=7, strikes_each_side=10), cfg)
I["gen_history"] = {"start": "2026-01-05", "days": 4, "interval_minutes": 30, "seed": 7, "strikes_each_side": 10}
gprior = synthetic_daily_bars(date(2025, 1, 6), 60, seed=7, spot=ghist[0][1].frame.spot)
BARS["gen_prior"] = [bar_json(b) for b in gprior]
gen_p = gn.TradeGenerator(gn.GeneratorRules(paths=200, min_score=-10.0), cfg, settings=OPEN_DOOR)
plan = gn.generator_plan(gen_p, gn.PaperRules(stage="paper", max_open=1, daily_loss_limit=1e9), gprior)
t0_ = _time.perf_counter()
res = backtest(plan, ghist, cfg, risk_limits=RiskLimits())
out["timing"]["generator_backtest_seconds"] = _time.perf_counter() - t0_
tr0 = plan.builder.traders[0]
GN["plan"] = {"trades": [{"trade_id": x.trade_id, "day": x.day, "gd": x.gd, "reason": x.reason, "plan": x.plan,
                          "family": x.family, "holding": x.holding, "opened_at": x.opened_at, "exited_at": x.exited_at,
                          "costs": x.costs} for x in res.trades], "refused": res.refused, "skipped": res.skipped,
              "replay_rows": gn.trades_of_replay(res, plan),
              "decisions": tr0.decisions, "stage": tr0.rules.stage}


# ------------------------------------------------------------------------------------------------
# training.chain_history
# ------------------------------------------------------------------------------------------------
import csv  # noqa: E402
import io  # noqa: E402
import tempfile  # noqa: E402

from optionselling.training import chain_history  # noqa: E402


def fo_csv_text(bars):
    fields = ("day", "instrument", "expiry", "strike", "kind", "open", "high", "low", "close", "settle", "contracts",
              "oi", "oi_change", "underlying")
    fh = io.StringIO(newline="")
    w = csv.DictWriter(fh, fields)
    w.writeheader()
    for b in bars:
        spot = b["close"]
        w.writerow({"day": b["day"], "instrument": "FUT", "expiry": "2099-01-29", "close": spot + 30})
        w.writerow({"day": b["day"], "instrument": "FUT", "expiry": "2099-02-26", "close": spot + 80})
        for j, expiry in enumerate(("2099-01-08", "2099-01-15", "2099-01-22")):
            for k in range(-3, 4):
                strike = round(spot / 50) * 50 + 50 * k
                for kind in ("CE", "PE"):
                    w.writerow({"day": b["day"], "instrument": "OPT", "expiry": expiry, "strike": strike,
                                "kind": kind, "close": 100 + 10 * abs(k) + j + (0.5 if kind == "PE" else 0.0),
                                "contracts": 0 if k == 3 else 5 + j, "oi": 1000 + k, "settle": 99.5})
    return fh.getvalue()


fo_bars = ALL_HISTORY[-5:]
fo_text = fo_csv_text(fo_bars)
I["fo_csv"] = fo_text
I["fo_bars_from"] = len(ALL_HISTORY) - 5
with tempfile.TemporaryDirectory() as tmp:
    pth = Path(tmp) / "fo.csv"
    pth.write_text(fo_text, encoding="utf-8")
    G["chain_history"] = {
        "default": [[ts.isoformat(), compact_frame(f)] for ts, f in chain_history(pth, fo_bars)],
        "narrow": [[ts.isoformat(), compact_frame(f)] for ts, f in chain_history(pth, fo_bars[1:4], expiries=1, min_contracts=6)],
    }


# ------------------------------------------------------------------------------------------------
# Write (sections above and below append to G)
# ------------------------------------------------------------------------------------------------
def write():
    path = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "rust" / "golden" / "data" / "rank.json"
    text = json.dumps(clean(out), separators=(",", ":"), allow_nan=False)
    path.write_text(text)
    print(f"wrote {path} ({len(text) / 1e6:.2f} MB)")


if __name__ == "__main__":
    write()
    print(out["timing"])
