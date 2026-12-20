"""Step 25: a strategy ranker trained on history ("which strategy now?").

Data. Every session from 2009 to 2026 (the shipped Nifty and India VIX closes) is replayed: at the close each
of the library's strategies is built on a chain priced from that day's close and VIX (the synthetic feed's IV
smile around the VIX level, Black-76, the next weekly expiry), then managed the way the desk manages it:

* a sale is held to expiry, checked at each later close against its stop and target (exit_levels), and settled at
  expiry; a buy is held to the next close (the daily history has no intraday prices, so the desk's intraday
  buys are replayed as one-night holds);
* later closes are valued with that day's spot and VIX on the same smile; costs are the desk's round trip.

The label is the result as a share of the capital the trade ties up: the desk's margin estimate for anything
with a short leg, the premium for a plain buy.

Features are known at the decision close only: the VIX level, its changes and its rank over the last year,
realised volatility over 5, 20 and 60 sessions, the VIX minus realised volatility, the 1, 5 and 20-session moves
in standard moves, the distance from the 20-session average, the day's range and opening gap, the rule-based
regime, the sessions to expiry, the weekday, and a scheduled major event before expiry. The strategy enters
through its own exposures (optionselling.suggest.profile: direction, volatility, big move, time decay, capped
risk, credit or debit) rather than its name, so one model covers every strategy.

Model: gradient-boosted trees (the premium model's numpy StagedTrees) for the label. Validation is walk-forward
by year (fit on every earlier year, score the next, never look ahead); each day the model's best pick is compared
with the rule-based suggester's best pick (optionselling.suggest.fit on the same day), the best single strategy
of the training years, and the average strategy. Real option prices (NSE's daily F&O files) give a second check
on days the synthetic chain cannot speak for.
"""
from __future__ import annotations

import math
from bisect import bisect_right
from dataclasses import dataclass
from datetime import date, datetime, timedelta

import numpy as np

from .config import DEFAULT, Settings
from .costs import CostModel
from .model import finite
from .strategies import FULL_LIBRARY, StrategyBuild, build, extremes, is_plain_buy, margin_estimate, payoff_today

TUESDAY_FROM = date(2025, 9, 1)      # Nifty weekly expiry moved from Thursday to Tuesday
SMILE_SLOPE, SMILE_CURVE = -0.6, 3.0  # the synthetic feed's smile
YEAR = 365.0

DAY_FEATURES = ("vix", "vix_chg1", "vix_chg5", "vix_rank", "rv5", "rv20", "rv60", "vrp5", "vrp20", "ret1_z", "ret5_z",
                "ret20_z", "ma20_gap", "range", "gap", "regime_trending", "regime_stressed", "sessions_left",
                "weekday", "event_ahead")
STRATEGY_FEATURES = ("buying", "credit", "defined_risk", "legs", "direction", "volatility", "big_move", "theta_share",
                     "premium_share", "max_loss_share", "max_profit_share", "width")
FEATURES = DAY_FEATURES + STRATEGY_FEATURES


def _d(x) -> date:
    return x if isinstance(x, date) else date.fromisoformat(str(x)[:10])


def expiry_index(days: list[date], t: int) -> int | None:
    """Index of the weekly expiry after day t: the Thursday (Tuesday from September 2025) after it, or the last
    session before that when it is a holiday. Bank Nifty: its next real expiry after day t (weekly to Nov 2024,
    monthly since), from the bhavcopy calendar. Every other index: its own recorded expiries, then its rule
    (underlyings.expiry_calendar)."""
    from .underlyings import ACTIVE
    if not ACTIVE.is_nifty:
        return _calendar_expiry_index(days, t)
    d = days[t]
    weekday = 1 if d >= TUESDAY_FROM else 3
    nominal = d + timedelta(days=(weekday - d.weekday()) % 7 or 7)
    for _ in range(3):
        i = bisect_right(days, nominal) - 1
        if i > t:
            return i if nominal <= days[-1] else None
        nominal += timedelta(days=7)
    return None


_CAL: dict[tuple, list[date]] = {}


def _calendar_expiry_index(days: list[date], t: int) -> int | None:
    from .underlyings import ACTIVE, expiry_calendar
    key = (ACTIVE.key, days[0], days[-1], len(days))
    if key not in _CAL:
        # Bank Nifty goes to banknifty_expiry_calendar inside, as before
        _CAL[key] = expiry_calendar(ACTIVE, days, days[0], days[-1] + timedelta(days=60))
    cal = _CAL[key]
    k = bisect_right(cal, days[t])                  # first expiry strictly after day t
    if k >= len(cal) or cal[k] > days[-1]:
        return None
    i = bisect_right(days, cal[k]) - 1
    return i if i > t else None


def smile_iv(strike: float, fwd: float, vix: float) -> float:
    k = math.log(strike / fwd)
    return max(0.03, vix / 100.0 + SMILE_SLOPE * k + SMILE_CURVE * k * k)


# --------------------------------------------------------------------------------------------
# Features known at the close
# --------------------------------------------------------------------------------------------


def _series(bars):
    close = np.array([float(b["close"]) for b in bars])
    vix = np.array([float(b["vix_close"]) if b.get("vix_close") else np.nan for b in bars])
    return close, vix, np.concatenate([[np.nan], np.diff(np.log(close))])


def _features_at(bars, series, t: int, sessions_left: int, regime: str, event_ahead: bool) -> dict | None:
    close, vix, r = series
    if t < 260 or not np.isfinite(vix[t]) or not np.isfinite(vix[t - 5]) or not np.isfinite(vix[t - 1]):
        return None

    def rv(n):
        return float(np.std(r[t - n + 1:t + 1]) * math.sqrt(252))

    sd = float(np.std(r[t - 59:t + 1])) or 1e-9
    year = vix[t - 250:t + 1]
    year = year[np.isfinite(year)]
    trend_z = math.log(close[t] / close[t - 5]) / (sd * math.sqrt(5))
    return {
        "vix": vix[t], "vix_chg1": vix[t] - vix[t - 1], "vix_chg5": vix[t] - vix[t - 5],
        "vix_rank": float(np.mean(year <= vix[t])) if len(year) else np.nan,
        "rv5": rv(5), "rv20": rv(20), "rv60": rv(60), "vrp5": vix[t] / 100 - rv(5), "vrp20": vix[t] / 100 - rv(20),
        "ret1_z": r[t] / sd, "ret5_z": trend_z,
        "ret20_z": math.log(close[t] / close[t - 20]) / (sd * math.sqrt(20)),
        "ma20_gap": close[t] / float(np.mean(close[t - 19:t + 1])) - 1,
        "range": (float(bars[t]["high"]) - float(bars[t]["low"])) / close[t],
        "gap": float(bars[t]["open"]) / close[t - 1] - 1,
        "regime_trending": float(regime == "trending"), "regime_stressed": float(regime == "stressed"),
        "sessions_left": float(sessions_left), "weekday": float(_d(bars[t]["day"]).weekday()),
        "event_ahead": float(bool(event_ahead)), "_trend_z": trend_z, "_regime": regime,
    }


def _major_days(events) -> list[date]:
    return sorted(_d(e.day) for e in events if getattr(e, "importance", 0) >= 3)


def day_feature_table(bars, events=()) -> list[dict | None]:
    """One dict per bar (None where the history is too short, the VIX is missing or no expiry follows)."""
    from .volatility import rule_regime

    days = [_d(b["day"]) for b in bars]
    series = _series(bars)
    regimes = rule_regime(bars)
    major = _major_days(events)
    out: list[dict | None] = []
    for t in range(len(bars)):
        e = expiry_index(days, t)
        f = None if e is None else _features_at(
            bars, series, t, e - t, regimes.get(bars[t]["day"], "calm"), any(days[t] < x <= days[e] for x in major))
        if f is not None:
            f["_expiry"] = e
        out.append(f)
    return out


def live_features(bars, spot: float, vix: float, now: datetime, expiry: date, sessions_left: int, events=(),
                  today: dict | None = None) -> dict | None:
    """The day's features now: the stored daily bars before today plus today's bar so far (open, high and low
    from `today` when known; the previous close as the open otherwise), the live spot and VIX as its close."""
    from .volatility import rule_regime

    day = now.date()
    before = [b for b in bars if _d(b["day"]) < day]
    if len(before) < 261 or not spot or not vix:
        return None
    prev = float(before[-1]["close"])
    today = today or {}
    bar = {"day": day.isoformat(), "open": float(today.get("open") or prev), "close": float(spot),
           "high": max(float(today.get("high") or spot), spot), "low": min(float(today.get("low") or spot), spot),
           "vix_close": float(vix)}
    rows = before[-300:] + [bar]
    regime = rule_regime(rows).get(bar["day"], "calm")
    ahead = any(day < x <= expiry for x in _major_days(events))
    return _features_at(rows, _series(rows), len(rows) - 1, sessions_left, regime, ahead)


def strategy_features(b: StrategyBuild, p, capital: float, family: str, spot: float) -> dict:
    mp, ml = extremes(b)
    strikes = [c.strike for c in b.legs]
    return {
        "buying": float(family == "buying"), "credit": float(b.net_premium() > 0), "defined_risk": float(p.defined_risk),
        "legs": float(len(b.legs)), "direction": p.direction, "volatility": p.volatility, "big_move": p.big_move,
        "theta_share": p.theta / p.scale, "premium_share": b.net_premium() / capital,
        "max_loss_share": max(ml / capital, -20.0) if math.isfinite(ml) else -20.0,
        "max_profit_share": min(mp / capital, 20.0) if math.isfinite(mp) else 20.0,
        "width": (max(strikes) - min(strikes)) / spot,
    }


def capital_of(b: StrategyBuild, spot: float, tau: float, rate: float, cfg: Settings) -> float:
    """What the trade ties up: the premium for a plain buy; otherwise what a broker blocks (scan loss, the 2%
    exposure margin on every short leg and the premium of bought legs), never less than the most it can lose."""
    premium = max(-b.net_premium(), 0.0)
    if is_plain_buy(b):
        return max(premium, 1.0)
    _, ml = extremes(b)
    worst = -ml if math.isfinite(ml) and ml > -1e7 else 0.0
    return max(margin_estimate(b, spot, tau, rate, cfg).broker_total, premium, worst, 1.0)


# --------------------------------------------------------------------------------------------
# Replay
# --------------------------------------------------------------------------------------------


@dataclass
class Outcome:
    pnl: float          # rupees after costs
    capital: float
    exit_session: int   # sessions after entry
    reason: str         # stop | target | expiry | next close

    @property
    def ret(self) -> float:
        return self.pnl / self.capital


def manage(b: StrategyBuild, family: str, path, entry_day: date, expiry_day: date, rate: float, cfg: Settings,
           costs: CostModel, value_at=None) -> Outcome:
    """Hold a built strategy along `path` [(day, spot, vix), ...] after the entry close.
    value_at(b, day, spot, vix, tau_entry) -> P and L before costs, or None where it cannot tell (then, and by
    default, the legs are valued on the VIX smile)."""
    from .strategies import exit_levels

    tau0 = max((expiry_day - entry_day).days, 0) / YEAR
    trip = costs.round_trip(b.legs, b.multiple)
    capital = capital_of(b, b.spot_at_build, tau0, rate, cfg)

    def default_value(b, day, spot, vix, tau_entry):
        ahead = (day - entry_day).days
        tau_j = max(tau_entry - ahead / YEAR, 0.0)
        ratio = math.exp(rate * tau_j)
        return float(payoff_today(b, [spot], tau_entry, rate, lambda c: smile_iv(c.strike, spot * ratio, vix),
                                  futures_ratio=ratio, days_ahead=ahead)[0])

    def worth(day, spot, vix):
        v = value_at(b, day, spot, vix, tau0) if value_at else None
        return default_value(b, day, spot, vix, tau0) if v is None else v

    if family == "buying":
        day, spot, vix = path[0]
        return Outcome(worth(day, spot, vix) - trip, capital, 1, "next close")
    levels = exit_levels(b, cfg)
    for j, (day, spot, vix) in enumerate(path, start=1):
        gd = worth(day, spot, vix) - trip
        if day >= expiry_day:
            return Outcome(gd, capital, j, "expiry")
        if gd <= levels.sl_gd:
            return Outcome(gd, capital, j, "stop")
        if gd >= levels.target_gd:
            return Outcome(gd, capital, j, "target")
    day, spot, vix = path[-1]
    return Outcome(worth(day, spot, vix) - trip, capital, len(path), "expiry")


def synthetic_priced(spot: float, vix: float, day: date, expiry: date, cfg: Settings, seed: int = 0):
    from .clock import market_zone
    from .feeds import SyntheticFeed
    from .pricing import price_chain

    when = datetime.combine(day, cfg.market_close, market_zone(cfg))
    feed = SyntheticFeed(spot=spot, vix=vix, expiries=[expiry, expiry + timedelta(days=7)], move_spot=False,
                         seed=seed, strikes_each_side=30, cfg=cfg)
    return price_chain(feed.fetch_frame(when), cfg, when)


def replay_day(bars, t: int, feats: dict, cfg: Settings = DEFAULT, keys=None, priced=None, value_at=None) -> list[dict]:
    """Rows (one per strategy) for the decision at the close of bars[t]: built on `priced` (a real chain) and valued
    with `value_at` when given, else on the synthetic chain and the VIX smile."""
    from .suggest import fit as rule_fit
    from .suggest import holding_view, profile

    days = [_d(b["day"]) for b in bars]
    e = feats["_expiry"]
    spot, vix = float(bars[t]["close"]), float(bars[t]["vix_close"])
    if not all(bars[j].get("vix_close") for j in range(t + 1, e + 1)):
        return []
    if priced is None:
        try:
            priced = synthetic_priced(spot, vix, days[t], days[e], cfg, seed=t)
        except (ValueError, KeyError):
            return []
    expiry = days[e]
    if expiry not in priced.expiries():
        return []
    costs = CostModel.from_settings(cfg)
    path = [(days[j], float(bars[j]["close"]), float(bars[j]["vix_close"])) for j in range(t + 1, e + 1)]
    situation = rule_situation(feats, spot, vix)
    rows = []
    for key in keys or FULL_LIBRARY:
        template = FULL_LIBRARY[key]
        try:
            b = build(template, priced, expiry, cfg=cfg)
        except (ValueError, KeyError):
            continue
        p = profile(b, priced, *holding_view(template.family, e - t, feats["rv20"]))
        out = manage(b, template.family, path, days[t], expiry, priced.rate, cfg, costs, value_at)
        f = rule_fit(p, situation, template.family, e - t, 300.0)
        row = {"day": bars[t]["day"], "key": key, "ret": out.ret, "pnl": out.pnl, "capital": out.capital,
               "exit": out.reason, "rule_fit": f.score}
        row.update({k: feats[k] for k in DAY_FEATURES})
        row.update(strategy_features(b, p, out.capital, template.family, spot))
        rows.append(row)
    return rows


# --------------------------------------------------------------------------------------------
# Real option prices (NSE's daily F&O files)
# --------------------------------------------------------------------------------------------


def chain_closes(chain_csv) -> dict:
    """{(day, expiry, strike, "CE" or "PE"): close} for every Nifty option in the combined F&O file (NSE carries the
    last price over where a contract did not trade; the settlement price where it has none)."""
    import csv

    out = {}
    with open(chain_csv, newline="", encoding="utf-8") as fh:
        for r in csv.DictReader(fh):
            if r["instrument"] != "OPT":
                continue
            px = float(r["close"] or 0) or float(r["settle"] or 0)
            if px > 0:
                out[(r["day"], r["expiry"], float(r["strike"]), r["kind"])] = px
    return out


def real_value(closes: dict):
    """value_at for manage(): every leg at that day's NSE close, at its intrinsic value on expiry day; None (the
    smile instead) when a leg has no price that day."""
    from .model import Kind

    def value(b, day, spot, vix, tau_entry):
        total = 0.0
        for c in b.legs:
            if day >= c.expiry:
                px = max(spot - c.strike, 0.0) if c.kind is Kind.UPPER else max(c.strike - spot, 0.0)
            else:
                px = closes.get((day.isoformat(), c.expiry.isoformat(), float(c.strike),
                                 "CE" if c.kind is Kind.UPPER else "PE"))
                if px is None:
                    return None
            total += c.side * c.units * b.multiple * (px - c.entry)
        return total

    return value


def real_dataset(bars, chain_csv, events=(), cfg: Settings = DEFAULT, keys=None, say=print) -> list[dict]:
    """Rows for every session the F&O file covers, built on that day's real chain and valued at real closes."""
    from .pricing import price_chain
    from .training import chain_history

    table = day_feature_table(bars, events)
    index = {b["day"]: t for t, b in enumerate(bars)}
    value_at = real_value(chain_closes(chain_csv))
    rows, skipped = [], 0
    for when, frame in chain_history(chain_csv, bars, cfg=cfg):
        t = index.get(when.date().isoformat())
        if t is None or table[t] is None:
            skipped += 1
            continue
        try:
            priced = price_chain(frame, cfg, when)
        except (ValueError, KeyError):
            skipped += 1
            continue
        got = replay_day(bars, t, table[t], cfg, keys, priced=priced, value_at=value_at)
        skipped += not got
        rows.extend(got)
    say(f"real chains: {len({r['day'] for r in rows})} sessions replayed, {skipped} skipped")
    return rows


def rule_situation(feats: dict, spot: float, vix: float, forecast: float | None = None):
    """The picker's Situation from the day's features (walls unknown in the history; the forecast is the
    20-session realised volatility unless given)."""
    from .picker import PickerRules, Situation

    rules = PickerRules()
    tz = feats["_trend_z"]
    trend = int(np.sign(tz)) if abs(tz) >= rules.trend_z else 0
    if feats["_regime"] == "trending" and trend == 0 and tz:
        trend = int(np.sign(tz))
    fc = feats["rv20"] if forecast is None else forecast
    gap = vix / 100 - fc
    verdict = "rich" if gap > rules.iv_band else "cheap" if gap < -rules.iv_band else "fair"
    return Situation(day="", spot=spot, regime=feats["_regime"], regime_probability=math.nan, regime_source="rules",
                     trend=trend, trend_z=tz, strong_trend=abs(tz) >= rules.strong_trend_z, iv=vix / 100, forecast=fc,
                     iv_gap=gap, iv_verdict=verdict, call_wall=math.nan, put_wall=math.nan, inside_range=False,
                     event="scheduled event" if feats["event_ahead"] else None,
                     sharp_fall=feats["ret1_z"] < -rules.sharp_fall_sd, iv_spiked=feats["vix_chg5"] >= rules.iv_spike_points)


def _replay_chunk(args):
    bars, ts, table, cfg = args
    out = []
    for t in ts:
        out.extend(replay_day(bars, t, table[t], cfg))
    return out


def build_dataset(bars, events=(), cfg: Settings = DEFAULT, every: int = 1, workers: int = 1, say=print) -> list[dict]:
    """Rows for every usable session (every `every`-th one), across `workers` processes."""
    table = day_feature_table(bars, events)
    ts = [t for t in range(len(bars)) if table[t] is not None][::every]
    say(f"replaying {len(ts)} sessions x {len(FULL_LIBRARY)} strategies")
    if workers <= 1:
        return _replay_chunk((bars, ts, table, cfg))
    from multiprocessing import get_context

    chunks = [ts[i::workers * 8] for i in range(workers * 8)]
    rows = []
    with get_context("spawn").Pool(workers) as pool:
        for i, part in enumerate(pool.imap_unordered(_replay_chunk, [(bars, c, table, cfg) for c in chunks])):
            rows.extend(part)
            say(f"  {i + 1}/{len(chunks)} chunks, {len(rows)} rows")
    rows.sort(key=lambda r: (r["day"], r["key"]))
    return rows


def matrix(rows, features=FEATURES) -> np.ndarray:
    return np.array([[float(r[f]) if r.get(f) is not None and finite(float(r[f])) else np.nan for f in features]
                     for r in rows])


# --------------------------------------------------------------------------------------------
# The model
# --------------------------------------------------------------------------------------------

# The credit trades the model ranks. Fitted on all 61 strategies the model chased the wildest payoffs (its pick's
# result swung three times as much as a short straddle's for a similar average); on these six it stays steady.
CORE = ("short_straddle", "short_strangle", "iron_condor", "iron_butterfly", "bull_put_spread", "bear_call_spread")
TREE_PARAMS = dict(n_trees=300, learning_rate=0.05, max_depth=3, min_leaf=300, subsample=0.8, early_stop=40,
                   clip=0.005, seed=1)
LABEL_CLIP = 1.5        # results beyond 150% of capital either way are counted as 150%
# walk-forward scores every year from here: the first full year of the index's options with a year of them to learn
# from where they exist (Bank Nifty: weekly options from mid 2016; Fin Nifty options from Jan 2021, Midcap Select
# from Jan 2022, Next 50 from Apr 2024, Sensex weekly again from May 2023). The same years as rank/ranker.rs.
FIRST_TEST_YEAR = {"nifty": 2014, "banknifty": 2017, "sensex": 2024, "finnifty": 2022, "midcpnifty": 2023,
                   "niftynxt50": 2025}.get(__import__("optionselling.underlyings", fromlist=["ACTIVE"]).ACTIVE.key, 2017)


class Ranker:
    """Expected result (share of capital to expiry) of each core credit trade from the day's features and the
    trade's own exposures; stand aside when none is expected to make money."""

    def __init__(self, trees=None, keys=CORE, features=FEATURES, min_edge: float = 0.0):
        self.trees, self.keys, self.features, self.min_edge = trees, tuple(keys), tuple(features), min_edge

    def fit(self, rows) -> "Ranker":
        from .premium_model import StagedTrees

        rows = [r for r in rows if r["key"] in self.keys]
        y = np.clip([r["ret"] for r in rows], -LABEL_CLIP, LABEL_CLIP)
        self.trees = StagedTrees(**TREE_PARAMS).fit(matrix(rows, self.features), y)
        return self

    def predict(self, rows) -> np.ndarray:
        return self.trees.predict(matrix(rows, self.features)) if rows else np.zeros(0)

    def to_dict(self) -> dict:
        return {"keys": list(self.keys), "features": list(self.features), "min_edge": self.min_edge,
                "trees": self.trees.to_dict()}

    @classmethod
    def from_dict(cls, raw: dict) -> "Ranker":
        from .premium_model import StagedTrees

        return cls(StagedTrees.from_dict(raw["trees"]), raw["keys"], raw["features"], raw.get("min_edge", 0.0))


def _stats(values) -> dict:
    v = np.asarray(values, dtype=float)
    if not len(v):
        return {"days": 0}
    sd = float(v.std())
    tail = np.sort(v)[:max(len(v) // 20, 1)]
    return {"days": int(len(v)), "mean_pct": float(v.mean() * 100), "sd_pct": sd * 100,
            "mean_per_sd": float(v.mean() / sd) if sd else 0.0, "worst_5pct_pct": float(tail.mean() * 100),
            "traded_pct": float(np.mean(v != 0) * 100)}


def day_picks(rows, models) -> dict[str, list]:
    """Per day, the result of each way of choosing: the model's best core trade, the same with stand-aside when
    none is expected to make money, always the short straddle, the rule-based fit's best of all strategies in the
    rows and of the core six, and the average of all. `models(day)` gives the Ranker for that day."""
    from collections import defaultdict

    by = defaultdict(dict)
    for r in rows:
        by[r["day"]][r["key"]] = r
    out = defaultdict(list)
    for day in sorted(by):
        rs = by[day]
        core = [rs[k] for k in CORE if k in rs]
        if len(core) < len(CORE):
            continue
        m = models(day)
        pred = m.predict(core)
        best = core[int(np.argmax(pred))]
        out["day"].append(day)
        out["pick"].append(best["key"] if pred.max() > m.min_edge else "")
        out["model"].append(best["ret"])
        out["model_gate"].append(best["ret"] if pred.max() > m.min_edge else 0.0)
        out["short_straddle"].append(rs["short_straddle"]["ret"])
        out["rules"].append(max(rs.values(), key=lambda r: r["rule_fit"])["ret"])
        out["rules_core"].append(max(core, key=lambda r: r["rule_fit"])["ret"])
        out["average"].append(float(np.mean([r["ret"] for r in rs.values()])))
    return out


CHOICES = ("model", "model_gate", "short_straddle", "rules", "rules_core", "average")


def compare(picks: dict) -> dict:
    """Overall and per-year statistics of each way of choosing, and in how many years the gated model's result
    per unit of swing beat the rules' and the straddle's."""
    years = np.array([int(d[:4]) for d in picks["day"]])
    overall = {k: _stats(picks[k]) for k in CHOICES}
    yearly = {}
    for y in sorted(set(years.tolist())):
        m = years == y
        yearly[str(y)] = {k: _stats(np.asarray(picks[k])[m]) for k in CHOICES}
    beats = {other: sum(v["model_gate"]["mean_per_sd"] > v[other]["mean_per_sd"] for v in yearly.values())
             for other in ("rules", "short_straddle")}
    return {"overall": overall, "yearly": yearly, "years": len(yearly), "gate_beats_years": beats}


def walk_forward(rows, first_year: int = FIRST_TEST_YEAR, say=print) -> tuple[dict, dict]:
    """Fit on every day before 24 December of the year before (labels need a week to settle), score the year;
    returns (picks, comparison)."""
    last = max(int(r["day"][:4]) for r in rows)
    models = {}
    for y in range(first_year, last + 1):
        cut = f"{y - 1}-12-24"
        models[y] = Ranker().fit([r for r in rows if r["day"] < cut])
        say(f"  {y}: fitted on {sum(r['day'] < cut for r in rows if r['key'] in CORE)} rows, "
            f"{len(models[y].trees.trees)} trees")
    picks = day_picks([r for r in rows if int(r["day"][:4]) >= first_year], lambda d: models[int(d[:4])])
    return picks, compare(picks)


def usable_for_desk(validation: dict) -> bool:
    """The gated model ranks the suggestions only if, walk-forward on the synthetic history, its result per unit of
    swing beat the rule-based pick overall and in most years, and, on real NSE prices when checked, beat it too."""
    syn = validation.get("synthetic") or {}
    o = syn.get("overall") or {}
    if not o:
        return False
    gate, rules = o["model_gate"]["mean_per_sd"], o["rules"]["mean_per_sd"]
    ok = gate > rules and o["model_gate"]["mean_pct"] > 0 and syn["gate_beats_years"]["rules"] * 2 > syn["years"]
    real = (validation.get("real") or {}).get("overall")
    if real:
        ok = ok and real["model_gate"]["mean_per_sd"] > real["rules"]["mean_per_sd"]
    return bool(ok)


_TRAINED: dict = {}


def trained_ranker() -> "Ranker | None":
    """optionselling/trained/ranker.json when its validation allows the desk to use it."""
    if "model" not in _TRAINED:
        from .trained import load_model_json

        raw = load_model_json("ranker")
        ok = bool(raw) and raw.get("used_by_desk") and usable_for_desk(raw.get("validation") or {})
        _TRAINED["model"] = Ranker.from_dict(raw["model"]) if ok else None
        _TRAINED["info"] = raw
    return _TRAINED["model"]
