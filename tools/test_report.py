"""Test the whole algo over a past period and write the report's data (one JSON file).

    python tools/test_report.py --start 2026-08-10 --end 2026-12-11

What it runs, all on data the models did not train on unless said:
* Rules: every playbook rule with the exits its walk-forward chose for that year, on recorded option candles
  (INDstocks, where they exist; the estimator for a minute without one). The live engine's shadow trades match
  these (tests/test_algo_auto.py).
* The algo (Phase 4, optionselling.trade_lab): every candidate signal in every instrument (buy, sell, debit
  and credit spreads; iron condor and iron butterfly at the close) and exit (target 2-4R, trailing or not),
  simulated on recorded option candles; the trade model (LightGBM and a network, fitted on data before the
  period) picks per signal the best instrument and exit, a threshold chosen on Jan 2025 - Aug 2026 decides
  whether it is worth taking, and the risk book has the final say: 3 trades a day (intraday and multi-day),
  one multi-day position at a time, one BTST, reward at least twice the risk, lot sizing, loss limits and
  event blackouts.
* Credit trades: the desk ranker's six core credit trades on NSE's closing chains (bhavcopy), held to expiry
  with stop and target at closes. The shipped ranker was trained on data that includes these months.
* Errors: every model's out-of-sample predictions in the period against what happened.
"""
from __future__ import annotations

import argparse
import json
import math
import pickle
import sys
import time
from datetime import date, datetime, timedelta
from pathlib import Path

import numpy as np
import pandas as pd

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from optionselling.algo_risk import EventTime, RiskLimits  # noqa: E402
from optionselling.rules import starter_rules  # noqa: E402
from optionselling.strategy_lab import load_lab, recorded_check  # noqa: E402

LAB = ROOT / "data" / "lab"
MODEL = ROOT / "data" / "model"
DOWNLOADS = Path.home() / "Downloads" / "optionselling_training_data"
CHAIN_CSV = DOWNLOADS / "premium" / "nifty_fo_eod.csv"
LOT = 65

WHY = {  # the indicator values that explain each rule's entry
    "rsi_reversal_5m": ["rsi14_5m", "ema21_15m", "ema50_15m"],
    "ema_cross_5m": ["ema9_5m", "ema21_5m", "close", "vwap"],
    "vwap_pullback": ["close", "vwap", "low", "high", "ema9_5m", "ema21_5m"],
    "supertrend_15m": ["st_dir_15m", "adx_15m"],
    "orb_15m": ["close", "or15_hi", "or15_lo"],
    "bb_squeeze_15m": ["close_15m", "bb_up_15m", "bb_lo_15m", "bb_width_15m"],
    "rsi_reversal_d": ["rsi14_d", "ema21_d", "ema50_d"],
    "ema_cross_d": ["ema9_d", "ema21_d"],
    "supertrend_d": ["st_dir_d", "adx_d"],
    "bb_squeeze_d": ["close_d", "bb_up_d", "bb_lo_d", "bb_width_d"],
}


def fnum(x, nd=2):
    try:
        x = float(x)
    except (TypeError, ValueError):
        return None
    return round(x, nd) if math.isfinite(x) else None


def entry_reason(name: str, side: int, v: dict, desc: str) -> str:
    up = side > 0
    d = "up" if up else "down"
    g = lambda k: v.get(k)  # noqa: E731
    try:
        if name in ("rsi_reversal_5m", "rsi_reversal_d"):
            tf = "5-minute" if name.endswith("5m") else "daily"
            lvl = (35 if up else 65) if tf == "5-minute" else (40 if up else 60)
            t = "15-minute" if tf == "5-minute" else "daily"
            k = "5m" if tf == "5-minute" else "d"
            kt = "15m" if tf == "5-minute" else "d"
            return (f"{tf} RSI(14) crossed back {'above' if up else 'below'} {lvl} (now {g('rsi14_' + k):.1f}) while the "
                    f"{t} EMA21 {g('ema21_' + kt):,.1f} was {'above' if up else 'below'} the EMA50 {g('ema50_' + kt):,.1f}: "
                    f"a pullback ending in an {d}trend")
        if name == "ema_cross_5m":
            return (f"5-minute EMA9 {g('ema9_5m'):,.1f} crossed {'above' if up else 'below'} EMA21 {g('ema21_5m'):,.1f}, "
                    f"with Nifty {g('close'):,.1f} {'above' if up else 'below'} VWAP {g('vwap'):,.1f}")
        if name == "vwap_pullback":
            return (f"after 30 minutes mostly {'above' if up else 'below'} VWAP, a bar touched VWAP {g('vwap'):,.1f} and "
                    f"closed back at {g('close'):,.1f}; 5-minute EMA9 {g('ema9_5m'):,.1f} {'above' if up else 'below'} "
                    f"EMA21 {g('ema21_5m'):,.1f}")
        if name in ("supertrend_15m", "supertrend_d"):
            k = "15m" if name.endswith("15m") else "d"
            return (f"{'15-minute' if k == '15m' else 'daily'} Supertrend(10, 3) turned {d} with ADX {g('adx_' + k):.1f} "
                    f"(above 20: a trending market)")
        if name == "orb_15m":
            lvl = g("or15_hi") if up else g("or15_lo")
            return (f"first close {'above' if up else 'below'} the 09:15-09:30 range {'high' if up else 'low'} "
                    f"{lvl:,.1f} (close {g('close'):,.1f})")
        if name in ("bb_squeeze_15m", "bb_squeeze_d"):
            k = "15m" if name.endswith("15m") else "d"
            band = g("bb_up_" + k) if up else g("bb_lo_" + k)
            return (f"{'15-minute' if k == '15m' else 'daily'} Bollinger width {100 * g('bb_width_' + k):.2f}% was in its "
                    f"lowest fifth (a squeeze), then a close {g('close_' + k):,.1f} {'above the upper' if up else 'below the lower'}"
                    f" band {band:,.1f}: a breakout {d}")
        if name == "ema_cross_d":
            return (f"daily EMA9 {g('ema9_d'):,.1f} crossed {'above' if up else 'below'} EMA21 {g('ema21_d'):,.1f}")
    except (TypeError, ValueError):
        pass
    return desc


def exit_reason(t: dict) -> str:
    r, side = t["reason"], t["side"]
    if r == "target":
        return f"Nifty reached the target {t['target']:,.1f} ({t['target_r']:g}R: {t['target_r']:g} x the stop distance)"
    if r == "stop":
        return f"Nifty hit the stop {t['stop']:,.1f} ({t['stop_atr']:g} ATR {'below' if side > 0 else 'above'} the entry)"
    if r == "trail":
        return (f"after Nifty moved {t['trail_after_r']:g}R in favour the stop trailed {t['trail_atr']:g} ATR behind the best "
                f"price; Nifty came back to the trailed stop {t['spot_out']:,.1f} (started at {t['stop']:,.1f})")
    if r == "premium_stop":
        return f"the option's own price stop was hit (premium moved {100 * t['premium_stop']:g}% against)"
    if r == "time":
        return ("held to the planned exit time (15:15) without stop or target" if t["style"] == "intraday" else
                "held to the last day of the swing (5 sessions) without stop or target")
    return r


def excursion(lab, t: dict) -> dict:
    """The best open profit and the worst open loss a trade reached between entry and exit, per option.

    Uses the same option minute prices the backtest filled at (recorded candles, the estimator where none). Every
    bar from the entry up to the exit bar counts with its high and low; the exit bar counts only at the exit
    price, since the trade left at the stop, target or exit time inside it. Before costs.
    """
    mkt, setup = lab.mkt, lab.real_setup
    i0, i1 = int(t["signal_i"]) + 1, int(t["exit_i"])
    buying, side = t["trade"] == "buy", int(t["side"])
    is_call = t["kind"] == "CE"
    exp = t["expiry"] if isinstance(t["expiry"], date) else date.fromisoformat(str(t["expiry"])[:10])
    p_in, p_out = float(t["prem_in"]), float(t["prem_out"])
    best_v, best_k, worst_v, worst_k = p_out, i1, p_out, i1
    spot_best, spot_worst = float(t["spot_out"]), float(t["spot_out"])
    if i1 > i0:
        path = setup.prices.path(mkt, i0, i1, exp, float(t["strike"]), is_call)
        fav = path.h if buying else path.l              # the side of the bar that helps the trade
        adv = path.l if buying else path.h
        jf = int(np.argmax(fav) if buying else np.argmin(fav))
        ja = int(np.argmin(adv) if buying else np.argmax(adv))
        if (fav[jf] > best_v) if buying else (fav[jf] < best_v):
            best_v, best_k = float(fav[jf]), i0 + jf
        if (adv[ja] < worst_v) if buying else (adv[ja] > worst_v):
            worst_v, worst_k = float(adv[ja]), i0 + ja
        hi, lo = mkt.h[i0:i1], mkt.l[i0:i1]
        spot_best = max(spot_best, float(hi.max())) if side > 0 else min(spot_best, float(lo.min()))
        spot_worst = min(spot_worst, float(lo.min())) if side > 0 else max(spot_worst, float(hi.max()))
    sign = 1 if buying else -1
    return {"mfe_unit": max(0.0, sign * (best_v - p_in)), "mae_unit": min(0.0, sign * (worst_v - p_in)),
            "mfe_prem": best_v, "mae_prem": worst_v,
            "mfe_ts": pd.Timestamp(mkt.ts[best_k]), "mae_ts": pd.Timestamp(mkt.ts[worst_k]),
            "spot_best": spot_best, "spot_worst": spot_worst}


def rule_trades(lab, start: date, end: date, playbook: dict) -> tuple[pd.DataFrame, pd.DataFrame]:
    f = lab.mkt.f
    rules = {r.name: r for r in starter_rules()}
    rows, est_rows = [], []
    for src in playbook["sources"]:
        name = src["name"]
        with open(LAB / f"{name}.pkl", "rb") as fh:
            wf = pickle.load(fh)["wf"]
        real = recorded_check(rules[name], lab, wf)
        if real is None or real.empty:
            continue
        real = real[(real["entry_ts"].dt.date >= start) & (real["entry_ts"].dt.date <= end)].copy()
        key = wf.chosen.get(start.year)
        trade, _, stop, _, target = key.split(" ")
        real["trade"] = trade
        real["stop_atr"] = float(stop.replace("ATR", ""))
        real["target_r"] = None if target == "none" else float(target[:-1])
        real["variant"] = key
        real["expected_r"] = src["expected_r"]
        real["hold_days"] = src["hold_days"]
        real["trail_after_r"] = src["trail_after_r"]
        real["trail_atr"] = src["trail_atr"]
        real["premium_stop"] = src["premium_stop"]
        real["atr_col"] = src["atr_col"]
        real["description"] = rules[name].description
        rows.append(real)
        est = wf.oos[(pd.to_datetime(wf.oos["entry_ts"]).dt.date >= start) & (pd.to_datetime(wf.oos["entry_ts"]).dt.date <= end)]
        est_rows.append(est.assign(rule=name))
        print(f"  {name:16s} {len(real):4d} trades, net {real['net'].sum():>10,.0f} ({key})", flush=True)
    trades = pd.concat(rows, ignore_index=True).sort_values("entry_ts").reset_index(drop=True)
    out = []
    for t in trades.to_dict("records"):
        i = int(t["signal_i"])
        atr = float(f[t["atr_col"]].iloc[i])
        stop_dist = t["stop_atr"] * atr
        side = int(t["side"])
        t["atr"] = atr
        t["stop"] = t["spot_in"] - side * stop_dist
        t["target"] = t["spot_in"] + side * t["target_r"] * stop_dist if t["target_r"] else None
        t["delta"] = t["risk"] / (stop_dist * t["qty"]) if stop_dist > 0 else None
        vals = {k: float(f[k].iloc[i]) for k in WHY.get(t["rule"], []) if k in f.columns}
        t["why_values"] = {k: fnum(v, 4 if "width" in k else 2) for k, v in vals.items()}
        t["entry_why"] = entry_reason(t["rule"], side, vals, t["description"])
        t["exit_why"] = exit_reason(t)
        t.update(excursion(lab, t))
        t["mfe"], t["mae"] = t["mfe_unit"] * t["qty"], t["mae_unit"] * t["qty"]
        out.append(t)
    return pd.DataFrame(out), pd.concat(est_rows, ignore_index=True)


def load_events(start: date, end: date) -> list[EventTime]:
    ev = pd.read_csv(ROOT / "optionselling" / "trained" / "events_history.csv")
    ev = ev[(ev["day"] >= (start - timedelta(days=10)).isoformat()) & (ev["day"] <= (end + timedelta(days=10)).isoformat())]
    out = []
    for r in ev.itertuples():
        at = str(r.at) if isinstance(r.at, str) and ":" in str(r.at) else "09:15"
        out.append(EventTime(datetime.fromisoformat(f"{r.day}T{at}"), str(r.title), int(r.importance)))
    return out


def algo_book(lab, start: date, end: date, events, limits, charges) -> dict:
    """The Phase 4 algo over the period: model and thresholds chosen on the validation period, then the test."""
    from optionselling import trade_lab as tl
    folder = LAB / "trade_lab"
    cands = pd.read_parquet(folder / "cands.parquet")
    pred = pd.read_parquet(folder / "predicted.parquet")
    pred["pmean"] = (pred["p_lgbm"] + pred["p_dl"]) / 2
    mkt = lab.mkt
    valid, test = pred[pred["period"] == "valid"], pred[pred["period"] == "test"]
    test = test[(test["day"] >= start) & (test["day"] <= end)]
    choices = {}
    for col, label in (("p_lgbm", "LightGBM"), ("p_dl", "network"), ("pmean", "average of both")):
        best = tl.best_variants(valid, col)
        tau, table = tl.pick_thresholds(best, cands, mkt, limits, events, col, charges)
        top = next(r for r in table if r["intraday"] == tau["intraday"] and r["overnight"] == tau["overnight"])
        choices[col] = {"label": label, "tau": tau, "valid_net": top["net"], "valid_trades": top["trades"], "table": table}
        print(f"  validation {label}: bars {tau}, {top['trades']} trades, net {top['net']:,}", flush=True)
    col = max(choices, key=lambda k: choices[k]["valid_net"])
    ch = choices[col]
    best = tl.best_variants(test, col)
    n_var = test.groupby("cand").size()
    daily = tl.eod_daily(mkt)
    f = mkt.f

    def iso(i):
        return pd.Timestamp(mkt.ts[int(i)]).isoformat(timespec="minutes")

    free = RiskLimits(**tl.FREE_LIMITS)
    rr2 = test[test["rr"] >= limits.min_reward_risk - 1e-9]
    runs = {"set": (best, limits, ch["tau"], False), "zero": (best, limits, {"intraday": 0.0, "overnight": 0.0}, False),
            "free": (tl.best_variants(rr2, col), free, {"intraday": -1e9, "overnight": -1e9}, True),
            "buy": (tl.best_variants(rr2[rr2["instrument"] == "buy"], col), free, {"intraday": -1e9, "overnight": -1e9}, True)}
    books, signals = {}, {}
    for name, (bv, lim, tau, take_all) in runs.items():
        taken, log = tl.run_book(bv, cands, mkt, lim, events, tau, col, charges, take_all=take_all)
        books[name] = [fmt_algo_trade(t, cands, f, daily, mkt, tau, n_var, col, iso) for t in taken]
        status = {c: (ok, why) for c, ok, why in log}
        for r in bv.join(cands, on="cand").to_dict("records"):
            day = pd.Timestamp(mkt.ts[int(r["i"])]).date().isoformat()
            key = (int(r["i"]), r["rule"], r["style"])
            row = signals.setdefault(day, {}).setdefault(key, {"time": iso(r["i"])[11:16], "rule": r["rule"],
                                                                "style": r["style"], "st": {}})
            ok, why = status.get(r["cand"], (False, "not reached"))
            row["st"][name] = {"ok": ok, "why": why, "inst": tl.NAMES[r["instrument"]], "r": r["target_r"],
                               "pred": round(float(r[col]), 2), "net": round(float(r["net"]))}
        print(f"  {name}: {len(taken)} trades, net {sum(t['book_net'] for t in books[name]):,.0f}", flush=True)
    signals = {d: [v for _, v in sorted(rows.items())] for d, rows in signals.items()}
    trades = books["set"]
    hist = pd.read_parquet(folder / "outcomes.parquet", columns=["cand", "instrument", "net", "r"])
    hist = hist.join(cands[["i", "style"]], on="cand")
    hist = hist[mkt.ts[hist["i"].to_numpy()] < np.datetime64(pd.Timestamp(start))]
    evidence = [{"instrument": tl.NAMES[k[0]], "style": k[1], "n": int(len(g)), "win_pct": round(100 * float((g["net"] > 0).mean()), 1),
                 "avg_net": round(float(g["net"].mean())), "avg_r": round(float(g["r"].clip(-3, 6).mean()), 3)}
                for k, g in hist.groupby(["instrument", "style"])]
    errs = []
    for k, label in (("p_lgbm", "LightGBM"), ("p_dl", "DL")):
        e = classif(f"Trade model ({label})", "a candidate trade makes money after costs (all instruments and exits)",
                    (test["net"] > 0).astype(float).to_numpy(), test[k].to_numpy(),
                    note="out of sample: fitted on data before 10 Aug 2026")
        if e:
            pm = test[k].to_numpy()
            e["r_mae"] = round(float(np.mean(np.abs(np.clip(test["r"], -3, 6) - pm))), 2)
            errs.append(e)
    for name, label in (("set", "as set"), ("zero", "at a 0R bar"), ("free", "free run"), ("buy", "free run, buying only")):
        tr = books[name]
        if tr:
            errs.append({"model": f"The algo's chosen trades, {label}", "what": "a trade it took makes money after costs",
                         "n": len(tr), "error_pct": round(100 * float(np.mean([t["book_net"] <= 0 for t in tr])), 1),
                         "error_kind": "trades that lost", "baseline_error_pct": round(100 * float((best["net"] <= 0).mean()), 1),
                         "baseline": "every signal's best-rated choice",
                         "r_pred_mean": round(float(np.mean([t["pred"] for t in tr])), 2),
                         "r_real_mean": round(float(np.mean([t["r"] for t in tr])), 2),
                         "note": f"model: {ch['label']}"})
    fit = json.loads((folder / "fit.json").read_text(encoding="utf-8"))
    return {"trades": trades, "trades_zero": books["zero"], "trades_free": books["free"], "trades_buy": books["buy"],
            "signals": signals, "errors": errs,
            "design": {"model": ch["label"], "tau": ch["tau"], "valid_net": ch["valid_net"], "valid_trades": ch["valid_trades"],
                       "choices": {v["label"]: {"tau": v["tau"], "net": v["valid_net"], "trades": v["valid_trades"]}
                                   for v in choices.values()},
                       "grid": ch["table"], "importance": fit.get("test", {}).get("importance"),
                       "candidates": int(best.shape[0]), "variants": int(test.shape[0]),
                       "positive": int((best[col] > 0).sum()), "evidence": evidence}}


def fmt_algo_trade(t, cands, f, daily, mkt, tau, n_var, col, iso) -> dict:
    from optionselling import trade_lab as tl
    c = cands.loc[t["cand"]]
    t = dict(t, rule=c["rule"], style=c["style"], side=int(c["side"]), stop_atr=float(c["stop_atr"]), atr=float(c["atr"]))
    bar = tau["intraday" if t["style"] == "intraday" else "overnight"]
    return {
        "rule": t["rule"], "style": t["style"], "instrument": t["instrument"], "name": tl.NAMES[t["instrument"]],
        "side": t["side"], "signal_ts": iso(c["i"]), "entry_ts": iso(t["entry_i"]), "exit_ts": iso(t["exit_i"]),
        "reason": t["reason"], "expiry": str(t["expiry"])[:10], "spot_in": t["spot_in"], "spot_out": t["spot_out"],
        "stop": t["stop"], "target": t["target"], "target_r": t["target_r"], "rr": t["rr"], "trail": bool(t["trail"]),
        "tshare": t["tshare"], "lots": t["lots"], "qty": t["qty"], "book_gross": t["book_gross"],
        "book_costs": t["book_costs"], "book_net": t["book_net"], "margin": t["book_margin"], "risk_rs": t["risk_rs"],
        "pred": float(t[col]), "r": t["book_net"] / t["risk_rs"] if t["risk_rs"] else None,
        "book_mfe": t["book_mfe"], "book_mae": t["book_mae"], "mfe_ts": iso(t["mfe_i"]), "mae_ts": iso(t["mae_i"]),
        "real_share": t["real_share"], "days_left": t["days_left"],
        "legs": [{"leg": t[f"leg{j}"], "in": t[f"in{j}"], "out": t[f"out{j}"]} for j in range(4) if t[f"leg{j}"]],
        "entry_why": algo_entry_why(t, c, f, daily, mkt, bar, int(n_var.get(t["cand"], 0)), col),
        "exit_why": algo_exit_why(t, mkt)}


def algo_entry_why(t, c, f, daily, mkt, bar, n_choices, col) -> str:
    from optionselling.trade_lab import NAMES
    if t["style"] == "neutral":
        i = int(c["i"])
        legs = [x for x in (t["leg0"], t["leg1"], t["leg2"], t["leg3"]) if x]
        credit = -sum((1 if lg.startswith("+") else -1) * t[f"in{j}"] for j, lg in enumerate(legs))
        base = (f"end-of-day sale of a {NAMES[t['instrument']].lower()} to the {t['expiry']} expiry: India VIX "
                f"{mkt.vix[i]:.1f}, daily ATR {c['atr']:.0f} points ({100 * c['atr'] / mkt.c[i]:.2f}% of Nifty); "
                f"sold {legs[0][1:]} and {legs[1][1:]}, bought {legs[2][1:]} and {legs[3][1:]} as wings, credit Rs {credit:.2f}")
    else:
        cols = WHY.get(t["rule"], [])
        if t["style"] == "intraday":
            vals = {k: float(f[k].iloc[int(c["i"])]) for k in cols if k in f.columns}
        else:
            d = pd.Timestamp(mkt.ts[int(c["i"])]).normalize()
            vals = {k: float(daily.loc[d, k]) for k in cols if k in daily.columns and d in daily.index}
        rule = next((r for r in starter_rules() if r.name == t["rule"]), None)
        base = entry_reason(t["rule"], int(t["side"]), vals, rule.description if rule else t["rule"])
        if t["style"] != "intraday":
            base = f"at 15:20 (the day's bar so far): {base}"
    plan = (f"{t['target_r']:g}R target" if t["style"] != "neutral" else
            f"target {100 * t['tshare']:.0f}% of the credit, stop at 1/{t['target_r']:g} of that")
    return (f"{base}. The trade model expected {t[col]:+.2f}R for a {NAMES[t['instrument']].lower()} with a {plan}"
            f"{', trailing stop on' if t['trail'] else ''}, the best of {n_choices} choices for this signal "
            f"(the bar was {bar:.2f}R)")


def algo_exit_why(t, mkt) -> str:
    r, side = t["reason"], t["side"]
    if t["style"] == "neutral":
        if r == "target":
            return f"the position gained {100 * t['tshare']:.0f}% of its credit, the target"
        if r == "stop":
            return f"the loss reached the stop (Rs {t['risk']:,.0f} a lot; the target was {t['target_r']:g} times that)"
        return "held to 15:15 on the expiry day without reaching stop or target"
    dist = abs(t["spot_in"] - t["stop"])
    if r == "target":
        return f"Nifty reached the target {t['target']:,.1f} ({t['target_r']:g} x the stop distance of {dist:.0f} points)"
    if r == "stop":
        return f"Nifty hit the stop {t['stop']:,.1f} ({t['stop_atr']:g} ATR {'below' if side > 0 else 'above'} the entry)"
    if r == "trail":
        return (f"after Nifty went 1.5 stop distances in favour the stop trailed 1 ATR behind the best price; Nifty came "
                f"back to it at {t['spot_out']:,.1f} (the stop started at {t['stop']:,.1f})")
    if r == "premium_stop":
        return "the option's own premium stop was hit (halved for a bought option, doubled for a sold one)"
    last = pd.Timestamp(mkt.ts[int(t["last_i"])])
    return {"intraday": "held to 15:15 without stop or target", "btst": "held to 15:15 the next session",
            "swing": f"held to 15:15 on {last:%a %d %b} without stop or target"}.get(t["style"], r)


def credit_track(start: date, end: date) -> dict:
    """The ranker's six core credit trades on NSE closing chains, held to expiry (ranker.manage)."""
    from optionselling.config import DEFAULT
    from optionselling.pricing import price_chain
    from optionselling.ranker import CORE, Ranker, chain_closes, day_feature_table, real_value, replay_day
    from optionselling.trained import history_bars, load_model_json
    from optionselling.training import chain_history

    if not CHAIN_CSV.exists():
        return {"note": "NSE F&O file not found", "days": []}
    bars = history_bars()
    ev = pd.read_csv(ROOT / "optionselling" / "trained" / "events_history.csv")

    class E:
        def __init__(self, d, imp):
            self.day, self.importance = d, imp
    events = [E(date.fromisoformat(r.day), int(r.importance)) for r in ev.itertuples()]
    table = day_feature_table(bars, events)
    index = {b["day"]: t for t, b in enumerate(bars)}
    last_chain = None
    value_at = real_value(chain_closes(CHAIN_CSV))
    raw = load_model_json("ranker")
    ranker = Ranker.from_dict(raw["model"])
    days = []
    for when, frame in chain_history(CHAIN_CSV, bars, cfg=DEFAULT):
        d = when.date()
        last_chain = d if last_chain is None or d > last_chain else last_chain
        if d < start or d > end:
            continue
        t = index.get(d.isoformat())
        if t is None or table[t] is None:
            continue
        try:
            priced = price_chain(frame, DEFAULT, when)
        except (ValueError, KeyError):
            continue
        rows = replay_day(bars, t, table[t], DEFAULT, CORE, priced=priced, value_at=value_at)
        if not rows:
            continue
        pred = ranker.predict(rows)
        best = int(np.argmax(pred))
        pick = rows[best]["key"] if pred[best] > ranker.min_edge else None
        exp_day = bars[table[t]["_expiry"]]["day"]
        days.append({"day": d.isoformat(), "expiry": exp_day, "pick": pick,
                     "trades": [{"key": r["key"], "expected": fnum(p, 5), "ret": fnum(r["ret"], 5), "pnl": fnum(r["pnl"]),
                                 "capital": fnum(r["capital"], 0), "exit": r["exit"]} for r, p in zip(rows, pred)]})
    for x in days:
        x["complete"] = x["expiry"] <= (last_chain or end).isoformat()
    return {"days": days, "last_chain_day": last_chain.isoformat() if last_chain else None,
            "note": "shipped ranker (trained on data up to 10 Dec 2026, so these months are in its training)"}


def rr_exit(b, family: str = "", reward_risk: float = 2.0):
    from optionselling.multiday_lab import rr_exit as rr
    return rr(b, reward_risk)


MD = LAB / "multiday"
MD_BARS = (0.0, 0.25, 0.5, 1.0)
MD_TARGET = "r_pess"     # the model learns, and the books book, stops that fire during the day


def multiday_section(start: date, end: date) -> dict:
    """Phase 4.6: the walk-forward multi-day model over 2021-2026; model and bar chosen on 2021-2025."""
    from optionselling import multiday_lab as ml
    path = MD / "predicted.parquet"
    if not path.exists():
        return {}
    df = pd.read_parquet(path)
    df = df[np.isfinite(df["p_lgbm"])]
    yr = pd.to_datetime(df["day"]).dt.year
    sel, hold = df[yr <= 2025], df[yr == 2026]
    choices = []
    for col, label in (("p_lgbm", "LightGBM"), ("p_dl", "DL"), ("p_mean", "average of both")):
        for bar in MD_BARS:
            s_ = ml.summary(ml.run_book(sel, col, bar))
            choices.append({"col": col, "label": label, "bar": bar, **{k: fnum(v, 2) for k, v in s_.items()}})
    best = max(choices, key=lambda c: c["net"])
    col, bar = best["col"], best["bar"]

    def per_year(tr):
        out = {}
        for t in tr:
            y = t["day"][:4]
            a = out.setdefault(y, {"year": y, "n": 0, "net": 0.0, "won": 0, "r": 0.0})
            a["n"] += 1
            a["net"] += t["net"]
            a["won"] += t["net"] > 0
            a["r"] += t["r"]
        return [{**a, "net": round(a["net"]), "won": round(100 * a["won"] / a["n"], 1), "avg_r": round(a["r"] / a["n"], 2)}
                for a in sorted(out.values(), key=lambda a: a["year"])]

    rng = np.random.default_rng(3)
    df = df.assign(p_random=rng.random(len(df)))
    gap = df[df["gap_ok"]]
    runs = {
        "main": ("Multi-day model (entries at 09:20, 11:00, 13:00 or the close; stops during the day, moved to cost at +1.5R; one position at a time)", df, dict(col=col, bar=bar)),
        "nobe": ("The same without moving the stop to cost", df, dict(col=col, bar=bar, variant="_pess")),
        "gapcap": ("Only structures that cannot lose more than 2R even on a gap", gap, dict(col=col, bar=bar)),
        "buy": ("Multi-day model, buying strategies only", df, dict(col=col, bar=bar, family="buying")),
        "sell": ("Multi-day model, selling strategies only", df, dict(col=col, bar=bar, family="selling")),
        "free": ("Multi-day model, a new position every close (margin allowing)", df, dict(col=col, bar=bar, one_at_a_time=False)),
        "close": ("The earlier test: stops checked only at a close", df, dict(col=col, bar=bar, variant="")),
        "cost2": ("Stress: costs and slippage doubled", df, dict(col=col, bar=bar, cost_mult=2.0)),
        "noexit": ("Stress: no stop or target, held to expiry", df, dict(col=col, bar=bar, variant="_exp")),
        "random": ("Baseline: a random strategy every time", df, dict(col="p_random", bar=-1.0)),
    }
    for key in ("long_straddle", "long_call", "long_put", "bull_call_spread", "short_straddle", "iron_condor"):
        runs[f"k_{key}"] = (f"Baseline: always {key.replace('_', ' ')}", df, dict(col=col, fixed_key=key))
    books, table = {}, []
    for name, (label, data, kw) in runs.items():
        tr = ml.run_book(data, **kw)
        books[name] = tr
        s_all = ml.summary([t for t in tr if t["day"] < "2026-01-01"])
        s_26 = ml.summary([t for t in tr if t["day"] >= "2026-01-01"])
        s_w = ml.summary([t for t in tr if start.isoformat() <= t["day"] <= end.isoformat()])
        table.append({"key": name, "label": label, "sel": {k: fnum(v, 2) for k, v in s_all.items()},
                      "y2026": {k: fnum(v, 2) for k, v in s_26.items()}, "window": {k: fnum(v, 2) for k, v in s_w.items()},
                      "years": per_year(tr)})
        print(f"  multi-day {name}: {s_all['n']} trades {s_all['net']:,.0f} (2021-25); 2026 {s_26['n']} {s_26['net']:,.0f}",
              flush=True)
    boot = {k: [round(x) for x in ml.bootstrap([t for t in books[k] if t["day"] < "2026-01-01"])] for k in ("main", "buy")}
    gap_share = round(100 * float(df["gap_ok"].mean()), 1)
    win = lambda tr: [t for t in tr if start.isoformat() <= t["day"] <= end.isoformat()]  # noqa: E731
    errs = []
    w = hold[(hold["day"] >= start.isoformat()) & (hold["day"] <= end.isoformat())]
    for k, label in (("p_lgbm", "LightGBM"), ("p_dl", "DL")):
        e = classif(f"Multi-day trade model ({label})", "a registered strategy opened at the close makes money by its exit",
                    (w[MD_TARGET] > 0).astype(float).to_numpy(), w[k].to_numpy(),
                    note="walk-forward: fitted on cases that ended before 1 Jan 2026")
        if e:
            e["r_mae"] = round(float(np.mean(np.abs(np.clip(w[MD_TARGET], -3, 6) - w[k]))), 2)
            errs.append(e)
    imp = json.loads((MD / "importance.json").read_text(encoding="utf-8")) if (MD / "importance.json").exists() else {}
    fam = df.groupby("family")[["r", "r_pess", "r_exp"]].mean().round(3).to_dict("index")
    keys = df.groupby(["key", "family"])[MD_TARGET].agg(["mean", "count"]).reset_index().sort_values("mean", ascending=False)
    return {"model": best["label"], "col": col, "bar": bar, "choices": choices, "table": table, "bootstrap": boot,
            "trades": win(books["main"]), "trades_buy": win(books["buy"]), "errors": errs, "family_r": fam,
            "sessions": int(df["day"].nunique()), "cases": int(len(df)), "first_day": df["day"].min(), "gap_share": gap_share,
            "importance": imp.get("2026"),
            "keys": [{"key": r.key, "family": r.family, "avg_r": round(r.mean, 3), "n": int(r.count)} for r in keys.itertuples()]}


def registered_track(start: date, end: date) -> dict:
    """Every registered strategy (the desk's 61) built each close on NSE's closing chain, held to the weekly expiry
    with a stop and a target at reward : risk 1:2 checked at each close; the ranker's top pick per day."""
    from optionselling.config import DEFAULT
    from optionselling.costs import CostModel
    from optionselling.pricing import price_chain
    from optionselling.ranker import Ranker, chain_closes, day_feature_table, real_value, replay_day
    from optionselling.strategies import FULL_LIBRARY, build
    from optionselling.trained import history_bars, load_model_json
    from optionselling.training import chain_history

    if not CHAIN_CSV.exists():
        return {"days": [], "totals": []}
    bars = history_bars()
    ev = pd.read_csv(ROOT / "optionselling" / "trained" / "events_history.csv")

    class E:
        def __init__(self, d, imp):
            self.day, self.importance = d, imp
    table = day_feature_table(bars, [E(date.fromisoformat(r.day), int(r.importance)) for r in ev.itertuples()])
    index = {b["day"]: t for t, b in enumerate(bars)}
    value_at = real_value(chain_closes(CHAIN_CSV))
    ranker = Ranker.from_dict(load_model_json("ranker")["model"])
    costs = CostModel.from_settings(DEFAULT)
    days_all = [date.fromisoformat(b["day"]) for b in bars]
    keys = list(FULL_LIBRARY)
    out, last_chain = [], None
    for when, frame in chain_history(CHAIN_CSV, bars, cfg=DEFAULT):
        d = when.date()
        last_chain = d if last_chain is None or d > last_chain else last_chain
        if d < start or d > end:
            continue
        t = index.get(d.isoformat())
        if t is None or table[t] is None:
            continue
        try:
            priced = price_chain(frame, DEFAULT, when)
        except (ValueError, KeyError):
            continue
        e = table[t]["_expiry"]
        expiry = days_all[e]
        rows = replay_day(bars, t, table[t], DEFAULT, keys, priced=priced, value_at=value_at)
        if not rows:
            continue
        pred = dict(zip([r["key"] for r in rows], ranker.predict(rows)))
        path = [(days_all[j], float(bars[j]["close"]), float(bars[j]["vix_close"])) for j in range(t + 1, e + 1)]
        trades = []
        for key in keys:
            tpl = FULL_LIBRARY[key]
            try:
                b = build(tpl, priced, expiry, cfg=DEFAULT)
            except (ValueError, KeyError):
                continue
            lv = rr_exit(b, tpl.family)
            if lv is None or key not in pred:
                continue
            loss, tgt = lv
            trip = costs.round_trip(b.legs, b.multiple)
            res, why, held = None, "expiry", len(path)
            for j, (day, spot, vix) in enumerate(path, start=1):
                v = value_at(b, day, spot, vix, None)
                if v is None:
                    continue
                gross = v
                if day >= expiry:
                    res, why, held = gross, "expiry", j
                    break
                if gross <= -loss:
                    res, why, held = gross, "stop", j
                    break
                if gross >= tgt:
                    res, why, held = gross, "target", j
                    break
                res = gross
            if res is None:
                continue
            trades.append({"key": key, "family": tpl.family, "expected": fnum(pred[key], 5), "risk": fnum(loss, 0),
                           "target": fnum(tgt, 0), "pnl": fnum(res - trip, 0), "costs": fnum(trip, 0), "exit": why,
                           "sessions": held, "legs": len(b.legs)})
        if not trades:
            continue
        pick = max(trades, key=lambda x: x["expected"])["key"]
        out.append({"day": d.isoformat(), "expiry": expiry.isoformat(), "pick": pick,
                    "complete": expiry <= (last_chain or end), "trades": trades})
    tot = {}
    for day in out:
        for x in day["trades"]:
            a = tot.setdefault(x["key"], {"key": x["key"], "family": x["family"], "n": 0, "net": 0.0, "won": 0})
            a["n"] += 1
            a["net"] += x["pnl"]
            a["won"] += x["pnl"] > 0
    return {"days": out, "totals": sorted(tot.values(), key=lambda a: -a["net"])}


def auc(y, p):
    from sklearn.metrics import roc_auc_score
    m = np.isfinite(y) & np.isfinite(p)
    return float(roc_auc_score(y[m], p[m])) if m.sum() > 10 and len(np.unique(y[m])) == 2 else None


def classif(name, what, y, p, threshold=0.5, note="", top=True):
    """top: error of the signals the model rates highest (its top 10%), against a random pick's error (the models
    that only rank, never past 0.5); otherwise the error at `threshold` against always saying the commoner answer."""
    y, p = np.asarray(y, float), np.asarray(p, float)
    m = np.isfinite(y) & np.isfinite(p)
    y, p = y[m], p[m]
    if not len(y):
        return None
    err = float(np.mean((p > threshold) != (y > 0.5)))
    base = float(np.mean(y))
    best = p >= np.quantile(p, 0.9)
    hit = float(np.mean(y[best]))
    if top:
        err_pct, base_pct, kind = 100 * (1 - hit), 100 * (1 - base), "wrong among its top-10% signals"
        basis = "a random signal"
    else:
        err_pct, base_pct, kind = 100 * err, 100 * min(base, 1 - base), "wrong calls at 0.5"
        basis = "always the commoner answer"
    return {"model": name, "what": what, "n": int(len(y)), "error_pct": round(err_pct, 1), "error_kind": kind,
            "baseline_error_pct": round(base_pct, 1), "baseline": basis, "auc": fnum(auc(y, p), 3),
            "hit_rate_top10_pct": round(100 * hit, 1), "base_rate_pct": round(100 * base, 1),
            "note": note}


def model_errors(start: date, end: date, rule_df: pd.DataFrame, est_df: pd.DataFrame, credit: dict) -> list[dict]:
    out = []
    lo, hi = pd.Timestamp(start), pd.Timestamp(end) + pd.Timedelta(days=1)
    # signal models
    lab = pd.read_parquet(MODEL / "labels.parquet")
    for kind, path in (("LightGBM", MODEL / "signal_lgbm" / "oos_lgbm.parquet"), ("DL", MODEL / "signal_dl" / "oos_dl.parquet")):
        p = pd.read_parquet(path)
        m = (p.index >= lo) & (p.index < hi)
        for col, what in (("long_win", "Nifty rises 2 ATR before falling 1"), ("short_win", "Nifty falls 2 ATR before rising 1")):
            r = classif(f"Signal model ({kind}), {col.replace('_win', '')}", what, lab[col].to_numpy()[m], p[col].to_numpy()[m],
                        note="out of sample: trained on years before 2026")
            if r:
                out.append(r)
    # trade filter
    fd = pd.read_parquet(DOWNLOADS / "algo_filter" / "filter_dataset.parquet")
    for kind, path in (("LightGBM", MODEL / "filter" / "oos_lgbm.parquet"), ("DL", MODEL / "filter" / "oos_dl.parquet")):
        p = pd.read_parquet(path)
        m = (p.index >= lo) & (p.index < hi)
        r = classif(f"Trade filter ({kind})", "a rule's signal wins (2 ATR in favour before 1 against)",
                    fd["win"].to_numpy()[m], p["win"].to_numpy()[m], note="out of sample: trained on years before 2026")
        if r:
            out.append(r)
    # exit model
    ed = pd.read_parquet(MODEL / "exit" / "exit_dataset.parquet", columns=["meta_hold"])
    for kind, path in (("LightGBM", MODEL / "exit" / "oos_lgbm.parquet"), ("DL", MODEL / "exit" / "oos_dl.parquet")):
        p = pd.read_parquet(path)
        m = (p.index >= lo) & (p.index < hi)
        r = classif(f"Exit model ({kind})", "holding the open trade beats closing it now",
                    ed["meta_hold"].to_numpy()[m], p["hold"].to_numpy()[m], note="out of sample; not used by the algo",
                    top=False)
        if r:
            out.append(r)
    # option price estimator: same trades, estimated vs recorded prices
    j = est_df.merge(rule_df[["entry_ts", "rule", "prem_in", "prem_out", "net"]], on=["entry_ts", "rule"], suffixes=("_est", ""))
    if len(j):
        e_in = (j["prem_in_est"] / j["prem_in"] - 1).abs()
        e_out = (j["prem_out_est"] / j["prem_out"] - 1).abs()
        out.append({"model": "Option price estimator", "what": "option premium at entry and exit vs the recorded candle",
                    "n": int(len(j)), "error_pct": round(100 * float(pd.concat([e_in, e_out]).median()), 1),
                    "error_kind": "median absolute % error", "p90_error_pct": round(100 * float(pd.concat([e_in, e_out]).quantile(0.9)), 1),
                    "pnl_est": fnum(j["net_est"].sum(), 0), "pnl_real": fnum(j["net"].sum(), 0),
                    "note": "used for backtests before Apr 2025 and minutes without a recorded candle"})
    # rules
    for name, g in rule_df.groupby("rule"):
        out.append({"model": f"Rule: {name}", "what": "the trade makes money after costs", "n": int(len(g)),
                    "error_pct": round(100 * float((g["net"] <= 0).mean()), 1), "error_kind": "losing trades",
                    "net": fnum(g["net"].sum(), 0), "stops_pct": round(100 * float((g["reason"] == "stop").mean()), 1),
                    "note": "1 lot each, recorded option prices, costs and slippage"})
    # ranker
    done = [d for d in credit.get("days", []) if d["complete"] and d["pick"]]
    if done:
        picked = [next(t for t in d["trades"] if t["key"] == d["pick"]) for d in done]
        wrong = [t["ret"] <= 0 for t in picked]
        mae = np.mean([abs(t["expected"] - t["ret"]) for t in picked])
        out.append({"model": "Strategy ranker (credit trades)", "what": "its pick makes money (it expected a profit)",
                    "n": len(picked), "error_pct": round(100 * float(np.mean(wrong)), 1), "error_kind": "picks that lost",
                    "mae_pct_points": round(100 * float(mae), 2),
                    "note": "in sample: the shipped ranker was trained on data that includes these months"})
    return out


def desk_model_errors(start: date, end: date, db: Path | None) -> list[dict]:
    """The desk's daily models, from the server's saved forecasts (walk-forward replay) and opening scores."""
    out = []
    if db is None or not db.exists():
        return out
    from optionselling import track_record as tr
    from optionselling.telemetry import TelemetryStore
    s = TelemetryStore(str(db))
    rows = [r for r in tr.load(s.conn) if start.isoformat() <= r["day"] <= end.isoformat() and r["source"] == "replay"]
    sc = tr.score_rows(rows, s.daily_bars())
    gaps = [x["gap"] for x in sc if x.get("gap") and x["gap"].get("actual") is not None]
    if gaps:
        miss = [not g["in90"] for g in gaps]
        out.append({"model": "Gap model", "what": "next open inside its 90% range", "n": len(gaps),
                    "error_pct": round(100 * float(np.mean(miss)), 1), "error_kind": "opens outside the 90% range (10% expected)",
                    "mae_pct_points": round(float(np.median([abs(g["actual"] - g["mid"]) for g in gaps])), 3),
                    "note": "walk-forward replay; settings fitted on the full history"})
    vols = [x["volatility"] for x in sc if x.get("volatility") and x["volatility"].get("realized") is not None]
    if vols:
        e = [abs(v["forecast"] - v["realized"]) / v["realized"] for v in vols if v["realized"] > 0]
        base = [abs(v["base"] - v["realized"]) / v["realized"] for v in vols if v["realized"] > 0]
        out.append({"model": "Volatility model", "what": "volatility to expiry vs what Nifty realised", "n": len(e),
                    "error_pct": round(100 * float(np.median(e)), 1), "error_kind": "median absolute % error",
                    "baseline_error_pct": round(100 * float(np.median(base)), 1),
                    "inside_band_pct": round(100 * float(np.mean([v["inside"] for v in vols])), 1),
                    "note": "baseline: the last 20 sessions' realised volatility"})
    falls = [x["fall"] for x in sc if x.get("fall") and x["fall"].get("actual") is not None]
    if falls and "in80" in falls[0]:
        out.append({"model": "Fall model", "what": "VIX change after a fall inside its range", "n": len(falls),
                    "error_pct": round(100 * float(np.mean([not f["in80"] for f in falls])), 1),
                    "error_kind": "outside the 80% range", "note": "walk-forward replay"})
    try:
        op = s.conn.execute("SELECT open_date, mae_model, mae_prev_close, mape_model FROM opening_scores WHERE open_date >= ? "
                            "AND open_date <= ?", (start.isoformat(), end.isoformat())).fetchall()
    except Exception:
        op = []
    if op:
        mape = float(np.nanmean([r["mape_model"] for r in op if r["mape_model"] is not None]))
        out.append({"model": "Opening price model", "what": "each option's 09:15 price", "n": len(op),
                    "error_pct": round(100 * mape if mape < 1 else mape, 1),
                    "error_kind": "mean absolute % error",
                    "baseline_mae": fnum(np.nanmean([r["mae_prev_close"] for r in op if r["mae_prev_close"] is not None])),
                    "model_mae": fnum(np.nanmean([r["mae_model"] for r in op if r["mae_model"] is not None])),
                    "note": "live runs only (the model started in Dec 2026)"})
    return out


def jsonable(x):
    if isinstance(x, dict):
        return {k: jsonable(v) for k, v in x.items()}
    if isinstance(x, (list, tuple)):
        return [jsonable(v) for v in x]
    if isinstance(x, (pd.Timestamp, datetime)):
        return x.isoformat(timespec="minutes")
    if isinstance(x, date):
        return x.isoformat()
    if isinstance(x, (np.integer,)):
        return int(x)
    if isinstance(x, (np.floating, float)):
        return fnum(x, 4)
    if isinstance(x, np.bool_):
        return bool(x)
    return x


TRADE_KEYS = ["rule", "style", "trade", "side", "signal_ts", "entry_ts", "exit_ts", "reason", "expiry", "strike", "kind",
              "spot_in", "spot_out", "prem_in", "prem_out", "stop", "target", "atr", "stop_atr", "target_r", "delta",
              "variant", "entry_why", "exit_why", "why_values", "real_share", "days_left", "net", "gross", "costs",
              "mfe", "mae", "mfe_unit", "mae_unit", "mfe_prem", "mae_prem", "mfe_ts", "mae_ts", "spot_best", "spot_worst",
              "risk"]


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--start", default="2026-08-10")
    ap.add_argument("--end", default="2026-12-11")
    ap.add_argument("--server-db", type=Path, default=None, help="a copy of the desk server's database (desk models)")
    ap.add_argument("--out", type=Path, default=LAB / "test_report.json")
    args = ap.parse_args()
    start, end = date.fromisoformat(args.start), date.fromisoformat(args.end)
    t0 = time.time()
    lab = load_lab()
    print(f"lab loaded {time.time() - t0:.0f}s", flush=True)
    playbook = json.loads((ROOT / "optionselling" / "trained" / "algo_playbook.json").read_text(encoding="utf-8"))
    trades, est = rule_trades(lab, start, end, playbook)
    events = load_events(date(2025, 1, 1), end)
    limits = RiskLimits()
    charges = lab.real_setup.charges
    algo = algo_book(lab, start, end, events, limits, charges)
    print(f"algo: {len(algo['trades'])} trades, net {sum(t['book_net'] for t in algo['trades']):,.0f} "
          f"{time.time() - t0:.0f}s", flush=True)
    credit = credit_track(start, end)
    registered = registered_track(start, end)
    multiday = multiday_section(start, end)
    print(f"registered strategies: {len(registered['days'])} days {time.time() - t0:.0f}s", flush=True)
    print(f"credit days {len(credit['days'])} {time.time() - t0:.0f}s", flush=True)
    sessions = sorted({d for d in lab.mkt.days if start <= d <= end})
    errors = multiday.get("errors", []) + algo["errors"] + model_errors(start, end, trades, est, credit) + desk_model_errors(start, end, args.server_db)
    ev_days = {}
    for e in events:
        if start <= e.at.date() <= end and e.importance >= 3:
            ev_days.setdefault(e.at.date().isoformat(), []).append(f"{e.at:%H:%M} {e.title[:80]}")
    nifty = lab.mkt.f[["open", "high", "low", "close"]]
    daily = nifty.groupby(nifty.index.normalize()).agg(open=("open", "first"), high=("high", "max"), low=("low", "min"),
                                                       close=("close", "last"))
    report = {
        "built": datetime.now().isoformat(timespec="minutes"), "start": start, "end": end,
        "sessions": [d.isoformat() for d in sessions],
        "limits": limits.to_dict(),
        "nifty": {d.date().isoformat(): {k: fnum(v, 1) for k, v in r.items()} for d, r in daily.iterrows()
                  if start <= d.date() <= end},
        "events": ev_days,
        "book": algo["trades"],
        "book_zero": algo["trades_zero"],
        "book_free": algo["trades_free"],
        "book_buy": algo["trades_buy"],
        "registered": registered,
        "multiday": multiday,
        "signals_by_day": algo["signals"],
        "design": algo["design"],
        "rule_trades": [{k: t.get(k) for k in TRADE_KEYS} for t in trades.to_dict("records")],
        "playbook": [{k: s[k] for k in ("name", "style", "trade", "stop_atr", "target_r", "trail_after_r", "trail_atr",
                                        "hold_days", "expected_r", "passed", "reasons")} for s in playbook["sources"]],
        "credit": credit,
        "errors": errors,
        "recorded_until": "2026-12-08",
    }
    args.out.write_text(json.dumps(jsonable(report)), encoding="utf-8")
    print(f"wrote {args.out} ({args.out.stat().st_size / 1e6:.2f} MB) {time.time() - t0:.0f}s", flush=True)


if __name__ == "__main__":
    main()
