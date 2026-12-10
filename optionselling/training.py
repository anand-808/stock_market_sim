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


TRAINERS = {
    "volatility": train_volatility,
}


def train(name: str, bars, say=print) -> dict:
    payload = TRAINERS[name](bars, say=say)
    path = save_model_json(name, payload)
    say(f"Saved {path.relative_to(model_path(name).parent.parent.parent)}")
    return payload


def fmt_pct(x) -> str:
    return "n/a" if x is None or not math.isfinite(x) else f"{x * 100:.2f}%"
