"""The Models page: every trained model, what it says now, and what it says about each open SimLab position.

Read-only: nothing here changes a position. The numbers come from the same functions the desk's decisions use
(regime_view, forecast_report, fall_table_cached, gap_model_cached), on the stored real Nifty history.
"""
from __future__ import annotations

import math
from datetime import date, datetime, timedelta

import numpy as np

from .clock import market_zone, next_operating_day, session_bounds, tau_years
from .config import DEFAULT, Settings
from .model import finite
from .pricing import black_76_value, intrinsic
from .volatility import TRADING_DAYS_PER_YEAR

# What each model answers, where the desk uses it, and how to read its validation, in plain words.
MODELS = (
    ("volatility", "Volatility forecast",
     "How much is Nifty likely to move from now to expiry?",
     ["Strategies: IV vs forecast and the buying edge table", "Trade evaluator: expected move behind every check",
      "Picker", "Models page: expiry odds of each SimLab position"]),
    ("regime", "Market regime",
     "Is the market calm, trending or stressed today?",
     ["Market tiles", "Picker and trade generator: which strategies fit", "Overnight planner",
      "Exit manager's fall rule", "Models page"]),
    ("fall", "Fall response",
     "After a fall like today's, what usually happens to volatility and VIX next?",
     ["Trade evaluator: fall check (also in the paper trade generator)", "Exit manager: tighten or exit after a fall",
      "Models page: warning on SimLab selling positions"]),
    ("gap", "Overnight gap",
     "How far could Nifty open from tonight's close?",
     ["Carry decision (Strategies)", "Overnight planner (Positions)", "Models page: overnight risk of each SimLab "
      "position"]),
    ("premium", "Premium (IV change)",
     "Where will an option's IV and premium be at the next close?", []),
    ("move", "Next-day move",
     "Will Nifty's next close be up or down beyond the costs?", []),
)


def _pct(x, d=1):
    return None if x is None or not finite(x) else round(float(x) * 100.0, d)


def _score(key: str, raw: dict) -> tuple[str, bool]:
    """(plain one-line validation result, used by the desk)."""
    v = raw.get("validation") or {}
    try:
        if key == "volatility":
            g = v["gjr_garch"]["overall"]
            return (f"Next-day volatility {g['improvement_pct']:+.1f}% better than the 20-day average (QLIKE) over "
                    f"{g['days']:,} days of walk-forward tests", True)
        if key == "regime":
            m, r = v["model"], v["rules"]
            return (f"Explains {m['explained_share'] * 100:.0f}% of the variation in volatility against "
                    f"{r['explained_share'] * 100:.0f}% for simple rules; flagged 'stressed' before "
                    f"{m['stressed_before_wildest_tenth'] * 100:.0f}% of the wildest days", bool(v.get("beats_rules")))
        if key == "fall":
            o = v["out_of_sample"]["vol_multiple_1"]
            return (f"Next-session volatility after {o['falls']} falls since 2019: {o['improvement_pct']:+.0f}% better "
                    f"than ignoring the fall; {o['inside_10_90'] * 100:.0f}% inside its 10-90% range", True)
        if key == "gap":
            o = v["out_of_sample"]["recent_conditioned_vix_scaled"]
            used = raw.get("conditions_used") or {}
            extra = ("; events and the US cue tried, no gain, not used" if raw.get("conditions_validation")
                     and not (used.get("event") or used.get("cue")) else "")
            return (f"{o['nights']:,} nights since 2021: {o['improvement_pct']:+.1f}% better than all past gaps, "
                    f"{o['inside_10_90'] * 100:.0f}% inside its 10-90% range{extra}", True)
        if key == "premium":
            p = v["premium"]
            return (f"Better IV change, but premiums {p['improvement_pct']:+.0f}% further off than 'IV unchanged': "
                    "not used", bool(raw.get("used_by_desk")))
        if key == "move":
            m = v["overall"]["model"]
            return (f"{m['calls']} calls, {m['hit_rate'] * 100:.0f}% right, {m['avg_move_after_costs']:+.0f} points "
                    f"after costs; the rule beat it in {4 - int(v.get('folds_won', 0))} of 4 periods: not used", False)
    except (KeyError, TypeError, ZeroDivisionError):
        pass
    return ("no validation stored", False)


def model_cards() -> list[dict]:
    from .trained import load_model_json

    out = []
    for key, name, question, uses in MODELS:
        raw = load_model_json(key)
        if raw is None:
            out.append({"key": key, "name": name, "question": question, "trained": False, "used": False,
                        "score": "not trained", "uses": []})
            continue
        score, used = _score(key, raw)
        hist = raw.get("history") or {}
        out.append({"key": key, "name": name, "question": question, "trained": True, "used": used,
                    "trained_at": raw.get("trained_at"), "data_from": hist.get("first_day"),
                    "data_to": hist.get("last_day"), "days": hist.get("days"), "score": score,
                    "uses": uses if used else [], "note": str(raw.get("use") or "")})
    return out


# ---- what the models say now ------------------------------------------------------------------------------

def _important_ahead(events, now: datetime, until: datetime, cfg: Settings) -> list:
    zone = market_zone(cfg)
    return sorted((e for e in events or () if e.importance >= 3
                   and now < datetime.combine(e.day, e.at or cfg.market_open, zone) <= until),
                  key=lambda e: (e.day, e.at or cfg.market_open))


def market_now(bars, spot: float, vix: float, now: datetime, events=(), iv: float | None = None,
               expiry: date | None = None, cfg: Settings = DEFAULT, holidays=frozenset(), calibrated: bool = True) -> dict:
    """Regime, volatility forecast, fall response and tonight's gap distribution, from the trained models. With
    `calibrated` (the default) the gap and fall ranges are widened as the track record says; the track record
    itself saves the raw ones."""
    from .calibration import scale
    from .carry import close_strength, gap_exposed_opens, gap_model_cached, strength_bin
    from .fall_response import fall_table_cached, session_move_pct
    from .regime import regime_view
    from .volatility import forecast_report

    out: dict = {"spot": spot, "vix": vix, "at": now.isoformat(timespec="minutes"), "bars": len(bars or ())}
    if not bars or len(bars) < 60 or not finite(spot):
        out["error"] = "not enough daily history for the models"
        return out
    reg = None
    try:
        reg = regime_view(bars)
    except Exception as err:      # the page still shows the rest
        out["regime_error"] = str(err)
    regime = reg["regime"] if reg else "calm"
    if reg:
        out["regime"] = {"regime": regime, "probability": reg["probability"], "probabilities": reg["probabilities"],
                         "rules": reg.get("rules"), "day": reg["day"]}

    days = max(tau_years(now, expiry, cfg) * cfg.year_days, 0.25) if expiry else 5.0
    rep = forecast_report(bars, iv=iv, days_to_expiry=days)
    sessions = rep["sessions_to_expiry"]
    sigma = rep["to_expiry"]
    move_1sd = spot * sigma * math.sqrt(sessions / TRADING_DAYS_PER_YEAR)
    out["volatility"] = {"model": rep["model"], "next_day": rep["forecasts"].get(rep["model"], {}).get("next_day"),
                         "to_expiry": sigma, "sessions": sessions, "expiry": expiry.isoformat() if expiry else None,
                         "move_1sd_points": move_1sd, "range_1sd": [spot - move_1sd, spot + move_1sd],
                         "realized_20": rep["realized"]["multi_20"], "iv": iv, "gap": rep.get("gap")}

    move = session_move_pct(bars, spot, now.date())
    table = fall_table_cached(bars)
    if table is not None and finite(move):
        resp = table.lookup(move, regime)
        out["fall"] = {"move_pct": move, "is_fall": resp.is_fall, "text": resp.text(1),
                       "vol_next_session": resp.vol_median(1) if resp.is_fall else None,
                       "vix_next_session": resp.vix_median() if resp.is_fall else None, "band": resp.band,
                       "count": resp.count}
        if resp.is_fall:
            one = resp.vol_multiple.get(1) or resp.vol_multiple.get("1") or {}
            band = [one.get("q10"), one.get("q90")]
            s = scale("fall") if calibrated else 1.0
            mid = one.get("q50")
            if s != 1.0 and all(x is not None and x > 0 for x in (*band, mid)):
                band = [math.exp(math.log(mid) + s * (math.log(x) - math.log(mid))) for x in band]
                out["fall"]["range_scale"] = s
            out["fall"]["vol_band_1"] = band
            out["fall"]["vix_band"] = [resp.vix_change.get("q10"), resp.vix_change.get("q90")]
    elif finite(move):
        out["fall"] = {"move_pct": move, "is_fall": False, "text": f"move {move:+.2f}% (no fall table)"}

    # Tonight's gap: the model's conditions as the carry decision reads them.
    nxt = next_operating_day(now.date(), holidays)
    last = bars[-1]
    after_close = str(last["day"])[:10] == now.date().isoformat()
    strength = close_strength(last) if after_close else 0.5
    tonight = _important_ahead(events, now, session_bounds(nxt, cfg)[0], cfg)
    cond = {"regime": regime, "strength": strength_bin(strength),
            "event": nxt in gap_exposed_opens(tonight, [now.date(), nxt]), "long_break": (nxt - now.date()).days > 1}
    gm = gap_model_cached(bars)
    sample, basis = gm.scaled_sample(vix if finite(vix) else None, calibrate=calibrated, regime_first=True, **cond)
    if len(sample):
        q = np.quantile(sample, [0.05, 0.25, 0.5, 0.75, 0.95])
        out["gap"] = {"next_open": nxt.isoformat(), "nights": int(len(sample)), "basis": basis, "conditions": cond,
                      "range_scale": scale("gap") if calibrated else 1.0,
                      "close_strength_known": after_close, "quantiles_pct": {k: float(v) * 100 for k, v in
                                                                             zip(("q05", "q25", "q50", "q75", "q95"), q)},
                      "beyond_half_pct": float(np.mean(np.abs(sample) >= 0.005)),
                      "beyond_one_pct": float(np.mean(np.abs(sample) >= 0.01)),
                      "points_q05_q95": [spot * (math.exp(q[0]) - 1), spot * (math.exp(q[-1]) - 1)],
                      "events_tonight": [f"{e.title} ({e.day} {e.at.strftime('%H:%M') if e.at else ''})"
                                         for e in tonight]}
        out["_gap_sample"] = sample
    out["events_ahead"] = [{"day": e.day.isoformat(), "at": e.at.strftime("%H:%M") if e.at else None,
                            "category": e.category, "title": e.title}
                           for e in _important_ahead(events, now, now + timedelta(days=21), cfg)[:6]]
    out["_sigma"] = sigma
    return out


# ---- what they say about each SimLab position ---------------------------------------------------------------

def _leg_value(leg, spot: float, tau: float, iv: float, cfg: Settings) -> float:
    if tau <= 0:
        return intrinsic(leg.kind, spot, leg.strike)
    return black_76_value(spot, leg.strike, tau, max(iv, cfg.iv_floor), cfg.carry_rate, leg.kind)


def _position_pnl_at(pos, spot: float, now: datetime, nights: float, cfg: Settings) -> float:
    total = 0.0
    for leg in pos.legs:
        qty = leg.side * leg.units * pos.multiple
        if leg.status != "open":
            total += qty * ((leg.exit_price if leg.exit_price is not None else leg.entry) - leg.entry)
            continue
        tau = max(tau_years(now, leg.expiry, cfg) - nights / cfg.year_days, 0.0)
        iv = leg.entry_iv if finite(leg.entry_iv) and leg.entry_iv > 0 else 0.15
        total += qty * (_leg_value(leg, spot, tau, iv, cfg) - leg.entry)
    return total


def _expiry_odds(pos, spot: float, sigma: float, now: datetime, cfg: Settings) -> dict | None:
    """P and L at the nearest expiry of the open legs (later legs at their model value then) over a lognormal
    Nifty with the forecast volatility: chance of a profit, breakevens."""
    legs = [leg for leg in pos.legs if leg.status == "open"]
    if not legs or not (finite(sigma) and sigma > 0):
        return None
    first = min(leg.expiry for leg in legs)
    sessions = max(np.busday_count(now.date(), first) + 1, 1)
    sd = sigma * math.sqrt(sessions / TRADING_DAYS_PER_YEAR)
    z = np.linspace(-4.0, 4.0, 161)
    grid = spot * np.exp(sd * z - 0.5 * sd * sd)
    weight = np.exp(-0.5 * z * z)
    weight /= weight.sum()
    at = datetime.combine(first, cfg.market_close, market_zone(cfg))
    pnl = np.array([_position_pnl_at(pos, s, at, 0.0, cfg) for s in grid])
    sign = np.sign(pnl)
    crossings = [float(grid[i] + (grid[i + 1] - grid[i]) * (-pnl[i]) / (pnl[i + 1] - pnl[i]))
                 for i in range(len(grid) - 1) if sign[i] != sign[i + 1] and pnl[i + 1] != pnl[i]]
    return {"expiry": first.isoformat(), "sessions": int(sessions), "chance_profit": float(weight[pnl > 0].sum()),
            "expected_pnl": float((weight * pnl).sum()), "breakevens": [round(c, 0) for c in crossings],
            "range_1sd": [spot * math.exp(-sd), spot * math.exp(sd)]}


def position_insights(lab, market: dict, now: datetime, cfg: Settings = DEFAULT) -> list[dict]:
    """Per open SimLab position: overnight risk from the gap model, expiry odds from the volatility forecast,
    the fall-response warning, the regime and the events before expiry."""
    from .fall_response import FallRules

    spot = lab.sim_spot if finite(getattr(lab, "sim_spot", math.nan)) else market.get("spot")
    sample = market.get("_gap_sample")
    sigma = market.get("_sigma")
    fall = market.get("fall") or {}
    regime = (market.get("regime") or {}).get("regime")
    rules = FallRules()
    out = []
    for pos in lab.positions:
        if pos.status != "open" or not finite(spot):
            continue
        open_legs = [leg for leg in pos.legs if leg.status == "open"]
        credit = sum(-leg.side * leg.units * pos.multiple * leg.entry for leg in open_legs)
        seller = credit > 0
        pnl_now = lab._position_pnl(pos)
        item = {"trade_id": pos.trade_id, "title": pos.title, "pnl": pnl_now, "sl_gd": pos.sl_gd,
                "target_gd": pos.target_gd, "side": "net seller" if seller else "net buyer", "notes": []}
        if sample is not None and len(sample):
            nxt = date.fromisoformat(market["gap"]["next_open"])
            open_dt = session_bounds(nxt, cfg)[0]
            nights = max((open_dt - now).total_seconds() / 86400.0, 0.0)
            qs = np.quantile(sample, np.linspace(0.01, 0.99, 41))
            # The change the model gives, added to the P and L now (the model's own level may differ a little
            # from the lab's prices).
            base = _position_pnl_at(pos, spot, now, 0.0, cfg)
            pnls = np.array([pnl_now + _position_pnl_at(pos, spot * math.exp(g), now, nights, cfg) - base
                             for g in qs])
            item["overnight"] = {"next_open": nxt.isoformat(), "pnl_q05": float(np.interp(0.05, np.linspace(0.01, 0.99, 41), np.sort(pnls))),
                                 "pnl_median": float(np.median(pnls)), "pnl_worst_1pct": float(pnls.min()),
                                 "chance_below_sl": float(np.mean(pnls <= pos.sl_gd)),
                                 "basis": market["gap"]["basis"], "nights": market["gap"]["nights"]}
            if item["overnight"]["chance_below_sl"] >= 0.05:
                item["notes"].append(f"{item['overnight']['chance_below_sl'] * 100:.0f}% chance the next open is "
                                     f"already beyond the SL (from {market['gap']['nights']} past nights like tonight)")
        odds = _expiry_odds(pos, spot, sigma, now, cfg) if sigma else None
        if odds:
            item["expiry_odds"] = odds
        if fall.get("is_fall") and seller:
            mult = fall.get("vol_next_session")
            if finite(mult) and mult >= rules.exit_multiple:
                item["notes"].append(f"Fall response: after such a fall the next session's volatility is usually "
                                     f"x{mult:.2f}: the exit manager's rule would exit a selling position")
            elif finite(mult) and mult >= rules.tighten_multiple:
                item["notes"].append(f"Fall response: next session's volatility usually x{mult:.2f}: the exit "
                                     f"manager's rule would tighten the SL")
        if regime == "stressed" and seller:
            item["notes"].append("Regime is stressed: selling risk is higher than usual")
        if open_legs:
            first = min(leg.expiry for leg in open_legs)
            until = session_bounds(first, cfg)[1]
            ahead = [e for e in market.get("events_ahead") or ()
                     if datetime.combine(date.fromisoformat(e["day"]), datetime.strptime(e["at"], "%H:%M").time()
                                         if e["at"] else cfg.market_open, market_zone(cfg)) <= until]
            if ahead:
                item["events_before_expiry"] = ahead
                item["notes"].append(f"Before expiry: {ahead[0]['title']} on {ahead[0]['day']}"
                                     + (f" and {len(ahead) - 1} more" if len(ahead) > 1 else ""))
        out.append(item)
    return out


# ---- where each part of the desk runs and keeps its state -----------------------------------------------------

def runtime_map(guard_info: dict | None = None) -> list[dict]:
    g = guard_info or {}
    return [
        {"part": "Desk (web server)", "runs": "process optionselling-desk",
         "keeps": "memory, saved to desk.session.pickle every few seconds and at stop",
         "what": "pages, SimLab positions and GTTs, paper trades, the market clock"},
        {"part": "Exit guard", "runs": "process optionselling-exits (its own)",
         "keeps": "SQLite: exit_book, exit_events, process_heartbeats; highest P and L per position in memory",
         "what": f"SL and target exits of live SimLab positions every 15 s — now: {g.get('status', 'not running')}"},
        {"part": "Trained models", "runs": "inside the desk process, loaded once and cached in memory",
         "keeps": "files optionselling/trained/*.json (read-only, shipped with the code)",
         "what": "volatility, regime, fall, gap (premium and move trained but not used)"},
        {"part": "Daily history, events, US closes", "runs": "desk",
         "keeps": "SQLite tables daily_bars, events, global_cues (seeded from trained/*.csv at start)",
         "what": "what the models read"},
        {"part": "Track record", "runs": "desk: saves after each close; the past-year replay runs once in a "
                                           "low-priority background thread (again only after a retrain)",
         "keeps": "SQLite model_forecasts (what the models said); scores worked out from daily_bars when asked",
         "what": "did the gap, volatility, regime and fall models get it right"},
        {"part": "Paper trades and journal", "runs": "desk", "keeps": "SQLite sim_trades, sim_journal",
         "what": "every trade and change, kept for good"},
        {"part": "Broker token and secrets", "runs": "—",
         "keeps": "private files in ~/.config/optionselling (never in git or the database)",
         "what": "read by the desk and the exit guard"},
    ]
