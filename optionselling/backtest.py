"""Minute-by-minute backtests of single-option trades on Nifty.

For each signal of a rule (at the close of a 1-minute bar) the trade is entered at the next bar's open:

* expiry: the nearest one with at least `min_days_left` trading days to go; strike: the listed strike whose
  |delta| is nearest the rule's delta (50-point steps);
* option prices: recorded 1-minute candles where they exist (every weekly expiry since April 2025, strikes
  near the money), otherwise the estimator anchored on the previous NSE close (`option_estimator`);
* stop, target and trailing stop are watched on Nifty's 1-minute high and low; a level crossed inside a bar is
  filled at the option's price for Nifty at that level (or at the open after a gap); if the stop and the target
  are both inside one bar the stop is assumed first. A premium stop backs it up. Intraday trades are closed at
  the open of the `exit_by` bar; multi-day ones on their last session;
* every fill gives up slippage, and every order pays brokerage, taxes and fees (`charges`).

`run` returns one row per trade with its profit after costs in rupees and in R (the loss planned at the stop),
and `summary` the figures the pass gate reads.
"""
from __future__ import annotations

import bisect
import math
from dataclasses import dataclass, field
from datetime import date, time

import numpy as np
import pandas as pd

from .charges import DEFAULT_CHARGES, DEFAULT_SLIPPAGE, Charges, Slippage
from .option_estimator import YEAR_DAYS, ChainSurfaces, OptionEstimator, TradingClock
from .option_store import OptionStore
from .rules import Rule

from .underlyings import ACTIVE as _U

LOT_SIZE = _U.lot                # 65 for Nifty, 30 for Bank Nifty (today's lot on every backtest day)
STRIKE_STEP = _U.strike_step


# ---- the market on the 1-minute grid -------------------------------------------------------------

@dataclass
class Market:
    """Nifty 1-minute bars and the indicator panel as arrays, with each session's positions."""
    f: pd.DataFrame
    ts: np.ndarray = field(init=False)
    o: np.ndarray = field(init=False)
    h: np.ndarray = field(init=False)
    l: np.ndarray = field(init=False)
    c: np.ndarray = field(init=False)
    vix: np.ndarray = field(init=False)
    minute: np.ndarray = field(init=False)
    day_id: np.ndarray = field(init=False)
    days: list[date] = field(init=False)
    starts: np.ndarray = field(init=False)
    ends: np.ndarray = field(init=False)

    def __post_init__(self):
        f = self.f
        self.ts = f.index.to_numpy(dtype="datetime64[ns]")
        self.o, self.h, self.l, self.c = (f[k].to_numpy(dtype=float) for k in ("open", "high", "low", "close"))
        vix = f["vix"].ffill().bfill() if "vix" in f else pd.Series(15.0, index=f.index)
        self.vix = vix.to_numpy(dtype=float)
        self.minute = f["minute"].to_numpy()
        day = f.index.normalize()
        codes, uniq = pd.factorize(day, sort=True)
        self.day_id = codes
        self.days = [d.date() for d in uniq]
        self.starts = np.searchsorted(codes, np.arange(len(uniq)), side="left")
        self.ends = np.searchsorted(codes, np.arange(len(uniq)), side="right")

    def col(self, name: str) -> np.ndarray:
        return self.f[name].to_numpy(dtype=float)

    def first_at_or_after(self, d: int, t: time) -> int:
        """Position of the first bar of session d whose start is at or after t (the session end if none)."""
        a, b = self.starts[d], self.ends[d]
        target = t.hour * 60 + t.minute - (9 * 60 + 15)
        k = a + int(np.searchsorted(self.minute[a:b], target, side="left"))
        return min(k, b - 1)


# ---- option prices along a trade ---------------------------------------------------------------

@dataclass
class OptionPath:
    o: np.ndarray
    h: np.ndarray
    l: np.ndarray
    c: np.ndarray
    real: np.ndarray        # True where the price is a recorded candle


class PriceSource:
    """Option prices for a trade's minutes: recorded candles first, the anchored estimator otherwise."""

    def __init__(self, est: OptionEstimator, surfaces: ChainSurfaces, store: OptionStore | None = None,
                 min_real_share: float = 0.6):
        self.est = est
        self.surfaces = surfaces
        self.store = store
        self.min_real_share = min_real_share

    def _estimated(self, mkt: Market, a: int, b: int, expiry: date, strike: float, is_call: bool):
        d = mkt.days[mkt.day_id[a]]
        ts = mkt.ts[a:b]
        vix = mkt.vix[a:b]

        def at(spot):
            return self.surfaces.price_path(d, expiry, ts, spot, vix, strike, is_call)
        po, pc = at(mkt.o[a:b]), at(mkt.c[a:b])
        p_hi_spot, p_lo_spot = at(mkt.h[a:b]), at(mkt.l[a:b])
        ph = np.maximum.reduce([po, pc, p_hi_spot if is_call else p_lo_spot])
        pl = np.minimum.reduce([po, pc, p_lo_spot if is_call else p_hi_spot])
        return po, ph, pl, pc

    def path(self, mkt: Market, i0: int, i1: int, expiry: date, strike: float, is_call: bool) -> OptionPath:
        n = i1 - i0
        o, h, l, c = (np.empty(n) for _ in range(4))
        real = np.zeros(n, dtype=bool)
        k = i0
        while k < i1:
            d = mkt.day_id[k]
            b = min(i1, mkt.ends[d])
            seg = slice(k - i0, b - i0)
            got = None
            if self.store is not None:
                book = self.store.day_book(mkt.days[d])
                candles = book.get((expiry, float(strike), bool(is_call)))
                if candles is not None and len(candles):
                    idx = pd.DatetimeIndex(mkt.ts[k:b])
                    have = candles.reindex(idx)
                    share = float(have["close"].notna().mean())
                    if share >= self.min_real_share:
                        cl = have["close"].ffill()
                        filled = have.assign(close=cl, open=have["open"].fillna(cl), high=have["high"].fillna(cl),
                                             low=have["low"].fillna(cl))
                        if filled["close"].isna().any():          # before the first trade of the day
                            est = self._estimated(mkt, k, b, expiry, strike, is_call)
                            miss = filled["close"].isna().to_numpy()
                            for col, arr in zip(("open", "high", "low", "close"), est):
                                vals = filled[col].to_numpy(dtype=float)
                                vals[miss] = arr[miss]
                                filled[col] = vals
                        got = (filled["open"].to_numpy(float), filled["high"].to_numpy(float),
                               filled["low"].to_numpy(float), filled["close"].to_numpy(float))
                        real[seg] = have["close"].notna().to_numpy()
            if got is None:
                got = self._estimated(mkt, k, b, expiry, strike, is_call)
            o[seg], h[seg], l[seg], c[seg] = got
            k = b
        return OptionPath(o, h, l, c, real)


# ---- the backtest ---------------------------------------------------------------------------

@dataclass
class Setup:
    est: OptionEstimator
    clock: TradingClock
    calendar: list[date]
    prices: PriceSource
    charges: Charges = DEFAULT_CHARGES
    slippage: Slippage = DEFAULT_SLIPPAGE
    lots: int = 1
    lot_size: int = LOT_SIZE

    def expiry_for(self, ts: np.datetime64, min_days: float) -> date | None:
        day = pd.Timestamp(ts).date()
        i = bisect.bisect_left(self.calendar, day)
        for e in self.calendar[i:i + 6]:
            if self.clock.tau(pd.Timestamp(ts).to_pydatetime(), e) * YEAR_DAYS >= min_days:
                return e
        return None


def _level_price(p: OptionPath, j: int, delta: float, level: float, u_open: float) -> float:
    """The option's price when Nifty trades at `level` inside bar j: open moved by delta, kept in the bar."""
    guess = p.o[j] + delta * (level - u_open)
    return float(min(max(guess, p.l[j]), p.h[j]))


def simulate(rule: Rule, mkt: Market, setup: Setup, start: date | None = None, end: date | None = None,
             signals: tuple[np.ndarray, np.ndarray] | None = None) -> pd.DataFrame:
    """Every trade of `rule` between start and end (one position at a time)."""
    f = mkt.f
    if signals is None:
        long_ = rule.long_when(f).fillna(False).to_numpy(dtype=bool)
        short_ = rule.short_when(f).fillna(False).to_numpy(dtype=bool)
    else:
        long_, short_ = signals
    side_at = np.where(long_ & ~short_, 1, np.where(short_ & ~long_, -1, 0))
    lo_m = rule.window[0].hour * 60 + rule.window[0].minute - (9 * 60 + 15) - 1
    hi_m = rule.window[1].hour * 60 + rule.window[1].minute - (9 * 60 + 15) - 1
    ok = (side_at != 0) & (mkt.minute >= lo_m) & (mkt.minute <= hi_m)
    if start is not None:
        ok &= mkt.ts >= np.datetime64(pd.Timestamp(start))
    if end is not None:
        ok &= mkt.ts < np.datetime64(pd.Timestamp(end) + pd.Timedelta(days=1))
    atr_col = mkt.col(rule.atr_col)
    trades = []
    busy_until = -1
    per_day: dict[int, int] = {}
    for i in np.flatnonzero(ok):
        if i <= busy_until:
            continue
        d = int(mkt.day_id[i])
        if per_day.get(d, 0) >= rule.max_per_day:
            continue
        entry = i + 1
        if entry >= len(mkt.ts) or mkt.day_id[entry] != d:
            continue
        t = _trade(rule, mkt, setup, i, entry, int(side_at[i]), atr_col)
        if t is None:
            continue
        trades.append(t)
        busy_until = t["exit_i"]
        per_day[d] = per_day.get(d, 0) + 1
    cols = ["rule", "style", "side", "signal_ts", "entry_ts", "exit_ts", "reason", "expiry", "strike", "kind",
            "qty", "spot_in", "spot_out", "prem_in", "prem_out", "gross", "costs", "net", "risk", "r",
            "real_share", "days_left", "signal_i", "exit_i"]
    return pd.DataFrame(trades, columns=cols)


def _trade(rule: Rule, mkt: Market, setup: Setup, i: int, entry: int, side: int, atr_col: np.ndarray) -> dict | None:
    ex = rule.exits
    atr_v = atr_col[i]
    if not math.isfinite(atr_v) or atr_v <= 0:
        return None
    d = int(mkt.day_id[i])
    # last bar the position can be held into: exit at the open of `last`
    if ex.hold_days <= 0:
        last = mkt.first_at_or_after(d, ex.exit_by)
    else:
        d_last = d + ex.hold_days
        if d_last >= len(mkt.days):
            return None
        last = mkt.first_at_or_after(d_last, ex.last_day_exit)
    if last <= entry:
        return None
    u_in = mkt.o[entry]
    stop_dist = ex.stop_atr * atr_v
    stop = u_in - side * stop_dist
    target = u_in + side * ex.target_r * stop_dist if ex.target_r else None
    expiry = setup.expiry_for(mkt.ts[entry], rule.min_days_left)
    if expiry is None:
        return None
    buying = rule.trade == "buy"
    is_call = (side > 0) if buying else (side < 0)
    tau = setup.clock.tau(pd.Timestamp(mkt.ts[entry]).to_pydatetime(), expiry)
    strike = setup.est.strike_for_delta(u_in, tau, mkt.vix[entry], is_call, rule.delta, STRIKE_STEP)
    path = setup.prices.path(mkt, entry, last + 1, expiry, strike, is_call)
    delta = float(setup.est.delta(u_in, strike, tau, mkt.vix[entry], is_call))
    qty = setup.lots * setup.lot_size
    slip = setup.slippage
    p_in_mid = float(path.o[0])
    if not math.isfinite(p_in_mid) or p_in_mid < 0.5:
        return None
    p_in = slip.fill(p_in_mid, buying=buying)
    risk = abs(delta) * stop_dist * qty
    prem_stop = None
    if ex.premium_stop:
        prem_stop = p_in_mid * (1 - ex.premium_stop) if buying else p_in_mid * (1 + ex.premium_stop)
    best = u_in
    reason, j_exit, p_out_mid, stop_fill = "time", last - entry, float(path.o[last - entry]), False
    spot_out = float(mkt.o[last])
    moved = False
    for k in range(entry, last):
        j = k - entry
        hit_stop = mkt.l[k] <= stop if side > 0 else mkt.h[k] >= stop
        hit_target = target is not None and (mkt.h[k] >= target if side > 0 else mkt.l[k] <= target)
        hit_prem = prem_stop is not None and (path.l[j] <= prem_stop if buying else path.h[j] >= prem_stop)
        if hit_stop:
            gapped = mkt.o[k] <= stop if side > 0 else mkt.o[k] >= stop
            p_out_mid = float(path.o[j]) if gapped else _level_price(path, j, delta, stop, mkt.o[k])
            reason, j_exit, stop_fill = ("trail" if moved else "stop"), j, True
            spot_out = float(mkt.o[k]) if gapped else stop
            break
        if hit_prem:
            gapped = path.o[j] <= prem_stop if buying else path.o[j] >= prem_stop
            p_out_mid = float(path.o[j]) if gapped else float(prem_stop)
            reason, j_exit, stop_fill = "premium_stop", j, True
            spot_out = float(mkt.c[k])
            break
        if hit_target:
            gapped = mkt.o[k] >= target if side > 0 else mkt.o[k] <= target
            p_out_mid = float(path.o[j]) if gapped else _level_price(path, j, delta, target, mkt.o[k])
            reason, j_exit = "target", j
            spot_out = float(mkt.o[k]) if gapped else target
            break
        best = max(best, mkt.h[k]) if side > 0 else min(best, mkt.l[k])
        if ex.trail_after_r is not None and side * (best - u_in) >= ex.trail_after_r * stop_dist:
            a_now = atr_col[k] if math.isfinite(atr_col[k]) else atr_v
            new = best - side * ex.trail_atr * a_now
            if (side > 0 and new > stop) or (side < 0 and new < stop):
                stop, moved = new, True
    p_out = slip.fill(max(p_out_mid, 0.05), buying=not buying, stop=stop_fill)
    gross = (p_out - p_in) * qty if buying else (p_in - p_out) * qty
    costs = setup.charges.round_trip(p_in, p_out, qty, long=buying)
    net = gross - costs
    k_exit = entry + j_exit
    return {
        "rule": rule.name, "style": rule.style, "side": side, "signal_ts": pd.Timestamp(mkt.ts[i]),
        "entry_ts": pd.Timestamp(mkt.ts[entry]), "exit_ts": pd.Timestamp(mkt.ts[k_exit]), "reason": reason,
        "expiry": expiry, "strike": strike, "kind": "CE" if is_call else "PE", "qty": qty,
        "spot_in": u_in, "spot_out": spot_out,
        "prem_in": p_in, "prem_out": p_out, "gross": gross, "costs": costs, "net": net, "risk": risk,
        "r": net / risk if risk > 0 else np.nan, "real_share": float(path.real[: j_exit + 1].mean()),
        "days_left": tau * YEAR_DAYS, "signal_i": i, "exit_i": k_exit,
    }


# ---- results ----------------------------------------------------------------------------------

def summary(trades: pd.DataFrame) -> dict:
    """The figures the pass gate reads: count, win rate, profit factor, expectancy, drawdown, by year."""
    if trades.empty:
        return {"trades": 0}
    net = trades["net"]
    wins = net[net > 0]
    losses = net[net <= 0]
    equity = net.cumsum()
    dd = float((equity - equity.cummax()).min())
    years = trades.assign(year=pd.to_datetime(trades["entry_ts"]).dt.year).groupby("year")["net"]
    by_year = {int(y): {"trades": int(len(g)), "net": round(float(g.sum()))} for y, g in years}
    total = float(net.sum())
    best_year = max((v["net"] for v in by_year.values()), default=0.0)
    return {
        "trades": int(len(trades)),
        "win_rate": round(float((net > 0).mean()), 3),
        "net": round(total),
        "avg_net": round(float(net.mean()), 1),
        "avg_r": round(float(trades["r"].mean()), 3),
        "profit_factor": round(float(wins.sum() / -losses.sum()), 2) if losses.sum() < 0 else float("inf"),
        "max_drawdown": round(dd),
        "costs": round(float(trades["costs"].sum())),
        "positive_years": sum(1 for v in by_year.values() if v["net"] > 0),
        "years": len(by_year),
        "best_year_share": round(best_year / total, 2) if total > 0 else None,
        "real_price_share": round(float(trades["real_share"].mean()), 2),
        "by_reason": trades["reason"].value_counts().to_dict(),
        "by_year": by_year,
    }
