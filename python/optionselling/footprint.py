"""Footprint candles: the volume traded at each price inside a candle, split into sellers hitting the
bid and buyers lifting the ask.

The broker stream gives last price, best bid/ask and the day's cumulative volume per tick, not
every trade with its aggressor. So each tick's new volume (cumulative now minus cumulative before)
is put at the last traded price and classified by the quote that stood before the tick:
at or above the ask is a buy, at or below the bid is a sell, in between goes by the side of the
mid, and at the mid (or with no quote) by the tick rule: up from the last price is a buy, down is a
sell, unchanged keeps the last side. This is the usual Lee-Ready approximation; several trades
inside one tick are lumped at its last price.

Base bars are one minute; any timeframe and row size are built from them when asked, so switching
the view loses nothing. Everything is held in memory and starts empty when the desk restarts.
"""
from __future__ import annotations

import math
import random
import threading
from collections import OrderedDict
from dataclasses import dataclass, field
from datetime import date, datetime, time, timedelta

TICK = 0.05                      # NSE price step for options and futures
SESSION_ANCHOR = time(9, 15)     # candles are counted from the open, so 30-minute bars start 9:15
MAX_BASE_BARS = 1500             # about four sessions of one-minute bars per instrument
NICE_ROWS = (0.05, 0.1, 0.2, 0.25, 0.5, 1, 2, 2.5, 5, 10, 20, 25, 50, 100, 250, 500)
TIMEFRAMES = (1, 3, 5, 15, 30, 60)
DEMO_CODE = "DEMO"


def _finite(v) -> bool:
    return isinstance(v, (int, float)) and not isinstance(v, bool) and math.isfinite(v)


def _key(price: float) -> int:
    """Price as a whole number of ticks, so float noise never splits one level in two."""
    return int(round(price / TICK))


def classify(ltp: float, bid: float | None, ask: float | None, prev_ltp: float | None, prev_side: int) -> int:
    """+1 buy (lifted the ask), -1 sell (hit the bid), 0 unknown. See the module note."""
    if _finite(bid) and _finite(ask) and 0 < bid < ask:
        if ltp >= ask:
            return 1
        if ltp <= bid:
            return -1
        mid = (bid + ask) / 2
        if ltp > mid + 1e-9:
            return 1
        if ltp < mid - 1e-9:
            return -1
    if _finite(prev_ltp):
        if ltp > prev_ltp + 1e-9:
            return 1
        if ltp < prev_ltp - 1e-9:
            return -1
    return prev_side


@dataclass
class _Bar:
    start: datetime
    o: float
    h: float
    low: float
    c: float
    levels: dict[int, list[float]] = field(default_factory=dict)  # tick key -> [sell volume, buy volume]

    def add_price(self, price: float) -> None:
        self.h = max(self.h, price)
        self.low = min(self.low, price)
        self.c = price

    def add_volume(self, price: float, qty: float, side: int) -> None:
        cell = self.levels.setdefault(_key(price), [0.0, 0.0])
        if side > 0:
            cell[1] += qty
        elif side < 0:
            cell[0] += qty
        else:  # nothing to go by: half each
            cell[0] += qty / 2
            cell[1] += qty / 2


@dataclass
class _Instrument:
    code: str
    symbol: str
    bars: "OrderedDict[datetime, _Bar]" = field(default_factory=OrderedDict)
    last_cum: float | None = None
    last_ltp: float | None = None
    last_bid: float | None = None
    last_ask: float | None = None
    last_side: int = 0
    ticks: int = 0
    last_ts: datetime | None = None


def _minute(ts: datetime) -> datetime:
    return ts.replace(second=0, microsecond=0)


def _bucket(ts: datetime, tf: int) -> datetime:
    """Start of the `tf`-minute candle holding `ts`, counted from 9:15 that day."""
    anchor = datetime.combine(ts.date(), SESSION_ANCHOR, tzinfo=ts.tzinfo)
    mins = math.floor((ts - anchor).total_seconds() / 60.0)
    return anchor + timedelta(minutes=(mins // tf) * tf)


def auto_row(lows: list[float], highs: list[float], per_candle: int = 12, max_rows: int = 100) -> float:
    """Smallest round row size that gives a typical candle at most `per_candle` rows and keeps the
    whole window within `max_rows`."""
    if not lows:
        return TICK
    span = max(highs) - min(lows)
    ranges = sorted(h - lo for h, lo in zip(highs, lows))
    typical = ranges[len(ranges) // 2]
    for step in NICE_ROWS:
        if typical / step <= per_candle and span / step <= max_rows:
            return step
    return NICE_ROWS[-1]


class FootprintBook:
    """Collects ticks into one-minute footprint bars and serves footprint candles."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._inst: dict[str, _Instrument] = {}

    # ---- input ---------------------------------------------------------------------------

    def add_tick(self, code: str, ts: datetime, ltp, bid=None, ask=None, cum_volume=None, symbol: str = "") -> None:
        if not code or not _finite(ltp) or ltp <= 0:
            return
        with self._lock:
            inst = self._inst.get(code)
            if inst is None:
                inst = self._inst[code] = _Instrument(code, symbol or code)
            elif symbol:
                inst.symbol = symbol
            if inst.last_ts is not None and ts < inst.last_ts:
                ts = inst.last_ts  # a late tick goes in the current bar, never back in time
            qty = 0.0
            if _finite(cum_volume):
                if inst.last_cum is not None and cum_volume > inst.last_cum:
                    qty = cum_volume - inst.last_cum
                # Smaller than before means a new session's count: take it as the new baseline.
                inst.last_cum = cum_volume
            if qty > 0 or inst.bars:
                start = _minute(ts)
                bar = inst.bars.get(start)
                if bar is None:
                    bar = inst.bars[start] = _Bar(start, ltp, ltp, ltp, ltp)
                    while len(inst.bars) > MAX_BASE_BARS:
                        inst.bars.popitem(last=False)
                else:
                    bar.add_price(ltp)
                if qty > 0:
                    side = classify(ltp, inst.last_bid, inst.last_ask, inst.last_ltp, inst.last_side)
                    bar.add_volume(ltp, qty, side)
                    if side:
                        inst.last_side = side
            inst.last_ltp = ltp
            if _finite(bid) and _finite(ask) and 0 < bid < ask:
                inst.last_bid, inst.last_ask = bid, ask
            inst.ticks += 1
            inst.last_ts = ts

    # ---- output --------------------------------------------------------------------------

    def last_price(self, code: str) -> float | None:
        with self._lock:
            inst = self._inst.get(code)
            return inst.last_ltp if inst else None

    def instruments(self) -> list[dict]:
        with self._lock:
            out = [{"code": i.code, "symbol": i.symbol, "bars": len(i.bars), "ticks": i.ticks,
                    "last": i.last_ltp, "last_ts": i.last_ts.isoformat() if i.last_ts else None}
                   for i in self._inst.values() if i.bars]
        out.sort(key=lambda r: r["last_ts"] or "", reverse=True)
        return out

    def view(self, code: str, tf: int = 5, row: float | None = None, count: int = 12,
             ratio: float = 3.0, stack: int = 3) -> dict:
        """Footprint candles for `code`: the last `count` candles of `tf` minutes, prices grouped
        into rows of `row` (None picks one that fits)."""
        tf = int(tf) if int(tf) in TIMEFRAMES else 5
        count = max(1, min(int(count), 60))
        ratio = max(1.5, float(ratio))
        with self._lock:
            inst = self._inst.get(code)
            if inst is None:
                return {"code": code, "symbol": code, "candles": [], "tf": tf, "row": row or TICK,
                        "row_auto": row is None}
            symbol = inst.symbol
            merged: "OrderedDict[datetime, _Bar]" = OrderedDict()
            for bar in inst.bars.values():
                start = _bucket(bar.start, tf)
                m = merged.get(start)
                if m is None:
                    m = merged[start] = _Bar(start, bar.o, bar.h, bar.low, bar.c)
                else:
                    m.h, m.low, m.c = max(m.h, bar.h), min(m.low, bar.low), bar.c
                for k, (s, b) in bar.levels.items():
                    cell = m.levels.setdefault(k, [0.0, 0.0])
                    cell[0] += s
                    cell[1] += b
        bars = list(merged.values())[-count:]
        row_auto = row is None or not _finite(row) or row <= 0
        if row_auto:
            row = auto_row([b.low for b in bars], [b.h for b in bars])
        row = max(TICK, round(row / TICK) * TICK)
        candles = [_candle(b, row, ratio, stack) for b in bars]
        cum = 0.0
        for c in candles:
            cum += c["delta"]
            c["cum_delta"] = cum
        for i, c in enumerate(candles):
            c["notes"] = read_candle(c, candles[i - 1] if i else None, row)
        return {"code": code, "symbol": symbol, "tf": tf, "row": row, "row_auto": row_auto,
                "ratio": ratio, "stack": stack, "candles": candles}


def _row_of(price: float, row: float) -> float:
    return round(math.floor(price / row + 1e-9) * row, 2)


def _candle(bar: _Bar, row: float, ratio: float, stack: int) -> dict:
    rows: dict[float, list[float]] = {}
    for k, (s, b) in bar.levels.items():
        cell = rows.setdefault(_row_of(k * TICK, row), [0.0, 0.0])
        cell[0] += s
        cell[1] += b
    top, bottom = _row_of(bar.h, row), _row_of(bar.low, row)
    n = int(round((top - bottom) / row)) + 1
    prices = [round(top - i * row, 2) for i in range(n)]            # high to low
    sell = [rows.get(p, (0.0, 0.0))[0] for p in prices]
    buy = [rows.get(p, (0.0, 0.0))[1] for p in prices]
    levels = []
    for i, p in enumerate(prices):
        # Diagonal comparison: buyers at a price against sellers one row lower, and sellers against
        # buyers one row higher, because the ask at a price faces the bid one step below it.
        bi = i + 1 < n and buy[i] > 0 and buy[i] >= ratio * max(sell[i + 1], 1.0)
        si = i > 0 and sell[i] > 0 and sell[i] >= ratio * max(buy[i - 1], 1.0)
        levels.append({"p": p, "sell": sell[i], "buy": buy[i], "bi": bi, "si": si})
    vol = sum(sell) + sum(buy)
    delta = sum(buy) - sum(sell)
    totals = [s + b for s, b in zip(sell, buy)]
    poc_i = max(range(n), key=lambda i: (totals[i], -abs(i - n / 2))) if vol > 0 else None
    va_hi = va_lo = None
    if poc_i is not None:  # value area: rows around the POC holding 70% of the volume
        lo_i = hi_i = poc_i
        acc = totals[poc_i]
        while acc < 0.7 * vol and (hi_i > 0 or lo_i < n - 1):
            up = totals[hi_i - 1] if hi_i > 0 else -1
            dn = totals[lo_i + 1] if lo_i < n - 1 else -1
            if up >= dn:
                hi_i -= 1
                acc += up
            else:
                lo_i += 1
                acc += dn
        va_hi, va_lo = prices[hi_i], prices[lo_i]
    stacks = []
    for side, flag in (("buy", "bi"), ("sell", "si")):
        run = 0
        for i in range(n + 1):
            if i < n and levels[i][flag]:
                run += 1
                continue
            if run >= stack:
                stacks.append({"side": side, "high": prices[i - run], "low": prices[i - 1]})
            run = 0
    hi_cell = bar.levels.get(_key(bar.h), (0.0, 0.0))
    lo_cell = bar.levels.get(_key(bar.low), (0.0, 0.0))
    return {
        "t": bar.start.isoformat(),
        "o": bar.o, "h": bar.h, "l": bar.low, "c": bar.c,
        "levels": levels,
        "volume": vol,
        "delta": delta,
        "delta_pct": (delta / vol * 100.0) if vol else 0.0,
        "poc": prices[poc_i] if poc_i is not None else None,
        "va_high": va_hi, "va_low": va_lo,
        "stacks": stacks,
        # Unfinished auction: both sides still trading at the exact extreme price, so it often returns.
        "unfinished_high": bool(bar.h > bar.low and hi_cell[0] > 0 and hi_cell[1] > 0),
        "unfinished_low": bool(bar.h > bar.low and lo_cell[0] > 0 and lo_cell[1] > 0),
    }


def _fmt(v: float) -> str:
    return f"{v:,.2f}".rstrip("0").rstrip(".")


def read_candle(c: dict, prev: dict | None, row: float) -> list[dict]:
    """Plain-language reading of one footprint candle: what the order flow inside it says.
    Each note is {"tone": "buy"|"sell"|"info", "text": ...}."""
    notes: list[dict] = []
    vol = c["volume"]
    if vol <= 0:
        return [{"tone": "info", "text": "No volume traded in this candle yet."}]
    up = c["c"] > c["o"]
    down = c["c"] < c["o"]
    dp = c["delta_pct"]
    side = "buy" if c["delta"] > 0 else "sell"
    who = "Buyers" if c["delta"] > 0 else "Sellers"
    if abs(dp) >= 15:
        notes.append({"tone": side, "text": f"{who} in control: delta {c['delta']:+,.0f} ({dp:+.0f}% of volume)."})
    else:
        notes.append({"tone": "info", "text": f"Two-sided trade: delta {c['delta']:+,.0f} ({dp:+.0f}% of volume)."})
    # Divergence: the candle's colour disagrees with who was aggressive.
    if up and c["delta"] < 0 and abs(dp) >= 10:
        notes.append({"tone": "sell", "text": "Price closed up on negative delta: sellers were hitting bids into the "
                      "rise but passive buyers held it (absorption). Watch for the rise to stall."})
    elif down and c["delta"] > 0 and abs(dp) >= 10:
        notes.append({"tone": "buy", "text": "Price closed down on positive delta: buyers lifted offers but passive "
                      "sellers absorbed them. Watch for the fall to stall."})
    poc = c["poc"]
    span = c["h"] - c["l"]
    if poc is not None and span >= 2 * row:
        where = (poc + row / 2 - c["l"]) / span if span else 0.5
        if where >= 0.67:
            notes.append({"tone": "buy" if down else "info", "text": f"Most volume (POC {_fmt(poc)}) sits in the upper "
                          "part: trade was accepted high" + (", the fall came on little volume." if down else ".")})
        elif where <= 0.33:
            notes.append({"tone": "sell" if up else "info", "text": f"Most volume (POC {_fmt(poc)}) sits in the lower "
                          "part: trade was accepted low" + (", the rise came on little volume." if up else ".")})
    for s in c["stacks"]:
        rng = f"{_fmt(s['low'])}–{_fmt(s['high'] + row - TICK)}"
        if s["side"] == "buy":
            notes.append({"tone": "buy", "text": f"Stacked buy imbalances at {rng}: aggressive buyers stepped up level "
                          "after level. That zone often acts as support on a retest."})
        else:
            notes.append({"tone": "sell", "text": f"Stacked sell imbalances at {rng}: aggressive sellers pressed level "
                          "after level. That zone often acts as resistance on a retest."})
    if c["unfinished_high"]:
        notes.append({"tone": "info", "text": f"Unfinished auction at the high ({_fmt(c['h'])}): both sides still "
                      "trading there, price often comes back to it."})
    if c["unfinished_low"]:
        notes.append({"tone": "info", "text": f"Unfinished auction at the low ({_fmt(c['l'])}): both sides still "
                      "trading there, price often comes back to it."})
    if prev is not None and prev["volume"] > 0:
        if c["h"] > prev["h"] and c["delta"] < 0 and prev["delta"] > 0:
            notes.append({"tone": "sell", "text": "New high without buyer delta: the push up is not backed by "
                          "aggressive buying."})
        elif c["l"] < prev["l"] and c["delta"] > 0 and prev["delta"] < 0:
            notes.append({"tone": "buy", "text": "New low without seller delta: the push down is not backed by "
                          "aggressive selling."})
    return notes


# ---- demo ------------------------------------------------------------------------------------

def demo_book(day: date, tz=None, seed: int = 7, minutes: int = 118, start_price: float = 24000.0) -> FootprintBook:
    """A practice session of Nifty-futures-like ticks, so the page can be learned outside market
    hours. Phases of buying, selling, absorption and balance; reproducible from the seed."""
    rng = random.Random(seed)
    book = FootprintBook()
    ts = datetime.combine(day, SESSION_ANCHOR, tzinfo=tz)
    price, cum = start_price, 0.0
    phases = []
    while len(phases) * 15 < minutes:
        phases.append(rng.choice(["up", "down", "balance", "absorb_up", "absorb_down"]))
    book.add_tick(DEMO_CODE, ts, price, price - 0.5, price + 0.5, cum, "Demo: Nifty futures (practice)")
    end = ts + timedelta(minutes=minutes)
    while ts < end:
        phase = phases[int((ts - datetime.combine(day, SESSION_ANCHOR, tzinfo=tz)).total_seconds() // 900)]
        ts += timedelta(seconds=rng.uniform(0.5, 3.0))
        bias = {"up": 0.62, "down": 0.38, "balance": 0.5, "absorb_up": 0.38, "absorb_down": 0.62}[phase]
        drift = {"up": 0.35, "down": -0.35, "balance": 0.0, "absorb_up": 0.2, "absorb_down": -0.2}[phase]
        aggressor_buy = rng.random() < bias
        price = max(1.0, round((price + rng.gauss(drift * 0.15, 0.8)) / TICK) * TICK)
        spread = TICK * rng.choice([1, 2, 2, 3, 4, 6])
        bid = round(round((price - spread / 2) / TICK) * TICK, 2)
        ask = round(bid + spread, 2)
        trade = ask if aggressor_buy else bid
        cum += 75 * rng.choice([1, 1, 1, 2, 2, 3, 5, 8, 13, 20])
        # The quote that classifies a trade is the one standing before it: post it first.
        book.add_tick(DEMO_CODE, ts, book.last_price(DEMO_CODE) or trade, bid, ask, None)
        book.add_tick(DEMO_CODE, ts, trade, bid, ask, cum)
    return book
