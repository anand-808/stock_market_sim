"""The stock algo's research side: what it reads, how it trades a stock's options, and what each trade would have made.

Everything here is written twice, once for the tests (numpy, below) and once for the live job (rust/crates/recorder/src/
stock_algo): `FEATURES`, `legs_of`, `price` and `levels` must give the same numbers in both (rust/golden/data/stock_algo.json).

A signal is a stock doing something today: a new 20-day high or low, a move of one average true range, an opening gap of
three quarters of one, or a place in the evening forecast's top ten. For each signal both directions are offered to the
models (go with it or against it) with four instruments and three targets, and the model's expected result in R decides.

Option prices are estimates (no history of stock option quotes is stored): Black-76 with an implied volatility fitted on the
real quotes of 22 Dec 2026 (64 stocks), moved with India VIX and the stock's own volatility at the entry. On 385 real closes
of 17 stocks' December calls (16 Nov to 18 Dec 2026) the fit is 13 to 16% too dear, and the real volatility did not follow
the stock's own from day to day, only VIX, so a trade keeps the volatility of its entry. The tests are run again with
options 13% cheaper, which is the harder case for a seller.
"""
from __future__ import annotations

import math
from pathlib import Path

import numpy as np
import pandas as pd

from . import stock_forecaster as sf

RATE = 0.065
YEAR = 252.0
# ln IV = IV0 + IV_ND ln(normal day, a year) + IV_VIX ln(VIX/100); smile: x (1 + SMILE min(m^2, 6)), m = ln(K/F)/(iv sqrt t)
IV0, IV_ND, IV_VIX, SMILE = 0.213, 0.641, 0.36, 0.055
HALF_SPREAD, STOP_SPREAD, TICK = 0.010, 0.0175, 0.05
BROKERAGE, GST, STT, EXCHANGE, SEBI, STAMP = 20.0, 0.18, 0.0015, 3553e-7, 1e-6, 3e-5
MARGIN_SPAN, MARGIN_EXPOSURE = 0.155, 0.035

INSTRUMENTS = ("buy", "sell", "debit_spread", "credit_spread")
NEUTRALS = ("short_strangle", "short_straddle", "iron_condor", "iron_butterfly", "long_straddle")
TARGETS = (2.0, 3.0, 4.0)
STOP_ATR = {"intraday": 0.4, "btst": 0.5, "btst_am": 0.5, "multiday": 1.0, "neutral": 1.0}
HOLD = 5                    # sessions a multi-day trade is held at most
MIN_LEFT = {"intraday": 2, "btst": 3, "btst_am": 3, "multiday": HOLD + 2, "neutral": HOLD + 2}   # sessions to expiry
SIGNALS = ("breakout", "move", "gap", "pick")

FEATURES = (
    "move", "gap", "body", "range", "loc", "hi20", "hi55", "hi250", "lo20", "ret5", "ret20", "ret60", "ma20", "ma50", "ma200",
    "updays", "tight5", "width20", "vol5_20", "vol20_250", "vol_level", "atr_pct", "mkt1", "mkt5", "mkt20", "own1", "own5",
    "own20", "vix", "vix_chg5", "p_with", "p_against", "weekday", "slot", "left", "volx", "side",
    "sig_breakout", "sig_move", "sig_gap", "sig_pick",
)
DESIGN = FEATURES + tuple(f"inst_{k}" for k in INSTRUMENTS) + ("target_r", "rr", "prem_pct", "risk_pct")
DESIGN_N = FEATURES + tuple(f"inst_{k}" for k in NEUTRALS) + ("rr", "prem_pct", "risk_pct")
MANAGER = ("r_now", "best", "worst", "held", "left", "move", "day", "loc", "hi20", "mkt", "vix", "side", "risk_pct", "pred") + tuple(f"inst_{k}" for k in INSTRUMENTS)


# ---- what is known before a session --------------------------------------------------------------------------------------

def before(df: pd.DataFrame) -> pd.DataFrame:
    """Per session, from the finished sessions before it only."""
    c, h, lo, v = (df[k] for k in ("close", "high", "low", "volume"))
    lc = np.log(c)
    r = lc.diff()
    tr = pd.concat([h - lo, (h - c.shift(1)).abs(), (lo - c.shift(1)).abs()], axis=1).max(axis=1)
    f = pd.DataFrame(index=df.index)
    f["pc"], f["nd"], f["atr"] = c, sf.normal_day(c), tr.rolling(14).mean()
    for k in (5, 20, 60):
        f[f"c{k}"] = c.shift(k - 1)          # the close k sessions before the session the row is for
    for n in (20, 50, 200):
        f[f"ma{n}"] = c.rolling(n, min_periods=n // 2).mean()
    for n in (20, 55, 250):
        f[f"h{n}"] = h.rolling(n, min_periods=n // 2).max()
    f["l20"], f["l55"], f["l250"] = (lo.rolling(n, min_periods=n // 2).min() for n in (20, 55, 250))
    up, size = r.clip(lower=0).rolling(14).sum(), r.abs().rolling(14).sum()
    f["updays"] = (up / size).where(size > 0, 0.5)
    f["tight5"] = tr.rolling(5).mean() / tr.rolling(50, min_periods=25).mean()
    s5, s20 = r.rolling(5).std(), r.rolling(20, min_periods=15).std()
    s250 = r.rolling(250, min_periods=60).std()
    f["vol5_20"], f["vol20_250"] = np.log(s5 / s20), np.log(s20 / s250)
    f["av20"] = v.rolling(20, min_periods=10).mean()
    f["turnover"] = (c * v).rolling(20, min_periods=10).mean()
    return f.shift(1)


def features(b, m, o, hi, lo, p, no, np_, vix, vix5, p_up, p_dn, weekday, slot, left, vol, side, sig) -> dict[str, np.ndarray]:
    """`b`: the stock's `before` columns, `m`: Nifty's; today so far o, hi, lo, price p; Nifty now np_; `sig`: signal name ->
    +1 up, -1 down, 0 none; `vol`: today's volume (NaN inside the day)."""
    d, nd = side, b["nd"]
    ln = np.log
    up = d > 0
    move = ln(p / b["pc"])
    mk = ln(np_ / m["pc"])
    span = hi - lo
    loc = np.where(span > 0, (p - lo) / np.where(span > 0, span, 1.0), 0.5)
    high = lambda n: np.where(up, ln(p / b[f"h{n}"]), ln(b[f"l{n}"] / p)) / nd
    r5 = math.sqrt(5)
    r20, r60 = math.sqrt(20), math.sqrt(60)
    s = {k: ln(p / b[f"c{k}"]) for k in (5, 20, 60)}
    n = {k: ln(np_ / m[f"c{k}"]) for k in (5, 20)}
    return {
        "move": d * move / nd, "gap": d * ln(o / b["pc"]) / nd, "body": d * ln(p / o) / nd, "range": ln(hi / lo) / nd,
        "loc": np.where(up, loc, 1 - loc), "hi20": high(20), "hi55": high(55), "hi250": high(250),
        "lo20": np.where(up, ln(p / b["l20"]), ln(b["h20"] / p)) / nd,
        "ret5": d * s[5] / nd / r5, "ret20": d * s[20] / nd / r20, "ret60": d * s[60] / nd / r60,
        **{f"ma{k}": d * ln(p / b[f"ma{k}"]) / nd for k in (20, 50, 200)},
        "updays": np.where(up, b["updays"], 1 - b["updays"]), "tight5": b["tight5"], "width20": ln(b["h20"] / b["l20"]) / nd,
        "vol5_20": b["vol5_20"], "vol20_250": b["vol20_250"], "vol_level": ln(nd), "atr_pct": 100 * b["atr"] / p,
        "mkt1": d * mk / m["nd"], "mkt5": d * n[5] / m["nd"] / r5, "mkt20": d * n[20] / m["nd"] / r20,
        "own1": d * (move - mk) / nd, "own5": d * (s[5] - n[5]) / nd / r5, "own20": d * (s[20] - n[20]) / nd / r20,
        "vix": ln(vix), "vix_chg5": ln(vix / vix5), "p_with": np.where(up, p_up, p_dn), "p_against": np.where(up, p_dn, p_up),
        "weekday": weekday, "slot": slot, "left": left, "volx": ln(np.clip(vol / b["av20"], 0.05, 50)), "side": d,
        **{f"sig_{k}": d * sig[k] for k in SIGNALS},
    }


def signals(b, o, p, p_rank_up=None, p_rank_dn=None) -> dict[str, np.ndarray]:
    """Which signals stand at price p: +1 up, -1 down, 0 none."""
    f = lambda up, dn: np.where(up, 1.0, np.where(dn, -1.0, 0.0))
    t = b["atr"]
    out = {"breakout": f(p > b["h20"], p < b["l20"]), "move": f(p - b["pc"] >= t, p - b["pc"] <= -t),
           "gap": f(o - b["pc"] >= 0.75 * t, o - b["pc"] <= -0.75 * t)}
    out["pick"] = np.zeros_like(out["gap"]) if p_rank_up is None else f((p_rank_up <= 10) & (p_rank_up <= p_rank_dn), p_rank_dn <= 10)
    return out


def manager_inputs(r, best, worst, at, left, side, s, p, atr, pc, h, lo, h20, l20, nd, nifty, vix, vix0, risk_pct, pred, inst) -> np.ndarray:
    """An open multi-day trade at a close. r, best, worst: its result so far in R; at: sessions held; left: sessions to the
    expiry; s: the price now, p: at the entry; pc: the close before; h20, l20: the 20 sessions before today; nifty: Nifty's
    day in its normal days; vix0: VIX at the entry."""
    ln, up, span = np.log, side > 0, h - lo
    loc = np.where(span > 0, (s - lo) / np.where(span > 0, span, 1.0), 0.5)
    return np.column_stack([r, best, worst, at, left, side * (s - p) / atr, side * ln(s / pc) / nd, np.where(up, loc, 1 - loc),
                            np.where(up, ln(s / h20), ln(l20 / s)) / nd, side * nifty, ln(vix / vix0), side, risk_pct, pred]
                           + [np.asarray(inst == a, float) for a in range(len(INSTRUMENTS))])


# ---- option prices --------------------------------------------------------------------------------------------------------

def phi(x):
    from scipy.special import ndtr
    return ndtr(x)


def atm_iv(nd, vix, mult=1.0):
    return mult * np.exp(IV0 + IV_ND * np.log(nd * math.sqrt(YEAR)) + IV_VIX * np.log(vix / 100))


def price(s, k, t, iv, call):
    """Black-76 on the forward with the smile; `t` in sessions to the expiry's close."""
    t = np.maximum(t, 0.02) / YEAR
    f = s * np.exp(RATE * t)
    q = np.sqrt(t)
    m = np.log(k / f) / (iv * q)
    v = iv * (1 + SMILE * np.minimum(m * m, 6)) * q
    d1 = np.log(f / k) / v + v / 2
    c = np.exp(-RATE * t) * (f * phi(d1) - k * phi(d1 - v))
    return np.where(call, c, c - np.exp(-RATE * t) * (f - k))


def step_of(p):
    """The gap between a stock's strikes (feeds::stock_chain::sim_strike_step)."""
    p = np.asarray(p, float)
    return np.select([p < 100, p < 250, p < 500, p < 1000, p < 2500, p < 5000, p < 10000, p < 25000],
                     [1.0, 2.5, 5.0, 10.0, 20.0, 50.0, 100.0, 250.0], 500.0)


def legs_of(inst: str, side, p, atr, iv, t):
    """[(quantity +1 bought -1 sold, strike, call)] around price p."""
    st = step_of(p)
    near = lambda x: np.maximum(np.round(x / st), 1) * st
    k = near(p)
    w = np.maximum(np.round(1.5 * atr / st), 1) * st
    up = side > 0
    if inst == "buy":
        return [(1, k, up)]
    if inst == "sell":
        return [(-1, k, ~up)]
    if inst == "debit_spread":
        return [(1, k, up), (-1, np.where(up, k + w, k - w), up)]
    if inst == "credit_spread":
        return [(-1, k, ~up), (1, np.where(up, k - w, k + w), ~up)]
    yes, no = np.ones_like(up), np.zeros_like(up)
    far = iv * np.sqrt(np.maximum(t, 0.02) / YEAR) * p
    kc, kp = (near(p + far), near(p - far)) if inst in ("short_strangle", "iron_condor") else (k, k)
    if inst == "long_straddle":
        return [(1, k, yes), (1, k, no)]
    legs = [(-1, kc, yes), (-1, kp, no)]
    return legs if inst in ("short_strangle", "short_straddle") else legs + [(1, kc + w, yes), (1, np.maximum(kp - w, st), no)]


def value(legs, s, t, iv):
    return sum(q * price(s, k, t, iv, c) for q, k, c in legs)


def give(px, stop=False):
    return np.maximum(TICK, (STOP_SPREAD if stop else HALF_SPREAD) * np.abs(px))


def order_cost(px, qty, buying: bool):
    turn = np.maximum(px, TICK) * qty
    fees = BROKERAGE + (EXCHANGE + SEBI) * turn
    return fees * (1 + GST) + (STAMP if buying else STT) * turn


def costs(legs, s0, t0, iv0, s1, t1, iv1, qty, stop):
    """Slippage and charges per share of getting in and out. `qty`: shares in the lot."""
    out = 0.0
    for q, k, c in legs:
        a, b = np.maximum(price(s0, k, t0, iv0, c), TICK), np.maximum(price(s1, k, t1, iv1, c), TICK)
        out = out + give(a) + np.where(stop, give(b, True), give(b)) + (order_cost(a, qty, q > 0) + order_cost(b, qty, q < 0)) / qty
    return out


def margin_of(inst: str, prem, risk_max, p):
    """Rupees per share one lot needs: what is paid, or SPAN and exposure on the contract's value (Groww, 22 Dec 2026)."""
    if inst in ("buy", "debit_spread", "long_straddle"):
        return prem
    if inst in ("credit_spread", "iron_condor", "iron_butterfly"):
        return np.minimum(risk_max, MARGIN_SPAN * p) + MARGIN_EXPOSURE * p
    return (MARGIN_SPAN + MARGIN_EXPOSURE) * p


def levels(inst: str, side, p, atr, dist, t, iv, qty):
    """The trade at entry: legs, premium (paid +, received -), 1R per share (loss at the stop with costs), most it can make."""
    legs = legs_of(inst, side, p, atr, iv, t)
    prem = value(legs, p, t, iv)
    if inst in INSTRUMENTS:
        s = p - side * dist
        risk = prem - value(legs, s, t, iv) + costs(legs, p, t, iv, s, t, iv, qty, np.True_)
    elif inst == "long_straddle":           # half the premium
        risk = 0.35 * prem
    else:                                   # the worse of one ATR up and down
        lose = lambda s: prem - value(legs, s, t, iv) + costs(legs, p, t, iv, s, t, iv, qty, np.True_)
        risk = np.maximum(np.maximum(lose(p + dist), lose(p - dist)), 0.35 * -prem)
    width = np.abs(legs[-1][1] - legs[0][1])
    if inst in ("buy", "long_straddle"):
        best = np.full_like(prem, np.inf)
    elif inst == "debit_spread":
        best = width - prem
    else:
        best = -prem
    return legs, prem, risk, best


# ---- what each trade would have made ---------------------------------------------------------------------------------------

def directional(side, p, dist, target, path, last):
    """Follows a stop and a target on the stock over `path`: a list of (open, high, low, close, sessions since entry at the
    open and at the close, IV) arrays, oldest first. The stop is taken first when a bar holds both; a bar that opens past a level is filled
    at its open. Returns exit price, sessions held, IV, stopped (0/1), reason (0 time, 1 stop, 2 target)."""
    n = len(p)
    out, held, iv, why = np.full(n, np.nan), np.zeros(n), np.zeros(n), np.zeros(n, int)
    live = np.ones(n, bool)
    stop, goal = p - side * dist, p + side * target * dist

    def leave(mask, px, at, v, w):
        nonlocal live
        mask = mask & live
        out[mask], held[mask], iv[mask], why[mask] = px[mask], at[mask], v[mask], w
        live = live & ~mask

    for o, h, lo, c, t0, t1, v in path:
        ok = np.isfinite(o)
        lo_side, hi_side = np.where(side > 0, lo, h), np.where(side > 0, h, lo)
        leave(ok & (side * (o - stop) <= 0), o, t0, v, 1)
        leave(ok & (side * (o - goal) >= 0), o, t0, v, 2)
        mid = (t0 + t1) / 2
        leave(ok & (side * (lo_side - stop) <= 0), stop, mid, v, 1)
        leave(ok & (side * (hi_side - goal) >= 0), goal, mid, v, 2)
    o, h, lo, c, t0, t1, v = path[-1]
    leave(live.copy(), last, t1, v, 0)
    return out, held, iv, why


def by_pnl(legs, prem, p, t, risk, goal, cost_at, path):
    """Follows a multi-day trade on its own P and L (per share): stop at -1R, target `goal`, stop to cost after a close at
    +1.5R, out at the end of `path`. Worst point of a session first. Returns gross, sessions held, exit price, IV, reason."""
    n = len(p)
    gross, held, at, iv, why = np.full(n, np.nan), np.zeros(n), np.zeros(n), np.zeros(n), np.zeros(n, int)
    live, floor = np.ones(n, bool), -risk
    armed = np.zeros(n, bool)

    def leave(mask, g, tt, s, v, w):
        nonlocal live
        mask = mask & live
        gross[mask], held[mask], at[mask], iv[mask], why[mask] = g[mask], tt[mask], s[mask], v[mask], w
        live = live & ~mask

    last = None
    for o, h, lo, c, t0, t1, v in path:
        ok = np.isfinite(o)
        worth = lambda s, tt: np.where(ok, value(legs, np.where(ok, s, 1.0), t - tt, np.where(ok, v, 0.3)) - prem, np.nan)
        g = worth(o, t0)
        leave(ok & (g <= floor), g, t0, o, v, 1)
        leave(ok & (g >= goal), g, t0, o, v, 2)
        mid = (t0 + t1) / 2
        gh, gl = worth(h, mid), worth(lo, mid)
        inner = [np.clip(k, lo, h) for _, k, _ in legs]          # a long straddle is worst at its strike
        gi = [worth(s, mid) for s in inner]
        low = np.minimum.reduce([gh, gl] + gi)
        leave(ok & (low <= floor), floor, mid, np.where(gh < gl, h, lo), v, 1)
        high = np.maximum.reduce([gh, gl] + gi)
        leave(ok & (high >= goal), np.broadcast_to(goal, gh.shape), mid, np.where(gh > gl, h, lo), v, 2)
        g = worth(c, t1)
        armed = armed | (ok & (g >= 1.5 * risk))
        floor = np.where(armed, np.maximum(floor, 0.0), floor)
        last = (np.where(ok, g, last[0] if last else np.nan), np.where(ok, t1, last[1] if last else 0), np.where(ok, c, last[2] if last else np.nan), np.where(ok, v, last[3] if last else 0.3))
    leave(live.copy(), *last, 0)
    return gross, held, at, iv, why


# ---- the tests' tables ----------------------------------------------------------------------------------------------------

def expiries(days: pd.DatetimeIndex) -> np.ndarray:
    """For each session the positions (in sessions from the first) of the next three monthly expiries: the last Thursday
    until August 2025, the last Tuesday since, the session before when it is a holiday."""
    more = pd.bdate_range(days[-1] + pd.Timedelta(days=1), periods=120)
    cal = days.append(more)
    out = []
    for m in pd.period_range(cal[0], cal[-1], freq="M"):
        wd = 3 if m < pd.Period("2025-09") else 1
        d = m.end_time.normalize()
        while d.dayofweek != wd:
            d -= pd.Timedelta(days=1)
        k = cal.searchsorted(d, side="right") - 1
        if k >= 0:
            out.append(k)
    out = np.unique(np.array(out))
    at = np.searchsorted(out, np.arange(len(days)))
    return np.column_stack([out[np.minimum(at + j, len(out) - 1)] for j in range(3)])


def left_for(style: str, exp: np.ndarray, i: np.ndarray) -> np.ndarray:
    """Sessions after today up to the expiry traded: the first one with room for the hold."""
    l = exp[i] - i[:, None]
    ok = l >= MIN_LEFT[style]
    return np.where(ok[:, 0], l[:, 0], np.where(ok[:, 1], l[:, 1], l[:, 2]))


class Data:
    """Every stock's sessions side by side (sessions x stocks), so a trade is a pair of positions."""

    def __init__(self, chart: Path, forecasts: pd.DataFrame, lots: pd.DataFrame):
        stocks, nifty, vix = sf.load(chart)
        self.days = nifty.index
        self.syms = sorted(set(stocks) & set(lots["sym"]))
        wide = lambda f: np.column_stack([f(stocks[s]).reindex(self.days).to_numpy(float) for s in self.syms])
        self.o, self.h, self.lo, self.c, self.v = (wide(lambda d, k=k: d[k]) for k in ("open", "high", "low", "close", "volume"))
        b = [before(stocks[s]).reindex(self.days) for s in self.syms]
        self.b = {k: np.column_stack([x[k].to_numpy(float) for x in b]) for k in b[0].columns}
        m = before(nifty.assign(volume=1.0))
        self.m = {k: m[k].to_numpy(float) for k in m.columns}
        self.no, self.nc = nifty["open"].to_numpy(float), nifty["close"].to_numpy(float)
        vx = vix.reindex(self.days).ffill()
        self.vix, self.vix_prev, self.vix_prev5 = vx.to_numpy(float), vx.shift(1).to_numpy(float), vx.shift(6).to_numpy(float)
        self.vix5 = vx.shift(5).to_numpy(float)
        # the evening forecast of the session before
        g = lambda k: forecasts.pivot(index="day", columns="symbol", values=k).reindex(index=self.days, columns=self.syms).shift(1)
        up, dn = g("p_up"), g("p_dn")
        self.p_up, self.p_dn = up.to_numpy(float), dn.to_numpy(float)
        rank = lambda x: x.rank(axis=1, ascending=False, method="first").fillna(999).to_numpy(float)
        self.r_up, self.r_dn = rank(up), rank(dn)
        self.exp = expiries(self.days)
        self.lot_value = lots.set_index("sym")["value"].reindex(self.syms).to_numpy(float)
        self.wd = self.days.dayofweek.to_numpy()

    def usable(self, i, j):
        b = self.b
        return (b["turnover"][i, j] >= sf.MIN_TURNOVER) & np.isfinite(b["nd"][i, j]) & (b["nd"][i, j] > 0) & np.isfinite(b["atr"][i, j]) & np.isfinite(b["vol20_250"][i, j])


def table(d: Data, style: str, i, j, slot, o, hi, lo, p, npx, sig, first, mult=1.0, eod=False, asof=None):
    """Both directions of every signal in one style: features and, per instrument and target, what the trade would have made.
    `first`: the entry session's bars after the entry, as one (o, h, lo, c, t0, t1) or a list of them, with t in sessions since
    the entry, or None when it is entered at the close. Returns (meta, X, variants) with one variants row per trade.

    `asof` (the stricter test): the inputs stop before the fill. fill: the price traded at, after `p` was seen; vol: today's
    volume as known then; last: (high, low, close) of every session up to the time a trade is closed on its last one."""
    n = len(i)
    neutral = style == "neutral"
    sides = [1.0] if neutral else [1.0, -1.0]
    i2, j2 = np.concatenate([i] * len(sides)), np.concatenate([j] * len(sides))
    side = np.repeat(sides, n)
    rep = lambda x: np.concatenate([x] * len(sides))
    slot, o, hi, lo, p, npx = map(rep, (slot, o, hi, lo, p, npx))
    sig = {k: rep(v) for k, v in sig.items()}
    b, m = {k: v[i2, j2] for k, v in d.b.items()}, {k: v[i2] for k, v in d.m.items()}
    left = left_for(style, d.exp, i2).astype(float)
    vx, vx5 = (d.vix[i2], d.vix5[i2]) if eod else (d.vix_prev[i2], d.vix_prev5[i2])
    if asof and eod:
        vx, vx5 = d.vix_prev[i2], d.vix_prev5[i2]
    vol = np.full(len(i2), np.nan) if not eod else rep(asof["vol"]) if asof else d.v[i2, j2]
    f = features(b, m, o, hi, lo, p, None, npx, vx, vx5, d.p_up[i2, j2], d.p_dn[i2, j2], d.wd[i2].astype(float), slot, left, vol, side, sig)
    X = np.column_stack([np.asarray(f[k], float) for k in FEATURES]).astype(np.float32)
    t = left + (1 - slot)                      # sessions to the expiry's close
    if asof:
        p, vx = rep(asof["fill"]), d.vix[i2] if eod else vx
    iv0 = atm_iv(b["nd"], vx, mult)
    atr, dist = b["atr"], STOP_ATR[style] * b["atr"]
    qty = d.lot_value[j2] / p
    # the bars after the entry
    bars = first if isinstance(first, list) else [] if first is None else [first]
    path = [(*[rep(x) for x in bar], iv0) for bar in bars]
    start = path[-1][5] if path else np.zeros(len(i2))
    T = len(d.days)
    k_of = lambda k: np.minimum(i2 + k, T - 1)
    ahead = {"intraday": 0, "btst": 1, "btst_am": 1}.get(style, HOLD if first is None or eod else HOLD - 1)
    for k in range(1, ahead + 1):
        q = k_of(k)
        good = (i2 + k < T)
        bar = [np.where(good, x[q, j2], np.nan) for x in (d.o, *(asof["last"] if asof and k == ahead else (d.h, d.lo, d.c)))]
        path.append((*bar, start + k - 1, start + k, atm_iv(b["nd"], d.vix[q], mult)))
    done = i2 + ahead < T
    rows = []
    for a, inst in enumerate(NEUTRALS if neutral else INSTRUMENTS):
        legs, prem, risk, best = levels(inst, side, p, atr, dist, t, iv0, qty)
        ok = done & np.isfinite(risk) & (risk > 0) & (best > 0) & np.isfinite(p)
        mg = margin_of(inst, prem, best * 0 + np.abs(np.abs(legs[-1][1] - legs[0][1]) + prem), p)
        for tr in ((2.0,) if neutral else TARGETS if style in ("intraday", "btst") else (2.0, 3.0) if style == "multiday" else (2.0,)):
            if style in ("multiday", "neutral"):
                goal = np.minimum(tr * risk, (0.5 if neutral else 0.8) * best)
                g, held, s1, iv1, why = by_pnl(legs, prem, p, t, risk, goal, None, path)
                cost = costs(legs, p, t, iv0, s1, t - held, iv1, qty, why == 1)
                rr = goal / risk
                net = g - cost
                days = held
            else:
                if style == "btst_am":
                    # sold at the next open: a night costs 0.3 of a session's time
                    s1, held, iv1, why = path[-1][0], np.full(len(p), 0.3), path[-1][6], np.zeros(len(p), int)
                else:
                    s1, held, iv1, why = directional(side, p, dist, tr, path, path[-1][3])
                g = value(legs, s1, t - held, iv1) - prem
                cost = costs(legs, p, t, iv0, s1, t - held, iv1, qty, (why == 1) | (style == "btst_am"))   # wide quotes at the open
                net = g - cost
                sg = p + side * tr * dist
                rr = (value(legs, sg, t, iv0) - prem - costs(legs, p, t, iv0, sg, t, iv0, qty, np.False_)) / risk
            keep = ok & np.isfinite(net) & (rr >= (0.5 if neutral else 1.0))
            z = np.flatnonzero(keep)
            rows.append(pd.DataFrame({"e": z, "inst": a, "target_r": tr, "rr": rr[z], "prem_pct": 100 * np.abs(prem[z]) / p[z],
                                      "risk_pct": 100 * risk[z] / p[z], "r": net[z] / risk[z], "gross_r": g[z] / risk[z], "held": held[z], "why": why[z],
                                      "risk_rs": risk[z] * qty[z], "margin_rs": mg[z] * qty[z]}).astype(np.float32).astype({"e": int, "inst": int}))
    meta = pd.DataFrame({"i": i2, "j": j2, "side": side, "slot": slot, "p": p, "entry": np.arange(len(i2)) % n})
    return meta, X, pd.concat(rows, ignore_index=True)


def matrix(X: np.ndarray, v: pd.DataFrame, neutral: bool = False) -> np.ndarray:
    names = NEUTRALS if neutral else INSTRUMENTS
    hot = np.eye(len(names), dtype=np.float32)[v["inst"].to_numpy()]
    own = v[["rr", "prem_pct", "risk_pct"] if neutral else ["target_r", "rr", "prem_pct", "risk_pct"]].to_numpy(np.float32)
    return np.hstack([X[v["e"].to_numpy()], hot, own])
