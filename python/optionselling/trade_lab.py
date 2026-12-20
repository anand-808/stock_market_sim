"""Phase 4: the algo's trades as it would place them, and the model that picks them.

What changed after the user's review of the first test (12 Dec 2026):

* every instrument, not one sold option: on a directional signal the algo can buy the option, sell it, buy a
  debit spread or sell a credit spread; at the close it can also sell an iron condor or an iron butterfly to the
  weekly expiry;
* intraday, BTST and multi-day trades: end-of-day signals (15:20) are held to the next session (BTST) or to the
  weekly expiry (multi-day);
* it waits for quality: a signal is taken only when the trade model expects enough after costs, at whatever
  time of day it comes; days with no trade are normal;
* every trade plans a reward of at least twice its risk, the target picked per trade: 2, 3 or 4 times the stop
  distance (for condors and butterflies a share of the credit at 2 or 3 times the stop loss).

Candidates (`candidates`):

* intraday: the six intraday rules' signals between 09:30 and 14:30, at most one per rule and side in 30
  minutes; the stop is the rule's walk-forward stop (ATRs on its own timeframe, chosen on earlier years);
* end of day: the four daily rules on the day so far at 15:20 (that day's bar closed at 15:20), each signal
  both a BTST (stop 0.5 daily ATR, out by 15:15 next session) and a multi-day trade (stop 1 daily ATR, out by
  15:15 on the expiry day or after five sessions);
* neutral: an iron condor (short legs near 0.2 delta, wings 150 points out) and an iron butterfly (short at the
  money, wings 200 points out) every session at 15:20, held to the expiry.

Outcomes (`simulate`): every candidate in every instrument and exit, minute by minute on the option prices
the backtester uses (recorded candles where they exist, the estimator elsewhere): stops, targets and the
trailing stop on Nifty's 1-minute high and low (levels filled at the option's price for Nifty there, gaps at the
open), the premium stop for single options, slippage on every fill and charges on every order. Each outcome
also records the most profit and the most loss it reached while open.

Model (`fit_predict`): LightGBM and a small network predict a candidate's result in R (multiples of its planned
loss) from the market inputs at the signal (`features.model_inputs`) and the instrument and exit. Each is fitted
only on data before the period it predicts. Per signal the algo takes the instrument and exit with the best
prediction if it clears a threshold, and the risk book (`algo_risk`) has the final say.
"""
from __future__ import annotations

import bisect
import math
from datetime import date, time

import numpy as np
import pandas as pd

from .backtest import LOT_SIZE, Market, OptionPath, Setup
from .indicators import indicator_set
from .option_estimator import YEAR_DAYS
from .rules import Rule, starter_rules
from .underlyings import ACTIVE as _U

WIDTH = _U.points(100.0)                       # spread wings (points)
TARGETS = (2.0, 3.0, 4.0)           # target at this many stop distances
TRAIL_AFTER, TRAIL_ATR = 1.5, 1.0   # trail once Nifty has gone 1.5 stops in favour, 1 ATR behind the best price
INSTRUMENTS = ("buy", "sell", "debit_spread", "credit_spread")
NEUTRALS = {"iron_condor": _U.points(150.0), "iron_butterfly": _U.points(200.0)}     # wing width
NEUTRAL_EXITS = ((0.5, 2.0), (0.5, 3.0), (0.8, 2.0), (0.8, 3.0))  # (target share of the credit, reward : risk)
EOD = time(15, 20)
# no exit is decided on a bar after 15:27 (the strategy reviewer's last fill): a stop or target first crossed in the
# 15:28 or 15:29 minute waits for the next session's open (booked at the open when it gaps past the level)
LAST_EXIT_MIN = (15 * 60 + 27) - (9 * 60 + 15)
BE_LEVELS = (0.5, 1.0, 1.5)         # move the stop to cost once the trade is this many R in profit
BE_TAGS = {0.5: "05", 1.0: "10", 1.5: "15"}
# exits on the option prices instead of Nifty's level (directional trades), as extra columns *_be<tag>: the stop when
# the position has lost its risk (1R in rupees), the target when it has made target_r x risk, capped at this share of
# the most it can make (a sold option: the premium; a spread: its width less the debit); None = no cap
PX_EXITS = {"pxR": None, "px80": 0.8, "px50": 0.5}
# Nifty's stop kept, the target on the position's P and L at this share of the most it can make (when it is below
# target_r x risk); a bought option keeps the Nifty target
HYBRID_EXITS = {"hy30": 0.3, "hy50": 0.5, "hy70": 0.7}
DEDUPE_BARS = 30
EOD_STOPS = {"btst": 0.5, "swing": 1.0}    # daily ATRs
SELL_MARGIN_SHARE = 0.08            # margin of one naked sold option, share of its notional (as algo_auto)
EXPOSURE_MARGIN = 0.02              # exposure margin on the short legs of a hedged position
NAMES = {"buy": "Buy option", "sell": "Sell option", "debit_spread": "Debit spread",
         "credit_spread": "Credit spread", "iron_condor": "Iron condor", "iron_butterfly": "Iron butterfly"}


# ---- candidates ---------------------------------------------------------------------------------

def eod_daily(mkt: Market) -> pd.DataFrame:
    """The daily indicator set as it stands at 15:20: each day's bar closed at its 15:20 bar."""
    f = mkt.f
    m = f[f["minute"] <= (EOD.hour * 60 + EOD.minute) - (9 * 60 + 15)]
    g = m.groupby(m.index.normalize())
    bars = pd.DataFrame({"open": g["open"].first(), "high": g["high"].max(), "low": g["low"].min(),
                         "close": g["close"].last()})
    return indicator_set(bars, "d")


def _window_mask(mkt: Market, rule: Rule) -> np.ndarray:
    lo = rule.window[0].hour * 60 + rule.window[0].minute - (9 * 60 + 15) - 1
    hi = rule.window[1].hour * 60 + rule.window[1].minute - (9 * 60 + 15) - 1
    return (mkt.minute >= lo) & (mkt.minute <= hi)


def candidates(mkt: Market, start: date, end: date, stops: dict[str, dict[int, float]]) -> pd.DataFrame:
    """Every candidate decision between start and end: (bar i, rule, side, style, stop in ATRs, ATR)."""
    f = mkt.f
    lo_ts, hi_ts = np.datetime64(pd.Timestamp(start)), np.datetime64(pd.Timestamp(end) + pd.Timedelta(days=1))
    in_range = (mkt.ts >= lo_ts) & (mkt.ts < hi_ts)
    rows = []
    rules = starter_rules()
    for rule in (r for r in rules if r.style == "intraday"):
        lw = rule.long_when(f).fillna(False).to_numpy(dtype=bool)
        sw = rule.short_when(f).fillna(False).to_numpy(dtype=bool)
        ok = (lw ^ sw) & _window_mask(mkt, rule) & in_range
        atr = mkt.col(rule.atr_col)
        last = {1: -10**9, -1: -10**9}
        for i in np.flatnonzero(ok):
            side = 1 if lw[i] else -1
            if i - last[side] <= DEDUPE_BARS and mkt.day_id[i] == mkt.day_id[last[side]]:
                continue
            last[side] = i
            yr = pd.Timestamp(mkt.ts[i]).year
            rows.append((int(i), rule.name, side, "intraday", stops.get(rule.name, {}).get(yr, 1.0), float(atr[i])))
    daily = eod_daily(mkt)
    day_pos = {d: k for k, d in enumerate(mkt.days)}
    eod_i = {}
    for d in daily.index:
        k = day_pos.get(d.date())
        if k is not None:
            i = mkt.first_at_or_after(k, EOD)
            if mkt.minute[i] >= (EOD.hour * 60 + EOD.minute) - (9 * 60 + 15) and i + 1 < mkt.ends[k]:
                eod_i[d] = int(i)
    for rule in (r for r in rules if r.style == "swing"):
        lw = rule.long_when(daily).fillna(False).to_numpy(dtype=bool)
        sw = rule.short_when(daily).fillna(False).to_numpy(dtype=bool)
        for k, d in enumerate(daily.index):
            if not (lw[k] ^ sw[k]) or d not in eod_i or not (start <= d.date() <= end):
                continue
            atr = float(daily["atr14_d"].iloc[k])
            for style, st in EOD_STOPS.items():
                rows.append((eod_i[d], rule.name, 1 if lw[k] else -1, style, st, atr))
    for d, i in eod_i.items():
        if start <= d.date() <= end:
            rows.append((i, "neutral", 0, "neutral", 0.0, float(daily.loc[d, "atr14_d"])))
    out = pd.DataFrame(rows, columns=["i", "rule", "side", "style", "stop_atr", "atr"])
    out = out[np.isfinite(out["atr"]) & ((out["atr"] > 0) | (out["style"] == "neutral"))]
    return out.sort_values(["i", "rule", "style"], kind="stable").reset_index(drop=True)


def walk_forward_stops(lab_dir) -> dict[str, dict[int, float]]:
    """{rule: {year: stop in ATRs}} from the walk-forward choices kept in data/lab (chosen on earlier years)."""
    import pickle
    from pathlib import Path
    out = {}
    for r in starter_rules():
        p = Path(lab_dir) / f"{r.name}.pkl"
        if r.style != "intraday" or not p.exists():
            continue
        with open(p, "rb") as fh:
            wf = pickle.load(fh)["wf"]
        out[r.name] = {int(y): float(k.split(" ")[2].replace("ATR", "")) for y, k in wf.chosen.items()}
    return out


# ---- option prices by session ---------------------------------------------------------------------

class Paths:
    """Option prices for whole sessions, cached, sliced to any span of bars (a span may cross sessions)."""

    def __init__(self, mkt: Market, setup: Setup):
        self.mkt, self.prices, self.cache = mkt, setup.prices, {}

    def day(self, d: int, expiry: date, strike: float, call: bool) -> OptionPath:
        key = (d, expiry, strike, call)
        p = self.cache.get(key)
        if p is None:
            p = self.prices.path(self.mkt, int(self.mkt.starts[d]), int(self.mkt.ends[d]), expiry, strike, call)
            self.cache[key] = p
        return p

    def span(self, i0: int, i1: int, expiry: date, strike: float, call: bool) -> OptionPath:
        mkt = self.mkt
        parts, k = [], i0
        while k < i1:
            d = int(mkt.day_id[k])
            a, b = int(mkt.starts[d]), min(int(mkt.ends[d]), i1)
            p = self.day(d, expiry, strike, call)
            s = slice(k - a, b - a)
            parts.append((p.o[s], p.h[s], p.l[s], p.c[s], p.real[s]))
            k = b
        return OptionPath(*(np.concatenate([x[j] for x in parts]) for j in range(5)))

    def trim(self, d_min: int) -> None:
        for key in [k for k in self.cache if k[0] < d_min]:
            del self.cache[key]


# ---- simulation ---------------------------------------------------------------------------------

def _first(mask: np.ndarray, ok: np.ndarray | None = None) -> int:
    """The first bar where mask holds (and ok, the bars an exit may be decided on), else len(mask)."""
    if ok is not None:
        mask = mask & ok
    if not mask.size:
        return 0
    k = int(np.argmax(mask))
    return k if mask[k] else mask.size


def legs_for(instrument: str, side: int, k_call: float, k_put: float) -> list[tuple[int, float, bool]]:
    """(sign, strike, is_call) per leg: +1 bought, -1 sold."""
    up = side > 0
    if instrument == "buy":
        return [(1, k_call, True)] if up else [(1, k_put, False)]
    if instrument == "sell":
        return [(-1, k_put, False)] if up else [(-1, k_call, True)]
    if instrument == "debit_spread":
        return [(1, k_call, True), (-1, k_call + WIDTH, True)] if up else [(1, k_put, False), (-1, k_put - WIDTH, False)]
    if instrument == "credit_spread":
        return [(-1, k_put, False), (1, k_put - WIDTH, False)] if up else [(-1, k_call, True), (1, k_call + WIDTH, True)]
    raise ValueError(instrument)


def _hold(mkt: Market, setup: Setup, i: int, style: str):
    """(entry bar, exit-by bar, expiry) for a candidate, or None when it cannot be held as planned."""
    entry = i + 1
    d = int(mkt.day_id[i])
    if style == "intraday":
        expiry = setup.expiry_for(mkt.ts[entry], 1.0)
        last = mkt.first_at_or_after(d, time(15, 15))
    elif style == "btst":
        expiry = setup.expiry_for(mkt.ts[entry], 2.0)
        if d + 1 >= len(mkt.days):
            return None
        last = mkt.first_at_or_after(d + 1, time(15, 15))
    elif style == "btst_am":                  # BTST v2: held overnight, out by 09:30 the next session
        expiry = setup.expiry_for(mkt.ts[entry], 2.0)
        if d + 1 >= len(mkt.days):
            return None
        last = mkt.first_at_or_after(d + 1, time(9, 30))
    else:
        expiry = setup.expiry_for(mkt.ts[entry], 2.0 if style == "neutral" else 3.0)
        if expiry is None:
            return None
        e_d = bisect.bisect_right(mkt.days, expiry) - 1
        last_d = e_d if style == "neutral" else min(e_d, d + 5)
        if last_d <= d or last_d >= len(mkt.days):
            return None
        last = mkt.first_at_or_after(last_d, time(15, 15))
    if expiry is None or last <= entry:
        return None
    return entry, int(last), expiry


class _Leg:
    __slots__ = ("sign", "strike", "call", "path", "delta", "fill")

    def __init__(self, sign, strike, call, path, delta, fill):
        self.sign, self.strike, self.call, self.path, self.delta, self.fill = sign, strike, call, path, delta, fill


def _legs(paths: Paths, setup: Setup, spec, entry, last, expiry, u, tau, vix, cache) -> list[_Leg] | None:
    out = []
    for sign, strike, call in spec:
        key = (strike, call)
        if key not in cache:
            p = paths.span(entry, last + 1, expiry, float(strike), call)
            cache[key] = (p, float(setup.est.delta(u, strike, tau, vix, call)))
        p, dl = cache[key]
        mid = float(p.o[0])
        if not math.isfinite(mid) or mid < 0.5:
            return None
        out.append(_Leg(sign, float(strike), call, p, dl, setup.slippage.fill(mid, buying=sign > 0)))
    return out


def _level(leg: _Leg, k: int, level: float, u_open: float) -> float:
    p = leg.path
    return float(min(max(p.o[k] + leg.delta * (level - u_open), p.l[k]), p.h[k]))


def _pnl_at(legs: list[_Leg], O, X, n: int, qty: int) -> np.ndarray:
    """Position P and L (before costs) on each of the first n bars with Nifty at X (each leg moved from its open
    by its delta, kept inside its bar)."""
    tot = np.zeros(n)
    for g in legs:
        p = g.path
        v = np.clip(p.o[:n] + g.delta * (X - O), p.l[:n], p.h[:n])
        tot += g.sign * (v - g.fill) * qty
    return tot


def _finish(setup: Setup, legs, px_out, stop_fill: bool, qty: int, gross_override: float | None = None):
    slip, ch = setup.slippage, setup.charges
    outs = [slip.fill(max(px, 0.05), buying=g.sign < 0, stop=stop_fill) for g, px in zip(legs, px_out)]
    if gross_override is None:
        gross = sum(g.sign * (o - g.fill) * qty for g, o in zip(legs, outs))
    else:
        gross = gross_override - sum(slip.points(max(px, 0.05), stop_fill) * qty for px in px_out)
    costs = sum(ch.round_trip(g.fill, o, qty, long=g.sign > 0) for g, o in zip(legs, outs))
    return outs, gross, costs


def _excursion(fav, adv, k, gross, entry, k_exit):
    if k > 0:
        jf, ja = int(np.argmax(fav[:k])), int(np.argmin(adv[:k]))
        mfe, mfe_i, mae, mae_i = float(fav[jf]), entry + jf, float(adv[ja]), entry + ja
    else:
        mfe = mae = gross
        mfe_i = mae_i = k_exit
    if gross > mfe:
        mfe, mfe_i = gross, k_exit
    if gross < mae:
        mae, mae_i = gross, k_exit
    return max(mfe, 0.0), int(mfe_i), min(mae, 0.0), int(mae_i)


def _be_cols(tag: str, reason: str, gross: float, costs: float, k_exit: int, spot_out: float, outs) -> dict:
    """One stop-to-cost exit version of a row, as extra columns."""
    out = {f"reason_be{tag}": reason, f"gross_be{tag}": gross, f"costs_be{tag}": costs, f"net_be{tag}": gross - costs,
           f"exit_i_be{tag}": int(k_exit), f"spot_out_be{tag}": float(spot_out)}
    for j in range(4):
        out[f"out{j}_be{tag}"] = outs[j] if j < len(outs) else np.nan
    return out


def _row(c, inst, legs, outs, gross, costs, risk, rr, reason, k_exit, spot_out, margin, mfe, mae, real, **kw):
    r = {"cand": c, "instrument": inst, "reason": reason, "exit_i": int(k_exit), "spot_out": float(spot_out),
         "gross": gross, "costs": costs, "net": gross - costs, "risk": risk, "r": (gross - costs) / risk if risk > 0 else np.nan,
         "rr": rr, "margin_lot": margin, "mfe": mfe[0], "mfe_i": mfe[1], "mae": mae[0], "mae_i": mae[1], "real_share": real}
    for j in range(4):
        g = legs[j] if j < len(legs) else None
        r[f"leg{j}"] = (f"{'+' if g.sign > 0 else '-'}{g.strike:.0f}{'CE' if g.call else 'PE'}") if g else ""
        r[f"in{j}"] = g.fill if g else np.nan
        r[f"out{j}"] = outs[j] if g else np.nan
    r.update(kw)
    return r


def sim_directional(mkt: Market, setup: Setup, paths: Paths, c: int, cand) -> list[dict]:
    held = _hold(mkt, setup, int(cand.i), cand.style)
    if held is None:
        return []
    entry, last, expiry = held
    side, dist, atr = int(cand.side), float(cand.stop_atr * cand.atr), float(cand.atr)
    u = float(mkt.o[entry])
    tau = setup.clock.tau(pd.Timestamp(mkt.ts[entry]).to_pydatetime(), expiry)
    vix = float(mkt.vix[entry])
    k_call = setup.est.strike_for_delta(u, tau, vix, True, 0.5)
    k_put = setup.est.strike_for_delta(u, tau, vix, False, 0.5)
    n = last - entry
    O, H, L = mkt.o[entry:last], mkt.h[entry:last], mkt.l[entry:last]
    ok = mkt.minute[entry:last] <= LAST_EXIT_MIN
    stop0 = u - side * dist
    best = np.maximum.accumulate(H) if side > 0 else np.minimum.accumulate(L)
    trail = np.where(side * (best - u) >= TRAIL_AFTER * dist, best - side * TRAIL_ATR * atr, np.nan)
    prev = np.concatenate([[np.nan], trail[:-1]])
    st_tr = np.fmax(stop0, prev) if side > 0 else np.fmin(stop0, prev)
    st_0 = np.full(n, stop0)
    qty = LOT_SIZE
    cache, rows = {}, []
    for inst in INSTRUMENTS:
        legs = _legs(paths, setup, legs_for(inst, side, k_call, k_put), entry, last, expiry, u, tau, vix, cache)
        if legs is None:
            continue
        net_delta = abs(sum(g.sign * g.delta for g in legs))
        risk = net_delta * dist * qty
        prem = sum(g.sign * g.fill for g in legs)          # paid (+) or received (-) per unit
        if inst == "buy":
            max_profit, margin = np.inf, prem * qty
        elif inst == "sell":
            max_profit, margin = -prem * qty, SELL_MARGIN_SHARE * u * qty
        elif inst == "debit_spread":
            max_profit, margin = (WIDTH - prem) * qty, prem * qty
            risk = min(risk, prem * qty)
        else:
            max_loss = (WIDTH + prem) * qty
            max_profit, margin = -prem * qty, max_loss + EXPOSURE_MARGIN * u * qty
            risk = min(risk, max_loss)
        if risk <= 0 or max_profit <= 0:
            continue
        pnl_h, pnl_l = _pnl_at(legs, O, H, n, qty), _pnl_at(legs, O, L, n, qty)
        fav, adv = np.maximum(pnl_h, pnl_l), np.minimum(pnl_h, pnl_l)
        pnl_o = sum(g.sign * (g.path.o[:n] - g.fill) * qty for g in legs)
        best_pnl = np.maximum.accumulate(fav)
        k_prem, prem_lvl = n, None
        if len(legs) == 1:
            g = legs[0]
            mid0 = float(g.path.o[0])
            prem_lvl = mid0 * 0.5 if g.sign > 0 else mid0 * 2.0
            k_prem = _first(g.path.l[:n] <= prem_lvl, ok) if g.sign > 0 else _first(g.path.h[:n] >= prem_lvl, ok)
        real = float(np.mean([g.path.real.mean() for g in legs]))
        if len(legs) == 1:                   # one option: its own bar high and low
            g = legs[0]
            hp, lp = g.path.h[:n], g.path.l[:n]
            px_fav, px_adv = ((hp - g.fill) * qty, (lp - g.fill) * qty) if g.sign > 0 else \
                ((g.fill - lp) * qty, (g.fill - hp) * qty)
        else:
            px_fav, px_adv = fav, adv
        for R in TARGETS:
            px_extra = {}
            for tag, share in PX_EXITS.items():
                tgt = R * risk if share is None else min(R * risk, share * max_profit)
                k_s, k_t = _first(px_adv <= -risk, ok), _first(px_fav >= tgt, ok)
                k = min(k_s, k_t, n)
                if k == n:
                    reason, px, over, sf, so = "time", [g.path.o[n] for g in legs], None, False, mkt.o[last]
                elif k == k_s:                 # the stop first when both fall in one bar
                    gap = pnl_o[k] <= -risk
                    reason, px, sf, so = "stop", [g.path.o[k] if gap else g.path.c[k] for g in legs], True, mkt.c[entry + k]
                    over = float(pnl_o[k]) if gap else -risk
                else:
                    gap = pnl_o[k] >= tgt
                    reason, px, sf, so = "target", [g.path.o[k] if gap else g.path.c[k] for g in legs], False, mkt.c[entry + k]
                    over = float(pnl_o[k]) if gap else tgt
                po, pg, pc = _finish(setup, legs, px, sf, qty, over)
                px_extra.update(_be_cols(tag, reason, pg, pc, entry + k, so, po))
            target = u + side * R * dist
            k_t = _first((H >= target) if side > 0 else (L <= target), ok)
            rr = min(R * net_delta * dist * qty, max_profit) / risk
            def exit_with(st, armed=None, pnl_tgt=None):
                """armed: bars on which the stop sits at cost (the position's P and L back to 0, before charges);
                pnl_tgt: the target as the position's P and L in rupees instead of Nifty's level."""
                hit = (L <= st) if side > 0 else (H >= st)
                k_s = _first(hit, ok)
                k_b = _first(armed & (adv <= 0.0), ok) if armed is not None else n
                kt = k_t if pnl_tgt is None else _first(px_fav >= pnl_tgt, ok)
                k = min(k_s, k_b, k_prem, kt, n)
                stop_fill, over = False, None
                if k == n:
                    reason, px, spot_out = "time", [g.path.o[n] for g in legs], mkt.o[last]
                elif k == k_b:
                    gap = pnl_o[k] <= 0.0
                    px = [g.path.o[k] if gap else g.path.c[k] for g in legs]
                    reason, stop_fill = "breakeven", True
                    over, spot_out = (float(pnl_o[k]) if gap else 0.0), (O[k] if gap else mkt.c[entry + k])
                elif k == k_s:
                    lvl = float(st[k])
                    gap = (O[k] <= lvl) if side > 0 else (O[k] >= lvl)
                    px = [g.path.o[k] if gap else _level(g, k, lvl, O[k]) for g in legs]
                    reason = "stop" if lvl == stop0 else "trail"
                    spot_out, stop_fill = (O[k] if gap else lvl), True
                elif k == k_prem:
                    g = legs[0]
                    gap = (g.path.o[k] <= prem_lvl) if g.sign > 0 else (g.path.o[k] >= prem_lvl)
                    px = [g.path.o[k] if gap else prem_lvl]
                    reason, spot_out, stop_fill = "premium_stop", mkt.c[entry + k], True
                elif pnl_tgt is not None:
                    gap = pnl_o[k] >= pnl_tgt
                    px = [g.path.o[k] if gap else g.path.c[k] for g in legs]
                    reason, spot_out = "target", mkt.c[entry + k]
                    over = float(pnl_o[k]) if gap else pnl_tgt
                else:
                    gap = (O[k] >= target) if side > 0 else (O[k] <= target)
                    px = [g.path.o[k] if gap else _level(g, k, target, O[k]) for g in legs]
                    reason, spot_out = "target", (O[k] if gap else target)
                outs, gross, costs = _finish(setup, legs, px, stop_fill, qty, over)
                return k, reason, outs, gross, costs, spot_out

            for trail_on in (False, True):
                st = st_tr if trail_on else st_0
                k, reason, outs, gross, costs, spot_out = exit_with(st)
                extra = dict(px_extra)
                for tag, share in HYBRID_EXITS.items():
                    pt = share * max_profit if np.isfinite(max_profit) and share * max_profit < R * risk else None
                    kh, rh, oh, gh, ch, sh = exit_with(st, pnl_tgt=pt)
                    extra.update(_be_cols(tag, rh, gh, ch, entry + kh, sh, oh))
                for lv in BE_LEVELS:
                    armed = np.concatenate([[False], (best_pnl >= lv * risk)[:-1]])
                    kb, rb, ob, gb, cb, sb = exit_with(st, armed)
                    extra.update(_be_cols(BE_TAGS[lv], rb, gb, cb, entry + kb, sb, ob))
                k_exit = entry + k
                ex = _excursion(fav, adv, k, gross, entry, k_exit)
                rows.append(_row(c, inst, legs, outs, gross, costs, risk, rr, reason, k_exit, spot_out, margin,
                                 ex[:2], ex[2:], real,
                                 target_r=R, trail=trail_on, tshare=np.nan, stop=stop0, target=target,
                                 entry_i=entry, last_i=last, expiry=expiry, spot_in=u, days_left=tau * YEAR_DAYS, **extra))
    return rows


def sim_neutral(mkt: Market, setup: Setup, paths: Paths, c: int, cand) -> list[dict]:
    held = _hold(mkt, setup, int(cand.i), "neutral")
    if held is None:
        return []
    entry, last, expiry = held
    u = float(mkt.o[entry])
    tau = setup.clock.tau(pd.Timestamp(mkt.ts[entry]).to_pydatetime(), expiry)
    vix = float(mkt.vix[entry])
    n = last - entry
    O, H, L = mkt.o[entry:last], mkt.h[entry:last], mkt.l[entry:last]
    ok = mkt.minute[entry:last] <= LAST_EXIT_MIN
    qty, cache, rows = LOT_SIZE, {}, []
    for name, wing in NEUTRALS.items():
        if name == "iron_butterfly":
            kc = kp = round(u / _U.strike_step) * _U.strike_step
        else:
            kc = setup.est.strike_for_delta(u, tau, vix, True, 0.2)
            kp = setup.est.strike_for_delta(u, tau, vix, False, 0.2)
        spec = [(-1, kc, True), (-1, kp, False), (1, kc + wing, True), (1, kp - wing, False)]
        legs = _legs(paths, setup, spec, entry, last, expiry, u, tau, vix, cache)
        if legs is None:
            continue
        credit = -sum(g.sign * g.fill for g in legs)
        if credit <= 0.5:
            continue
        max_profit, max_loss = credit * qty, (wing - credit) * qty
        margin = max_loss + EXPOSURE_MARGIN * u * qty
        pnl_h, pnl_l = _pnl_at(legs, O, H, n, qty), _pnl_at(legs, O, L, n, qty)
        fav, adv = np.maximum(pnl_h, pnl_l), np.minimum(pnl_h, pnl_l)
        pnl_o = sum(g.sign * (g.path.o[:n] - g.fill) * qty for g in legs)
        real = float(np.mean([g.path.real.mean() for g in legs]))
        best_pnl = np.maximum.accumulate(fav)
        for share, R in NEUTRAL_EXITS:
            tgt = share * max_profit
            loss = tgt / R

            def exit_with(floor):   # floor: the stop level in P and L on each bar
                k_s, k_t = _first(adv <= floor, ok), _first(fav >= tgt, ok)
                k = min(k_s, k_t, n)
                if k == n:
                    reason, px, over, stop_fill = "time", [g.path.o[n] for g in legs], None, False
                elif k == k_s:
                    lvl = float(floor[k])
                    gap = pnl_o[k] <= lvl
                    reason = "stop" if lvl < 0 else "breakeven"
                    px, stop_fill = [g.path.o[k] if gap else g.path.c[k] for g in legs], True
                    over = float(pnl_o[k]) if gap else lvl
                else:
                    gap = pnl_o[k] >= tgt
                    reason, px, stop_fill = "target", [g.path.o[k] if gap else g.path.c[k] for g in legs], False
                    over = float(pnl_o[k]) if gap else tgt
                outs, gross, costs = _finish(setup, legs, px, stop_fill, qty, over)
                return k, reason, outs, gross, costs

            k, reason, outs, gross, costs = exit_with(np.full(n, -loss))
            extra = {}
            for lv in BE_LEVELS:
                armed = np.concatenate([[False], (best_pnl >= lv * loss)[:-1]])
                kb, rb, ob, gb, cb = exit_with(np.where(armed, 0.0, -loss))
                extra.update(_be_cols(BE_TAGS[lv], rb, gb, cb, entry + kb, mkt.o[min(entry + kb, len(mkt.o) - 1)], ob))
            k_exit = entry + k
            ex = _excursion(fav, adv, k, gross, entry, k_exit)
            rows.append(_row(c, name, legs, outs, gross, costs, loss, R, reason, k_exit, mkt.o[min(k_exit, len(mkt.o) - 1)],
                             margin, ex[:2], ex[2:], real, target_r=R, trail=False, tshare=share, stop=np.nan,
                             target=np.nan, entry_i=entry, last_i=last, expiry=expiry, spot_in=u,
                             days_left=tau * YEAR_DAYS, max_loss=max_loss, **extra))
    return rows


def simulate(mkt: Market, setup: Setup, cands: pd.DataFrame, say=print) -> pd.DataFrame:
    """Every candidate in every instrument and exit (one row each)."""
    paths = Paths(mkt, setup)
    rows = []
    for c, cand in enumerate(cands.itertuples(index=False)):
        if c % 2000 == 0:
            paths.trim(int(mkt.day_id[int(cand.i)]) - 1)
            if c:
                say(f"  simulated {c:,} of {len(cands):,} candidates", flush=True)
        try:
            rows += sim_neutral(mkt, setup, paths, c, cand) if cand.style == "neutral" else \
                sim_directional(mkt, setup, paths, c, cand)
        except (ValueError, KeyError, IndexError):
            continue
    return pd.DataFrame(rows)


# ---- the trade model ------------------------------------------------------------------------------

CAT_RULES = [r.name for r in starter_rules()] + ["neutral"]
STYLES = ("intraday", "btst", "swing", "neutral")
ALL_INST = INSTRUMENTS + tuple(NEUTRALS)


def design(out: pd.DataFrame, cands: pd.DataFrame, inputs: pd.DataFrame, mkt: Market) -> pd.DataFrame:
    """Model inputs per outcome row: the market at the signal plus what the trade is."""
    ci = cands.loc[out["cand"].to_numpy()]
    X = inputs.iloc[ci["i"].to_numpy()].reset_index(drop=True).copy()
    X["side"] = ci["side"].to_numpy(dtype="float32")
    for r in CAT_RULES:
        X[f"rule_{r}"] = (ci["rule"].to_numpy() == r).astype("float32")
    for s in STYLES:
        X[f"style_{s}"] = (ci["style"].to_numpy() == s).astype("float32")
    for k in ALL_INST:
        X[f"inst_{k}"] = (out["instrument"].to_numpy() == k).astype("float32")
    X["target_r"] = out["target_r"].to_numpy(dtype="float32")
    X["trail"] = out["trail"].astype(float).to_numpy(dtype="float32")
    X["tshare"] = out["tshare"].fillna(0).to_numpy(dtype="float32")
    X["stop_atr"] = ci["stop_atr"].to_numpy(dtype="float32")
    X["days_left"] = out["days_left"].to_numpy(dtype="float32")
    X["risk_pct"] = (100 * out["risk"] / 250_000).to_numpy(dtype="float32")
    X["planned_rr"] = out["rr"].to_numpy(dtype="float32")
    X["prem_pct"] = (100 * out["in0"] / out["spot_in"]).to_numpy(dtype="float32")
    return X


LGB_REG = {"objective": "huber", "alpha": 1.5, "learning_rate": 0.03, "num_leaves": 31, "min_data_in_leaf": 400,
           "feature_fraction": 0.7, "bagging_fraction": 0.8, "bagging_freq": 1, "lambda_l2": 10.0, "verbose": -1,
           "seed": 7, "num_threads": 0}


def _lgbm(X, y, Xv, yv, Xall, yall):
    import lightgbm as lgb
    m = lgb.train(LGB_REG, lgb.Dataset(X, label=y), num_boost_round=3000,
                  valid_sets=[lgb.Dataset(Xv, label=yv)], callbacks=[lgb.early_stopping(100, verbose=False)])
    rounds = max(50, m.best_iteration or 50)
    return lgb.train(LGB_REG, lgb.Dataset(Xall, label=yall), num_boost_round=rounds), rounds


def _mlp(X, y, Xv, yv, Xall, yall, seed=7):
    import torch
    from torch import nn

    from .models import Scaler
    torch.manual_seed(seed)
    dev = "cuda" if torch.cuda.is_available() else "cpu"

    def fit(Xt, yt, epochs, Xval=None, yval=None):
        sc = Scaler.fit(Xt)
        net = nn.Sequential(nn.Linear(Xt.shape[1], 128), nn.ReLU(), nn.Dropout(0.2), nn.Linear(128, 64), nn.ReLU(),
                            nn.Dropout(0.2), nn.Linear(64, 1)).to(dev)
        opt = torch.optim.AdamW(net.parameters(), lr=1e-3, weight_decay=1e-4)
        lossf = nn.HuberLoss(delta=1.5)
        xt = torch.from_numpy(sc(Xt)).to(dev)
        ytt = torch.from_numpy(yt.astype(np.float32)).to(dev)
        best, best_ep, best_state = math.inf, 0, None
        for ep in range(epochs):
            net.train()
            perm = torch.randperm(len(xt), device=dev)
            for k in range(0, len(xt), 4096):
                idx = perm[k:k + 4096]
                opt.zero_grad()
                loss = lossf(net(xt[idx]).squeeze(1), ytt[idx])
                loss.backward()
                opt.step()
            if Xval is not None:
                net.eval()
                with torch.no_grad():
                    pv = net(torch.from_numpy(sc(Xval)).to(dev)).squeeze(1)
                    v = float(lossf(pv, torch.from_numpy(yval.astype(np.float32)).to(dev)))
                if v < best - 1e-5:
                    best, best_ep, best_state = v, ep + 1, {k: t.detach().clone() for k, t in net.state_dict().items()}
                elif ep + 1 - best_ep >= 4:
                    break
        if best_state is not None:
            net.load_state_dict(best_state)
        net.eval()
        return net, sc, best_ep

    _, _, eps = fit(X, y, 40, Xv, yv)
    net, sc, _ = fit(Xall, yall, max(eps, 2))

    def predict(Z):
        with torch.no_grad():
            out = []
            for k in range(0, len(Z), 65536):
                out.append(net(torch.from_numpy(sc(Z[k:k + 65536])).to(dev)).squeeze(1).cpu().numpy())
            return np.concatenate(out)
    predict.net, predict.scaler = net, sc        # for export (live_models.export_mlp)
    return predict, eps


def _mlp_finetune(Xp, yp, X, y, Xv, yv, Xall, yall, seed=7):
    """Transfer from another index: the network is first fitted on `Xp, yp` (Nifty rows, early-stopped on their
    last tenth), then trained on on this index's rows at a lower learning rate, early-stopped on `Xv, yv`, and
    refitted on `Xall, yall` for the same number of epochs from the same pretrained weights. The input scaler
    is the pretraining one, so the weights see inputs on the scale they learnt."""
    import torch
    from torch import nn

    from .models import Scaler
    torch.manual_seed(seed)
    dev = "cuda" if torch.cuda.is_available() else "cpu"
    sc = Scaler.fit(Xp)
    lossf = nn.HuberLoss(delta=1.5)

    def run(net, Xt, yt, epochs, lr, Xval=None, yval=None):
        opt = torch.optim.AdamW(net.parameters(), lr=lr, weight_decay=1e-4)
        xt, ytt = torch.from_numpy(sc(Xt)).to(dev), torch.from_numpy(yt.astype(np.float32)).to(dev)
        best, best_ep, best_state = math.inf, 0, None
        for ep in range(epochs):
            net.train()
            perm = torch.randperm(len(xt), device=dev)
            for k in range(0, len(xt), 4096):
                idx = perm[k:k + 4096]
                opt.zero_grad()
                lossf(net(xt[idx]).squeeze(1), ytt[idx]).backward()
                opt.step()
            if Xval is not None:
                net.eval()
                with torch.no_grad():
                    v = float(lossf(net(torch.from_numpy(sc(Xval)).to(dev)).squeeze(1),
                                    torch.from_numpy(yval.astype(np.float32)).to(dev)))
                if v < best - 1e-5:
                    best, best_ep, best_state = v, ep + 1, {k: t.detach().clone() for k, t in net.state_dict().items()}
                elif ep + 1 - best_ep >= 4:
                    break
        if best_state is not None:
            net.load_state_dict(best_state)
        net.eval()
        return best_ep

    net = nn.Sequential(nn.Linear(X.shape[1], 128), nn.ReLU(), nn.Dropout(0.2), nn.Linear(128, 64), nn.ReLU(),
                        nn.Dropout(0.2), nn.Linear(64, 1)).to(dev)
    cut = int(len(Xp) * 0.9)
    run(net, Xp[:cut], yp[:cut], 40, 1e-3, Xp[cut:], yp[cut:])
    base = {k: t.detach().clone() for k, t in net.state_dict().items()}
    eps = run(net, X, y, 30, 3e-4, Xv, yv)
    net.load_state_dict(base)
    run(net, Xall, yall, max(eps, 1), 3e-4)

    def predict(Z):
        with torch.no_grad():
            return np.concatenate([net(torch.from_numpy(sc(Z[k:k + 65536])).to(dev)).squeeze(1).cpu().numpy()
                                   for k in range(0, len(Z), 65536)])
    predict.net, predict.scaler = net, sc
    return predict, eps


MIN_TRAIN_ROWS = 1000   # fewer rows before a walk-forward year than this: the year is left without a prediction


def fit_predict(X: pd.DataFrame, y: np.ndarray, ts: pd.Series, train_end: date, valid_days: int, predict_mask: np.ndarray,
                say=print, dl_seeds=(7,), pretrain: tuple | None = None) -> dict[str, np.ndarray]:
    """Fit LightGBM and the network on rows before train_end (early-stopped on the last `valid_days`, then refitted
    on all of them) and predict the rows in predict_mask. Returns {"lgbm": preds, "dl": preds}. With several
    `dl_seeds` the network is trained once per seed and its predictions averaged (steadier from one fit to the next)."""
    yc = np.clip(y, -3.0, 6.0)
    t = pd.to_datetime(ts).dt.date.to_numpy()
    cut = train_end - pd.Timedelta(days=valid_days).to_pytimedelta()
    tr, va, al = t < cut, (t >= cut) & (t < train_end), t < train_end
    Xn = X.to_numpy(dtype=np.float32)
    say(f"  fit until {train_end}: {tr.sum():,} train, {va.sum():,} early-stop, {predict_mask.sum():,} to predict", flush=True)
    if tr.sum() < MIN_TRAIN_ROWS or va.sum() == 0:
        # an index with a short history (minute bars from 2019 or 2022): no prediction for a year it cannot learn yet
        say(f"  skipped: fewer than {MIN_TRAIN_ROWS:,} rows to learn from before {train_end}", flush=True)
        nan = np.full(int(predict_mask.sum()), np.nan)
        out = {"lgbm": nan, "dl": nan.copy(), "importance": {}}
        if pretrain is not None:
            out["dl_ft"] = nan.copy()
        return out
    m, rounds = _lgbm(X[tr], yc[tr], X[va], yc[va], X[al], yc[al])
    p_lgbm = m.predict(X[predict_mask])
    p_dl, eps = 0.0, 0
    for sd in dl_seeds:
        pred_dl, eps = _mlp(Xn[tr], yc[tr], Xn[va], yc[va], Xn[al], yc[al], seed=sd)
        p_dl = p_dl + pred_dl(Xn[predict_mask]) / len(dl_seeds)
    say(f"  LightGBM {rounds} rounds, network {eps} epochs", flush=True)
    imp = pd.Series(m.feature_importance("gain"), index=X.columns).sort_values(ascending=False)
    out = {"lgbm": p_lgbm, "dl": p_dl, "importance": imp.head(15).round(0).to_dict()}
    if pretrain is not None:            # (X, y, ts) of another index: its rows before train_end pretrain the network
        Xp, yp, tp = pretrain
        keep = pd.to_datetime(tp).dt.date.to_numpy() < train_end
        Xpn, ypc = Xp[list(X.columns)].to_numpy(dtype=np.float32)[keep], np.clip(yp, -3.0, 6.0)[keep]
        p_ft = 0.0
        for sd in dl_seeds:
            pred_ft, eps_ft = _mlp_finetune(Xpn, ypc, Xn[tr], yc[tr], Xn[va], yc[va], Xn[al], yc[al], seed=sd)
            p_ft = p_ft + pred_ft(Xn[predict_mask]) / len(dl_seeds)
        say(f"  fine-tuned network: {keep.sum():,} pretraining rows, {eps_ft} epochs on this index", flush=True)
        out["dl_ft"] = p_ft
    return out


def fit_final(X: pd.DataFrame, y: np.ndarray, ts: pd.Series, train_end: date, valid_days: int, lgbm: bool = True,
              dl_seeds=(), say=print) -> dict:
    """The models the live desk runs: fitted like fit_predict on every row before train_end. Returns {"lgbm":
    booster or None, "dl": [predict functions with .net and .scaler], "rounds", "epochs"}."""
    yc = np.clip(y, -3.0, 6.0)
    t = pd.to_datetime(ts).dt.date.to_numpy()
    cut = train_end - pd.Timedelta(days=valid_days).to_pytimedelta()
    tr, va, al = t < cut, (t >= cut) & (t < train_end), t < train_end
    Xn = X.to_numpy(dtype=np.float32)
    out = {"lgbm": None, "dl": [], "rounds": 0, "epochs": []}
    if lgbm:
        out["lgbm"], out["rounds"] = _lgbm(X[tr], yc[tr], X[va], yc[va], X[al], yc[al])
    for sd in dl_seeds:
        pred, eps = _mlp(Xn[tr], yc[tr], Xn[va], yc[va], Xn[al], yc[al], seed=sd)
        out["dl"].append(pred)
        out["epochs"].append(eps)
    say(f"  final fit until {train_end}: {al.sum():,} rows, LightGBM {out['rounds']} rounds, network epochs "
        f"{out['epochs']}", flush=True)
    return out


# ---- the book: per signal the best prediction, through the risk book ---------------------------------

def best_variants(pred: pd.DataFrame, col: str) -> pd.DataFrame:
    """Per candidate, the instrument and exit with the highest prediction in `col`."""
    p = pred[np.isfinite(pred[col])]
    return p.loc[p.groupby("cand")[col].idxmax().to_numpy()]


def run_book(best: pd.DataFrame, cands: pd.DataFrame, mkt: Market, limits, events, tau: dict, col: str, charges,
             take_all: bool = False):
    """The chosen variants in time order through the risk book. tau: {"intraday": bar, "overnight": bar} in R.
    take_all: no bar and no expected-profit check (the free run). Returns (trades, [(candidate, taken, why not)])."""
    from .algo_risk import AlgoRiskBook, TradePlan, choose
    df = best.join(cands, on="cand").sort_values(["entry_i", col], ascending=[True, False])
    book = AlgoRiskBook(limits)
    open_pos, taken, log = [], [], []
    for entry_i, g in df.groupby("entry_i", sort=True):
        now = pd.Timestamp(mkt.ts[entry_i]).to_pydatetime()
        for q in sorted([q for q in open_pos if q["exit_dt"] <= now], key=lambda q: q["exit_dt"]):
            book.closed_trade(q["style_book"], q["book_net"], q["exit_dt"])
            open_pos.remove(q)
        plans = {}
        for t in g.to_dict("records"):
            cat = "intraday" if t["style"] == "intraday" else "overnight"
            pv = float(t[col])
            if not take_all and pv < tau[cat]:
                log.append((t["cand"], False, f"model expects {pv:+.2f}R, under the {tau[cat]:.2f}R bar"))
                continue
            inst = t["instrument"]
            prem = t["in0"] if inst == "buy" else (t["in0"] - t["in1"] if inst == "debit_spread" else 0.0)
            plan = TradePlan(source=str(t["cand"]), style="swing" if t["style"] == "neutral" else t["style"],
                             side=int(t["side"]), buying=inst in ("buy", "debit_spread"), premium=float(prem),
                             loss_per_unit=float(t["risk"]) / LOT_SIZE, gain_per_unit=float(t["rr"] * t["risk"]) / LOT_SIZE,
                             lot_size=LOT_SIZE, margin_per_lot=float(t["margin_lot"]),
                             expected_r=max(pv, 1e-6) if take_all else pv,
                             until=pd.Timestamp(mkt.ts[int(t["last_i"])]).to_pydatetime())
            plans[plan.source] = (plan, t)
        remaining = [x[0] for x in plans.values()]
        while remaining:
            chosen, reasons = choose(remaining, book, now, events)
            if chosen is None:
                log += [(plans[src][1]["cand"], False, why) for src, why in reasons]
                break
            t = plans[chosen.source][1]
            lots = book.lots(chosen)
            qty = lots * LOT_SIZE
            costs = 0.0
            for j in range(4):
                if t[f"leg{j}"]:
                    costs += charges.round_trip(t[f"in{j}"], t[f"out{j}"], qty, long=t[f"leg{j}"].startswith("+"))
            rec = dict(t, lots=lots, qty=qty, book_gross=t["gross"] * lots, book_costs=costs,
                       book_net=t["gross"] * lots - costs, book_margin=t["margin_lot"] * lots,
                       risk_rs=t["risk"] * lots, book_mfe=t["mfe"] * lots, book_mae=t["mae"] * lots,
                       style_book=chosen.style, exit_dt=pd.Timestamp(mkt.ts[int(t["exit_i"])]).to_pydatetime())
            book.opened(chosen, now, lots)
            taken.append(rec)
            open_pos.append(rec)
            log.append((t["cand"], True, ""))
            remaining = [x for x in remaining if x is not chosen]
    return taken, log


FREE_LIMITS = dict(max_intraday_trades=10**6, max_btst_trades=10**6, max_multiday_open=10**6,
                   max_intraday_open=10**6, max_btst_open=10**6, max_daily_loss=10.0, max_weekly_loss=10.0,
                   pause_drawdown=10.0, event_min_importance=99)   # the free run: only sizing and margin remain


TAU_GRID = (0.0, 0.1, 0.2, 0.3, 0.4, 0.6, 0.8, math.inf)


def pick_thresholds(best, cands, mkt, limits, events, col, charges, grid=TAU_GRID):
    """The intraday and overnight bars that made the most on the validation period (ties: fewer trades)."""
    best = best[best[col] > 0]          # the risk book refuses anything not expected to profit, at any bar
    table = []
    for ti in grid:
        for to in grid:
            taken, _ = run_book(best, cands, mkt, limits, events, {"intraday": ti, "overnight": to}, col, charges)
            net = float(sum(t["book_net"] for t in taken))
            table.append({"intraday": ti, "overnight": to, "trades": len(taken), "net": round(net)})
    top = max(table, key=lambda r: (r["net"], -r["trades"]))
    return {"intraday": top["intraday"], "overnight": top["overnight"]}, table


__all__ = ["candidates", "simulate", "design", "fit_predict", "walk_forward_stops", "legs_for", "NAMES",
           "best_variants", "run_book", "pick_thresholds"]
