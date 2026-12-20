"""Train the models on the real Nifty history and save them in optionselling/trained/.

    python -m optionselling.cli train volatility      # one model
    python -m optionselling.cli train all             # every model that trains on the daily history

The history is the shipped CSV (optionselling/trained/nifty_vix_daily.csv) unless --db names a store whose
daily_bars should be used instead. Each trainer fits on all the history, validates walk-forward (refit on
data up to each day, score the next days, never look ahead) against a simple baseline, prints what it learnt
and writes one JSON file: what the model is, the history it saw, its fitted numbers and its scores.
"""
from __future__ import annotations

import hashlib
import json
import math
from datetime import datetime, timezone

import numpy as np

from .trained import HISTORY_CSV, model_path, save_model_json


def history_info(bars) -> dict:
    info = {"first_day": bars[0]["day"], "last_day": bars[-1]["day"], "days": len(bars),
            "days_with_vix": sum(1 for b in bars if b.get("vix_close") not in (None, "")),
            "source": "optionselling/trained/nifty_vix_daily.csv"}
    if HISTORY_CSV.exists():
        info["csv_sha256"] = hashlib.sha256(HISTORY_CSV.read_bytes()).hexdigest()[:16]
    return info


def _stamp() -> str:
    return datetime.now(timezone.utc).replace(microsecond=0).isoformat()


def _periods(n: int, start: int, count: int) -> list[tuple[int, int]]:
    """`count` consecutive test periods (index ranges) covering start..n."""
    edges = np.linspace(start, n, count + 1).astype(int)
    return [(int(a), int(b)) for a, b in zip(edges[:-1], edges[1:])]


# --------------------------------------------------------------------------------------------
# Volatility forecasters (step 6)
# --------------------------------------------------------------------------------------------


def train_volatility(bars, say=print, start: int = 1000, refit_every: int = 60, periods: int = 3) -> dict:
    from .volatility import FORECASTERS, GJRGARCHForecaster, HARRVForecaster, walk_forward_validation

    if len(bars) < start + 250:
        raise ValueError(f"need at least {start + 250} daily bars, have {len(bars)}")
    say(f"Fitting HAR-RV and GJR-GARCH on {len(bars)} days ({bars[0]['day']} to {bars[-1]['day']}) ...")
    har = HARRVForecaster().fit(bars)
    garch = GJRGARCHForecaster().fit(bars)
    g = garch.to_dict()
    say(f"  GJR-GARCH: omega {g['omega']:.3g}, alpha {g['alpha']:.4f} (any shock), lean {g['lean']:.4f} (extra for "
        f"falls), beta {g['beta']:.4f} (memory)")
    say(f"    persistence {g['persistence']:.4f}: a shock halves in {g['half_life_sessions']:.0f} sessions; "
        f"long-run volatility {g['long_run_vol'] * 100:.1f}% a year")
    h = har.to_dict()
    say("  HAR-RV next-day variance = " + " + ".join(f"{c:.3g} x {n}" for c, n in zip(h["coef"], h["coef_names"])))
    validation = {}
    for name in ("har_rv", "gjr_garch"):
        say(f"Walk-forward validation of {name}: train on the first {start} days, then refit every {refit_every} "
            f"days and forecast each next day ({len(bars) - start - 1} forecasts) ...")
        overall = walk_forward_validation(bars, FORECASTERS[name], start=start, refit_every=refit_every)
        by_period = []
        for a, b in _periods(len(bars), start, periods):
            res = walk_forward_validation(bars[:b], FORECASTERS[name], start=a, refit_every=refit_every)
            by_period.append({"first": bars[a]["day"], "last": bars[b - 1]["day"], **_rounded(res)})
        validation[name] = {"overall": _rounded(overall), "by_period": by_period}
        say(f"  QLIKE {overall['qlike_model']:.4f} vs baseline (20-day realised) {overall['qlike_baseline']:.4f}: "
            f"{overall['improvement_pct']:+.2f}% ({'beats' if overall['beats_baseline'] else 'does NOT beat'} the baseline)")
        for p in by_period:
            say(f"    {p['first']} to {p['last']}: {p['improvement_pct']:+.2f}%")
    now = {"next_day": garch.forecast(1), "five_sessions": garch.forecast(5), "twenty_sessions": garch.forecast(20),
           "har_next_day": har.forecast(1), "vix_close": bars[-1].get("vix_close")}
    say(f"Forecast after {bars[-1]['day']}: GJR-GARCH next day {now['next_day'] * 100:.2f}%, 5 sessions "
        f"{now['five_sessions'] * 100:.2f}%, 20 sessions {now['twenty_sessions'] * 100:.2f}%; HAR-RV next day "
        f"{now['har_next_day'] * 100:.2f}% (VIX {now['vix_close']})")
    return {
        "kind": "volatility", "version": 1, "trained_at": _stamp(), "history": history_info(bars),
        "har_rv": h, "gjr_garch": g,
        "validation": {"method": "walk-forward, next-day variance, QLIKE (lower is better) against the 20-day "
                                 "realised variance; improvement_pct > 0 means better than the baseline",
                       "start_index": start, "refit_every": refit_every, **validation},
        "forecast_at_end": now,
        "use": "the desk uses these parameters on the stored Nifty history, rolled forward to the last day "
               "(volatility.trained_forecaster); a fresh fit only for other histories",
    }


def _rounded(res: dict) -> dict:
    return {k: (round(v, 6) if isinstance(v, float) else v) for k, v in res.items()}


# --------------------------------------------------------------------------------------------
# Regime model (step 8)
# --------------------------------------------------------------------------------------------


def _forward_vol(bars, horizon: int = 5) -> dict[str, float]:
    """{day: annualised close-to-close volatility of the next `horizon` sessions} (the thing a regime should tell)."""
    closes = np.array([float(b["close"]) for b in bars])
    r = np.diff(np.log(closes))
    out = {}
    for i in range(len(bars) - horizon):
        nxt = r[i:i + horizon]
        out[bars[i]["day"]] = float(np.sqrt(np.mean(nxt * nxt) * 252.0))
    return out


def _label_report(labels: dict[str, str], fwd: dict[str, float]) -> dict:
    """Share of days, mean next-5-session volatility per label, and the share of its variance the labels explain."""
    days = [d for d in labels if d in fwd]
    y = np.array([fwd[d] for d in days])
    lab = np.array([labels[d] for d in days])
    groups = {}
    between = 0.0
    for name in ("calm", "trending", "stressed"):
        sel = lab == name
        if sel.any():
            groups[name] = {"share": round(float(sel.mean()), 4), "next5_vol": round(float(y[sel].mean()), 4)}
            between += sel.sum() * (y[sel].mean() - y.mean()) ** 2
    top = y >= np.quantile(y, 0.9)
    return {"days": len(days), "by_label": groups,
            "explained_share": round(float(between / max(((y - y.mean()) ** 2).sum(), 1e-18)), 4),
            "stressed_before_wildest_tenth": round(float((lab[top] == "stressed").mean()), 4)}


def _episodes(days: list[str], labels: list[str], name: str = "stressed", min_days: int = 10) -> list[dict]:
    out, start = [], None
    for i, lab in enumerate(labels + [None]):
        if lab == name and start is None:
            start = i
        elif lab != name and start is not None:
            if i - start >= min_days:
                out.append({"first": days[start], "last": days[i - 1], "sessions": i - start})
            start = None
    return out


def train_regime(bars, say=print, warmup: int = 750, refit_every: int = 500) -> dict:
    from .regime import FEATURE_NAMES, HiddenMarkovModel, regime_observations
    from .volatility import rule_regime

    days, X = regime_observations(bars)
    if len(X) < warmup + 250:
        raise ValueError(f"need at least {warmup + 250} days of observations, have {len(X)}")
    say(f"Fitting the 3-state hidden Markov model on {len(X)} days ({days[0]} to {days[-1]}); observations: "
        f"{', '.join(FEATURE_NAMES)} ...")
    model = HiddenMarkovModel(seed=0).fit(X)
    desc = model.describe()
    for name, st in desc["states"].items():
        m = st["means"]
        stay = st["stay_probability"]
        say(f"  {name:<14} trend {m['abs_trend']:.2f} sd, volatility {math.exp(m['log_volatility'] / 2) * 100:.1f}%, "
            f"VIX {m['vix']:.1f}; stays {stay:.3f} a day (about {1 / max(1 - stay, 1e-9):.0f} sessions)")
    if model.trend_split is not None:
        say(f"  The two quieter states differ in volatility, not trend: trending is taken from the day's own 5-day "
            f"move (at least {model.trend_split:.1f} sd), stressed from the model.")
    say(f"Walk-forward: fit on the first {warmup} days, refit every {refit_every}, call each day from data up to its "
        f"close ...")
    calls, fitted = {}, None
    for i in range(warmup, len(days)):
        if fitted is None or (i - warmup) % refit_every == 0:
            fitted = HiddenMarkovModel(seed=0).fit(X[: i + 1])
            say(f"  refit on {i + 1} days (to {days[i]})")
        probs = fitted.regime_probabilities(fitted.filter(X[max(0, i - 400): i + 1]), X[max(0, i - 400): i + 1])[-1]
        calls[days[i]] = max(probs, key=probs.get)
    fwd = _forward_vol(bars)
    rules = rule_regime(bars)
    model_rep = _label_report(calls, fwd)
    rules_rep = _label_report({d: rules[d] for d in calls if d in rules}, fwd)
    for title, rep in (("model", model_rep), ("rules", rules_rep)):
        groups = ", ".join(f"{k} {v['share']:.0%} of days -> next 5 sessions {v['next5_vol'] * 100:.1f}%"
                           for k, v in rep["by_label"].items())
        say(f"  {title}: {groups}")
        say(f"    explains {rep['explained_share']:.1%} of the next-5-session volatility; flagged stressed before "
            f"{rep['stressed_before_wildest_tenth']:.0%} of the wildest tenth of weeks")
    full = [max(p, key=p.get) for p in model.calls(X)]
    episodes = _episodes(days, full)
    say("Stressed spells (filtered with the final model, at least 10 sessions): " +
        "; ".join(f"{e['first']} to {e['last']} ({e['sessions']})" for e in episodes))
    last = model.calls(X)[-1]
    say(f"Regime after {days[-1]}: " + ", ".join(f"{k} {v:.0%}" for k, v in last.items()))
    return {
        "kind": "regime", "version": 1, "trained_at": _stamp(), "history": history_info(bars),
        "model": model.to_dict(), "states": desc["states"], "trend_split": model.trend_split,
        "validation": {"method": "walk-forward: each day's regime from a model fitted on data up to that day; "
                                 "scored by how well it separates the realised volatility of the next 5 sessions "
                                 "(explained_share), against the rule-based tags",
                       "warmup": warmup, "refit_every": refit_every, "model": model_rep, "rules": rules_rep,
                       "beats_rules": model_rep["explained_share"] > rules_rep["explained_share"]},
        "stressed_spells": episodes,
        "regime_at_end": {"day": days[-1], "probabilities": last},
        "use": "the desk filters the stored Nifty history with these parameters (regime.trained_regime_model) "
               "in the regime view, the picker, the trade generator and the overnight planner",
    }


# --------------------------------------------------------------------------------------------
# Fall-response table (step 7)
# --------------------------------------------------------------------------------------------


def _pinball(y: float, q: dict) -> float:
    from .fall_response import QUANTILES, _qkey

    total = 0.0
    for level in QUANTILES:
        pred = q.get(_qkey(level))
        if pred is None or not math.isfinite(pred):
            return math.nan
        total += max(level * (y - pred), (level - 1) * (y - pred))
    return total / len(QUANTILES)


def model_regimes(bars) -> dict[str, str]:
    """{day: regime} from the trained regime model filtered over `bars` (each day from data up to it)."""
    from .regime import regime_observations, trained_regime_model

    model = trained_regime_model(bars)
    if model is None:
        return {}
    days, X = regime_observations(bars)
    return {d: max(p, key=p.get) for d, p in zip(days, model.calls(X))}


def train_fall(bars, say=print, split_day: str = "2019-01-01") -> dict:
    from .fall_response import (ALL, BAND_LABELS, NO_FALL, FallResponseTable, _qkey, fall_events,
                                stability_report)

    regimes = model_regimes(bars)
    source = "the trained regime model" if regimes else "the rule-based tags"
    say(f"Fall study on {len(bars)} days with regimes from {source} (the regime at the previous close) ...")
    table = FallResponseTable.from_bars(bars, regimes or None)
    table.meta["regimes"] = "model" if regimes else "rules"
    say(f"  {table.meta['falls']} sessions fell 0.5% or more out of {table.meta['sessions']}")
    say("  after a fall of ...   count   VIX next session (median, 10%..90%)   volatility next session / 5 sessions vs "
        "the 20 before")
    for label in BAND_LABELS + (NO_FALL,):
        cell = table.study[ALL][label]
        v, m1, m5 = cell["vix_change"], cell["vol_multiple_1"], cell["vol_multiple_5"]
        if v.get("count"):
            say(f"  {label:<20} {v['count']:>6}   {v['q50']:+.2f} ({v['q10']:+.2f}..{v['q90']:+.2f})"
                f"{'':>17}x{m1['q50']:.2f} / x{m5['q50']:.2f}")
    for regime in ("calm", "trending", "stressed"):
        cell = table.study.get(regime, {}).get(BAND_LABELS[1], {})
        v = cell.get("vix_change", {})
        if v.get("count"):
            say(f"  falls of 1-2% starting {regime:<9}: {v['count']:>4}, VIX next session {v['q50']:+.2f}, "
                f"volatility x{cell['vol_multiple_1']['q50']:.2f}")
    # Out of sample: the table from the days before split_day, scored on the falls from split_day on.
    cut = next(i for i, b in enumerate(bars) if b["day"] >= split_day)
    train_table = FallResponseTable.from_bars(bars[:cut], regimes or None)
    ev = fall_events(bars, regimes or None)
    payoffs = ("vix_change", "vol_multiple_1", "vol_multiple_5")
    scores = {p: {"inside_10_90": [], "pinball": [], "pinball_baseline": []} for p in payoffs}
    base = train_table.study[ALL]
    for i, day in enumerate(ev.days):
        if day < split_day or ev.move_pct[i] > -0.5:
            continue
        hit = train_table.lookup(float(ev.move_pct[i]), ev.regime[i])
        for p in payoffs:
            y = float(ev.payoffs[p][i])
            q = hit.vix_change if p == "vix_change" else (hit.vol_multiple or {}).get(int(p[-1]))
            if not math.isfinite(y) or not q:
                continue
            # baseline: what usually follows any session (no knowledge of the fall), same quantiles
            ref = {_qkey(level): base[NO_FALL][p].get(_qkey(level)) for level in (0.1, 0.25, 0.5, 0.75, 0.9)}
            scores[p]["inside_10_90"].append(q[_qkey(0.1)] <= y <= q[_qkey(0.9)])
            scores[p]["pinball"].append(_pinball(y, q))
            scores[p]["pinball_baseline"].append(_pinball(y, ref))
    oos = {}
    for p, s in scores.items():
        if not s["pinball"]:
            continue
        pb, pr = float(np.nanmean(s["pinball"])), float(np.nanmean(s["pinball_baseline"]))
        oos[p] = {"falls": len(s["pinball"]), "inside_10_90": round(float(np.mean(s["inside_10_90"])), 4),
                  "pinball": round(pb, 5), "pinball_baseline": round(pr, 5),
                  "improvement_pct": round((pr - pb) / pr * 100.0, 2)}
        say(f"  out of sample ({split_day} on, {oos[p]['falls']} falls) {p}: {oos[p]['inside_10_90']:.0%} inside the "
            f"10%..90% range (aim 80%); quantile loss {oos[p]['improvement_pct']:+.1f}% vs 'what follows any day'")
    stab = stability_report(bars, periods=3, regimes=regimes or None)
    say(f"  stable across 3 periods: {'yes' if stab['stable'] else 'no'}"
        + ("" if stab["stable"] else " (" + "; ".join(stab["reasons"]) + ")"))
    payload = {"kind": "fall_response_model", "version": 1, "trained_at": _stamp(), "history": history_info(bars),
               "table": table.to_dict(),
               "validation": {"method": f"table built on days before {split_day}, scored on every fall of 0.5% or "
                                        "more after it: share inside the table's 10%..90% range and the quantile "
                                        "(pinball) loss against what follows any session",
                              "out_of_sample": oos,
                              "stability": {"stable": stab["stable"], "reasons": stab["reasons"],
                                            "checks": stab.get("checks")}},
               "use": "the desk reads this table on the stored Nifty history (fall_response.fall_table_cached): "
                      "the evaluator's fall check and the exit manager's fall rule"}
    return payload


# --------------------------------------------------------------------------------------------
# Overnight gap model (steps 14 and 23)
# --------------------------------------------------------------------------------------------

_GAP_Q = (0.1, 0.25, 0.5, 0.75, 0.9)


def _gap_scores(y: float, sample: np.ndarray) -> tuple[float, bool, float]:
    """(quantile loss, inside the 10-90% range, predicted chance of a move beyond 0.5%) for one night."""
    qs = np.quantile(sample, _GAP_Q)
    loss = float(np.mean([max(q * (y - p), (q - 1) * (y - p)) for q, p in zip(_GAP_Q, qs)]))
    return loss, bool(qs[0] <= y <= qs[-1]), float(np.mean(np.abs(sample) >= 0.005))


def train_gap(bars, say=print, split_day: str = "2021-01-01", recent: int = 1250) -> dict:
    from .carry import GAP_HISTORY_START, GapModel, close_strength, strength_bin

    used = [b for b in bars if b["day"] >= GAP_HISTORY_START]
    say(f"Overnight gaps from {used[0]['day']} (index opens before 2011 are mostly the previous close, so they are "
        f"left out); {len(used) - 1} nights")
    from .trained import history_cues, history_events

    regimes = model_regimes(bars)
    events = history_events()
    cues = history_cues([b["day"] for b in used])
    model = GapModel().fit(used, regimes or None, events=events, cues=cues)
    for rec, cur in zip(model.records, used[1:]):
        rec["day"] = cur["day"]
    n_event = sum(r["event"] for r in model.records)
    say(f"  {len(events)} scheduled events (FOMC, RBI, Budget, elections): {n_event} nights before an open they can move "
        f"(FOMC after the close, election counting before the open; RBI and Budget come inside the session); "
        f"US close cue on {sum(r['cue'] is not None for r in model.records)} nights")
    gaps = model.all_gaps(calibrate=False) * 100
    say(f"  gap (open vs previous close): sd {gaps.std():.2f}%, 10%..90% {np.quantile(gaps, 0.1):+.2f}%.."
        f"{np.quantile(gaps, 0.9):+.2f}%, beyond 0.5% on {np.mean(np.abs(gaps) >= 0.5):.0%} of nights, beyond 1% on "
        f"{np.mean(np.abs(gaps) >= 1):.0%}")
    buckets = {}
    for key in ("regime", "strength", "long_break"):
        for value in sorted({r[key] for r in model.records}, key=str):
            g = np.array([r["gap"] for r in model.records if r[key] == value]) * 100
            buckets[f"{key}={value}"] = {"nights": len(g), "mean": round(float(g.mean()), 4), "sd": round(float(g.std()), 4),
                                         "beyond_half_pct": round(float(np.mean(np.abs(g) >= 0.5)), 4)}
            b = buckets[f"{key}={value}"]
            say(f"  {key} {str(value):<9} {b['nights']:>5} nights: mean {b['mean']:+.3f}%, sd {b['sd']:.2f}%, beyond 0.5% "
                f"{b['beyond_half_pct']:.0%}")
    # Out of sample: records before split_day, scored on each night from split_day.
    train_recs = [r for r in model.records if r["day"] < split_day]
    test = [(r, prev) for r, prev in zip(model.records, used) if r["day"] >= split_day]
    past = GapModel()
    past.records = train_recs
    recent_past = GapModel(recent=recent)   # rolling: each night sees the `recent` nights before it
    everything = np.array([r["gap"] for r in train_recs])
    s = {"all_past_gaps": [], "conditioned": [], "conditioned_vix_scaled": [], "recent_conditioned_vix_scaled": []}
    inside = {k: [] for k in s}
    big_pred = {k: [] for k in s}
    big_true = []
    for rec, prev in test:
        cond = {"regime": rec["regime"], "strength": strength_bin(close_strength(prev)), "event": False,
                "long_break": rec["long_break"]}
        cand = {"all_past_gaps": everything,
                "conditioned": past.conditional_records(regime_first=True, **cond)[0],
                "conditioned_vix_scaled": past.scaled_sample(prev.get("vix_close"), calibrate=False, regime_first=True, **cond)[0]}
        cand["conditioned"] = np.array([r["gap"] for r in cand["conditioned"]])
        recent_past.records = [r for r in model.records if r["day"] < rec["day"]]
        cand["recent_conditioned_vix_scaled"] = recent_past.scaled_sample(prev.get("vix_close"), calibrate=False, regime_first=True,
                                                                          **cond)[0]
        big_true.append(abs(rec["gap"]) >= 0.005)
        for k, sample in cand.items():
            loss, ok, p_big = _gap_scores(rec["gap"], sample)
            s[k].append(loss)
            inside[k].append(ok)
            big_pred[k].append(p_big)
    oos = {}
    base = float(np.mean(s["all_past_gaps"]))
    for k in s:
        loss = float(np.mean(s[k]))
        oos[k] = {"nights": len(s[k]), "quantile_loss_bp": round(loss * 1e4, 4),
                  "improvement_pct": round((base - loss) / base * 100, 2),
                  "inside_10_90": round(float(np.mean(inside[k])), 4),
                  "predicted_beyond_half_pct": round(float(np.mean(big_pred[k])), 4)}
        say(f"  out of sample ({split_day} on, {len(s[k])} nights) {k:<23}: quantile loss {loss * 1e4:.2f} bp "
            f"({oos[k]['improvement_pct']:+.1f}% vs all past gaps), {oos[k]['inside_10_90']:.0%} inside 10%..90%, "
            f"predicts a gap beyond 0.5% on {oos[k]['predicted_beyond_half_pct']:.0%} of nights")
    say(f"  actual gaps beyond 0.5% from {split_day}: {np.mean(big_true):.0%} of nights")
    choice = _gap_condition_choice(model.records, used, recent, say)
    records = [{"day": r["day"], "gap": round(r["gap"], 6), "intraday": round(r["intraday"], 6), "regime": r["regime"],
                "strength": r["strength"], "event": r["event"], "long_break": r["long_break"], "cue": r["cue"],
                "vix": None if not math.isfinite(r["vix"]) else round(r["vix"], 4)} for r in model.records]
    return {"kind": "gap_model", "version": 1, "trained_at": _stamp(), "history": history_info(bars),
            "records_first_day": records[0]["day"], "records_last_day": records[-1]["day"],
            "recent_nights": recent,
            "conditions_used": choice["used"],
            "conditions_validation": choice["scores"],
            "recent_choice": "draw from the last 1,250 nights only: chosen on 2016-2020 among all / 750 / 1,250 nights and "
                             "widening multipliers 1.0-1.4 (lowest quantile loss), then scored on 2021-2026 below",
            "conditions": "regime (trained regime model, at the previous close), close strength (weak / mid / strong "
                          "third of the day's range), weekend or holiday break; event = an FOMC decision or election "
                          "result moves this open (events_history.csv); cue = the last US (S&P 500) close change known "
                          "at the previous close, up / down beyond 0.5% or flat (global_daily.csv). The desk uses event "
                          "and cue only as conditions_used says",
            "buckets": buckets,
            "validation": {"method": f"records before {split_day}; each night after it scored with the quantile "
                                     "(pinball) loss of the sample the desk would draw, against all past gaps",
                           "out_of_sample": oos, "actual_beyond_half_pct": round(float(np.mean(big_true)), 4)},
            "records": records,
            "use": "the overnight planner and the carry decision draw gaps from these records (carry.trained_gap_model), "
                   "plus nights after records_last_day from the stored history"}


GAP_VARIANTS = {"none": (False, False), "event": (True, False), "cue": (False, True), "event and cue": (True, True)}


def _gap_condition_choice(records, used, recent, say, choose=("2016-01-01", "2021-01-01"),
                          test=("2021-01-01", "9999"), min_gain_pct: float = 0.5) -> dict:
    """Which conditions (event night, US cue) the desk should use: each variant draws each night's sample as the desk
    would (last `recent` nights before it, VIX-scaled); the lowest quantile loss over `choose` wins, `test` reports."""
    from .carry import GapModel, close_strength, strength_bin

    prev_of = dict(zip([b["day"] for b in used[1:]], used))
    scores = {}
    for name, (use_event, use_cue) in GAP_VARIANTS.items():
        gm = GapModel(recent=recent, use_event=use_event, use_cue=use_cue)
        out = {}
        for label, (lo, hi) in (("choose", choose), ("test", test)):
            loss, inside, big = [], [], []
            for i, rec in enumerate(records):
                if not lo <= rec["day"] < hi:
                    continue
                prev = prev_of[rec["day"]]
                gm.records = records[:i]
                sample, _ = gm.scaled_sample(prev.get("vix_close"), calibrate=False, regime=rec["regime"], regime_first=True,
                                             strength=strength_bin(close_strength(prev)), event=rec["event"],
                                             long_break=rec["long_break"], cue=rec["cue"])
                lo_, ok, p_big = _gap_scores(rec["gap"], sample)
                loss.append(lo_)
                inside.append(ok)
                big.append(p_big)
            out[label] = {"nights": len(loss), "quantile_loss_bp": round(float(np.mean(loss)) * 1e4, 4),
                          "inside_10_90": round(float(np.mean(inside)), 4),
                          "predicted_beyond_half_pct": round(float(np.mean(big)), 4)}
        scores[name] = out
        say(f"  conditions {name:<14}: choose {choose[0][:4]}-{int(choose[1][:4]) - 1} loss {out['choose']['quantile_loss_bp']:.2f} bp; "
            f"test {test[0][:4]} on loss {out['test']['quantile_loss_bp']:.2f} bp, {out['test']['inside_10_90']:.0%} "
            f"inside 10%..90%, gap beyond 0.5% expected on {out['test']['predicted_beyond_half_pct']:.0%} of nights")
    plain = scores["none"]["choose"]["quantile_loss_bp"]
    best = min(scores, key=lambda k: scores[k]["choose"]["quantile_loss_bp"])
    gain = (plain - scores[best]["choose"]["quantile_loss_bp"]) / plain * 100
    if gain < min_gain_pct:        # a hair's difference is noise: keep the simpler model
        best = "none"
    use_event, use_cue = GAP_VARIANTS[best]
    say(f"  chosen on {choose[0][:4]}-{int(choose[1][:4]) - 1}: {best} (a condition must lower the loss by "
        f"{min_gain_pct}% or more; the best one gained {gain:+.2f}%)")
    return {"used": {"event": use_event, "cue": use_cue, "variant": best}, "scores": scores}


# --------------------------------------------------------------------------------------------
# Daily Nifty option chains from NSE F&O bhavcopy (tools/fetch_nse_fo_bhavcopy.py)
# --------------------------------------------------------------------------------------------


def chain_history(chain_csv, bars, expiries: int = 4, min_contracts: float = 1.0, cfg=None) -> list:
    """[(close time, ChainFrame)] per day from the combined Nifty F&O file: options that traded that day
    (`min_contracts`) on the nearest `expiries` expiries, the near futures close, the day's Nifty close as spot and
    the VIX close. A contract that did not trade is left out: its close is NSE's carried-over price."""
    import csv
    from datetime import date as _date

    from .clock import session_bounds
    from .config import DEFAULT
    from .model import ChainFrame, ChainRow, Kind

    cfg = cfg or DEFAULT
    by_bar = {b["day"]: b for b in bars}
    out = []

    def flush(day, opts, futs):
        bar = by_bar.get(day)
        if bar is None or not opts:
            return
        d = _date.fromisoformat(day)
        live = sorted({r["expiry"] for r in opts if r["expiry"] >= day})[:expiries]
        rows = [ChainRow(expiry=r["expiry"], strike=float(r["strike"]),
                         kind=Kind.UPPER if r["kind"] == "CE" else Kind.LOWER, ltp=float(r["close"]),
                         volume=float(r["contracts"] or 0), oi=float(r["oi"] or 0))
                for r in opts if r["expiry"] in live]
        fut = sorted((r for r in futs if r["expiry"] >= day), key=lambda r: r["expiry"])
        out.append((session_bounds(d, cfg)[1],
                    ChainFrame(ts=session_bounds(d, cfg)[1], spot=float(bar["close"]), rows=rows,
                               futures=float(fut[0]["close"]) if fut else math.nan,
                               vix=float(bar["vix_close"]) if bar.get("vix_close") else math.nan, source="nse_bhavcopy")))

    with open(chain_csv, newline="", encoding="utf-8") as fh:
        day, opts, futs = None, [], []
        for r in csv.DictReader(fh):
            if r["day"] != day:
                if day is not None:
                    flush(day, opts, futs)
                day, opts, futs = r["day"], [], []
            if r["instrument"] == "FUT":
                futs.append(r)
            elif float(r["contracts"] or 0) >= min_contracts and float(r["close"] or 0) > 0:
                opts.append(r)
        if day is not None:
            flush(day, opts, futs)
    return out


# --------------------------------------------------------------------------------------------
# Premium model (step 9)
# --------------------------------------------------------------------------------------------


def train_premium(bars, say=print, chain_csv=None, ahead: int = 1, min_train: int = 250) -> dict:
    from .harness import price_history
    from .premium_model import PremiumModel, StagedTrees, iv_change_rows, usable_for_desk, walk_forward_validation

    if not chain_csv:
        raise ValueError("give --chain-csv: the Nifty F&O file from tools/fetch_nse_fo_bhavcopy.py")
    say(f"Reading daily Nifty chains from {chain_csv} ...")
    history = chain_history(chain_csv, bars)
    say(f"  {len(history)} sessions ({history[0][0]:%Y-%m-%d} to {history[-1][0]:%Y-%m-%d}), "
        f"{sum(len(f.rows) for _, f in history)} traded option closes on the nearest 4 expiries")
    say("Pricing every chain (Black-76 IV per option, smile per expiry) ...")
    priced = price_history(history)
    say(f"  {len(priced)} sessions priced")
    regimes = model_regimes(bars)
    data = iv_change_rows(priced, ahead=ahead, regimes=regimes or None, bars=bars)
    sessions = len(set(data.day_index.tolist()))
    say(f"  {len(data)} training rows over {sessions} sessions: each an out-of-the-money option on the 2 nearest "
        f"expiries; aim = its IV change to the next close (sd {data.y.std() * 100:.2f} vol points)")
    make = lambda: PremiumModel(ahead, StagedTrees(n_trees=300, seed=5))  # noqa: E731
    say(f"Walk-forward: first {min_train} sessions to train, then every 20-session block predicted by a model fitted "
        f"only on rows known before it ...")
    rep = walk_forward_validation(data, make, min_train_sessions=min_train)
    o = rep["overall"]
    say(f"  squared error {o['mse_model'] * 1e4:.3f} vs 'IV unchanged' {o['mse_baseline'] * 1e4:.3f} pts^2 "
        f"({o['improvement_pct']:+.1f}%); mean abs {o['mae_model'] * 100:.3f} vs {o['mae_baseline'] * 100:.3f} pts")
    say(f"  ahead in {rep['block_win_share']:.0%} of {rep['blocks']} blocks, t {rep['t_stat']:.2f}, without the best "
        f"blocks {rep['without_best']['improvement_pct']:+.1f}%")
    say(f"  premium error once the spot move is known: {rep['premium']['mae_model']:.2f} vs "
        f"{rep['premium']['mae_baseline']:.2f} with IV unchanged ({rep['premium']['improvement_pct']:+.1f}%)")
    for title, part in (("by regime", rep["by_regime"]), ("by days to expiry", rep["by_days_to_expiry"])):
        say(f"  {title}: " + ", ".join(f"{k} {v['improvement_pct']:+.1f}% ({v['rows']})" for k, v in part.items()))
    say(f"  beats 'IV unchanged' consistently: {'yes' if rep['beats_baseline'] else 'no'}"
        + ("" if rep["beats_baseline"] else " (" + "; ".join(rep["reasons"]) + ")"))
    use = usable_for_desk(rep)
    say("  used by the desk: " + ("yes" if use else "no, " + ("the premium it gives is further off than with IV "
                                                            "unchanged" if rep["beats_baseline"] else "see above")))
    model = make().fit(data)
    say(f"Fitted on all {len(data)} rows: {len(model.trees.trees)} trees; top features: "
        + ", ".join(f"{k} {v:.0%}" for k, v in model.importance(6)))
    payload = model.to_dict()
    payload.update({
        "trained_at": _stamp(), "history": history_info(bars),
        "chain_history": {"source": "NSE F&O bhavcopy (Nifty options that traded that day, nearest 4 expiries)",
                          "first_day": f"{history[0][0]:%Y-%m-%d}", "last_day": f"{history[-1][0]:%Y-%m-%d}",
                          "sessions": len(history), "rows": len(data)},
        "validation": _jsonable(rep),
        "importance": dict(model.importance(len(model.features))),
        "used_by_desk": use,
        "use": ("the evaluator's premium check on the stored Nifty history (premium_model.trained_premium_model)"
                if use else
                "not used by the desk: the premium it gives at the next close is further off than with IV unchanged"
                if rep["beats_baseline"] else
                "not used by the desk: it did not beat 'IV unchanged' consistently in walk-forward validation"),
    })
    return payload


# --------------------------------------------------------------------------------------------
# Move model (step 21)
# --------------------------------------------------------------------------------------------


def train_move(bars, say=print, chain_csv=None, folds: int = 4) -> dict:
    from datetime import time as clock_time

    from .harness import price_history
    from .move import FEATURES, available_backend, build_samples, walk_forward_validate

    if not chain_csv:
        raise ValueError("give --chain-csv: the Nifty F&O file from tools/fetch_nse_fo_bhavcopy.py")
    say(f"Reading daily Nifty chains from {chain_csv} ...")
    from .trained import history_cues, history_events

    priced = price_history(chain_history(chain_csv, bars))
    regimes = model_regimes(bars)
    cues, events = history_cues([b["day"] for b in bars]), history_events()
    samples = build_samples(priced, decision_time=clock_time(15, 10), window_sessions=1, daily_bars=bars,
                            regimes=regimes or None, cues=cues, events=events)
    say(f"  with the US (S&P 500) move known at each close and {len(events)} scheduled events (event in the next 3 days, "
        f"event before the next close)")
    moves = np.array([s.move for s in samples]) * 100
    say(f"  {len(samples)} decision samples ({samples[0].day} to {samples[-1].day}), one per session at the close; "
        f"{len(FEATURES)} features (trend, range, chain walls and OI build-up, ATM IV, VIX, regime, days to expiry); "
        f"label = the move to the next close (sd {moves.std():.2f}%)")
    say(f"Walk-forward in {folds} expanding folds with backend {available_backend()} (probability of a move up / down "
        f"beyond the threshold, calibrated; quantiles of the move) against the rule 'follow yesterday's direction' ...")
    rep = walk_forward_validate(samples, folds=folds, min_train=max(250, len(samples) // 3))
    for f in rep["folds"]:
        m, r = f["model"], f["baseline"]
        say(f"  fold {f['fold']}: Brier {m['brier']:.4f} vs {r['brier']:.4f}; calls {m['calls']} hit {m['hit_rate']:.2f} "
            f"after costs {m['avg_move_after_costs']:+.1f} pts vs rule hit {r['hit_rate']:.2f} "
            f"{r['avg_move_after_costs']:+.1f} pts -> {'beats' if f['beats'] else 'does not beat'}")
    for title, groups in (("regime", rep["by_regime"]), ("day type", rep["by_day_type"])):
        for name, g in groups.items():
            say(f"  {title} {name:<12} model hit {g['model']['hit_rate']:.2f} ({g['model']['calls']} calls), rule hit "
                f"{g['baseline']['hit_rate']:.2f}")
    verdict = rep["verdict"]
    say("Verdict: " + ("the model beats the rule consistently after costs" if verdict == "model" else
                       "no consistent edge over the rule after costs: the buyer side stays rule-based"))
    return {"kind": "move_model", "version": 1, "trained_at": _stamp(), "history": history_info(bars),
            "samples": {"count": len(samples), "first_day": str(samples[0].day), "last_day": str(samples[-1].day),
                        "decision": "at the close, from the end-of-day chain", "label": "log move to the next close"},
            "backend": available_backend(), "features": list(FEATURES), "validation": _jsonable(rep),
            "verdict": verdict,
            "use": ("the model's fitted trees are not stored (scikit-learn objects); refit with this command"
                    if verdict == "model" else
                    "not used: it did not beat the rule-based signal consistently after costs, so buyer direction "
                    "stays on the rules (move.BaselineSignal)")}


# --------------------------------------------------------------------------------------------
# Strategy ranker (step 25)
# --------------------------------------------------------------------------------------------


def train_ranker(bars, say=print, chain_csv=None, workers: int | None = None) -> dict:
    import os

    from .ranker import CORE, FEATURES, FIRST_TEST_YEAR, Ranker, compare, day_picks, real_dataset, usable_for_desk
    from .ranker import build_dataset, walk_forward
    from .strategies import FULL_LIBRARY
    from .trained import history_events

    events = history_events()
    workers = workers or min(os.cpu_count() or 1, 8)
    say(f"Replaying every session at the close: {len(FULL_LIBRARY)} strategies on a chain priced from the close and "
        f"the VIX, managed to expiry (sales) or the next close (buys), {workers} processes ...")
    rows = build_dataset(bars, events, workers=workers, say=say)
    days = sorted({r["day"] for r in rows})
    say(f"  {len(rows)} rows, {len(days)} sessions ({days[0]} to {days[-1]}); label = result after costs as a share "
        f"of the capital tied up")
    say(f"Walk-forward by year from {FIRST_TEST_YEAR} (fit on the years before, score the year) over the {len(CORE)} "
        f"core credit trades, against the rule-based pick of all {len(FULL_LIBRARY)} and always the short straddle ...")
    syn_picks, syn = walk_forward(rows, say=say)
    validation = {"synthetic": syn}
    picks_out = {"synthetic": dict(syn_picks)}
    real_info = None
    if chain_csv:
        say(f"Real prices: every session in {chain_csv}, built on that day's NSE chain and valued at NSE closes ...")
        real_rows = real_dataset(bars, chain_csv, events, say=say)
        if real_rows:
            last_cut = {}

            def model_for(day):
                y = int(day[:4])
                if y not in last_cut:
                    last_cut[y] = Ranker().fit([r for r in rows if r["day"] < f"{y - 1}-12-24"])
                return last_cut[y]

            real_picks = day_picks(real_rows, model_for)
            validation["real"] = compare(real_picks)
            picks_out["real"] = dict(real_picks)
            rd = sorted({r["day"] for r in real_rows})
            real_info = {"sessions": len(rd), "first_day": rd[0], "last_day": rd[-1], "source": "NSE F&O bhavcopy"}
    for name, rep in validation.items():
        o = rep["overall"]
        say(f"  {name}: " + "; ".join(f"{k} {v['mean_pct']:+.2f}% (sd {v['sd_pct']:.1f}%, {v['mean_per_sd']:.3f} per sd, "
                                      f"worst 5% {v['worst_5pct_pct']:+.1f}%)" for k, v in o.items()))
        say(f"    stand-aside model ahead of the rules in {rep['gate_beats_years']['rules']} of {rep['years']} years, "
            f"of always the straddle in {rep['gate_beats_years']['short_straddle']}")
    use = usable_for_desk(validation)
    _save_ranker_picks(picks_out, say)
    say("Fitting the final model on every session ...")
    model = Ranker().fit(rows)
    say("Verdict: " + ("the model ranks the core credit trades in Best for now" if use else
                       "not used: the rule-based suggestions stay"))
    return {"kind": "strategy_ranker", "version": 1, "trained_at": _stamp(), "history": history_info(bars),
            "samples": {"rows": len(rows), "sessions": len(days), "first_day": days[0], "last_day": days[-1],
                        "strategies": len(FULL_LIBRARY), "ranked": list(CORE),
                        "label": "result after costs / capital tied up; sales to expiry with stop and target at "
                                 "closes, buys to the next close; synthetic chain from the close and the VIX",
                        "real": real_info},
            "features": list(FEATURES), "validation": _jsonable(validation), "used_by_desk": use,
            "use": ("Best for now: ranks the six core credit trades by expected result and stands aside when none "
                    "is expected to make money (ranker.trained_ranker)" if use else
                    "not used: it did not beat the rule-based pick walk-forward"),
            "model": model.to_dict()}


def _save_ranker_picks(picks: dict, say=print) -> None:
    """The walk-forward day picks (synthetic, and real when checked) in the index's lab folder, for the strategy
    reviewer (tools/build_new_indices.py review). Best effort: a folder that cannot be written only skips it."""
    from .underlyings import ACTIVE
    try:
        path = ACTIVE.lab_dir / "ranker_picks.json"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(_jsonable(picks)) + "\n", encoding="utf-8")
        say(f"  day picks -> {path}")
    except OSError as err:
        say(f"  day picks not saved: {err}")


def _jsonable(value):
    if isinstance(value, dict):
        return {str(k): _jsonable(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [_jsonable(v) for v in value]
    if hasattr(value, "item"):
        value = value.item()
    if isinstance(value, float):
        return round(value, 8) if math.isfinite(value) else None
    return value


TRAINERS = {
    "volatility": train_volatility,
    "regime": train_regime,
    "fall": train_fall,
    "gap": train_gap,
    "premium": train_premium,
    "move": train_move,
    "ranker": train_ranker,
}
CHAIN_MODELS = ("premium", "move")   # trained on daily option chains, given with --chain-csv
CHAIN_CHECKED = ("ranker",)          # trained on the daily history, checked on real chains when given


# --------------------------------------------------------------------------------------------
# Training datasets, one folder per model
# --------------------------------------------------------------------------------------------


def _write_csv(path, header, rows) -> int:
    import csv

    with open(path, "w", newline="", encoding="utf-8") as fh:
        w = csv.writer(fh)
        w.writerow(header)
        n = 0
        for row in rows:
            w.writerow(["" if (isinstance(v, float) and not math.isfinite(v)) else
                        (round(v, 8) if isinstance(v, float) else v) for v in row])
            n += 1
    return n


def _volatility_rows(bars):
    from .volatility import daily_variances

    closes = np.array([float(b["close"]) for b in bars])
    r = np.concatenate([[math.nan], np.diff(np.log(closes))])
    total = daily_variances(bars, "total")
    v = np.where(np.isfinite(total), total, np.nanmean(total))
    for t, b in enumerate(bars):
        week = float(v[max(0, t - 4):t + 1].mean())
        month = float(v[max(0, t - 21):t + 1].mean())
        nxt = float(r[t + 1] ** 2) if t + 1 < len(bars) else math.nan
        yield (b["day"], b["open"], b["high"], b["low"], b["close"], b.get("vix_close"), float(r[t]),
               float(r[t] ** 2) if t else math.nan, float(total[t]), float(v[t]), week, month, nxt)


def _regime_rows(bars):
    from .regime import regime_observations, trained_regime_model
    from .volatility import rule_regime

    days, X = regime_observations(bars)
    model = trained_regime_model(bars)
    calls = model.calls(X) if model is not None else [{}] * len(days)
    rules = rule_regime(bars)
    fwd = _forward_vol(bars)
    for d, x, p in zip(days, X, calls):
        name = max(p, key=p.get) if p else ""
        yield (d, float(x[0]), float(x[1]), float(x[2]), name, p.get("calm", math.nan), p.get("trending", math.nan),
               p.get("stressed", math.nan), rules.get(d, ""), fwd.get(d, math.nan))


def _fall_rows(bars):
    from .fall_response import PAYOFFS, fall_events

    regimes = model_regimes(bars)
    ev = fall_events(bars, regimes or None)
    for i, d in enumerate(ev.days):
        yield (d, float(ev.move_pct[i]), ev.regime[i] or "", *(float(ev.payoffs[p][i]) for p in PAYOFFS))


def export_datasets(bars, out_dir, say=print, chain_csv=None) -> dict:
    """Write each model's own training dataset (the rows and features it learnt from) to out_dir/<model>/,
    with a copy of the raw history and of the trained model file, and a README. Returns {model: rows}.
    chain_csv: the Nifty F&O file (tools/fetch_nse_fo_bhavcopy.py) for the premium and move datasets."""
    import json
    import shutil
    from pathlib import Path

    from .fall_response import PAYOFFS
    from .trained import load_model_json

    out = Path(out_dir)
    out.mkdir(parents=True, exist_ok=True)
    counts = {}

    def folder(name):
        f = out / name
        f.mkdir(exist_ok=True)
        shutil.copy2(HISTORY_CSV, f / f"raw_{HISTORY_CSV.name}")
        if model_path(name).exists():
            shutil.copy2(model_path(name), f / f"{name}_model.json")
        return f

    f = folder("volatility")
    counts["volatility"] = _write_csv(
        f / "volatility_dataset.csv",
        ["day", "open", "high", "low", "close", "vix_close", "log_return", "var_close_to_close", "var_total",
         "har_input_last_day", "har_input_last_week", "har_input_last_month", "target_next_day_var"],
        _volatility_rows(bars))
    f = folder("regime")
    counts["regime"] = _write_csv(
        f / "regime_dataset.csv",
        ["day", "abs_trend_sd", "log_volatility", "vix_or_proxy", "model_regime", "p_calm", "p_trending",
         "p_stressed", "rule_regime", "next5_realised_vol"], _regime_rows(bars))
    f = folder("fall")
    counts["fall"] = _write_csv(f / "fall_dataset.csv", ["day", "move_pct", "regime_at_previous_close", *PAYOFFS],
                                _fall_rows(bars))
    from .trained import EVENTS_CSV, GLOBAL_CSV

    f = folder("gap")
    for extra in (EVENTS_CSV, GLOBAL_CSV):
        if extra.exists():
            shutil.copy2(extra, f / extra.name)
            if chain_csv:
                (out / "move").mkdir(exist_ok=True)
                shutil.copy2(extra, out / "move" / extra.name)
    raw = load_model_json("gap")
    if raw:
        keys = ["day", "gap", "intraday", "regime", "strength", "event", "long_break", "cue", "vix"]
        counts["gap"] = _write_csv(f / "gap_dataset.csv", keys, ([r.get(k) for k in keys] for r in raw["records"]))
    if chain_csv:
        from datetime import time as clock_time

        from .harness import price_history
        from .move import FEATURES as MOVE_FEATURES, build_samples
        from .premium_model import iv_change_rows

        say("  pricing the daily chains for the premium and move datasets ...")
        priced = price_history(chain_history(chain_csv, bars))
        regimes = model_regimes(bars) or None
        for name in ("premium", "move"):
            f = folder(name)
            (f / "PENDING.md").unlink(missing_ok=True)
            if Path(chain_csv).resolve() != (f / "nifty_fo_eod.csv").resolve():
                shutil.copy2(chain_csv, f / "nifty_fo_eod.csv")
        data = iv_change_rows(priced, regimes=regimes, bars=bars)
        pay = data.premium
        counts["premium"] = _write_csv(
            out / "premium" / "premium_dataset.csv",
            ["day", "regime", *data.features, "strike", "option", "iv", "target_iv_change", "fwd_next", "tau_next",
             "value_next"],
            ([data.days[int(data.day_index[i])], data.regime[i], *(float(v) for v in data.X[i]),
              float(pay["strike"][i]), "CE" if pay["kind"][i] > 0 else "PE", float(pay["iv"][i]), float(data.y[i]),
              float(pay["fwd_next"][i]), float(pay["tau_next"][i]), float(pay["value_next"][i])]
             for i in range(len(data))))
        from .trained import history_cues, history_events

        samples = build_samples(priced, decision_time=clock_time(15, 10), daily_bars=bars, regimes=regimes,
                                cues=history_cues([b["day"] for b in bars]), events=history_events())
        counts["move"] = _write_csv(
            out / "move" / "move_dataset.csv",
            ["day", "spot", "regime", *MOVE_FEATURES, "target_log_move", "move_points"],
            ([str(s.day), s.spot, s.regime, *s.vector(), s.move, s.move_points] for s in samples))
    else:
        for name in ("premium", "move"):
            f = out / name
            f.mkdir(exist_ok=True)
            (f / "PENDING.md").write_text(f"# {name} dataset not written\n\nRun training-data with --chain-csv (the "
                                          "Nifty F&O file from tools/fetch_nse_fo_bhavcopy.py).\n", encoding="utf-8")
    info = history_info(bars)
    (out / "README.md").write_text(_DATASET_README.format(**info, counts=json.dumps(counts)), encoding="utf-8")
    for name, n in counts.items():
        say(f"  {name:<11} {n:>5} rows -> {out / name}")
    return counts


_DATASET_README = """# Training data for the optionselling models

Written by `python -m optionselling.cli training-data --out <folder>`. One folder per model; each holds
the dataset that model learnt from, a copy of the raw history (raw_nifty_vix_daily.csv) and the trained
model file (<model>_model.json). Copies on purpose, so each folder stands on its own.

Raw history: Nifty 50 daily OHLC with the India VIX close, {first_day} to {last_day}, {days} sessions
({days_with_vix} with a VIX close), from Kite daily candles. Rows per dataset: {counts}

- volatility/volatility_dataset.csv: one row per session. log_return; var_close_to_close (squared
  return: the GJR-GARCH input and the scoring target); var_total (overnight gap squared plus the
  Garman-Klass intraday variance: the HAR-RV input); the HAR-RV regressors (last day, last week, last
  month of var_total) and target_next_day_var (the next session's squared return).
- regime/regime_dataset.csv: the hidden Markov model's three observations per day (|5-day move| in sd,
  log realised volatility, VIX, or realised volatility when VIX is missing), the trained model's regime and
  probabilities (from data up to that day), the rule-based tag and the realised volatility of the next 5
  sessions (what the validation scores).
- fall/fall_dataset.csv: one row per session: its move in percent, the regime at the previous close, the
  next session's VIX change and the realised volatility over the next 1 to 5 sessions as a multiple of the 20
  sessions before. Falls are rows with move_pct <= -0.5.
- gap/gap_dataset.csv: one row per night from 2011 (earlier index opens are mostly the previous close): gap
  = log(open / previous close), intraday = log(close / open), regime, close strength, weekend or holiday
  break, VIX at the previous close, event (an FOMC decision or election result moves this open) and cue (the
  last US close change known at the previous close: up / down beyond 0.5%, or flat). events_history.csv and
  global_daily.csv are the event calendar and the overseas closes they come from (tools/fetch_market_history.py).
- premium/premium_dataset.csv: one row per out-of-the-money option on the 2 nearest expiries per session
  (from NSE F&O bhavcopy, options that traded that day): the model's features, the option's IV and
  target_iv_change (its IV at the next close minus today's), plus the next close's futures, time left and
  price (what the premium error is scored on). nifty_fo_eod.csv is the daily Nifty futures and options file
  it was built from (one row per contract and day; contracts = traded that day).
- move/move_dataset.csv: one row per session at the close: the move model's 28 features and
  target_log_move (log of the next close over this close). us_ret is the US move known at the close;
  event_next / event_in_window come from events_history.csv. remote_gap (GIFT Nifty) is empty: no history.
"""


def train(name: str, bars, say=print, **options) -> dict:
    payload = TRAINERS[name](bars, say=say, **options)
    path = save_model_json(name, payload)
    say(f"Saved {path.relative_to(model_path(name).parent.parent.parent)}")
    return payload


def fmt_pct(x) -> str:
    return "n/a" if x is None or not math.isfinite(x) else f"{x * 100:.2f}%"
