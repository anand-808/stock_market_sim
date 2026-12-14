"""BTST v2: the rules and the market reading behind the second BTST model (numpy only, so the server can run it).

The trade
* Entry between 15:00 and 15:30: candidates at 15:00, 15:15 and 15:25, both directions.
* Exit the next session between 09:15 and 09:30: stop, target and trail are watched from entry, and whatever is
  still open is closed at 09:30.

What the model reads at entry, on top of the market inputs the first BTST model reads
1. The last hour: the last 60 minutes (rolling) and the last completed hourly candle on the exchange's grid
   (09:15, 10:15 ... 14:15). The idea: the last hour's direction carries into the next morning.
2. Critical zones on 4-hour candles (09:15-13:15 and 13:15-15:30): swing highs and lows of the last 25 sessions,
   grouped into support and resistance zones; how far the nearest of each is (in daily ATRs) and how often it held.
3. Fibonacci: the last swing on 4-hour candles (30 candles) and on daily bars (20 days); where the price sits in
   its retracement, the nearest level (23.6 / 38.2 / 50 / 61.8 / 78.6) and whether it is in the 50-61.8 zone.
4. Global events and crisis: the last US session (S&P 500, Nasdaq 100, US VIX) known at the time, Nikkei today,
   scheduled events (FOMC, RBI, Budget, results) overnight or the next day, and a crisis flag (US VIX >= 30,
   India VIX >= 25, S&P 500 down 5% in 5 sessions, Nikkei or S&P 500 down 3% in a day).
5. Direction and streaks: how many sessions in a row Nifty has closed the same way (today counted at entry),
   the week's move, and whether the hold spans a weekend or holiday. The idea: after a run of down days
   (into a Monday) the market tends to turn up, and the other way round.

Nothing here looks past the entry bar: 4-hour candles and hourly candles count only when complete, swing points
only once two later candles confirm them, the US close is the last one before the Indian day, the ATR is
yesterday's.
"""

from __future__ import annotations

import bisect
import math
from dataclasses import dataclass
from datetime import date, datetime, time, timedelta

import numpy as np

SLOTS = (time(15, 0), time(15, 15), time(15, 25))
EXIT_BY = time(9, 30)
STOP_ATR = 0.5                        # the stop, in daily ATRs (as the first BTST model)
H4_SPLIT = 240                        # minutes after 09:15 where the second 4-hour candle starts (13:15)
ZONE_SESSIONS = 25                    # 4-hour candles of this many sessions make the zones (live keeps 30)
ZONE_TOL_ATR = 0.25                   # swing points this close (in ATRs) are one zone
CRITICAL_ATR = 0.3                    # a zone this close, held twice or more, puts the market in a critical zone
PIVOT_W = 2                           # a swing point needs this many candles on each side
FIB_H4, FIB_DAYS = 30, 20
FIB_LEVELS = (0.0, 0.236, 0.382, 0.5, 0.618, 0.786, 1.0)
STREAK_MIN = 3
CRISIS = {"us_vix": 30.0, "india_vix": 25.0, "spx_5d": -0.05, "day_drop": -0.03}
CAP_ATR = 5.0                         # distances beyond this (or no zone at all) read as this

FEATURES = [
    # the last hour
    "lh_ret", "lh_body", "lh_loc", "lh_range", "lh_last15", "hc_ret", "hc_body", "hc_dir", "lh_with_day",
    # critical zones (4-hour candles)
    "z_res_dist", "z_res_str", "z_sup_dist", "z_sup_str", "z_pos", "z_critical",
    # Fibonacci
    "f4_dir", "f4_retr", "f4_near", "f4_dist", "f4_golden", "f4_range",
    "fd_dir", "fd_retr", "fd_near", "fd_dist", "fd_golden", "fd_range",
    # global, events, crisis
    "us_ret1", "ndx_ret1", "us_vix", "us_vix_chg", "spx_5d", "nk_ret1", "has_global",
    "ev_overnight", "ev_fed_overnight", "ev_next_day", "ev_today", "crisis", "crisis_score",
    # direction and streaks
    "streak", "day_ret", "ret5", "weekday", "gap_days", "next_monday", "rev_signal",
]
# features with a direction: the model also gets them times the trade's side (+1 up, -1 down)
SIDED = ["lh_ret", "lh_body", "lh_last15", "hc_ret", "hc_dir", "f4_dir", "fd_dir", "us_ret1", "ndx_ret1",
         "nk_ret1", "streak", "day_ret", "ret5", "rev_signal"]


@dataclass
class Bars:
    """1-minute Nifty bars with each session's positions, plus 4-hour candles and daily bars built from them."""
    o: np.ndarray
    h: np.ndarray
    l: np.ndarray  # noqa: E741
    c: np.ndarray
    minute: np.ndarray                 # minutes after 09:15
    day_id: np.ndarray
    days: list
    starts: np.ndarray
    ends: np.ndarray

    def __post_init__(self):
        # 4-hour candles: two a session
        key = self.day_id.astype(np.int64) * 2 + (self.minute >= H4_SPLIT)
        st = np.flatnonzero(np.r_[True, key[1:] != key[:-1]])
        en = np.r_[st[1:], len(key)]
        self.h4_o, self.h4_c = self.o[st], self.c[en - 1]
        self.h4_h, self.h4_l = np.maximum.reduceat(self.h, st), np.minimum.reduceat(self.l, st)
        self.h4_last = en - 1
        # daily bars and yesterday's ATR (Wilder, 14)
        s, e = self.starts, self.ends
        self.d_h, self.d_l = np.maximum.reduceat(self.h, s), np.minimum.reduceat(self.l, s)
        self.d_c = self.c[e - 1]
        pc = np.r_[np.nan, self.d_c[:-1]]
        tr = np.fmax(self.d_h - self.d_l, np.fmax(np.abs(self.d_h - pc), np.abs(self.d_l - pc)))
        atr = np.empty_like(tr)
        a = tr[0]
        for k, x in enumerate(tr):
            a = x if k == 0 else a + (x - a) / 14.0
            atr[k] = a
        self.atr_prev = np.r_[np.nan, atr[:-1]]     # known before session k opens

    @classmethod
    def from_market(cls, mkt) -> Bars:
        return cls(mkt.o, mkt.h, mkt.l, mkt.c, np.asarray(mkt.minute), np.asarray(mkt.day_id), list(mkt.days),
                   np.asarray(mkt.starts), np.asarray(mkt.ends))

    def at(self, k: int, t: time) -> int:
        """Position of the first bar of session k at or after t (the session's last bar if none)."""
        a, b = self.starts[k], self.ends[k]
        j = a + int(np.searchsorted(self.minute[a:b], t.hour * 60 + t.minute - (9 * 60 + 15), side="left"))
        return min(j, b - 1)


# ---- the five readings ------------------------------------------------------------------------------

def last_hour(b: Bars, i: int, k: int, atr: float) -> dict:
    s = b.starts[k]
    j0 = max(s, i - 59)
    hi, lo = float(b.h[j0:i + 1].max()), float(b.l[j0:i + 1].min())
    rng = max(hi - lo, 1e-9)
    move = float(b.c[i] - b.o[j0])
    out = {"lh_ret": move / atr, "lh_body": move / rng, "lh_loc": (float(b.c[i]) - lo) / rng, "lh_range": rng / atr,
           "lh_last15": float(b.c[i] - b.c[max(s, i - 15)]) / atr}
    m = int(b.minute[i])
    last_done = (m + 1) // 60 - 1                   # the last hourly candle (09:15 + 60n) complete at bar i
    if last_done >= 0:
        a = s + int(np.searchsorted(b.minute[s:i + 1], 60 * last_done, side="left"))
        z = s + int(np.searchsorted(b.minute[s:i + 1], 60 * last_done + 60, side="left"))
        hh, ll = float(b.h[a:z].max()), float(b.l[a:z].min())
        mv = float(b.c[z - 1] - b.o[a])
        out.update(hc_ret=mv / atr, hc_body=mv / max(hh - ll, 1e-9), hc_dir=float(np.sign(mv)))
    else:
        out.update(hc_ret=0.0, hc_body=0.0, hc_dir=0.0)
    day_move = float(b.c[i] - (b.d_c[k - 1] if k > 0 else b.o[s]))
    out["lh_with_day"] = float(np.sign(move) == np.sign(day_move) and move != 0)
    return out


def _pivots(hh: np.ndarray, ll: np.ndarray, w: int = PIVOT_W) -> list[float]:
    """Swing highs and lows confirmed by w candles on each side."""
    lv = []
    for j in range(w, len(hh) - w):
        if hh[j] > hh[j - w:j].max() and hh[j] >= hh[j + 1:j + w + 1].max():
            lv.append(float(hh[j]))
        if ll[j] < ll[j - w:j].min() and ll[j] <= ll[j + 1:j + w + 1].min():
            lv.append(float(ll[j]))
    return lv


def zones(levels: list[float], atr: float) -> list[tuple[float, int]]:
    """Swing points within ZONE_TOL_ATR of each other grouped into (zone level, times it held)."""
    out: list[list[float]] = []
    for x in sorted(levels):
        if out and x - out[-1][-1] <= ZONE_TOL_ATR * atr:
            out[-1].append(x)
        else:
            out.append([x])
    return [(float(np.mean(g)), len(g)) for g in out]


def critical_zones(b: Bars, i: int, k: int, atr: float) -> dict:
    n = int(np.searchsorted(b.h4_last, i, side="left"))       # 4-hour candles complete before bar i
    lo = max(0, n - 2 * ZONE_SESSIONS)
    zs = zones(_pivots(b.h4_h[lo:n], b.h4_l[lo:n]), atr)
    px = float(b.c[i])
    res = [(z - px, s) for z, s in zs if z > px]
    sup = [(px - z, s) for z, s in zs if z <= px]
    rd, rs = min(res) if res else (CAP_ATR * atr, 0)
    sd, ss = min(sup) if sup else (CAP_ATR * atr, 0)
    rd, sd = min(rd / atr, CAP_ATR), min(sd / atr, CAP_ATR)
    near = min((rd, rs), (sd, ss))
    return {"z_res_dist": rd, "z_res_str": float(rs), "z_sup_dist": sd, "z_sup_str": float(ss),
            "z_pos": sd / max(sd + rd, 1e-9), "z_critical": float(near[0] <= CRITICAL_ATR and near[1] >= 2)}


def fib(hh: np.ndarray, ll: np.ndarray, px: float, atr: float, p: str) -> dict:
    if len(hh) < 3:
        return {f"{p}_{k}": 0.0 for k in ("dir", "retr", "near", "dist", "golden", "range")}
    ihi, ilo = int(np.argmax(hh)), int(np.argmin(ll))
    hi, lo = float(hh[ihi]), float(ll[ilo])
    rng = max(hi - lo, 1e-9)
    up = ilo < ihi                                   # low first, then high: an up swing, retraced from the high
    retr = (hi - px) / rng if up else (px - lo) / rng
    near = min(FIB_LEVELS, key=lambda v: abs(retr - v))
    return {f"{p}_dir": 1.0 if up else -1.0, f"{p}_retr": float(retr), f"{p}_near": float(near),
            f"{p}_dist": min(abs(retr - near) * rng / atr, CAP_ATR), f"{p}_golden": float(0.5 <= retr <= 0.618),
            f"{p}_range": rng / atr}


def fibs(b: Bars, i: int, k: int, atr: float) -> dict:
    n = int(np.searchsorted(b.h4_last, i, side="left"))
    px = float(b.c[i])
    out = fib(b.h4_h[max(0, n - FIB_H4):n], b.h4_l[max(0, n - FIB_H4):n], px, atr, "f4")
    out.update(fib(b.d_h[max(0, k - FIB_DAYS):k], b.d_l[max(0, k - FIB_DAYS):k], px, atr, "fd"))
    return out


def streaks(b: Bars, i: int, k: int, atr: float, next_day: date) -> dict:
    closes = np.r_[b.d_c[max(0, k - 30):k], b.c[i]]          # past closes, then today at entry
    ch = np.sign(np.diff(closes))
    st = 0
    for x in ch[::-1]:
        if x == 0 or (st and np.sign(st) != x):
            break
        st += int(x)
    today = b.days[k]
    gap = (next_day - today).days
    return {"streak": float(st), "day_ret": float(b.c[i] - b.d_c[k - 1]) / atr if k else 0.0,
            "ret5": float(b.c[i] - b.d_c[k - 5]) / atr if k >= 5 else 0.0, "weekday": float(today.weekday()),
            "gap_days": float(gap), "next_monday": float(next_day.weekday() == 0),
            "rev_signal": float(-np.sign(st)) if abs(st) >= STREAK_MIN else 0.0}


class World:
    """Overseas closes and the event calendar, read as they stood at a given moment."""

    def __init__(self, global_rows: list[dict], events: list):
        rows = sorted(global_rows, key=lambda r: r["day"])

        def series(key):
            got = [(r["day"], r[key]) for r in rows if r.get(key) is not None and math.isfinite(r[key])]
            return [d for d, _ in got], np.array([v for _, v in got], float)
        self.spx_d, self.spx = series("spx")
        self.ndx_d, self.ndx = series("ndx")
        self.vix_d, self.vix = series("us_vix")
        self.nk_d, self.nk = series("nikkei")
        ev = []
        for e in events:
            try:
                at = e.at if isinstance(e.at, time) else time(*map(int, (e.at or "09:00").split(":")[:2]))
                ev.append((datetime.combine(date.fromisoformat(str(e.day)[:10]), at), str(e.category), int(e.importance)))
            except (ValueError, AttributeError):
                continue
        ev.sort()
        self.ev, self.ev_t = ev, [x[0] for x in ev]

    @staticmethod
    def _last(days, vals, day: str, strict: bool) -> int:
        """Index of the last value dated before (strict) or on the day, -1 if none."""
        return (bisect.bisect_left if strict else bisect.bisect_right)(days, day) - 1

    def at(self, now: datetime, exit_at: datetime, india_vix: float) -> dict:
        day = now.date().isoformat()
        out = dict.fromkeys(("us_ret1", "ndx_ret1", "us_vix", "us_vix_chg", "spx_5d", "nk_ret1"), 0.0)
        j = self._last(self.spx_d, self.spx, day, True)    # a US session ends 01:30-02:30 IST the next morning
        has = j >= 5 and (now.date() - date.fromisoformat(self.spx_d[j])).days <= 5
        if has:
            out["us_ret1"] = float(self.spx[j] / self.spx[j - 1] - 1)
            out["spx_5d"] = float(self.spx[j] / self.spx[j - 5] - 1)
            q = self._last(self.ndx_d, self.ndx, day, True)
            if q >= 1:
                out["ndx_ret1"] = float(self.ndx[q] / self.ndx[q - 1] - 1)
            v = self._last(self.vix_d, self.vix, day, True)
            if v >= 1:
                out["us_vix"], out["us_vix_chg"] = float(self.vix[v]), float(self.vix[v] - self.vix[v - 1])
        n = self._last(self.nk_d, self.nk, day, False)       # Tokyo closes 12:00 IST: today's close is known
        if n >= 1 and (now.date() - date.fromisoformat(self.nk_d[n])).days <= 5:
            out["nk_ret1"] = float(self.nk[n] / self.nk[n - 1] - 1)
        out["has_global"] = float(has)
        a, z = bisect.bisect_right(self.ev_t, now), bisect.bisect_right(self.ev_t, exit_at)
        over = self.ev[a:z]
        nd = exit_at.date()
        out["ev_overnight"] = float(max((x[2] for x in over), default=0))
        out["ev_fed_overnight"] = float(any(x[1] == "fed" for x in over))
        lo = bisect.bisect_left(self.ev_t, datetime.combine(nd, time(0)))
        hi = bisect.bisect_left(self.ev_t, datetime.combine(nd + timedelta(days=1), time(0)))
        out["ev_next_day"] = float(max((x[2] for x in self.ev[lo:hi]), default=0))
        t0 = bisect.bisect_left(self.ev_t, datetime.combine(now.date(), time(0)))
        out["ev_today"] = float(max((x[2] for x in self.ev[t0:a]), default=0))
        flags = [out["us_vix"] >= CRISIS["us_vix"], india_vix >= CRISIS["india_vix"],
                 has and out["spx_5d"] <= CRISIS["spx_5d"],
                 out["nk_ret1"] <= CRISIS["day_drop"], has and out["us_ret1"] <= CRISIS["day_drop"]]
        out["crisis_score"] = float(sum(bool(f) for f in flags))
        out["crisis"] = float(out["crisis_score"] > 0)
        return out


def features_at(b: Bars, i: int, next_day: date, world: World, india_vix: float, now: datetime | None = None) -> dict:
    """Every v2 reading at entry bar i (session k); next_day is the session the trade exits in."""
    k = int(b.day_id[i])
    atr = float(b.atr_prev[k])
    if not (math.isfinite(atr) and atr > 0):
        raise ValueError("no ATR yet")
    if now is None:
        m = int(b.minute[i]) + 9 * 60 + 15
        now = datetime.combine(b.days[k], time(m // 60, m % 60))
    out = {}
    out.update(last_hour(b, i, k, atr))
    out.update(critical_zones(b, i, k, atr))
    out.update(fibs(b, i, k, atr))
    out.update(world.at(now, datetime.combine(next_day, EXIT_BY), india_vix))
    out.update(streaks(b, i, k, atr, next_day))
    out["atr"] = atr
    return out


def sided(feats: dict, side: int) -> dict:
    """The readings as they bear on one direction: the directional ones times the side, plus the room to the
    nearest zone in the trade's way and the cushion behind it."""
    out = {f"{k}_s": feats[k] * side for k in SIDED}
    room, wall = ("z_res", "z_sup") if side > 0 else ("z_sup", "z_res")
    out.update(room_dist=feats[f"{room}_dist"], room_str=feats[f"{room}_str"], wall_dist=feats[f"{wall}_dist"],
               wall_str=feats[f"{wall}_str"], follows_hour=float(np.sign(feats["lh_ret"]) == side),
               follows_reversal=float(feats["rev_signal"] == side))
    return out


SIDED_OUT = [f"{k}_s" for k in SIDED] + ["room_dist", "room_str", "wall_dist", "wall_str", "follows_hour",
                                        "follows_reversal"]


def rule_side(feats: dict) -> int:
    """The plain rule book (a baseline for the model): the last hour's direction, turned by a streak of 3 or more
    sessions the other way; no trade in a crisis, when the two disagree, or with a held zone within 0.5 ATR ahead."""
    score = float(np.sign(feats["lh_ret"])) + feats["rev_signal"]
    if feats["crisis"] or score == 0:
        return 0
    side = int(np.sign(score))
    s = sided(feats, side)
    if s["room_dist"] < 0.5 and s["room_str"] >= 2:
        return 0
    return side
