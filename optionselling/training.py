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
    regimes = model_regimes(bars)
    model = GapModel().fit(used, regimes or None)
    for rec, cur in zip(model.records, used[1:]):
        rec["day"] = cur["day"]
    gaps = model.all_gaps() * 100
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
                "conditioned_vix_scaled": past.scaled_sample(prev.get("vix_close"), regime_first=True, **cond)[0]}
        cand["conditioned"] = np.array([r["gap"] for r in cand["conditioned"]])
        recent_past.records = [r for r in model.records if r["day"] < rec["day"]]
        cand["recent_conditioned_vix_scaled"] = recent_past.scaled_sample(prev.get("vix_close"), regime_first=True,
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
    records = [{"day": r["day"], "gap": round(r["gap"], 6), "intraday": round(r["intraday"], 6), "regime": r["regime"],
                "strength": r["strength"], "event": r["event"], "long_break": r["long_break"], "cue": r["cue"],
                "vix": None if not math.isfinite(r["vix"]) else round(r["vix"], 4)} for r in model.records]
    return {"kind": "gap_model", "version": 1, "trained_at": _stamp(), "history": history_info(bars),
            "records_first_day": records[0]["day"], "records_last_day": records[-1]["day"],
            "recent_nights": recent,
            "recent_choice": "draw from the last 1,250 nights only: chosen on 2016-2020 among all / 750 / 1,250 nights and "
                             "widening multipliers 1.0-1.4 (lowest quantile loss), then scored on 2021-2026 below",
            "conditions": "regime (trained regime model, at the previous close), close strength (weak / mid / strong "
                          "third of the day's range), weekend or holiday break; scheduled events and global cues "
                          "(GIFT Nifty, US close) are not in the history yet, so every record has event false and cue null",
            "buckets": buckets,
            "validation": {"method": f"records before {split_day}; each night after it scored with the quantile "
                                     "(pinball) loss of the sample the desk would draw, against all past gaps",
                           "out_of_sample": oos, "actual_beyond_half_pct": round(float(np.mean(big_true)), 4)},
            "records": records,
            "use": "the overnight planner and the carry decision draw gaps from these records (carry.trained_gap_model), "
                   "plus nights after records_last_day from the stored history"}


TRAINERS = {
    "volatility": train_volatility,
    "regime": train_regime,
    "fall": train_fall,
    "gap": train_gap,
}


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


def export_datasets(bars, out_dir, say=print) -> dict:
    """Write each model's own training dataset (the rows and features it learnt from) to out_dir/<model>/,
    with a copy of the raw history and of the trained model file, and a README. Returns {model: rows}."""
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
        shutil.copy2(HISTORY_CSV, f / "raw_nifty_vix_daily.csv")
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
    f = folder("gap")
    raw = load_model_json("gap")
    if raw:
        keys = ["day", "gap", "intraday", "regime", "strength", "event", "long_break", "cue", "vix"]
        counts["gap"] = _write_csv(f / "gap_dataset.csv", keys, ([r.get(k) for k in keys] for r in raw["records"]))
    for name, need in (("premium", "end-of-day option chain for every strike and expiry over hundreds of sessions"),
                       ("move", "daily features from bars, the option chain (OI, IV), VIX, global cues and events")):
        f = out / name
        f.mkdir(exist_ok=True)
        (f / "PENDING.md").write_text(f"# {name} model: not trained yet\n\nNeeds real data that is not stored yet: "
                                      f"{need}.\n", encoding="utf-8")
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
  break, VIX at the previous close. event and cue are empty: no event calendar or global cues stored yet.
- premium/, move/: not trained yet; PENDING.md says what real data they need.
"""


def train(name: str, bars, say=print) -> dict:
    payload = TRAINERS[name](bars, say=say)
    path = save_model_json(name, payload)
    say(f"Saved {path.relative_to(model_path(name).parent.parent.parent)}")
    return payload


def fmt_pct(x) -> str:
    return "n/a" if x is None or not math.isfinite(x) else f"{x * 100:.2f}%"
