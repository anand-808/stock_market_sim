"""One trade model for the whole index family (22 Dec 2026): trained on every index together, then tuned for each.

Why. The 21 Dec run gave Fin Nifty, Midcap Select and Next 50 the same labs as Nifty, each fitted on its own short
history, and every profile failed the reviewer. Three things were wrong for these indices, and each is answered here:

* too little history of their own: one model learns from all six indices (the inputs are already scale free: VIX,
  moves in standard moves, shares of capital), then is tuned on the index's own trades, as far as they support it;
* Nifty's trades: since Nov 2024 the three NSE indices only have monthly options, and they trade thinly. Here a trade
  is held for days on the monthly expiry, risk is always capped by a bought leg, and at most four legs are used
  (each leg pays the bid-ask spread twice). Sensex keeps its weekly expiry (`Family.contracts`);
* Nifty's costs: the multi-day lab books 0.05 points of slippage a fill. Live quotes on 22 Dec 2026 11:14 IST showed
  far wider spreads on Fin Nifty, and no quotes near the money on Next 50 (`HALF_SPREAD`). Every trade carries both
  costs, so results can be compared with the 21 Dec run and judged on what a fill costs.

A case is one strategy opened at 15:20 (filled on the 15:21 bar, so nothing is booked after 15:27), managed as the
multi-day lab's book variant: stop during the day at the day's extremes, target at 15:20, stop moved to cost after
+1.5R, otherwise the expiry. Prices come from the index's real closing chains when their CSV is there (laptop), else
from the option estimator ("stand-in" prices: good enough to compare one model with another on the same trades, not to
say what an index would have earned). Sensex has no estimator until its BSE chains are downloaded: Nifty's is used.
"""
from __future__ import annotations

import json
import math
from bisect import bisect_right
from dataclasses import dataclass, replace
from datetime import date, datetime, time, timedelta

import numpy as np
import pandas as pd

from . import multiday_lab as ml
from .charges import DEFAULT_CHARGES
from .config import DEFAULT
from .costs import CostModel
from .model import ChainFrame, ChainRow, Kind
from .option_estimator import OptionEstimator, TradingClock
from .ranker import (DAY_FEATURES, _features_at, _major_days, _series, capital_of, strategy_features)
from .strategies import FULL_LIBRARY, LegSpec, StrikeRule, build, extremes
from .underlyings import ACTIVE as _U
from .underlyings import ALL, expiry_calendar

START = date(2019, 3, 1)
STOP_SLIP, BE_AT = ml.STOP_SLIP, 1.5
MIN_SESSIONS = {"near": 1, "monthly": 4}     # no new trade with fewer sessions left
MAX_SESSIONS = 24                            # further out the monthly contract hardly trades

# Half the bid-ask spread as a share of the premium, and its floor in points. Live chains on 22 Dec 2026, 11:14 IST,
# strikes around the money: Nifty and Bank Nifty 0.1-0.2%, Sensex 0.15%, Midcap Select 0.2-0.4%, Fin Nifty 0.5-1.9%
# (median 1.3%, one strike 30%); Next 50 had no quotes on 9 of 11 strikes and 2,102 / 3,996 on another. One snapshot
# a week before expiry: the quote recorder replaces it once it has run. Never below the labs' slippage model.
HALF_SPREAD = {"nifty": (0.003, 0.25), "banknifty": (0.003, 0.25), "sensex": (0.003, 0.25), "midcpnifty": (0.004, 0.25),
               "finnifty": (0.013, 1.0), "niftynxt50": (0.05, 20.0)}
UNTRADEABLE = {"niftynxt50": "no bid or offer on most strikes near the money (22 Dec 2026), about one traded "
                             "out-of-the-money option a day with 100 contracts in 2026"}

BASE_KEYS = ("bull_put_spread", "bear_call_spread", "bull_call_spread", "bear_put_spread", "iron_condor", "iron_butterfly",
             "long_call", "long_put")


def _wide(key: str):
    """The same strategy with wings twice as far: the spread paid per leg weighs half as much on the most it can make."""
    t = FULL_LIBRARY[key]
    specs = tuple(s if s.rule.mode != "steps_from" else
                  LegSpec(s.kind, s.side, StrikeRule.steps_from(s.rule.base, 2 * s.rule.value), s.ratio) for s in t.specs)
    return replace(t, key=f"{key}_wide", title=f"{t.title} (wide)", specs=specs)


LIBRARY = {k: FULL_LIBRARY[k] for k in BASE_KEYS}
LIBRARY.update({t.key: t for t in (_wide(k) for k in BASE_KEYS[:6])})
KEYS = tuple(LIBRARY)
STRATEGY = ("buying", "credit", "legs", "direction", "volatility", "big_move", "theta_share", "premium_share",
            "max_loss_share", "max_profit_share", "width")
DAY = tuple(f for f in DAY_FEATURES)
FEATURES = DAY + STRATEGY + ml.SIG_FEATURES + ("risk_share", "prem_risk", "cost_r", "monthly", "iv_vix")


def exits(b, key: str):
    """(risk, target) in rupees. The library's strategies keep the multi-day lab's exits, which the desk's simulator
    runs today. A wide credit trade aims for 90% of the most it can make instead of half: at reward : risk 1:2 its stop
    is then nearly twice as far, where the lab's sits within a few spreads of the entry."""
    if key.endswith("_wide") and b.net_premium() > 0:
        mp, _ = extremes(b)
        loss = 0.45 * mp
        return None if loss < ml.MIN_RISK_POINTS * b.multiple else (loss, 2.0 * loss)
    return ml.rr_exit(b)


@dataclass(frozen=True)
class Family:
    key: str
    contracts: tuple[str, ...]     # what is simulated for training
    trade: str                     # the contract the index would trade today


FAMILY = {
    "nifty": Family("nifty", ("near", "monthly"), "near"),
    "banknifty": Family("banknifty", ("monthly",), "monthly"),
    "sensex": Family("sensex", ("near", "monthly"), "near"),
    "finnifty": Family("finnifty", ("near", "monthly"), "monthly"),
    "midcpnifty": Family("midcpnifty", ("near", "monthly"), "monthly"),
    "niftynxt50": Family("niftynxt50", ("monthly",), "monthly"),
}


def half_spread(key: str, premium: float) -> float:
    share, floor = HALF_SPREAD[key]
    return max(floor, share * abs(premium))


def quoted_cost(b, key: str) -> tuple[float, float]:
    """(charges and spread for opening and closing every leg, the spread's part) in rupees."""
    fees = spread = 0.0
    for c in b.legs:
        q = c.units * b.multiple
        fees += DEFAULT_CHARGES.round_trip(c.entry, c.entry, q, long=c.side > 0)
        spread += 2.0 * half_spread(key, c.entry) * q
    return fees + spread, spread


# ---- the market at 15:20 ---------------------------------------------------------------------------------

def bars_1520(bars: list[dict], minutes: pd.DataFrame | None) -> list[dict]:
    """Daily bars whose close is the price a 15:20 decision fills at (the 15:21 bar's open) and whose high and low
    stop there, on the days the minute store has. The settle price stays in `eod`."""
    out = [dict(b, eod=float(b["close"])) for b in bars]
    if minutes is None or not len(minutes):
        return out
    m = minutes[minutes.index.time <= time(15, 21)]
    g = m.groupby(m.index.date)
    last = g.tail(1)
    ok = last.index.time >= time(15, 15)
    at = {d: float(o) for d, o in zip(last.index[ok].date, last["open"][ok])}
    hi, lo = g["high"].max(), g["low"].min()
    for b in out:
        d = date.fromisoformat(b["day"])
        if d in at:
            b.update(close=at[d], high=max(float(hi[d]), at[d]), low=min(float(lo[d]), at[d]))
    return out


def monthly_only(cal: list[date]) -> list[date]:
    last = {}
    for e in cal:
        last[(e.year, e.month)] = max(e, last.get((e.year, e.month), e))
    return sorted(last.values())


def index_calendar(days: list[date]) -> list[date]:
    if _U.is_nifty:
        from .option_estimator import expiry_calendar as nifty_calendar
        return nifty_calendar(days, days[0], days[-1] + timedelta(days=60))
    return expiry_calendar(_U, days, days[0], days[-1] + timedelta(days=60))


def estimator() -> tuple[OptionEstimator, str]:
    path = _U.trained_dir / "option_estimator.json"
    if path.exists():
        return OptionEstimator.load(path), "own"
    return OptionEstimator.load(ALL["nifty"].trained_dir / "option_estimator.json"), "nifty's"


class StandIn:
    """Chains and marks from the option estimator."""
    real = False

    def __init__(self, bars, days, est: OptionEstimator, cfg):
        self.bars, self.days, self.est, self.cfg = bars, days, est, cfg
        self.clock = TradingClock(days)

    def frame(self, t: int, expiry: date):
        from .clock import market_zone
        b, d = self.bars[t], self.days[t]
        spot, vix, step = float(b["close"]), float(b["vix_close"]), _U.strike_step
        n = int(round(0.10 * spot / step))
        strikes = (round(spot / step) + np.arange(-n, n + 1)) * step
        tau = self.clock.tau_at_close(d, expiry) + 0.02 / 252
        rows = []
        for call, kind in ((True, Kind.UPPER), (False, Kind.LOWER)):
            px = self.est.price(spot, strikes, tau, vix, call)
            rows += [ChainRow(expiry=expiry, strike=float(k), kind=kind, ltp=float(p), volume=1.0)
                     for k, p in zip(strikes, px) if math.isfinite(p) and p >= 1.0]
        if len(rows) < 20:
            return None
        ts = datetime.combine(d, time(15, 20), market_zone(self.cfg))
        return ChainFrame(ts=ts, spot=spot, rows=rows, futures=float(self.est.forward(spot, tau)), vix=vix, source="estimated")

    def marks(self, b, t: int, e: int, expiry: date):
        """Per later session: leg prices at the open, at the day's high, at its low and at 15:20 (sessions x 4 x legs)."""
        js = np.arange(t + 1, e + 1)
        rows = [self.bars[j] for j in js]
        u = np.array([[r["open"], r["high"], r["low"], r["close"]] for r in rows], float)
        vix = np.array([float(self.bars[j]["vix_close"]) for j in js])
        prev = np.array([float(self.bars[j - 1]["vix_close"]) for j in js])
        v = np.stack([prev, vix, vix, vix], axis=1)
        end = np.array([self.clock.tau_at_close(self.days[j], expiry) for j in js])
        tau = np.stack([end + 0.63 / 252, end + 0.3 / 252, end + 0.3 / 252, end + 0.02 / 252], axis=1)
        out = np.empty((len(js), 4, len(b.legs)))
        for i, c in enumerate(b.legs):
            out[:, :, i] = self.est.price(u, c.strike, tau, v, c.kind is Kind.UPPER)
            if expiry == self.days[e]:
                k = u[-1, 3] - c.strike
                out[-1, 3, i] = max(k if c.kind is Kind.UPPER else -k, 0.0)
        return out


class RealChains(StandIn):
    """Chains and marks from the exchange's daily files; closes moved from 15:30 to the 15:20 price with the estimator."""
    real = True

    def __init__(self, bars, days, est, cfg, chains: pd.DataFrame):
        super().__init__(bars, days, est, cfg)
        self.frames = ml._frames(chains, {b["day"]: dict(b, close=b["eod"]) for b in bars}, cfg)

    def _shift(self, j: int, expiry: date, strike, call):
        b = self.bars[j]
        tau = self.clock.tau_at_close(self.days[j], expiry)
        return (self.est.price(float(b["close"]), strike, tau + 0.02 / 252, float(b["vix_close"]), call)
                - self.est.price(float(b["eod"]), strike, max(tau, 1e-6), float(b["vix_close"]), call))

    def frame(self, t: int, expiry: date):
        got = self.frames.get(self.bars[t]["day"])
        if got is None:
            return None
        fr = got[0]
        rows = [r for r in fr.rows if r.expiry == expiry.isoformat() or r.expiry == expiry]
        if len(rows) < 10:
            return None
        ks = np.array([r.strike for r in rows])
        up = np.array([r.kind is Kind.UPPER for r in rows])
        dx = np.where(up, self._shift(t, expiry, ks, True), self._shift(t, expiry, ks, False))
        rows = [replace(r, expiry=expiry, ltp=max(r.ltp + float(x), 0.05)) for r, x in zip(rows, dx)]
        fut = fr.futures + float(self.bars[t]["close"]) - float(self.bars[t]["eod"]) if math.isfinite(fr.futures) else math.nan
        return replace(fr, spot=float(self.bars[t]["close"]), rows=rows, futures=fut)

    def marks(self, b, t, e, expiry):
        out = np.full((e - t, 4, len(b.legs)), np.nan)
        for n, j in enumerate(range(t + 1, e + 1)):
            px = (self.frames.get(self.bars[j]["day"]) or (None, {}))[1]
            for i, c in enumerate(b.legs):
                call = c.kind is Kind.UPPER
                q = px.get((expiry.isoformat(), float(c.strike), "CE" if call else "PE"))
                if q is not None:
                    o, h, lo, cl = q
                    x = float(self._shift(j, expiry, c.strike, call))
                    out[n, :, i] = (o, h if call else lo, lo if call else h, max(cl + x, 0.05))
                if j == e:
                    k = float(self.bars[j]["close"]) - c.strike
                    out[n, 3, i] = max(k if call else -k, 0.0)
        return out


def manage(b, marks: np.ndarray, loss: float, tgt: float) -> dict:
    """The book's exit on the legs' marks: P and L before costs, why, and after how many sessions."""
    qty = np.array([c.side * c.units * b.multiple for c in b.legs], float)
    entry = np.array([c.entry for c in b.legs], float)
    v = ((marks - entry) * qty).sum(axis=2)           # sessions x (open, high, low, 15:20)
    worst = np.minimum(v[:, 1], v[:, 2])              # nan when a leg did not trade: no stop is seen that day
    floor, n = -loss, len(v)
    for j in range(n):
        if math.isfinite(worst[j]) and worst[j] <= floor:
            fill = v[j, 0] if math.isfinite(v[j, 0]) and v[j, 0] <= floor else floor - STOP_SLIP * loss
            return {"gross": fill, "exit": "stop" if floor < 0 else "breakeven", "held": j + 1, "out": None}
        x = v[j, 3]
        if not math.isfinite(x):
            continue
        if j == n - 1:
            return {"gross": x, "exit": "expiry", "held": j + 1, "out": marks[j, 3]}
        if x >= tgt:
            return {"gross": x, "exit": "target", "held": j + 1, "out": marks[j, 3]}
        if x >= BE_AT * loss:
            floor = 0.0
    return {}


def cases(contract: str, prices: StandIn, events=(), start: date = START, keys=KEYS, library=LIBRARY) -> pd.DataFrame:
    """Every strategy opened at 15:20 of every session on the near or the monthly expiry."""
    from .pricing import price_chain
    from .suggest import holding_view, profile
    from .volatility import rule_regime

    cfg = replace(prices.cfg, unit_multiple=_U.lot)
    bars, days = prices.bars, prices.days
    cal = index_calendar(days)
    cal = monthly_only(cal) if contract == "monthly" else cal
    series, regimes, major = _series(bars), rule_regime(bars), _major_days(events)
    sig = ml.daily_signals(bars)
    costs = CostModel.from_settings(cfg)
    rows = []
    for t, bar in enumerate(bars):
        if days[t] < start or not bar.get("vix_close"):
            continue
        k = bisect_right(cal, days[t])
        e = None
        while k < len(cal) and cal[k] <= days[-1]:
            e = bisect_right(days, cal[k]) - 1
            if e - t >= MIN_SESSIONS[contract]:
                break
            k, e = k + 1, None
        if e is None or e - t > MAX_SESSIONS or not all(bars[j].get("vix_close") for j in range(t + 1, e + 1)):
            continue
        expiry = days[e]
        ahead = any(days[t] < x <= expiry for x in major)
        feats = _features_at(bars, series, t, e - t, regimes.get(bar["day"], "calm"), ahead)
        if feats is None:
            continue
        frame = prices.frame(t, expiry)
        if frame is None:
            continue
        try:
            priced = price_chain(frame, cfg, frame.ts)
        except (ValueError, KeyError):
            continue
        if expiry not in priced.expiries():
            continue
        spot, vix = float(bar["close"]), float(bar["vix_close"])
        tau0 = max((expiry - days[t]).days, 0) / 365.0
        for key in keys:
            tpl = library[key]
            try:
                b = build(tpl, priced, expiry, cfg=cfg)
            except (ValueError, KeyError):
                continue
            lv = exits(b, key)
            if lv is None:
                continue
            loss, tgt = lv
            res = manage(b, prices.marks(b, t, e, expiry), loss, tgt)
            if not res:
                continue
            _, most = extremes(b)
            gross = max(res["gross"], most) if math.isfinite(most) else res["gross"]
            p = profile(b, priced, *holding_view("selling", e - t, feats["rv20"]))
            cap = capital_of(b, spot, tau0, priced.rate, cfg)
            quoted, spread = quoted_cost(b, _U.key)
            sf = strategy_features(b, p, cap, tpl.family, spot)
            legs = [{"q": c.side * c.units * b.multiple, "k": "CE" if c.kind is Kind.UPPER else "PE", "x": c.strike,
                     "in": round(c.entry, 2), "out": None if res["out"] is None else round(float(res["out"][i]), 2)}
                    for i, c in enumerate(b.legs)]
            row = {"index": _U.key, "contract": contract, "real": prices.real, "day": bar["day"], "expiry": expiry.isoformat(),
                   "exit_day": days[t + res["held"]].isoformat(), "key": key, "family": tpl.family, "risk": loss, "target": tgt,
                   "capital": cap, "gross": gross, "exit": res["exit"], "held": res["held"],
                   "max_loss": -float(most) if math.isfinite(most) else math.inf, "spot": spot,
                   "costs": costs.round_trip(b.legs, b.multiple), "costs_quoted": quoted, "spread_rs": spread,
                   "legs_json": json.dumps(legs), "risk_share": loss / max(cap, 1.0), "prem_risk": b.net_premium() / loss,
                   "cost_r": quoted / loss, "monthly": float(contract == "monthly"),
                   "iv_vix": float(np.mean([c.entry_iv for c in b.legs])) / (vix / 100)}
            row.update({f: feats[f] for f in DAY})
            row.update({f: sf[f] for f in STRATEGY})
            row.update(sig[t])
            rows.append(row)
    df = pd.DataFrame(rows)
    if len(df):
        df["r"] = (df["gross"] - df["costs"]) / df["risk"]
        df["r_quoted"] = (df["gross"] - df["costs_quoted"]) / df["risk"]
    return df


# ---- trades that settle: one entry, no stop, no exit order ------------------------------------------------

# distances in standard moves to expiry: a spread from a to a + w, a butterfly centred on c with wings w away
_SPREADS = {f"{side}_{a}_{w}": (side, a, w) for side in ("call", "put") for a in (0.25, 0.75) for w in (0.5, 1.0)}
_FLIES = {f"fly_{c}_{w}": (c, w) for c in (-0.75, 0.0, 0.75) for w in (0.5, 1.0)}
SETTLE_KEYS = (*_SPREADS, *_FLIES, "strangle_1.0")
MIN_RR = 2.0                    # the desk's rule: plan at least twice the risk
SETTLE_SESSIONS = (5, MAX_SESSIONS)
STT_EXERCISE = 0.0015           # of the intrinsic value of a bought option settled in the money


def settle_legs(key: str, spot: float, sd: float) -> list[tuple[int, str, float]]:
    """(quantity, CE or PE, strike) in units of one lot; `sd` is one standard move to expiry in points (from the VIX).
    Strikes sit half a move to a move apart, so the spread paid is small against what the trade can make."""
    st = _U.strike_step

    def k(x):
        return round((spot + x * sd) / st) * st
    if key in _SPREADS:
        side, a, w = _SPREADS[key]
        up = side == "call"
        c = "CE" if up else "PE"
        legs = [(1, c, k(a if up else -a)), (-1, c, k(a + w if up else -a - w))]
    elif key in _FLIES:
        m, w = _FLIES[key]
        c = "PE" if m < 0 else "CE"
        mid, wing = k(m), max(round(w * sd / st), 1) * st
        legs = [(1, c, mid - wing), (-2, c, mid), (1, c, mid + wing)]
    else:
        legs = [(1, "CE", k(1.0)), (1, "PE", k(-1.0))]
    return legs if len({(c, x) for _, c, x in legs}) == len(legs) else []


def settled_cases(contract: str, prices: StandIn, densities: dict, panel: pd.DataFrame, start: date) -> pd.DataFrame:
    """Every trade held to settlement, opened at 15:20 of every session, with the result expected by each forecast."""
    from .index_density import MODELS, expected_payoff
    bars, days = prices.bars, prices.days
    cal = index_calendar(days)
    cal = monthly_only(cal) if contract == "monthly" else cal
    known = {d: g for d, g in panel[panel["h"] == 1].groupby("day")}
    rows = []
    for t, bar in enumerate(bars):
        dens = densities.get(days[t].year)
        if days[t] < start or not bar.get("vix_close") or dens is None or bar["day"] not in known:
            continue
        k = bisect_right(cal, days[t])
        e = None
        while k < len(cal) and cal[k] <= days[-1]:
            e = bisect_right(days, cal[k]) - 1
            if e - t >= SETTLE_SESSIONS[0]:
                break
            k, e = k + 1, None
        if e is None or e - t > SETTLE_SESSIONS[1]:
            continue
        frame = prices.frame(t, days[e])
        if frame is None:
            continue
        quotes = {(float(r.strike), "CE" if r.kind is Kind.UPPER else "PE"): float(r.ltp) for r in frame.rows}
        spot, vix, h = float(bar["close"]), float(bar["vix_close"]), e - t
        sd = spot * vix / 100 * math.sqrt(h / 252)
        settle = bars[e]["eod"]
        x = known[bar["day"]].assign(h=h)
        near = min(dens.level.get(("vix", _U.key), {h: 1}), key=lambda q: abs(math.log(q / h)))
        vols = {m: float(dens.vol(m, _U.key, x.assign(h=near))[0]) for m in MODELS}
        for key in SETTLE_KEYS:
            legs = settle_legs(key, spot, sd)
            if not legs or any((s, c) not in quotes for _, c, s in legs):
                continue
            px = [quotes[(s, c)] for _, c, s in legs]
            spread = sum(half_spread(_U.key, p) * abs(q) for p, (q, _, _) in zip(px, legs)) * _U.lot
            fees = sum(DEFAULT_CHARGES.order(p, abs(q) * _U.lot, buying=q > 0) for p, (q, _, _) in zip(px, legs))
            debit = sum(q * p for p, (q, _, _) in zip(px, legs)) * _U.lot
            if debit <= 0:
                continue
            cost = spread + fees
            risk = debit + cost
            grid = np.linspace(0.6, 1.4, 1601)
            most = float(expected_payoff(legs, spot, np.log(grid)).max()) * _U.lot - risk
            if not key.startswith("strangle") and most < MIN_RR * risk:
                continue
            pay = [q * max(settle - s if c == "CE" else s - settle, 0.0) * _U.lot for q, c, s in legs]
            stt = sum(STT_EXERCISE * p for p in pay if p > 0)
            row = {"index": _U.key, "contract": contract, "real": prices.real, "day": bar["day"], "expiry": days[e].isoformat(),
                   "exit_day": days[e].isoformat(), "key": key, "family": "buying", "risk": risk, "target": most, "h": h,
                   "capital": risk + (0.02 * spot * _U.lot * sum(-q for q, _, _ in legs if q < 0)), "gross": sum(pay) - debit,
                   "exit": "expiry", "held": h, "max_loss": debit, "spot": spot, "costs_quoted": cost + stt,
                   "costs": sum(20.0 + 0.001 * p * abs(q) * _U.lot + 0.05 * abs(q) * _U.lot for p, (q, _, _) in zip(px, legs)),
                   "spread_rs": spread, "cost_r": cost / risk,
                   "legs_json": json.dumps([{"q": q * _U.lot, "k": c, "x": s, "in": round(p, 2),
                                             "out": round(max(settle - s if c == "CE" else s - settle, 0.0), 2)}
                                            for p, (q, c, s) in zip(px, legs)])}
            for m, v in vols.items():
                row[f"p_{m}"] = (float(expected_payoff(legs, spot, dens.moves(h, v)).mean()) * _U.lot - risk) / risk \
                    if math.isfinite(v) else math.nan
            rows.append(row)
    df = pd.DataFrame(rows)
    if len(df):
        df["r"] = (df["gross"] - df["costs"]) / df["risk"]
        df["r_quoted"] = (df["gross"] - df["costs_quoted"]) / df["risk"]
    return df
