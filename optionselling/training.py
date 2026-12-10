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


TRAINERS = {
    "volatility": train_volatility,
    "regime": train_regime,
}


def train(name: str, bars, say=print) -> dict:
    payload = TRAINERS[name](bars, say=say)
    path = save_model_json(name, payload)
    say(f"Saved {path.relative_to(model_path(name).parent.parent.parent)}")
    return payload


def fmt_pct(x) -> str:
    return "n/a" if x is None or not math.isfinite(x) else f"{x * 100:.2f}%"
