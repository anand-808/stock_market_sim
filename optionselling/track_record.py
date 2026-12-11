"""Track record: what the models said after each close, and what happened next.

After every close the desk saves the models' forecasts (SQLite table model_forecasts, source "live"). A replay
of the past year (source "replay") gives a record from the start: for each past day the models see only the
Nifty bars up to that day, and the gap model only the nights before it. Their fitted settings came from
training on the full history, so the replay flatters them somewhat; the live record is the real test.

Scores are not stored. They are worked out from the saved forecasts and the daily bars when the page asks, so a
forecast is scored as soon as the bars it needs are in.
"""
from __future__ import annotations

import json
import logging
import math
import time
from datetime import date, timedelta

import numpy as np

from .clock import session_bounds
from .config import DEFAULT, Settings

log = logging.getLogger(__name__)

SCHEMA = """
CREATE TABLE IF NOT EXISTS model_forecasts (
    day TEXT NOT NULL,
    source TEXT NOT NULL,
    made_at TEXT NOT NULL,
    models TEXT NOT NULL,
    payload TEXT NOT NULL,
    PRIMARY KEY (day, source)
);
"""
REPLAY_DAYS = 500          # about two years of trading days: one to calibrate on, one to test
GAP_WINDOW, GAP_MIN = 250, 60          # nights behind the gap calibration (most recent first), and the least
FALL_WINDOW, FALL_MIN = 120, 30        # falls behind the fall calibration
TRACKED = ("volatility", "regime", "fall", "gap")
YEAR = 252
RECENT = 15


def ensure_schema(conn) -> None:
    conn.executescript(SCHEMA)


def models_signature() -> str:
    """Which trained files made a forecast: the replay is redone when a model is retrained."""
    from .trained import load_model_json

    return ";".join(f"{k}:{(load_model_json(k) or {}).get('trained_at', 'none')}" for k in TRACKED)


def training_cutoff() -> str | None:
    """The last day any tracked model was trained on: replayed days after it are a true test."""
    from .trained import load_model_json

    days = [((load_model_json(k) or {}).get("history") or {}).get("last_day") for k in TRACKED]
    days = [str(d)[:10] for d in days if d]
    return max(days) if days else None


def _num(x) -> float | None:
    try:
        x = float(x)
    except (TypeError, ValueError):
        return None
    return x if math.isfinite(x) else None


def forecast_payload(market: dict) -> dict | None:
    """The parts of the Models page reading that can be scored later."""
    if market.get("error"):
        return None
    out: dict = {"close": _num(market.get("spot")), "vix": _num(market.get("vix"))}
    r = market.get("regime")
    if r:
        out["regime"] = {"regime": r["regime"], "probability": _num(r.get("probability"))}
    v = market.get("volatility")
    if v:
        out["volatility"] = {"sigma": _num(v["to_expiry"]), "sessions": int(v["sessions"]),
                             "next_day": _num(v.get("next_day")), "realized_20": _num(v.get("realized_20")),
                             "model": v.get("model")}
    f = market.get("fall")
    if f and f.get("is_fall"):
        out["fall"] = {"move_pct": _num(f["move_pct"]), "band": f.get("band"),
                       "vol_median": _num(f.get("vol_next_session")),
                       "vol_band": [_num(x) for x in (f.get("vol_band_1") or [None, None])],
                       "vix_median": _num(f.get("vix_next_session")),
                       "vix_band": [_num(x) for x in (f.get("vix_band") or [None, None])]}
    g = market.get("gap")
    if g:
        out["gap"] = {"next_open": g["next_open"], "nights": int(g["nights"]),
                      "q": {k: _num(x) for k, x in g["quantiles_pct"].items()},
                      "beyond_half": _num(g["beyond_half_pct"]), "beyond_one": _num(g["beyond_one_pct"])}
    return out


def forecast_after_close(bars, cfg: Settings = DEFAULT, events=(), holidays=frozenset()) -> tuple[dict | None, str]:
    """The models' raw reading after the close of the last bar's day (ranges not calibrated, so the record
    measures the models themselves and the calibration can be worked out from it)."""
    from .models_view import market_now

    last = bars[-1]
    day = date.fromisoformat(str(last["day"])[:10])
    now = session_bounds(day, cfg)[1] + timedelta(minutes=cfg.eod_capture_delay_minutes)
    vix = _num(last.get("vix_close"))
    market = market_now(bars, float(last["close"]), vix if vix else math.nan, now, events, cfg=cfg,
                        holidays=holidays, calibrated=False)
    return forecast_payload(market), now.isoformat(timespec="minutes")


def record(conn, day: str, source: str, made_at: str, payload: dict, models: str) -> None:
    conn.execute("INSERT OR REPLACE INTO model_forecasts (day, source, made_at, models, payload) VALUES (?,?,?,?,?)",
                 (day, source, made_at, models, json.dumps(payload)))
    conn.commit()


def has_forecast(conn, day: str, source: str) -> bool:
    return conn.execute("SELECT 1 FROM model_forecasts WHERE day = ? AND source = ?", (day, source)).fetchone() \
        is not None


def load(conn) -> list[dict]:
    rows = conn.execute("SELECT day, source, made_at, models, payload FROM model_forecasts ORDER BY day").fetchall()
    return [{"day": r[0], "source": r[1], "made_at": r[2], "models": r[3], "payload": json.loads(r[4])}
            for r in rows]


def replay(store, cfg: Settings = DEFAULT, days: int = REPLAY_DAYS, pause: float = 0.0, stop=None,
           progress=None) -> int:
    """Forecasts for the last `days` stored days that have none from these trained models yet. Returns how many
    were written. Replayed forecasts from older trained models are dropped first."""
    from .volatility import is_real_history

    ensure_schema(store.conn)
    sig = models_signature()
    store.conn.execute("DELETE FROM model_forecasts WHERE source = 'replay' AND models != ?", (sig,))
    store.conn.commit()
    bars = store.daily_bars()
    if len(bars) < 300 or not is_real_history(bars):
        return 0
    have = {r[0] for r in store.conn.execute("SELECT day FROM model_forecasts WHERE source = 'replay'")}
    holidays = frozenset(store.holidays())
    todo = [i for i in range(max(260, len(bars) - days), len(bars)) if str(bars[i]["day"])[:10] not in have]
    written = 0
    for n, i in enumerate(todo):
        if stop is not None and stop():
            break
        sub = bars[:i + 1]
        day = date.fromisoformat(str(sub[-1]["day"])[:10])
        events = store.events_between(day - timedelta(days=1), day + timedelta(days=30))
        try:
            payload, made_at = forecast_after_close(sub, cfg, events, holidays)
        except Exception:
            log.exception("track record: replay of %s failed", day)
            payload = None
        if payload:
            record(store.conn, day.isoformat(), "replay", made_at, payload, sig)
            written += 1
        if progress is not None:
            progress(n + 1, len(todo))
        if pause:
            time.sleep(pause)
    return written


# ---- scoring ------------------------------------------------------------------------------------------------

def _fall_actuals(bars) -> dict:
    """{fall day: (volatility multiple over the next session, VIX change next session)}, measured exactly as the
    fall model was trained."""
    from .fall_response import fall_events

    try:
        ev = fall_events(bars)
    except ValueError:
        return {}
    vm, vx = ev.payoffs["vol_multiple_1"], ev.payoffs["vix_change"]
    return {d: (_num(vm[k]), _num(vx[k])) for k, d in enumerate(ev.days)}


def score_rows(rows: list[dict], bars) -> list[dict]:
    """Each forecast with what happened (None while the bars it needs are not in yet)."""
    idx = {str(b["day"])[:10]: i for i, b in enumerate(bars)}
    closes = np.array([float(b["close"]) for b in bars])
    falls = None
    out = []
    for row in rows:
        p, i = row["payload"], idx.get(row["day"])
        if i is None:
            continue
        s: dict = {"day": row["day"], "source": row["source"]}
        g = p.get("gap")
        if g and g["q"].get("q05") is not None:
            q = g["q"]
            item = {"lo": q["q05"], "hi": q["q95"], "lo50": q["q25"], "hi50": q["q75"], "mid": q["q50"],
                    "p_half": g["beyond_half"], "p_one": g["beyond_one"], "actual": None}
            if i + 1 < len(bars) and _num(bars[i + 1].get("open")) and closes[i] > 0:
                gap = math.log(float(bars[i + 1]["open"]) / closes[i]) * 100.0
                item.update(actual=gap, open_day=str(bars[i + 1]["day"])[:10], in90=q["q05"] <= gap <= q["q95"],
                            in50=q["q25"] <= gap <= q["q75"], half=abs(gap) >= 0.5, one=abs(gap) >= 1.0,
                            r90=_position(gap, q["q50"], q["q05"], q["q95"]),
                            r50=_position(gap, q["q50"], q["q25"], q["q75"]))
            s["gap"] = item
        v = p.get("volatility")
        if v and v.get("sigma"):
            k = max(int(v["sessions"]), 1)
            item = {"sessions": k, "forecast": v["sigma"], "band_pct": v["sigma"] * math.sqrt(k / YEAR) * 100.0,
                    "base": v.get("realized_20"), "realized": None}
            if i + k < len(bars):
                seg = closes[i:i + k + 1]
                r = np.diff(np.log(seg))
                realized = float(math.sqrt(float(np.mean(r ** 2)) * YEAR))
                move = float(math.log(seg[-1] / seg[0])) * 100.0
                base = v.get("realized_20")
                rv = max(realized, 1e-4)
                vix = p.get("vix")
                iv = vix / 100.0 if vix else None
                item.update(realized=realized, move_pct=move, inside=abs(move) <= item["band_pct"],
                            model_closer=(abs(math.log(rv / v["sigma"])) < abs(math.log(rv / base)))
                            if base else None,
                            vix=iv, vix_above=(iv > realized) if iv else None,
                            priced_above=(iv > v["sigma"]) if iv else None, big_next=abs(float(r[0])) >= 0.01)
            s["volatility"] = item
        if p.get("regime"):
            s["regime"] = p["regime"]["regime"]
        f = p.get("fall")
        if f:
            if falls is None:
                falls = _fall_actuals(bars)
            lo, hi = (f.get("vol_band") or [None, None])[:2]
            item = {"move_pct": f["move_pct"], "band": f.get("band"), "median": f.get("vol_median"), "lo": lo,
                    "hi": hi, "actual": None}
            got = falls.get(row["day"])
            if got and got[0] is not None and i + 1 < len(bars):
                item.update(actual=got[0], inside=(lo is not None and hi is not None and lo <= got[0] <= hi),
                            vix_actual=got[1], r80=_log_position(got[0], f.get("vol_median"), lo, hi))
            s["fall"] = item
        out.append(s)
    return out


def _position(x: float, mid, lo, hi) -> float | None:
    """Where x falls against a range around mid: 0 at mid, 1 at the range's edge on its side, >1 outside. Widening
    the range by s around mid makes it hold exactly when this is at most s."""
    if None in (mid, lo, hi):
        return None
    span = (hi - mid) if x >= mid else (mid - lo)
    return abs(x - mid) / span if span > 0 else None


def _log_position(x, mid, lo, hi) -> float | None:
    if None in (x, mid, lo, hi) or min(x, mid, lo, hi) <= 0:
        return None
    return _position(math.log(x), math.log(mid), math.log(lo), math.log(hi))


def _scale_from(positions: list, target: float, window: int, least: int) -> float | None:
    """The widening that would have made the range hold `target` of the last `window` results."""
    xs = [x for x in positions if x is not None][-window:]
    if len(xs) < least:
        return None
    return float(min(max(np.quantile(xs, target), 0.8), 2.0))


def walk_forward(scored: list[dict]) -> dict:
    """For each day, the gap and fall scales from the results known before it (one row per day, live first), and
    the scales to use now. Adds in90_cal / in50_cal / inside_cal to each scored result with a scale."""
    by_day: dict[str, dict] = {}
    for s in scored:
        if s["day"] not in by_day or s["source"] == "live":
            by_day[s["day"]] = s
    days = sorted(by_day)
    gap_pos, fall_pos, scales = [], [], {}
    for d in days:
        scales[d] = (_scale_from(gap_pos, 0.9, GAP_WINDOW, GAP_MIN), _scale_from(fall_pos, 0.8, FALL_WINDOW, FALL_MIN))
        s = by_day[d]
        g, f = s.get("gap"), s.get("fall")
        if g and g.get("r90") is not None:
            gap_pos.append(g["r90"])
        if f and f.get("r80") is not None:
            fall_pos.append(f["r80"])
    for s in scored:
        gs, fs = scales.get(s["day"], (None, None))
        g, f = s.get("gap"), s.get("fall")
        if g and gs is not None and g.get("r90") is not None:
            g.update(scale=gs, in90_cal=g["r90"] <= gs, in50_cal=(g["r50"] is not None and g["r50"] <= gs))
        if f and fs is not None and f.get("r80") is not None:
            f.update(scale=fs, inside_cal=f["r80"] <= fs)
    gap_now = _scale_from(gap_pos, 0.9, GAP_WINDOW, GAP_MIN)
    fall_now = _scale_from(fall_pos, 0.8, FALL_WINDOW, FALL_MIN)
    return {"gap": {"scale": gap_now, "nights": min(len(gap_pos), GAP_WINDOW), "through": days[-1] if days else None},
            "fall": {"scale": fall_now, "falls": min(len(fall_pos), FALL_WINDOW)}}


def _qlike(h, r) -> float | None:
    h, r = np.asarray(h, dtype=float), np.maximum(np.asarray(r, dtype=float), 1e-3)
    ok = np.isfinite(h) & (h > 0)
    if not ok.any():
        return None
    x = r[ok] ** 2 / h[ok] ** 2
    return float(np.mean(x - np.log(x) - 1.0))


def _share(xs) -> float | None:
    xs = [bool(x) for x in xs if x is not None]
    return sum(xs) / len(xs) if xs else None


def _mean(xs) -> float | None:
    xs = [float(x) for x in xs if x is not None]
    return float(np.mean(xs)) if xs else None


def _calibration(share: float | None, target: float, n_eff: float, wide: str, narrow: str) -> str:
    if share is None or n_eff < 15:
        return "too few results yet"
    tol = 2.0 * math.sqrt(target * (1 - target) / n_eff)
    if share < target - tol:
        return narrow
    if share > target + tol:
        return wide
    return "about right"


def summarize(scored: list[dict]) -> dict:
    out: dict = {}
    gaps = [s["gap"] for s in scored if s.get("gap") and s["gap"]["actual"] is not None]
    if gaps:
        in90 = _share(g["in90"] for g in gaps)
        cal = [g for g in gaps if "in90_cal" in g]
        in90c = _share(g["in90_cal"] for g in cal)
        out["gap"] = {"n": len(gaps), "in90": in90, "in50": _share(g["in50"] for g in gaps),
                      "calibrated": {"n": len(cal), "in90": in90c, "in50": _share(g["in50_cal"] for g in cal),
                                     "scale_avg": _mean(g["scale"] for g in cal),
                                     "in90_raw_same_nights": _share(g["in90"] for g in cal),
                                     "verdict": _calibration(in90c, 0.9, len(cal), "range too wide",
                                                             "range still too narrow")} if cal else None,
                      "p_half": _mean(g["p_half"] for g in gaps), "half": _share(g["half"] for g in gaps),
                      "p_one": _mean(g["p_one"] for g in gaps), "one": _share(g["one"] for g in gaps),
                      "verdict": _calibration(in90, 0.9, len(gaps), "range too wide: gaps were smaller than it said",
                                              "range too narrow: more big gaps than it said")}
    vols = [s["volatility"] for s in scored if s.get("volatility") and s["volatility"]["realized"] is not None]
    if vols:
        k = max(vols[-1]["sessions"], 1)
        inside = _share(v["inside"] for v in vols)
        ratios = [v["realized"] / v["forecast"] for v in vols if v["forecast"]]
        priced = [v for v in vols if v.get("priced_above")]
        realized = [v["realized"] for v in vols]
        q_model = _qlike([v["forecast"] for v in vols], realized)
        q_base = _qlike([v.get("base") for v in vols], realized)
        q_vix = _qlike([v.get("vix") for v in vols], realized)
        out["volatility"] = {
            "n": len(vols), "sessions": k, "inside": inside,
            "ratio_median": float(np.median(ratios)) if ratios else None,
            "model_closer": _share(v.get("model_closer") for v in vols),
            "qlike_model": q_model, "qlike_20d": q_base, "qlike_vix": q_vix,
            "better_than_20d": (1 - q_model / q_base) if q_model is not None and q_base else None,
            "better_than_vix": (1 - q_model / q_vix) if q_model is not None and q_vix else None,
            "forecast_avg": _mean(v["forecast"] for v in vols),
            "realized_rms": float(math.sqrt(np.mean(np.square(realized)))),
            "vix_above": _share(v.get("vix_above") for v in vols),
            "priced_above_n": len(priced), "priced_above_held": _share(v["vix_above"] for v in priced),
            "verdict": _calibration(inside, 0.6827, len(vols) / k, "too cautious: Nifty moved less than it said",
                                    "too low: Nifty moved more than it said")}
    regimes: dict[str, list] = {}
    for s in scored:
        v = s.get("volatility")
        if s.get("regime") and v and v["realized"] is not None:
            regimes.setdefault(s["regime"], []).append(v)
    if regimes:
        rows = [{"regime": name, "n": len(vs), "realized": _mean(v["realized"] for v in vs),
                 "big_next": _share(v["big_next"] for v in vs)} for name, vs in regimes.items()]
        order = {"calm": 0, "trending": 1, "stressed": 2}
        rows.sort(key=lambda r: order.get(r["regime"], 9))
        calm = next((r for r in rows if r["regime"] == "calm"), None)
        hot = next((r for r in rows if r["regime"] == "stressed"), None)
        if calm and hot and min(calm["n"], hot["n"]) >= 5:
            verdict = ("stressed days were followed by bigger moves than calm days" if hot["realized"] > calm["realized"]
                       else "stressed days were NOT followed by bigger moves")
        else:
            verdict = "not enough stressed and calm days to compare yet"
        out["regime"] = {"rows": rows, "verdict": verdict}
    falls = [s["fall"] for s in scored if s.get("fall") and s["fall"]["actual"] is not None]
    if falls:
        inside = _share(f["inside"] for f in falls)
        cal = [f for f in falls if "inside_cal" in f]
        insc = _share(f["inside_cal"] for f in cal)
        out["fall"] = {"n": len(falls), "inside": inside, "median_said": _mean(f["median"] for f in falls),
                       "calibrated": {"n": len(cal), "inside": insc, "scale_avg": _mean(f["scale"] for f in cal),
                                      "inside_raw_same_falls": _share(f["inside"] for f in cal),
                                      "verdict": _calibration(insc, 0.8, len(cal), "range too wide",
                                                              "range still too narrow")} if cal else None,
                       "median_actual": float(np.median([f["actual"] for f in falls])),
                       "verdict": _calibration(inside, 0.8, len(falls), "range too wide", "range too narrow")}
    return out


def scorecard(rows: list[dict], bars, cutoff: str | None = None) -> dict:
    """Summaries for the live record, the replayed days after training (a true test) and the replayed days
    inside the training period, plus the latest days one by one (live preferred)."""
    scored = score_rows(rows, bars)
    calibration = walk_forward(scored)
    groups = []
    spec = (
        ("live", "Recorded live", "saved by the desk after each close: the real test",
         lambda s: s["source"] == "live"),
        ("test", "Replayed after training", f"days after {cutoff}, which the models were not trained on",
         lambda s: s["source"] == "replay" and cutoff is not None and s["day"] > cutoff),
        ("replay", "Replayed past year", "each day sees only the bars up to it, but the models' settings were "
         "trained on the full history, so this flatters them", lambda s: s["source"] == "replay"
         and (cutoff is None or s["day"] <= cutoff)),
    )
    for key, label, note, keep in spec:
        part = [s for s in scored if keep(s)]
        if part:
            groups.append({"key": key, "label": label, "note": note, "days": len(part),
                           "first": part[0]["day"], "last": part[-1]["day"], "summary": summarize(part)})
    by_day: dict[str, dict] = {}
    for s in scored:
        if s["day"] not in by_day or s["source"] == "live":
            by_day[s["day"]] = s
    recent = [by_day[d] for d in sorted(by_day, reverse=True)[:RECENT]]
    return {"groups": groups, "recent": recent, "cutoff": cutoff, "forecasts": len(rows), "calibration": calibration}
