"""The breakout plan: what to do in the morning with a stock on last evening's breakout lists (stock_forecaster.lists).

A plan is a trigger price, a limit on how far past it is still worth entering, a stop, a target and a last day. This
module replays any such plan on past prices, bar by bar, so that the rules on the Breakouts page are ones that were
tested, and the numbers beside them are what the test gave.

Prices. Daily bars reach back to 2007; hourly ones start in January 2024. Both go through the same replay. A bar that
touches two levels counts as the worse one: the stop before the target, and on the bar that triggers the entry the stop
too when the bar's low is past it, although the low may have come first. Hourly bars leave little of that doubt; daily
ones make tight stops look worse than they are, never better. A bar that opens past a level fills at its open.

Everything is on the stock's own price. An option on it costs more to trade and loses time value.
"""
from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path

import numpy as np
import pandas as pd

from . import market_data as md
from . import stock_forecaster as sf

LONGEST = 16         # sessions of bars kept after the list's evening: the longest wait plus the longest hold


@dataclass(frozen=True)
class Plan:
    """entry   open: at the next open, whatever it is
               break: when the price goes through the trigger, at the trigger (or at the open if it opens past it)
               confirm: at the next bar after one that closes past the trigger
               dip: when the price comes back `dip` average days from the evening's close
    trigger    high20: the 20-session high, the list's own day included (low20 for a fall); day: that day's high
    valid      sessions the order waits; then the plan is over without a trade
    chase      average days past the trigger that are still an entry; past that the plan is over ("too late")
    stop, target   in average days (ATR 14) from the entry; target 0: none
    hold       sessions, the entry's own included; out at the last one's close"""
    entry: str = "break"
    trigger: str = "high20"
    valid: int = 1
    chase: float = 0.5
    stop: float = 1.0
    target: float = 2.0
    hold: int = 5
    dip: float = 0.5


@dataclass
class Tape:
    """The bars that follow each row of `rows` (day, symbol, close, atr, triggers), one line a row, NaN past the end."""
    rows: pd.DataFrame
    o: np.ndarray
    h: np.ndarray
    l: np.ndarray  # noqa: E741
    c: np.ndarray
    s: np.ndarray      # the bar's session after the list's evening, from 1; 99 past the end


def hourly(root: Path, daily: dict[str, pd.DataFrame]) -> dict[str, pd.DataFrame]:
    """{symbol: hourly bars} on the daily bars' scale (a split or demerger is adjusted in one and not in the other)."""
    m = pd.DataFrame(md.read_markets(root))
    keys = {str(r.symbol).replace(".NS", ""): r.key for r in m[m["kind"] == "fo_stock"].itertuples()}
    out = {}
    for sym, d in daily.items():
        f = root / "bars" / "hourly" / f"{keys.get(sym, '')}.csv"
        if not f.exists():
            continue
        b = pd.read_csv(f, parse_dates=["ts"])
        ts = b.pop("ts").dt.tz_convert("Asia/Kolkata").dt.tz_localize(None)
        b.index = ts
        b = b[(ts.dt.strftime("%H:%M").between("09:15", "15:29")).to_numpy()]
        b = b[(b[["open", "high", "low", "close"]] > 0).all(axis=1)]
        day = b.index.normalize()
        last = b["close"].groupby(day).last()
        k = (d["close"].reindex(last.index) / last)
        k = k.where((k - 1).abs() > 0.02, 1.0)
        b = b[k.reindex(day).notna().to_numpy()]
        f_ = k.reindex(b.index.normalize()).to_numpy()
        for c in ("open", "high", "low", "close"):
            b[c] = b[c] * f_
        b["high"], b["low"] = b[["open", "high", "low", "close"]].max(axis=1), b[["open", "high", "low", "close"]].min(axis=1)
        out[sym] = b
    return out


def levels(daily: dict[str, pd.DataFrame]) -> pd.DataFrame:
    """The triggers known on each evening: the 20-session high and low with that day in it, and the day's own."""
    out = []
    for sym, d in daily.items():
        out.append(pd.DataFrame({"day": d.index, "symbol": sym, "up_high20": d["high"].rolling(20, min_periods=10).max().to_numpy(),
                                 "dn_high20": d["low"].rolling(20, min_periods=10).min().to_numpy(), "up_day": d["high"].to_numpy(),
                                 "dn_day": d["low"].to_numpy(), "volume": d["volume"].to_numpy()}))
    return pd.concat(out, ignore_index=True)


def tape(rows: pd.DataFrame, daily: dict[str, pd.DataFrame], bars: dict[str, pd.DataFrame], longest: int = LONGEST) -> Tape:
    """The bars after each row's day. `bars` is `daily` itself or `hourly(...)`; sessions are counted on the daily ones,
    so a stock whose hourly bars miss a day is left out there rather than held a day longer."""
    rows = rows.reset_index(drop=True)
    per = max((b.groupby(b.index.normalize()).size().max() for b in list(bars.values())[:5]), default=1)
    width = int(per) * longest
    a = {k: np.full((len(rows), width), np.nan, np.float64) for k in ("open", "high", "low", "close")}
    s = np.full((len(rows), width), 99, np.int16)
    for sym, ix in rows.groupby("symbol").indices.items():
        if sym not in bars:
            continue
        d, b = daily[sym], bars[sym]
        sess = d.index.get_indexer(b.index.normalize())
        t = d.index.get_indexer(rows["day"].to_numpy()[ix])
        start = np.searchsorted(sess, t, side="right")
        pos = start[:, None] + np.arange(width)[None, :]
        there = pos < len(b)
        pos = np.minimum(pos, len(b) - 1)
        k = sess[pos] - t[:, None]
        there &= (k >= 1) & (k <= longest)
        s[ix] = np.where(there, k, 99)
        for c in a:
            a[c][ix] = np.where(there, b[c].to_numpy()[pos], np.nan)
    ok = s[:, 0] == 1
    return Tape(rows[ok].reset_index(drop=True), *(a[k][ok] for k in ("open", "high", "low", "close")), s[ok])


def replay(t: Tape, side: int, p: Plan, first_bar: str = "worst") -> pd.DataFrame:
    """Each row's plan played out. Columns: status (waiting: never reached, late: opened too far past, stop, target,
    time, cut: the prices end before the plan does), entry, exit, r (in units of the loss at the stop, before costs), cost_r, pct, sessions waited
    and held, and `past` (the exit opened past the stop).

    first_bar: 'worst' counts the stop on the entry's own bar whenever that bar reached it; 'close' only when the bar
    also closed past it (the kinder reading; the truth is between the two)."""
    n, w = t.o.shape
    sg = float(side)
    o, c = sg * t.o, sg * t.c
    h, l = (t.h, t.l) if side > 0 else (-t.l, -t.h)  # noqa: E741
    atr = t.rows["atr"].to_numpy(float)
    at = np.arange(n)
    trig = sg * t.rows[f"{'up' if side > 0 else 'dn'}_{p.trigger}"].to_numpy(float)
    alive = t.s <= p.valid
    late = np.zeros(n, bool)
    if p.entry == "open":
        b, got = np.zeros(n, int), np.isfinite(o[:, 0])
        price = o[:, 0]
    elif p.entry == "break":
        hit = alive & (h >= trig[:, None])
        b, got = hit.argmax(1), hit.any(1)
        price = np.maximum(o[at, b], trig)
        late = got & (price > trig + p.chase * atr)
    elif p.entry == "confirm":
        hit = alive & (c > trig[:, None])
        b, got = hit.argmax(1) + 1, hit.any(1)
        got &= b < w
        b = np.minimum(b, w - 1)
        price = o[at, b]
        got &= np.isfinite(price)
        late = got & (price > trig + p.chase * atr)
    elif p.entry == "dip":
        lim = sg * t.rows["close"].to_numpy(float) - p.dip * atr
        hit = alive & (l <= lim[:, None])
        b, got = hit.argmax(1), hit.any(1)
        price = np.minimum(o[at, b], lim)
    else:
        raise ValueError(p.entry)
    got &= ~late
    risk = p.stop * atr
    stop, goal = price - risk, price + (p.target * atr if p.target else np.inf)
    first = t.s[at, b].astype(int)
    last = first + p.hold - 1
    out, why, held = np.full(n, np.nan), np.full(n, "", object), np.zeros(n, int)
    past = np.zeros(n, bool)
    open_ = got.copy()
    k = np.arange(w)[None, :]
    live = (k >= b[:, None]) & (t.s <= last[:, None])
    ends = np.where(live, k, -1).max(1)
    for j in range(int(b[got].min()) if got.any() else 0, int(ends[got].max()) + 1 if got.any() else 0):
        on = open_ & live[:, j]
        if not on.any():
            continue
        new = on & (j == b)
        inside = p.entry in ("break", "dip")       # the entry came during this bar, not at its open
        with np.errstate(invalid="ignore"):
            gap_s = on & (o[:, j] <= stop) & ~new
            gap_t = on & (o[:, j] >= goal) & ~new & ~gap_s
            low = l[:, j] <= stop
            if inside and first_bar == "close" and p.entry == "break":
                low = np.where(new, c[:, j] <= stop, low)
            hit_s = on & low & ~gap_s & ~gap_t
            top = h[:, j] >= goal
            if p.entry == "dip":
                top = np.where(new, c[:, j] >= goal, top)
            hit_t = on & top & ~hit_s & ~gap_s & ~gap_t
        for m, x, word in ((gap_s, o[:, j], "stop"), (gap_t, o[:, j], "target"), (hit_s, stop, "stop"), (hit_t, goal, "target")):
            out[m], why[m] = x[m], word
            held[m] = t.s[m, j] - first[m] + 1
        past |= gap_s
        open_ &= ~(gap_s | gap_t | hit_s | hit_t)
    full = t.s[at, ends] == last
    m = open_ & full
    out[m], why[m], held[m] = c[at, ends][m], "time", p.hold
    why[open_ & ~full] = "cut"
    # an order that waited past the end of the prices is not a plan that was never reached
    why[~got & ~late] = "waiting"
    if p.entry != "open":
        why[~got & ~late & (np.where(t.s < 99, t.s, 0).max(1) < p.valid)] = "cut"
    why[late] = "late"
    r = (out - price) / risk
    done = np.isfinite(r)
    ent = np.where(got, sg * price, np.nan)
    return pd.DataFrame({"day": t.rows["day"], "symbol": t.rows["symbol"], "status": why, "entry": ent, "exit": np.where(done, sg * out, np.nan),
                         "r": r, "cost_r": np.where(done, sf.COST * np.abs(ent) / risk, np.nan), "pct": np.where(done, (out - price) / np.abs(price) * 100, np.nan),
                         "waited": np.where(got, first, 0), "held": held, "past": past, "atr": atr})


def book(x: pd.DataFrame, days: np.ndarray) -> pd.DataFrame:
    """The plans as one person could follow them: one a stock. A stock that is listed again before its order was reached
    gets the new evening's levels in place of the old; one whose trade is still open gets no second one. `days`: the
    market's sessions."""
    x = x.sort_values(["symbol", "day"], kind="stable").reset_index(drop=True)
    at = np.searchsorted(days, x["day"].to_numpy())
    wait, held, stat = x["waited"].to_numpy(), x["held"].to_numpy(), x["status"].to_numpy(object).copy()
    sym = x["symbol"].to_numpy()
    busy, who = -1, None
    for i in range(len(x)):
        if sym[i] != who:
            who, busy = sym[i], -1
        if at[i] < busy:
            stat[i] = "open already"
            continue
        gap = at[i + 1] - at[i] if i + 1 < len(x) and sym[i + 1] == who else 10 ** 6
        if stat[i] in ("waiting", "cut", "late") and wait[i] == 0:
            if stat[i] == "waiting" and gap < 10 ** 6:
                stat[i] = "renewed"
        elif wait[i] > gap:
            stat[i] = "renewed"
        else:
            busy = at[i] + wait[i] + max(held[i], 1) - 1
    x = x.copy()
    x["status"] = stat
    gone = x["status"].isin(["open already", "renewed"])
    x.loc[gone, ["entry", "exit", "r", "cost_r", "pct"]] = np.nan
    return x


def score(x: pd.DataFrame, cost: float = 1.0) -> dict:
    """A plan's numbers over the trades it made; days are the units for the t value, as a day's stocks move together."""
    d = x[x["r"].notna()]
    if d.empty:
        return {"trades": 0}
    net = d["r"] - cost * d["cost_r"]
    by = net.groupby(d["day"]).sum()
    seen = x[~x["status"].isin(["cut", "renewed", "open already"])]
    eq = by.sort_index().cumsum()
    return {"trades": int(len(d)), "filled": float(len(d) / len(seen)), "late": float((seen["status"] == "late").mean()), "r": float(net.mean()),
            "won": float((net > 0).mean()), "reached": float((d["status"] == "target").mean()), "stopped": float((d["status"] == "stop").mean()),
            "timed": float((d["status"] == "time").mean()), "days_held": float(d["held"].mean()), "total_r": float(net.sum()),
            "t": float(by.mean() / by.std() * np.sqrt(len(by))) if len(by) > 2 else float("nan"), "pct": float((d["pct"] - cost * sf.COST * 100).mean()),
            "fall_r": float((eq - eq.cummax().clip(lower=0)).min())}
