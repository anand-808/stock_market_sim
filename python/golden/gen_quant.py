"""Golden data for the quant crate (pricing, analyzer, volatility, regime, fall_response, move).

Run from the repository root:  python3 -I python/golden/gen_quant.py [out.json]
Writes rust/golden/data/quant.json by default. Inputs that other crates generate (SyntheticFeed frames,
harness histories) are stored here too, compactly, so the Rust tests read the same inputs."""
import dataclasses
import json
import math
import sys
from datetime import date, datetime, time, timedelta
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "python"))

import numpy as np  # noqa: E402

from optionselling import analyzer as an  # noqa: E402
from optionselling import fall_response as fr  # noqa: E402
from optionselling import move as mv  # noqa: E402
from optionselling import pricing as pr  # noqa: E402
from optionselling import regime as rg  # noqa: E402
from optionselling import volatility as vo  # noqa: E402
from optionselling.clock import is_operating_day, market_zone  # noqa: E402
from optionselling.config import DEFAULT  # noqa: E402
from optionselling.feeds import SyntheticFeed  # noqa: E402
from optionselling.harness import bars_from_history, synthetic_history, synthetic_regime_path  # noqa: E402
from optionselling.model import ChainFrame, ChainRow, Event, Kind  # noqa: E402
from optionselling.trained import history_bars  # noqa: E402

cfg = DEFAULT


class _PortableArgsort:
    """numpy's argsort orders ties by CPU: with AVX512 it runs x86-simd-sort (ties in any order), elsewhere
    an insertion sort for short arrays (ties in input order). scipy's Nelder-Mead sorts its simplex with it,
    and the GJR-GARCH likelihood has exact ties once a parameter saturates, so the fit would depend on the
    machine. The golden data use the portable order (the one the Rust port and non-AVX512 servers use)."""

    def __getattr__(self, name):
        return getattr(np, name)

    @staticmethod
    def argsort(a, *args, **kwargs):
        return np.argsort(np.asarray(a), kind="stable")


import scipy.optimize._optimize as _scipy_optimize  # noqa: E402

_scipy_optimize.np = _PortableArgsort()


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
    if isinstance(o, datetime):
        return o.isoformat()
    if isinstance(o, date):
        return o.isoformat()
    if dataclasses.is_dataclass(o) and not isinstance(o, type):
        return {f.name: clean(getattr(o, f.name)) for f in dataclasses.fields(o)}
    if isinstance(o, dict):
        return {str(k) if not isinstance(k, (date, Kind)) else clean(k): clean(v) for k, v in o.items()}
    if isinstance(o, np.ndarray):
        return [clean(x) for x in o.tolist()]
    if isinstance(o, (list, tuple)):
        return [clean(x) for x in o]
    raise TypeError(type(o))


def compact_frame(f: ChainFrame, with_rows: bool = True) -> dict:
    expiries = sorted({r.expiry for r in f.rows})
    rows = [[expiries.index(r.expiry), r.strike, r.kind.value, r.ltp, r.bid, r.ask, r.bid_qty, r.ask_qty, r.volume, r.oi, r.iv]
            for r in f.rows] if with_rows else []
    return clean({"ts": f.ts.isoformat(), "spot": f.spot, "futures": f.futures, "vix": f.vix, "source": f.source,
                  "expiries": [e.isoformat() for e in expiries], "rows": rows})


def bar_json(b: dict) -> dict:
    return clean({"day": b["day"], "open": b["open"], "high": b["high"], "low": b["low"], "close": b["close"],
                  "vix_close": b.get("vix_close"), "source": b.get("source", "")})


out: dict = {"inputs": {}, "golden": {}}
G = out["golden"]
I = out["inputs"]

# ------------------------------------------------------------------------------------------------
# Fixtures (tests/conftest.py)
# ------------------------------------------------------------------------------------------------
session_day = date(2026, 11, 30)
while not is_operating_day(session_day):
    session_day += timedelta(days=1)
now = datetime.combine(session_day, time(10, 30), market_zone(cfg))
frame = SyntheticFeed(seed=11, move_spot=False, cfg=cfg).fetch_frame(now)
priced = pr.price_chain(frame, cfg, now)
frame2 = SyntheticFeed(seed=12, move_spot=False, cfg=cfg).fetch_frame(now + timedelta(minutes=3))
I["now"] = now.isoformat()
I["frame"] = compact_frame(frame)
I["frame2"] = compact_frame(frame2)

# ------------------------------------------------------------------------------------------------
# Pricing
# ------------------------------------------------------------------------------------------------
RATE, FWD = 0.065, 24000.0
cases = []
for kind in (Kind.UPPER, Kind.LOWER):
    for ratio in (0.9, 0.97, 1.0, 1.03, 1.1):
        for tau in (0.0, 2 / 365, 30 / 365, 0.5):
            for iv in (0.0, 0.08, 0.15, 0.4, 1.5):
                strike = FWD * ratio
                v = pr.black_76_value(FWD, strike, tau, iv, RATE, kind)
                g = pr.black_76_greeks(FWD, strike, tau, iv, RATE, kind)
                solved = pr.solve_iv(v, FWD, strike, tau, RATE, kind)
                bs = pr.black_scholes_value(FWD * 0.995, strike, tau, iv, RATE, 0.012, kind)
                bg = pr.black_scholes_greeks(FWD * 0.995, strike, tau, iv, RATE, 0.012, kind)
                cases.append({"kind": kind.value, "strike": strike, "tau": tau, "iv": iv, "value": v,
                              "greeks": [g.delta, g.gamma, g.theta, g.vega], "solved": solved,
                              "bs_value": bs, "bs_greeks": [bg.delta, bg.gamma, bg.theta, bg.vega]})
G["b76"] = clean(cases)
G["solve_edge"] = clean([pr.solve_iv(p, FWD, k, t, RATE, Kind.parse(kd)) for p, k, t, kd in
                         ((math.exp(-RATE * 10 / 365) * 500 - 1.0, 23500.0, 10 / 365, "U"), (FWD * 1.01, 23500.0, 10 / 365, "U"),
                          (-1.0, FWD, 10 / 365, "L"), (100.0, FWD, 0.0, "L"), (120.0, 24100.0, 7 / 365, "U"))])
G["norm"] = clean([[x, pr.norm_cdf(x), pr.norm_pdf(x)] for x in np.linspace(-9, 9, 73)])
fd = pr.finite_difference_greeks(lambda f, t, v: pr.black_76_value(f, 24300.0, t, v, RATE, Kind.LOWER), FWD, 20 / 365, 0.17)
G["finite_difference"] = clean([fd.delta, fd.gamma, fd.theta, fd.vega])
fwd_arr = np.linspace(22000, 26000, 41)
tau_arr = np.linspace(-0.01, 0.2, 41)
iv_arr = np.linspace(0.0, 0.6, 41)
G["b76_array"] = clean({
    "fwd": fwd_arr, "tau": tau_arr, "iv": iv_arr,
    "upper_scalar": pr.black_76_value_array(fwd_arr, 24000.0, 15 / 365, 0.14, RATE, Kind.UPPER),
    "lower_scalar": pr.black_76_value_array(fwd_arr, 24000.0, 15 / 365, 0.14, RATE, Kind.LOWER),
    "upper_arrays": pr.black_76_value_array(fwd_arr, 24100.0, tau_arr, iv_arr, RATE, Kind.UPPER),
    "lower_arrays": pr.black_76_value_array(fwd_arr, 23900.0, tau_arr, iv_arr, RATE, Kind.LOWER),
})
fwd0, coeffs = 24000.0, (2.5, -0.5, 0.13)
strikes = [fwd0 * (1 + x / 100) for x in range(-5, 6)]
ivs = [coeffs[0] * math.log(n / fwd0) ** 2 + coeffs[1] * math.log(n / fwd0) + coeffs[2] for n in strikes]
curve = pr.IVSmile.fit(None, strikes, ivs, fwd0, 0.05, degree=2)
w = [1.0 + 0.1 * i for i in range(len(strikes))]
curve_w = pr.IVSmile.fit(None, strikes, [v + 0.001 * math.sin(i) for i, v in enumerate(ivs)], fwd0, 0.05, degree=2, weights=w)
G["smile"] = clean({"strikes": strikes, "ivs": ivs, "coeffs": list(curve.coeffs), "rmse": curve.rmse,
                    "iv_at": [curve.iv_at(k) for k in (23000.0, 24000.0, 25100.0)], "asym": curve.asymmetry_pct(0.02),
                    "w": w, "coeffs_w": list(curve_w.coeffs), "rmse_w": curve_w.rmse})


def priced_json(p):
    exps = {}
    for e in p.expiries():
        c = p.curves.get(e)
        exps[e.isoformat()] = {
            "futures": p.futures[e], "tau": p.taus[e],
            "curve": None if c is None else {"coeffs": list(c.coeffs), "rmse": c.rmse, "points": c.points, "degree": c.degree},
            "rows": [[r.strike, r.kind.value, r.market_value, r.iv, r.moneyness, r.curve_iv, r.model_value, r.gap]
                     + ([r.sens.delta, r.sens.gamma, r.sens.theta, r.sens.vega] if r.sens else [None] * 4)
                     for r in p.rows_of(e)],
            "central": p.central_strike(e),
            "atm_iv": pr.atm_iv(p, e),
            "nearest_delta": [[k.value, d, getattr(p.nearest_delta(e, k, d), "strike", None)] for k in (Kind.UPPER, Kind.LOWER)
                              for d in ((0.1, 0.25, 0.5) if k is Kind.UPPER else (-0.1, -0.25, -0.5))],
            "current_iv": [[k.value, s, p.current_iv(e, s, k)] for k in (Kind.UPPER, Kind.LOWER)
                           for s in (p.central_strike(e) - 300, p.central_strike(e), p.central_strike(e) + 275)],
            "implied_move": [pr.implied_move(p, e), pr.implied_move(p, e, 1), pr.implied_move(p, e, 3.5)],
        }
    return clean({"rate": p.rate, "model": p.model, "nearest": p.nearest_expiry(), "expiries": exps})


G["priced"] = priced_json(priced)
G["priced_bs"] = priced_json(pr.price_chain(frame, cfg, now, model="black_scholes"))
G["priced2"] = priced_json(pr.price_chain(frame2, cfg))
e0 = priced.nearest_expiry()
G["parity"] = clean([pr.parity_futures(frame.rows_for(e), frame.spot, priced.taus[e], cfg.carry_rate) for e in priced.expiries()])
G["scenario_grid"] = clean(pr.scenario_grid(Kind.UPPER, 24000, FWD, 20 / 365, 0.14, RATE))
G["scenario_grid_lower"] = clean(pr.scenario_grid(Kind.LOWER, 23800, FWD, 3 / 365, 0.01, RATE, days=(0, 0.5, 4), moves_pct=(-1.5, 0, 2.5),
                                                  iv_shifts=(-0.05, 0.0)))
G["holding_decay"] = clean([pr.holding_decay_cost(k, s, FWD, t, 0.15, RATE, wd) for k in (Kind.UPPER, Kind.LOWER)
                            for s in (23500.0, 24000.0) for t, wd in ((10 / 365, 3), (2 / 365, 5))])
G["percentile_rank"] = clean([pr.percentile_rank(5, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]), pr.percentile_rank(11, list(range(10))),
                              pr.percentile_rank(1, []), pr.percentile_rank(2.5, [3.0, 2.5, math.nan, 1.0, 2.5])])

# ------------------------------------------------------------------------------------------------
# Analyzer
# ------------------------------------------------------------------------------------------------
H = date(2026, 12, 3)
STRIKES = [23800.0, 23900.0, 24000.0, 24100.0, 24200.0]


def hand_frame(ts, spot=24030.0, upper_oi=(100.0, 300.0, 600.0, 900.0, 700.0), lower_oi=(800.0, 650.0, 500.0, 200.0, 50.0),
               upper_ltp=None, lower_ltp=None):
    rows = []
    for i, strike in enumerate(STRIKES):
        rows.append(ChainRow(H, strike, Kind.UPPER, ltp=(upper_ltp or [250, 170, 100, 50, 20])[i],
                             bid_qty=300, ask_qty=100, volume=10 * upper_oi[i], oi=upper_oi[i]))
        rows.append(ChainRow(H, strike, Kind.LOWER, ltp=(lower_ltp or [20, 45, 80, 140, 220])[i],
                             bid_qty=100, ask_qty=200, volume=5 * lower_oi[i], oi=lower_oi[i]))
    return ChainFrame(ts=ts, spot=spot, rows=rows, vix=12.5)


hf_prev = hand_frame(now - timedelta(minutes=3))
hf_cur = hand_frame(now, upper_oi=[100.0, 350.0, 550.0, 900.0, 700.0], upper_ltp=[250, 180, 95, 50, 20],
                    lower_oi=[850.0, 600.0, 500.0, 200.0, 50.0], lower_ltp=[18, 50, 80, 140, 220])
syn = an.analyze(frame, priced=priced, cfg=cfg)
syn2 = an.analyze(frame2, prev=frame, priced=pr.price_chain(frame2, cfg), cfg=cfg)
syn2_spot = an.analyze(frame2, prev=frame, cfg=cfg, price_basis="spot", oi_eps_frac=0.01, near_steps=2, top=4)
hand = an.analyze(hand_frame(now), expiry=H)
G["analyzer"] = clean({
    "synthetic": syn, "synthetic_dict": syn.as_dict(), "synthetic_text": an.summary_text(syn),
    "synthetic2": syn2, "synthetic2_text": an.summary_text(syn2), "synthetic2_spot": syn2_spot,
    "hand": hand, "hand_text": an.summary_text(hand),
    "buildup": an.analyze(hf_cur, expiry=H, prev=hf_prev),
    "density": [an.density_levels(frame), an.density_levels(frame2, frame2.expiries()[-1])],
    "max_pain": [an.max_pain(frame.rows_for(e)) for e in frame.expiries()],
    "pcr": [[an.put_call_ratio(frame.rows_for(e), "oi"), an.put_call_ratio(frame.rows_for(e), "volume")] for e in frame.expiries()],
    "classify": [[pc, oc, pe, oe, an.classify_buildup(pc, oc, pe, oe)] for pc in (-5.0, 0.0, 0.3, 5.0, math.nan)
                 for oc in (-100.0, 0.0, 100.0) for pe, oe in ((0.0, 0.0), (0.5, 50.0))],
    "wall_band": an.wall_band_study([(hand, 23850.0), (hand, 24050.0), (hand, 24300.0), (hand, math.nan), (syn, 24010.0),
                                     (syn2, 23000.0)]),
})

# ------------------------------------------------------------------------------------------------
# Volatility
# ------------------------------------------------------------------------------------------------
vbars = vo.synthetic_daily_bars(date(2022, 1, 3), 900, seed=11)
G["vol_bars"] = clean({"bars": [bar_json(b) for b in vbars], "true_vol": [b["true_vol"] for b in vbars]})
for b in vbars:
    b.pop("true_vol")
garch = vo.GJRGARCHForecaster().fit(vbars)
har = vo.HARRVForecaster().fit(vbars)
base = vo.BaselineForecaster().fit(vbars)
har_close = vo.HARRVForecaster("close").fit(vbars[:400])
G["volatility"] = clean({
    "variances": {e: vo.daily_variances(vbars, e)[-120:] for e in ("close", "parkinson", "multi", "total")},
    "realized": {e: [vo.realized(vbars, w, e) for w in (5, 20, 60)] for e in ("close", "parkinson", "multi", "total")},
    "garch": {"params": dataclasses.asdict(garch.params), "next_vol": garch.next_vol, "dict": garch.to_dict(),
              "forecast": [garch.forecast(d) for d in (1, 5, 10)], "path": garch.daily_path(10)},
    "har": {"dict": har.to_dict(), "forecast": [har.forecast(d) for d in (1, 5, 10)], "path": har.daily_path(10)},
    "har_close": {"dict": har_close.to_dict(), "forecast": [har_close.forecast(d) for d in (1, 7)]},
    "baseline": {"forecast": [base.forecast(d) for d in (1, 5, 10)], "level": base.level},
    "asym_path": vo.asymmetric_variance_path(vo.log_returns(vbars[:60]), garch.params, 1e-4),
    "wf_garch": vo.walk_forward_validation(vbars, vo.GJRGARCHForecaster, start=400, refit_every=50),
    "wf_har": vo.walk_forward_validation(vbars, vo.HARRVForecaster, start=400, refit_every=50),
    "report": vo.forecast_report(vbars, iv=0.2, days_to_expiry=7),
    "report_quick": vo.forecast_report(vbars[:500], models=("har_rv",), model="har_rv"),
    "report_short": vo.forecast_report(vbars[:30], iv=0.15),
    "vrp": [vo.variance_risk_premium(a, b) for a, b in ((0.16, 0.12), (0.10, 0.14), (0.12, 0.125), (0.13, 0.125))],
    "rule_regime": vo.rule_regime(vbars),
})
real = history_bars()
G["real"] = clean({
    "count": len(real), "first": real[0]["day"], "last": real[-1]["day"],
    "report": vo.forecast_report(real, iv=0.14, days_to_expiry=4),
    "rule_regime_tail": list(vo.rule_regime(real).items())[-300:],
})

# ------------------------------------------------------------------------------------------------
# Regime
# ------------------------------------------------------------------------------------------------
G["choice"] = [[s, n, k, [int(x) for x in np.random.default_rng(s).choice(n, k, replace=False)]]
               for s, n, k in ((0, 10, 3), (1, 285, 3), (7, 40, 40), (3, 5000, 7), (5, 1, 1), (9, 100, 99))]
regime_path = synthetic_regime_path(300, seed=2)
raw_world = synthetic_history(date(2025, 1, 6), 300, cfg, interval_minutes=60, seed=2, strikes_each_side=10, regime_path=regime_path)
wbars = bars_from_history(raw_world)
del raw_world
truth = {b["day"]: r for b, r in zip(wbars, regime_path)}
I["regime_world"] = {"bars": [bar_json(b) for b in wbars], "truth": regime_path}
days, X = rg.regime_observations(wbars)
model = rg.HiddenMarkovModel().fit(X)
calls = rg.regimes_without_look_ahead(wbars, warmup=120, refit_every=40)
Trade = dataclasses.make_dataclass("Trade", [("regime", str), ("gd", float)])
tr_rng = np.random.default_rng(5)
trades = [Trade(r, float(tr_rng.normal(2.0 if r == "stressed" else -1.0, 3.0))) for r in tr_rng.choice(list(rg.REGIMES), 60)]
G["regime"] = clean({
    "days": days, "X": X, "model": model.to_dict(), "describe": model.describe(),
    "filter": model.filter(X), "smooth": model.smooth(X)[::7], "calls": model.calls(X),
    "current": rg.current_regime(wbars, model), "current_fresh": rg.current_regime(wbars[:200]),
    "look_ahead_free": {d: dataclasses.asdict(c) for d, c in calls.items()},
    "compare": rg.compare_with_rules(wbars, calls, truth),
    "compare_rules_only": rg.compare_with_rules(wbars, vo.rule_regime(wbars)),
    "for_entry": rg.regimes_for_entry(calls, wbars),
    "separation": [rg.regime_separation(trades, "stressed", "calm"), rg.regime_separation(trades[:5], "stressed", "calm"),
                   rg.regime_separation(trades, "trending", "calm")],
    "trades": [[t.regime, t.gd] for t in trades],
    "view_synthetic": rg.regime_view(wbars),
    "seed3": rg.HiddenMarkovModel(seed=3, n_init=2).fit(X[:150]).to_dict(),
})
rdays, RX = rg.regime_observations(real)
trained_model = rg.trained_regime_model(real)
rfilter = trained_model.filter(RX)
G["regime_real"] = clean({
    "days_count": len(rdays), "first_day": rdays[0], "X_head": RX[:50], "X_tail": RX[-50:],
    "filter_tail": rfilter[-200:], "calls_tail": trained_model.calls(RX)[-200:],
    "view": rg.regime_view(real), "describe": trained_model.describe(),
})

# ------------------------------------------------------------------------------------------------
# Fall response
# ------------------------------------------------------------------------------------------------
long_bars = vo.synthetic_daily_bars(date(2018, 1, 1), 1500, seed=11)
for b in long_bars:
    b.pop("true_vol")
table = fr.FallResponseTable.from_bars(long_bars)
lookups = []
for move in (-0.3, -0.7, -1.4, -2.2, -2.6, -3.4, -4.0, -6.0, 0.4, 1.2, math.nan):
    for regime in (None, "calm", "trending", "stressed", "bogus"):
        r = table.lookup(move, regime)
        lookups.append({"move": move, "regime": regime, "summary": r.summary(), "text1": r.text(), "text2": r.text(2),
                        "vix_median": r.vix_median(), "vol_median3": r.vol_median(3)})
closes = [100.0, 101.0, 100.0, 101.0, 100.0, 98.0, 99.0, 97.0, 97.5]
small = [{"day": f"2026-01-{i + 5:02d}", "open": c, "high": c, "low": c, "close": c, "vix_close": 10.0 + i} for i, c in enumerate(closes)]
small_regimes = {b["day"]: ("stressed" if i == 4 else "calm") for i, b in enumerate(small)}
ev_small = fr.fall_events(small, small_regimes, trailing=3)
daily_long = 0.15 ** 2 / 252
flat = vo.AsymmetricParams(omega=daily_long, alpha=0.0, lean=0.0, beta=0.0)
second = vo.synthetic_daily_bars(date(2018, 1, 1), 750, seed=61, params=flat)
for b in second:
    b.pop("true_vol")
joined = fr.concatenate_bars(long_bars[:750], second)
ev_long = fr.fall_events(long_bars)
G["fall"] = clean({
    "bands": [[m, fr.band_of(m)] for m in (-0.2, -0.5, -0.7, -1.0, -2.5, -3.0, -3.5, 0.8, math.nan)],
    "events_small": {"days": ev_small.days, "move_pct": ev_small.move_pct, "regime": ev_small.regime, "payoffs": ev_small.payoffs},
    "events_long_head": {"days": ev_long.days[:40], "move_pct": ev_long.move_pct[:40], "regime": ev_long.regime[:40],
                         "payoffs": {k: v[:40] for k, v in ev_long.payoffs.items()}, "count": len(ev_long)},
    "events_close": fr.fall_events(long_bars[:200], estimator="close").payoffs,
    "table": table.to_dict(), "slopes": table.slopes(), "lookups": lookups,
    "stability": fr.stability_report(long_bars, periods=3),
    "stability_joined": fr.stability_report(joined, periods=3),
    "stability_4": fr.stability_report(long_bars, periods=4, payoffs=("vix_change", "vol_multiple_2"), rel_tol=0.3),
    "joined_days": [b["day"] for b in joined[745:760]], "joined_closes": [b["close"] for b in joined[745:760]],
    "table_given": fr.FallResponseTable.from_bars(long_bars[:600], regimes=vo.rule_regime(long_bars[:600]), min_count=10).to_dict(),
    "session_move": [fr.session_move_pct(long_bars, 23520.0, "2099-01-01"), fr.session_move_pct(long_bars, 23520.0, long_bars[-1]["day"]),
                     fr.session_move_pct([], 100.0, "2020-01-01"), fr.session_move_pct(long_bars, 0.0, "2099-01-01")],
})
trained_table = fr.trained_fall_table(real)
G["fall_real"] = clean([{"move": m, "regime": r, "summary": trained_table.lookup(m, r).summary()}
                        for m in (-0.8, -1.5, -2.5, -3.5, 0.5) for r in (None, "calm", "stressed")])

# ------------------------------------------------------------------------------------------------
# Move
# ------------------------------------------------------------------------------------------------
hist = synthetic_history(date(2024, 1, 8), 30, cfg, interval_minutes=60, seed=2, realized_ratio=1.0, strikes_each_side=8, gap_bias=0.0)
need = set()
by_day = {}
for idx, (ts, f) in enumerate(hist):
    by_day.setdefault(ts.date(), []).append(idx)
for d, idxs in by_day.items():
    # every case below decides at 13:00 or later: the chains from 12:15 on are the ones read
    need.update(i for i in idxs if hist[i][0].time() >= time(12, 0))
I["move_history"] = [compact_frame(f, idx in need) for idx, (ts, f) in enumerate(hist)]
hist_bars = bars_from_history(hist)
eod = [(ts, f) for idx, (ts, f) in enumerate(hist) if idx in need and ts.time() >= time(15, 0)]
cues = {}
for i, b in enumerate(hist_bars):
    if i % 3 != 1:
        cues[b["day"]] = {"gift_nifty": b["close"] * (1.0 + 0.001 * (i % 5 - 2)), "us_close": 5000.0 + 10.0 * i}
    elif i % 6 == 1:
        cues[b["day"]] = {"gift_nifty": 0.0}
events = [Event(date(2024, 2, 1), "budget", "Budget", 3), Event(date(2024, 2, 8), "rbi", "Policy", 3),
          Event(date(2024, 2, 14), "other", "Minor", 1), Event(date(2024, 2, 20), "fed", "FOMC", 3)]
I["move_cues"] = clean(cues)
I["move_events"] = [[e.day.isoformat(), e.category, e.title, e.importance] for e in events]
fake_regimes = {b["day"]: rg.REGIMES[i % 3] for i, b in enumerate(hist_bars)}


def samples_json(ss):
    return clean([{"ts": s.ts, "day": s.day, "spot": s.spot, "features": [s.features[n] for n in mv.FEATURES], "move": s.move,
                   "move_points": s.move_points, "regime": s.regime, "weekday": s.weekday} for s in ss])


G["move"] = {
    "open": samples_json(mv.build_samples(hist, decision_time=time(15, 10), window_end="open")),
    "same_time": samples_json(mv.build_samples(hist, decision_time=time(15, 10))),
    "two_sessions": samples_json(mv.build_samples(hist, decision_time=time(14, 0), window_sessions=2, lookback_days=21)),
    "minutes": samples_json(mv.build_samples(hist, decision_time=time(13, 0), window_minutes=120, cues=cues, events=events)),
    "cues_events": samples_json(mv.build_samples(hist, decision_time=time(15, 10), window_end="open", cues=cues, events=events,
                                                 regimes=fake_regimes)),
    "eod": samples_json(mv.build_samples(eod, decision_time=time(15, 10), window_end="open", daily_bars=hist_bars)),
    "eod_plain": samples_json(mv.build_samples(eod, decision_time=time(15, 10))),
}
s_rng = np.random.default_rng(21)
Fake = mv.Sample
fake = []
for i in range(260):
    r1 = float(s_rng.normal(0, 0.008))
    m = float(0.3 * r1 + s_rng.normal(0, 0.006))
    d = date(2023, 1, 2) + timedelta(days=i)
    fake.append(Fake(datetime.combine(d, time(15, 15), market_zone(cfg)), d, 20000.0, {"ret_1d": r1}, m, 20000.0 * m,
                     rg.REGIMES[int(s_rng.integers(0, 3))], d.weekday()))
I["move_fake"] = clean([[s.day, s.features["ret_1d"], s.move, s.move_points, s.regime, s.weekday] for s in fake])


class Wiggle(mv.BaselineSignal):
    """A model that only calls when the previous move was large (to exercise no_signal and the fold rule)."""

    def predict(self, samples):
        outp = super().predict(samples)
        for s, p in zip(samples, outp):
            if abs(s.features["ret_1d"]) < 0.006:
                p["signal"] = "no_signal"
        return outp


base_sig = mv.BaselineSignal().fit(fake[:150])
mm = mv.MoveModel.__new__(mv.MoveModel)
mm.p_min, mm.lead_min = 0.5, 0.15
G["move_models"] = clean({
    "baseline_rates": {str(k): v for k, v in base_sig.rates.items()},
    "baseline_predict": base_sig.predict(fake[150:170]),
    "wf_baseline": mv.walk_forward_validate(fake, folds=4, min_train=80, make_model=lambda: mv.BaselineSignal(0.003)),
    "wf_wiggle": mv.walk_forward_validate(fake, folds=3, min_train=100, threshold=0.004, cost_points=5.0, make_model=lambda: Wiggle(0.004)),
    "signal": [[a, b, mm.signal(a, b)] for a in (0.2, 0.5, 0.66, 0.9) for b in (0.1, 0.35, 0.5, 0.7)],
    "expected_abs_move": [[q10, q50, q90, mv.MoveModel.expected_abs_move({"q10": q10, "q50": q50, "q90": q90}, 24000.0)]
                          for q10, q50, q90 in ((-0.01, 0.0, 0.01), (-0.004, 0.002, 0.012), (0.0, 0.0, 0.0), (-0.02, -0.01, 0.001))],
})

path = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "rust/golden/data/quant.json"
path.write_text(json.dumps(clean(out), allow_nan=False))
print(f"wrote {path} ({path.stat().st_size // 1024} KiB)")
