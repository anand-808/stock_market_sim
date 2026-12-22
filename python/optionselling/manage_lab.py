"""Managing open trades: the lab for exits, position adjustments and the master trade manager (22 Dec 2026).

One engine replays a trade bar by bar (five-minute bars) with today's exits, and any policy may act on top of them:
exit early, tighten the stop, bring the target closer, book half, buy wings, roll the tested side. The same trades,
the same prices and the same costs with and without the policy, so the difference is the policy's.

Prices. Each leg starts at the premium the book recorded and moves with Nifty, India VIX and time through the option
estimator (`option_estimator.py`), whose IV is scaled once, at the entry, to match that premium. Real option minutes
are on the laptop only, so these are stand-in prices: good enough to compare two ways of managing the same trade, not
to say what the book would have earned.

Today's exits (algo_live, "strategy" trades): stop at 1R and target on the position's P and L, the stop moved to cost
after a close at +1.5R, out when every option is at Rs 1 or less, out on the expiry day, nothing after 15:27. Inside a
bar the stop is judged at its high and its low before the target is, and fills 10% of the risk past the level, or at
the open when it gapped past.

A policy decides on a closed bar and its order fills at the next bar's open. It can never widen a stop, add risk or
open a trade: `Trade.apply` refuses anything else (`GUARDS`).
"""
from __future__ import annotations

import json
import math
from bisect import bisect_right
from dataclasses import dataclass, field
from datetime import date, timedelta
from pathlib import Path

import numpy as np

from .charges import DEFAULT_CHARGES, DEFAULT_SLIPPAGE
from .option_estimator import RATE, YEAR_DAYS, OptionEstimator, TradingClock

BARS = 75                               # five-minute bars in a session, 09:15 to 15:30
LAST = BARS - 1                         # the 15:25 bar: only its open is used (nothing fills after 15:27)
NIGHT = BARS - 3                        # the 15:15 bar: decisions for the night, filled at 15:20
STOP_SLIP = 0.10                        # as multiday_lab
BE_AT = 1.5
MIN_RISK_POINTS = 25.0
LOT, STEP = 65, 50.0
CAPITAL = 250_000.0
SHOCKS = np.array([-0.10, -0.07, -0.05, -0.03, 0.03, 0.05, 0.07, 0.10])      # the most an adjusted position may lose


_NUM = (3.52624965998911e-02, 0.700383064443688, 6.37396220353165, 33.912866078383, 112.079291497871, 221.213596169931, 220.206867912376)
_DEN = (8.83883476483184e-02, 1.75566716318264, 16.064177579207, 86.7807322029461, 296.564248779674, 637.333633378831,
        793.826512519948, 440.413735824752)


def ndtr(x) -> np.ndarray:
    """The normal distribution function for arrays (Hart's rational form, about 1e-15), without SciPy."""
    x = np.asarray(x, float)
    a = np.minimum(np.abs(x), 37.0)
    e = np.exp(-0.5 * a * a)
    n, d = _NUM[0], _DEN[0]
    for c in _NUM[1:]:
        n = n * a + c
    for c in _DEN[1:]:
        d = d * a + c
    far = a + 0.65
    for j in (4.0, 3.0, 2.0, 1.0):
        far = a + j / far
    p = np.where(a < 7.07106781186547, e * n / d, e / far / 2.506628274631)
    return np.where(x > 0, 1.0 - p, p)


def b76(fwd, strike: float, tau, iv, call: bool) -> np.ndarray:
    """Black-76 for arrays, as pricing.black_76_value_array."""
    fwd = np.asarray(fwd, float)
    root = np.maximum(iv * np.sqrt(np.maximum(tau, 1e-300)), 1e-12)
    d1 = (np.log(fwd / strike) + 0.5 * root * root) / root
    disc = np.exp(-RATE * np.maximum(tau, 0.0))
    if call:
        return disc * (fwd * ndtr(d1) - strike * ndtr(d1 - root))
    return disc * (strike * ndtr(root - d1) - fwd * ndtr(-d1))


def solve_iv(premium: float, fwd: float, strike: float, tau: float, call: bool) -> float:
    """option_estimator.implied_vol for one option (the same bisection); NaN where none fits."""
    disc = math.exp(-RATE * tau)
    floor = disc * max(fwd - strike if call else strike - fwd, 0.0)
    if not (tau > 0 and floor + 1e-9 < premium < disc * (fwd if call else strike)):
        return math.nan
    lo, hi = 1e-3, 5.0
    grid = np.linspace(0.0, 1.0, 33)
    for _ in range(9):                                       # 32 slices at a time: 5 bits a pass
        iv = lo + (hi - lo) * grid
        j = int(np.searchsorted(b76(np.full(33, fwd), strike, tau, iv, call), premium))
        lo, hi = iv[max(min(j, 32) - 1, 0)], iv[min(max(j, 1), 32)]
    return 0.5 * (lo + hi)


# ---- the tape --------------------------------------------------------------------------------------------

class Tape:
    """Regular sessions of five-minute bars with India VIX known at each bar's start (vix_o) and end (vix)."""

    def __init__(self, ts, o, h, l, c, vix, vix_o):
        day = ts.astype("datetime64[D]")
        days, first, count = np.unique(day, return_index=True, return_counts=True)
        ok = count == BARS
        self.days = [d.astype(object) for d in days[ok]]
        self.all_days = [d.astype(object) for d in days]
        rows = np.concatenate([np.arange(a, a + BARS) for a in first[ok]])
        self.ts = ts[rows]
        self.o, self.h, self.l, self.c, self.vix, self.vix_o = (np.asarray(x, float)[rows] for x in (o, h, l, c, vix, vix_o))
        self.at = {d: i for i, d in enumerate(self.days)}
        self.clock = TradingClock(self.all_days)
        d2 = lambda x: x.reshape(-1, BARS)  # noqa: E731
        self.dh, self.dl = d2(self.h).max(1), d2(self.l).min(1)
        self.do, self.dc, self.dv = d2(self.o)[:, 0], d2(self.c)[:, -1], d2(self.vix)[:, -1]
        prev = np.r_[np.nan, self.dc[:-1]]
        tr = np.fmax(self.dh - self.dl, np.fmax(np.abs(self.dh - prev), np.abs(self.dl - prev)))
        atr = np.full(len(tr), np.nan)
        for i in range(14, len(tr)):
            atr[i] = tr[i - 13:i + 1].mean()
        self.datr = atr                                                   # known at that day's close

    @classmethod
    def load(cls, path: str | Path) -> "Tape":
        z = np.load(path)
        return cls(z["ts"], z["open"], z["high"], z["low"], z["close"], z["vix"], z["vix_o"])

    def tau(self, expiry: date, i0: int, n: int) -> np.ndarray:
        """Trading years to 15:30 on `expiry` at each bar's (open, middle, middle, close), from day row i0 on n days."""
        out = np.empty((n, BARS, 4))
        k = np.arange(BARS)
        left = np.stack([1 - k / BARS, 1 - (k + 0.5) / BARS, 1 - (k + 0.5) / BARS, 1 - (k + 1) / BARS], axis=1)
        for j in range(n):
            d = self.days[i0 + j]
            later = self.clock.units_after(d, expiry) if d < expiry else 0.0
            out[j] = ((1.0 - self.clock.o) * left + later) / YEAR_DAYS
        return np.maximum(out.reshape(-1, 4), 1e-7)


def weekly_expiry(days: list[date], d: date) -> date | None:
    """The weekly expiry after day d, as ranker.expiry_index (Thursday, Tuesday from September 2025)."""
    weekday = 1 if d >= date(2025, 9, 1) else 3
    nominal = d + timedelta(days=(weekday - d.weekday()) % 7 or 7)
    for _ in range(3):
        i = bisect_right(days, nominal) - 1
        if i >= 0 and days[i] > d:
            return days[i] if nominal <= days[-1] else None
        nominal += timedelta(days=7)
    return None


# ---- prices ----------------------------------------------------------------------------------------------

class Pricer:
    def __init__(self, est: OptionEstimator | None = None):
        self.est = est or OptionEstimator.load()

    def iv(self, spot, strike, tau, vix):
        return self.est.iv(spot, np.full(np.shape(spot), float(strike)), np.broadcast_to(tau, np.shape(spot)), vix)

    def price(self, spot, strike, tau, vix, call: bool, scale: float = 1.0):
        spot = np.asarray(spot, float)
        tau = np.broadcast_to(np.asarray(tau, float), spot.shape)
        iv = self.iv(spot, strike, tau, vix) * scale
        return b76(self.est.forward(spot, tau), float(strike), tau, iv, call)

    def scale_for(self, premium, spot, strike, tau, vix, call) -> float:
        """What the estimator's IV is multiplied by so the leg starts at the premium the book recorded (1 when the
        premium has no IV, for example a deep in-the-money option below its intrinsic value)."""
        s = np.array([float(spot)])
        got = solve_iv(premium, float(self.est.forward(s, tau)[0]), strike, tau, call)
        base = float(self.iv(s, strike, tau, vix)[0])
        return float(np.clip(got / base, 0.4, 2.5)) if math.isfinite(got) and base > 0 else 1.0


@dataclass
class Leg:
    q: float                 # signed options (lots x lot size)
    call: bool
    strike: float
    entry: float
    scale: float = 1.0
    px: np.ndarray | None = None      # (bars, 4): open, high-of-Nifty, low-of-Nifty, close
    start: int = 0                    # the bar at whose open it was opened


def payoff_range(legs: list[Leg]) -> tuple[float, float]:
    """(most it can make, most it can lose as a negative number) at expiry, rupees; infinite when open-ended."""
    ks = sorted({g.strike for g in legs})
    pts = np.array([0.0, *ks, ks[-1] * 3])
    v = np.zeros(len(pts))
    for g in legs:
        v += g.q * (np.maximum(pts - g.strike, 0) if g.call else np.maximum(g.strike - pts, 0)) - g.q * g.entry
    calls = sum(g.q for g in legs if g.call)
    return (math.inf if calls > 0 else float(v.max())), (-math.inf if calls < 0 else float(v.min()))


def risk_target(legs: list[Leg], lots: int, lot: int = LOT) -> tuple[float, float] | None:
    """The book's stop and target in rupees (multiday_lab.rr_exit)."""
    prem = -sum(g.q * g.entry for g in legs)
    most, _ = payoff_range(legs)
    unit = lots * lot
    if abs(prem) < unit:
        return None
    if prem < 0:
        loss = 0.5 * -prem
        tgt = 2 * loss
    else:
        tgt = 0.5 * (most if math.isfinite(most) and most > 0 else prem)
        loss = tgt / 2
    floor = MIN_RISK_POINTS * unit
    if loss < floor:
        loss, tgt = floor, 2 * floor
    if math.isfinite(most) and most < tgt:
        return None
    return loss, tgt


def exposure(legs: list[Leg]) -> str:
    """"sold" when the position can lose without limit or takes in premium, else "bought"."""
    return "sold" if -sum(g.q * g.entry for g in legs) > 0 else "bought"


# ---- the overnight gap -----------------------------------------------------------------------------------

class Gaps:
    """Past overnight gaps rescaled to the night's VIX (the desk's gap model: the last 1,250 nights before the day)."""
    IV_DOWN, IV_UP = -3.6, -2.5          # % change of the VIX per % gap, down and up: fitted on 2011-2018 (`fit_iv`)

    def __init__(self, bars: list[dict], recent: int = 1250):
        self.day = np.array([b["day"] for b in bars[1:]], dtype="datetime64[D]")
        c = np.array([b["close"] for b in bars], float)
        o = np.array([b["open"] for b in bars], float)
        v = np.array([b.get("vix_close") or np.nan for b in bars], float)
        self.gap, self.vix, self.recent = np.log(o[1:] / c[:-1]), v[:-1], recent
        d = np.array([b["day"] for b in bars], dtype="datetime64[D]")
        self.long = np.diff(d).astype(int) > 1
        self.close_ret, self.vix_chg = np.log(c[1:] / c[:-1]), np.log(v[1:] / v[:-1])

    def fit_iv(self, before: str = "2019-01-01") -> tuple[float, float]:
        m = (self.day < np.datetime64(before)) & np.isfinite(self.vix_chg) & (self.day >= np.datetime64("2011-01-01"))
        r, y = self.close_ret[m], self.vix_chg[m]
        dn, up = r < -0.005, r > 0.005
        return float((r[dn] @ y[dn]) / (r[dn] @ r[dn])), float((r[up] @ y[up]) / (r[up] @ r[up]))

    def draw(self, day: date, vix: float, long_break: bool) -> np.ndarray:
        """Gaps for the night after `day`, from nights that ended on or before it."""
        n = int(np.searchsorted(self.day, np.datetime64(day), side="right"))
        a = max(n - self.recent, 0)
        ok = np.isfinite(self.vix[a:n]) & (self.long[a:n] == long_break)
        return self.gap[a:n][ok] * vix / self.vix[a:n][ok]

    def iv_mult(self, gaps: np.ndarray) -> np.ndarray:
        return np.exp(np.where(gaps < 0, self.IV_DOWN, self.IV_UP) * gaps)


# ---- one trade -------------------------------------------------------------------------------------------

@dataclass
class Spec:
    """A trade as the book opened it."""
    day: date
    slot: int                          # the bar at whose open it entered, or BARS when it entered at the close
    legs: list[tuple[float, bool, float, float]]      # (signed quantity, is call, strike, premium)
    lots: int
    expiry: date
    key: str = ""
    margin: float = math.nan
    recorded: dict = field(default_factory=dict)


@dataclass
class Act:
    kind: str                          # exit | stop | target | run | half | wings | roll
    why: str = ""
    level: float = math.nan            # stop / target: the new level in rupees of P and L
    steps: int = 4                     # wings: strikes beyond the sold one


GUARDS = ("a stop is never widened or removed", "size is never added", "a target only comes closer, except in the same "
          "step as a trailed stop that locks profit", "after an adjustment the most the position can lose has not grown")


class Trade:
    """One trade on the tape. `run(policy)` manages it to the end and returns the result."""

    def __init__(self, spec: Spec, tape: Tape, pricer: Pricer, gaps: Gaps | None = None):
        self.spec, self.tape, self.pricer, self.gaps = spec, tape, pricer, gaps
        i0 = tape.at[spec.day]
        entry_close = spec.slot >= BARS
        self.first = i0 + 1 if entry_close else i0             # the first day with managed bars
        last = tape.at.get(spec.expiry)
        if last is None:                                        # an expiry on a special session: the regular one before
            last = bisect_right(tape.days, spec.expiry) - 1
        if last < self.first:
            raise ValueError("no session to manage")
        self.n_days = last - self.first + 1
        a = self.first * BARS
        self.slice = slice(a, a + self.n_days * BARS)
        s = self.slice
        self.u = np.stack([tape.o[s], tape.h[s], tape.l[s], tape.c[s]], axis=1)
        self.v = np.stack([tape.vix_o[s], tape.vix[s], tape.vix[s], tape.vix[s]], axis=1)
        self.tau = tape.tau(spec.expiry, self.first, self.n_days)
        self.k0 = 0 if entry_close else spec.slot
        if entry_close:
            u0, v0 = float(tape.dc[i0]), float(tape.dv[i0])
            t0 = tape.clock.units_after(spec.day, spec.expiry) / YEAR_DAYS + 1e-6
        else:
            u0, v0, t0 = float(self.u[self.k0, 0]), float(self.v[self.k0, 0]), float(self.tau[self.k0, 0])
        self.u0, self.v0, self.t0 = u0, v0, t0
        self.legs0 = []
        for q, call, x, prem in spec.legs:
            sc = pricer.scale_for(prem, u0, x, t0, v0, call)
            g = Leg(q, call, x, prem, sc)
            p0 = float(pricer.price(np.array([u0]), x, t0, v0, call, sc)[0])
            off = prem - p0                                     # what no IV can explain: kept, fading with time
            g.px = np.maximum(pricer.price(self.u, x, self.tau, self.v, call, sc) + off * np.sqrt(self.tau / t0), 0.0)
            self.legs0.append(g)
        rt = risk_target(self.legs0, spec.lots)
        if rt is None:
            raise ValueError("no stop and target for this structure")
        self.risk, self.target0 = rt
        self.kind = exposure(self.legs0)

    # -- the state a policy sees -----------------------------------------------------------------------------
    def pnl_at(self, k: int, w: int) -> float:
        return self.booked + sum(g.q * (g.px[k, w] - g.entry) for g in self.legs)

    def close_pnl(self) -> np.ndarray:
        """P and L at every close with the opening legs (before any policy)."""
        return sum(g.q * (g.px[:, 3] - g.entry) for g in self.legs0)

    def shock(self, legs: list[Leg], k: int, moves: np.ndarray, iv_mult=1.0, later: float = 0.0) -> np.ndarray:
        """Change in value of `legs` if Nifty moved by `moves` from bar k's close, `later` trading years on."""
        u, v, tau = self.u[k, 3], self.v[k, 3], float(self.tau[k, 3])
        s = u * np.exp(moves)
        out = np.zeros(len(moves))
        for g in legs:
            base = float(self.pricer.price(np.array([u]), g.strike, tau, v, g.call, g.scale)[0])
            out += g.q * (self.pricer.price(s, g.strike, max(tau - later, 1e-7), v * np.asarray(iv_mult), g.call, g.scale) - base)
        return out

    def night_tail(self, k: int, share: float = 0.05) -> float:
        """Average loss in the worst 5% of overnight gaps after bar k, in R (positive = a loss)."""
        d = self.first + k // BARS
        day = self.tape.days[d]
        nxt = self.tape.days[d + 1] if d + 1 < len(self.tape.days) else day + timedelta(days=1)
        g = self.gaps.draw(day, float(self.v[k, 3]), (nxt - day).days > 1)
        if len(g) < 40:
            return 0.0
        later = self.tape.clock.o / YEAR_DAYS
        x = np.sort(self.shock(self.legs, k, g, self.gaps.iv_mult(g), later))
        return float(-x[:max(1, int(round(share * len(x))))].mean() / self.risk)

    def entry_tail(self, share: float = 0.05) -> float:
        """The same for the trade as it was opened: what one night could do to it, known before entering."""
        i = self.tape.at[self.spec.day]
        nxt = self.tape.days[i + 1] if i + 1 < len(self.tape.days) else self.spec.day + timedelta(days=1)
        g = self.gaps.draw(self.spec.day - timedelta(days=1), self.v0, (nxt - self.spec.day).days > 1)
        s, tau = self.u0 * np.exp(g), max(self.t0 - self.tape.clock.o / YEAR_DAYS, 1e-7)
        x = np.zeros(len(g))
        for leg in self.legs0:
            x += leg.q * (self.pricer.price(s, leg.strike, tau, self.v0 * self.gaps.iv_mult(g), leg.call, leg.scale)
                          - float(self.pricer.price(np.array([self.u0]), leg.strike, self.t0, self.v0, leg.call, leg.scale)[0]))
        x = np.sort(x)
        return float(-x[:max(1, int(round(share * len(x))))].mean() / self.risk)

    def last_night(self, k: int) -> bool:
        return k // BARS == self.n_days - 1

    # -- the run ---------------------------------------------------------------------------------------------
    def order(self, premium: float, q: float, stop: bool) -> tuple[float, float]:
        """(charges, slippage) in rupees for one fill of q options."""
        return DEFAULT_CHARGES.order(premium, q, q > 0), DEFAULT_SLIPPAGE.points(premium, stop) * abs(q)

    def _pay(self, premium: float, q: float, stop: bool = False) -> None:
        c, s = self.order(premium, q, stop)
        self.charges += c
        self.slip += s

    def _refuse(self, why: str) -> bool:
        self.refused.append(why)
        return False

    def apply(self, a: Act, k: int) -> bool:
        """An action decided on bar k-1's close, filled at bar k's open. False when a guard refuses it."""
        if a.kind == "stop":
            if a.level <= self.floor + 1e-9:
                return self._refuse(GUARDS[0])
            self.floor = a.level
        elif a.kind == "target":
            if a.level >= self.goal - 1e-9:
                return self._refuse(GUARDS[2])
            self.goal = a.level
        elif a.kind == "run":                        # target further out, only with a stop that locks profit
            if not (a.level > self.floor and a.level > 0):
                return self._refuse(GUARDS[2])
            self.floor, self.goal = a.level, self.goal + self.risk
        elif a.kind == "half":
            if self.halved or self.lots_open < 2:
                return self._refuse("half needs two lots")
            part = (self.lots_open // 2) / self.lots_open
            for g in self.legs:
                q = g.q * part
                self._pay(float(g.px[k, 0]), -q)
                self.booked += q * (g.px[k, 0] - g.entry)
                g.q -= q
            self.lots_open -= self.lots_open // 2
            self.halved = True
            self.floor = max(self.floor, 0.0)
        elif a.kind in ("wings", "roll"):
            return self._adjust(a, k)
        else:
            raise ValueError(a.kind)
        self.actions.append((k, a.kind, a.why))
        return True

    def _new_leg(self, q, call, strike, k, like: float) -> Leg:
        g = Leg(q, call, strike, 0.0, like, start=k)
        g.px = np.maximum(self.pricer.price(self.u, strike, self.tau, self.v, call, like), 0.0)
        g.entry = float(g.px[k, 0])
        return g

    def _adjust(self, a: Act, k: int) -> bool:
        kk = max(k - 1, 0)
        before = self.shock(self.legs, kk, SHOCKS)
        keep, add, gone = list(self.legs), [], []
        naked = []
        for g in self.legs:
            if g.q < 0 and not any(d.q > 0 and d.call == g.call and (d.strike > g.strike) == g.call and d.strike != g.strike
                                   for d in self.legs):
                naked.append(g)
        if not naked:
            return self._refuse("nothing sold without a wing")
        if a.kind == "wings":
            for g in naked:
                x = g.strike + (a.steps if g.call else -a.steps) * STEP
                add.append(self._new_leg(-g.q, g.call, x, k, g.scale))
        else:
            u = float(self.u[k, 0])
            g = max(naked, key=lambda s: (u - s.strike) if s.call else (s.strike - u))     # the tested side
            x = g.strike + (a.steps if g.call else -a.steps) * STEP
            if g.px[k, 0] < 2.0:
                return self._refuse("the tested side is already cheap")
            keep = [s for s in self.legs if s is not g]
            gone = [g]
            add = [self._new_leg(g.q, g.call, x, k, g.scale)]
        after = self.shock(keep + add, kk, SHOCKS)
        if after.min() < min(before.min(), 0.0) - 0.02 * self.risk:
            return self._refuse(GUARDS[3])
        for g in gone:
            self._pay(float(g.px[k, 0]), -g.q, stop=True)
            self.booked += g.q * (g.px[k, 0] - g.entry)
        for g in add:
            self._pay(g.entry, g.q, stop=True)
        self.legs = keep + add
        self.adjusted += 1
        self.actions.append((k, a.kind, a.why))
        return True

    def run(self, policy=None) -> dict:
        self.legs = [Leg(g.q, g.call, g.strike, g.entry, g.scale, g.px, 0) for g in self.legs0]
        self.booked = self.charges = self.slip = 0.0
        self.floor, self.goal = -self.risk, self.target0
        self.lots_open, self.halved, self.adjusted = self.spec.lots, False, 0
        self.actions, self.refused = [], []
        self.best = self.worst = 0.0
        self.armed = False
        for g in self.legs:
            self._pay(g.entry, g.q)
        n = len(self.u)
        mark = self._marks()
        end = n - 1                                     # the 15:25 bar of the expiry day
        pending: list[Act] = []
        gross, reason, k_out, stop_fill = None, "expiry", end, False
        for k in range(self.k0, n):
            b = k % BARS
            o, hi, lo, cl = mark[k]
            if pending:
                acts, pending = pending, []
                leave = next((a for a in acts if a.kind == "exit"), None)
                if leave is not None:
                    gross, reason, k_out, stop_fill = o, "manager" if not leave.why else leave.why, k, True
                    self.actions.append((k, "exit", leave.why))
                    break
                n_leg = len(self.legs), self.booked, self.adjusted, self.halved
                for a in acts:
                    self.apply(a, k)
                if n_leg != (len(self.legs), self.booked, self.adjusted, self.halved):
                    mark = self._marks()
                    o, hi, lo, cl = mark[k]
            opened = o if k > self.k0 or self.k0 == 0 else None
            if opened is not None and opened <= self.floor:
                gross, reason, k_out, stop_fill = opened - STOP_SLIP * self.risk, "stop", k, True
                break
            if k == end:
                gross, reason, k_out = o, "expiry", k
                break
            if opened is not None and opened >= self.goal:
                gross, reason, k_out = opened, "target", k
                break
            if b != LAST:
                if min(hi, lo, cl) <= self.floor:
                    gross, reason, k_out, stop_fill = self.floor - STOP_SLIP * self.risk, "stop", k, True
                    break
                if max(hi, lo, cl) >= self.goal:
                    gross, reason, k_out = self.goal, "target", k
                    break
                if all(g.px[k, 3] <= 1.0 for g in self.legs):
                    gross, reason, k_out = cl, "one_rupee", k
                    break
            self.best, self.worst = max(self.best, cl), min(self.worst, cl)
            if b == LAST and cl >= BE_AT * self.risk and self.floor < 0:
                self.floor, self.armed = 0.0, True
            if policy is not None and b != LAST:
                got = policy(self, k, cl)
                if got:
                    pending = got if isinstance(got, list) else [got]
        if reason == "stop" and self.floor >= 0:
            reason = "breakeven" if self.floor == 0 else "trail"
        for g in self.legs:
            c, s = self.order(max(float(g.px[k_out, 0]), 0.05), -g.q, stop_fill)
            self.charges += c
            self.slip += 0.0 if reason in ("stop", "breakeven", "trail") else s       # a stop pays STOP_SLIP instead
        _, most = payoff_range(self.legs) if not (self.adjusted or self.halved) else (0, -math.inf)
        gross = max(gross, most)
        net = gross - self.charges - self.slip
        d = self.first + k_out // BARS
        return {"net": float(net), "gross": float(gross), "charges": float(self.charges), "slippage": float(self.slip),
                "reason": reason, "k": k_out, "exit_day": self.tape.days[d].isoformat(), "bar": k_out % BARS,
                "r": float(net / self.risk), "risk": float(self.risk), "mae": float(min(self.worst, gross)),
                "actions": list(self.actions), "refused": list(self.refused)}

    def _marks(self) -> np.ndarray:
        """P and L at every bar's (open, high of Nifty, low of Nifty, close) with the legs now held."""
        m = np.full((len(self.u), 4), self.booked)
        for g in self.legs:
            m += g.q * (g.px - g.entry)
        return m


# ---- the policies tested ---------------------------------------------------------------------------------

def half_at(r: float = 1.0):
    """Book half once the profit reaches r x the risk, and move the stop of the rest to cost."""
    def policy(t: Trade, k: int, pnl: float):
        if not t.halved and t.lots_open >= 2 and pnl >= r * t.risk:
            return Act("half", f"half at +{r:g}R")
    return policy


def cost_at(r: float = 1.0):
    """Move the stop to cost as soon as the profit reaches r x the risk (today: after a close at +1.5R)."""
    def policy(t: Trade, k: int, pnl: float):
        if t.floor < 0 and pnl >= r * t.risk:
            return Act("stop", f"cost at +{r:g}R", 0.0)
    return policy


def night(limit: float, act: str = "exit", breaks_only: bool = False, steps: int = 4):
    """At 15:15, for the night: when the average loss in the worst 5% of gaps is above `limit` R, close the sold
    position (act "exit") or buy wings (act "wings"). breaks_only: before weekends and holidays only."""
    def policy(t: Trade, k: int, pnl: float):
        if k % BARS != NIGHT or t.last_night(k) or t.kind != "sold":
            return None
        if breaks_only:
            d = t.first + k // BARS
            if (t.tape.days[d + 1] - t.tape.days[d]).days <= 1:
                return None
        if t.night_tail(k) > limit:
            return Act(act, f"night {act}", steps=steps)
    return policy


def tested(at: float, act: str, steps: int = 4):
    """Once a sold position is `at` R down (before its stop at -1R): buy wings, or roll the tested side out."""
    def policy(t: Trade, k: int, pnl: float):
        if t.kind == "sold" and not t.adjusted and pnl <= -at * t.risk:
            return Act(act, f"{act} at -{at:g}R", steps=steps)
    return policy


def late(policy, bars: int = 1):
    """The same policy, every decision taken `bars` bars later (the reviewer's look-ahead check: it must not get better)."""
    def fresh():
        wait: list = []

        def run(t: Trade, k: int, pnl: float):
            due = [a for j, a in wait if j <= k]
            wait[:] = [(j, a) for j, a in wait if j > k]
            got = policy(t, k, pnl)
            if got and not wait and not due:
                wait.append((k + bars, got))
            return due or None
        return run
    return fresh


# ---- books -----------------------------------------------------------------------------------------------

SLOT_BAR = {"09:20": 1, "11:00": 21, "13:00": 45, "15:29": BARS}


def book_specs(path: str | Path, tape: Tape, name: str) -> list[Spec]:
    """The multi-day book's trades (tools/run_multiday_tune.py export) as specs; trades outside the tape are left out."""
    raw = json.loads(Path(path).read_text(encoding="utf-8"))["books"][name]["trades"]
    out = []
    for t in raw:
        d = date.fromisoformat(t["day"])
        e = weekly_expiry(tape.days, d)
        if d not in tape.at or e is None:
            continue
        legs = [(float(g["q"]), g["k"] == "CE", float(g["x"]), float(g["in"])) for g in t["legs"]]
        out.append(Spec(d, SLOT_BAR[t["entry_ts"][11:16]], legs, int(t["lots"]), e, t["key"], float(t["margin"]),
                        {k: t[k] for k in ("net", "costs", "reason", "exit_day", "entry_ts", "max_loss")}))
    return out


def replay_specs(tape: Tape, pricer: Pricer, slots=("11:00", "15:29"), start: date = date(2019, 3, 1), lots: int = 2) -> list[Spec]:
    """The sold structures the multi-day book trades most, opened on every session whether or not a model would have:
    many more paths than the book has, to choose settings and train on. Premiums come from the estimator."""
    out = []
    for i, d in enumerate(tape.days):
        e = weekly_expiry(tape.days, d)
        if d < start or e is None or e not in tape.at:
            continue
        for slot in slots:
            b = SLOT_BAR[slot]
            if b >= BARS:
                u, v, t = float(tape.dc[i]), float(tape.dv[i]), tape.clock.units_after(d, e) / YEAR_DAYS + 1e-6
            else:
                j = i * BARS + b
                u, v, t = float(tape.o[j]), float(tape.vix_o[j]), float(tape.tau(e, i, 1)[b, 0])
            atm = round(u / STEP) * STEP
            kc = pricer.est.strike_for_delta(u, t, v, True, 0.20, STEP)
            kp = pricer.est.strike_for_delta(u, t, v, False, 0.20, STEP)
            for key, legs in (("short_strangle", [(-1, True, kc), (-1, False, kp)]),
                              ("short_straddle", [(-1, True, atm), (-1, False, atm)]),
                              ("iron_condor", [(-1, True, kc), (1, True, kc + 4 * STEP), (-1, False, kp), (1, False, kp - 4 * STEP)])):
                px = [(q * lots * LOT, c, x, float(pricer.price(np.array([u]), x, t, v, c)[0])) for q, c, x in legs]
                out.append(Spec(d, b, px, lots, e, key))
    return out
