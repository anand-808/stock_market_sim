"""Option prices for backtests: any Nifty option at any minute, estimated from Nifty and India VIX.

Expired option contracts have no minute history we can download, so the minute backtester prices them:

    IV(strike, minute) = ATM IV(days to expiry, VIX) x smile(standardised moneyness, days to expiry)
    premium            = Black-76 on the forward (spot x e^(carry x tau)) with that IV

Both parts are learnt from three years of NSE closing chains (`nifty_fo_eod.csv`, Dec 2023 to Dec 2026):

* ATM IV: per days-to-expiry bucket, log(ATM IV) = a + b log(VIX). Weekly options trade at a different IV
  from the 30-day VIX, and the gap depends on how near the expiry is and on the VIX level.
* Smile: IV / ATM IV against x = ln(K/F) / (ATM IV sqrt(tau)), per days-to-expiry group, from the
  out-of-the-money side (calls above the forward, puts below), which is where the prices are traded.
* Forward: put-call parity on the strikes nearest the money; the carry (forward over spot) is learnt too.

Time to expiry is counted in trading time (`TradingClock`): a trading day is one unit (37% of it the overnight
gap, measured on Nifty 2015-2026), a weekend or holiday day 0.2 of a unit (a gap over a weekend carries about
twice a normal night's variance), and a year is 252 units. Calendar time made Friday and pre-holiday prices
wrong: weekly options do not lose two days of value over a closed weekend.

`calibrate` fits the tables, `validate` prices the held-out days and compares with the real closes, and
`expiry_calendar` gives the Nifty expiries for any day since 2015 (monthly before weekly options began in
February 2019, Thursdays until August 2025, Tuesdays since; a holiday moves the expiry to the day before).
Expiry day itself (less than one day left) cannot be learnt from closing prices: the estimator uses the
one-day tables there, and it is marked as less certain.
"""
from __future__ import annotations

import json
import math
from dataclasses import asdict, dataclass, field
from datetime import date, datetime, time, timedelta
from pathlib import Path
from typing import Iterable

import numpy as np

try:
    import pandas as pd
except ImportError:      # the server has no pandas: the clock and the estimator itself do not need it,
    pd = None            # only calibration, surfaces and validation do

from .pricing import black_76_value_array

from .underlyings import ACTIVE as _U

TRAINED = _U.trained_dir / "option_estimator.json"
EXPIRY_CLOSE = time(15, 30)
SESSION_OPEN = time(9, 15)
YEAR_DAYS = 252.0                       # trading-time units in a year
RATE = 0.065
OVERNIGHT_SHARE = 0.37                  # share of a trading day's variance in the gap before its open
WEEKEND_WEIGHT = 0.2                    # a non-trading calendar day, in trading days

# Time-to-expiry buckets (trading days, upper bound inclusive) for the ATM IV fit, and groups for the smile.
DTE_EDGES = (1, 2, 3, 4, 5, 7, 10, 15, 21, 30, 45)
SMILE_GROUPS = (1, 3, 5, 10, 45)
X_GRID = tuple(round(x, 2) for x in np.arange(-5.0, 5.01, 0.25))

WEEKLY_START = date(2019, 2, 11)        # Nifty weekly options began (first expiry 14 Feb 2019)
TUESDAY_START = date(2025, 9, 1)        # Nifty expiries moved from Thursday to Tuesday


# ---- expiries ---------------------------------------------------------------------------------

def expiry_calendar(trading_days: Iterable[date], start: date | None = None, end: date | None = None) -> list[date]:
    """Nifty option expiries between start and end, from the exchange's rules and the trading days given.

    Weekly expiries since February 2019 (Thursday, Tuesday from September 2025), monthly (last Thursday,
    then last Tuesday) before. An expiry that falls on a holiday moves to the trading day before."""
    days = sorted(set(trading_days))
    if not days:
        return []
    start = start or days[0]
    end = end or days[-1] + timedelta(days=70)
    open_days = set(days)
    last_known = days[-1]

    def shift(d: date) -> date:
        if d > last_known:                              # future: weekends are the only known holidays
            while d.weekday() >= 5:
                d -= timedelta(days=1)
            return d
        while d not in open_days and d >= days[0]:
            d -= timedelta(days=1)
        return d

    out: set[date] = set()
    d = start - timedelta(days=start.weekday())
    while d <= end + timedelta(days=7):
        for wd in (1, 3):                               # Tuesday, Thursday
            day = d + timedelta(days=wd)
            weekday_rule = 1 if day >= TUESDAY_START else 3
            if wd != weekday_rule:
                continue
            if day >= WEEKLY_START or _is_last_weekday_of_month(day):
                out.add(shift(day))
        d += timedelta(days=7)
    return sorted(e for e in out if start <= e <= end)


def _is_last_weekday_of_month(day: date) -> bool:
    return (day + timedelta(days=7)).month != day.month


def next_expiries(calendar: list[date], now: datetime, count: int = 2) -> list[date]:
    """The next `count` expiries still open at `now` (an expiry is open until 15:30 on its day)."""
    today, after_close = now.date(), now.time() >= EXPIRY_CLOSE
    live = [e for e in calendar if e > today or (e == today and not after_close)]
    return live[:count]


class TradingClock:
    """Time to an expiry in trading time (years of 252 trading days).

    Each trading day is one unit: OVERNIGHT_SHARE of it is the gap before its open, the rest is spread evenly
    over the session (09:15 to 15:30). Every other calendar day (weekend, holiday) is WEEKEND_WEIGHT of a unit.
    Days after the last known trading day count as trading days on weekdays (unless listed as holidays)."""

    def __init__(self, trading_days: Iterable[date], weekend_weight: float = WEEKEND_WEIGHT,
                 overnight_share: float = OVERNIGHT_SHARE, holidays: Iterable[date] = ()):
        self.days = frozenset(trading_days)
        self.last = max(self.days) if self.days else date.min
        self.first = min(self.days) if self.days else date.max
        self.holidays = frozenset(holidays)
        self.w = float(weekend_weight)
        self.o = float(overnight_share)
        self._cache: dict[tuple[date, date], float] = {}

    @classmethod
    def from_store(cls, holidays: Iterable[date] = (), **kw) -> "TradingClock":
        """A clock on the regular sessions of the minute store (Muhurat and Saturday drills left out)."""
        from .minute_store import MinuteStore, session_days
        return cls(session_days(MinuteStore()), holidays=holidays, **kw)

    def is_trading(self, d: date) -> bool:
        if self.first <= d <= self.last:
            return d in self.days
        return d.weekday() < 5 and d not in self.holidays

    def units_after(self, day: date, expiry: date) -> float:
        """Units of the whole days after `day` up to and including `expiry`."""
        key = (day, expiry)
        hit = self._cache.get(key)
        if hit is None:
            hit, d = 0.0, day + timedelta(days=1)
            while d <= expiry:
                hit += 1.0 if self.is_trading(d) else self.w
                d += timedelta(days=1)
            self._cache[key] = hit
        return hit

    def tau_at_close(self, day: date, expiry: date) -> float:
        return self.units_after(day, expiry) / YEAR_DAYS

    def tau(self, ts, expiry: date):
        """Years of trading time from `ts` (a datetime, or an array of datetime64) to 15:30 on `expiry`."""
        scalar = isinstance(ts, datetime)
        arr = np.atleast_1d(np.asarray(ts, dtype="datetime64[ns]"))
        days = arr.astype("datetime64[D]")
        minutes = (arr - days) / np.timedelta64(1, "m")
        open_m, close_m = 9 * 60 + 15, 15 * 60 + 30
        frac = np.clip((close_m - minutes) / (close_m - open_m), 0.0, 1.0)
        out = np.empty(arr.shape, dtype=float)
        exp64 = np.datetime64(expiry, "D")
        for d64 in np.unique(days):
            m = days == d64
            d = d64.astype(object)
            if d64 > exp64:
                out[m] = 0.0
                continue
            today = np.where(minutes[m] < open_m, 1.0, (1.0 - self.o) * frac[m]) if self.is_trading(d) else 0.0
            later = 0.0 if d64 == exp64 else self.units_after(d, expiry)
            out[m] = (today + later) / YEAR_DAYS
        return float(out[0]) if scalar else out


# ---- vectorised implied volatility --------------------------------------------------------------

def implied_vol(price, fwd, strike, tau, is_call, rate: float = RATE, iterations: int = 64) -> np.ndarray:
    """Black-76 implied volatility for arrays (bisection between 0.1% and 500%); NaN where none fits."""
    price, fwd, strike, tau = np.broadcast_arrays(*(np.asarray(a, dtype=float) for a in (price, fwd, strike, tau)))
    is_call = np.broadcast_to(np.asarray(is_call, dtype=bool), price.shape)
    disc = np.exp(-rate * tau)
    intrinsic = disc * np.where(is_call, np.maximum(fwd - strike, 0), np.maximum(strike - fwd, 0))
    ceiling = disc * np.where(is_call, fwd, strike)
    ok = (tau > 0) & (price > intrinsic + 1e-9) & (price < ceiling) & (fwd > 0) & (strike > 0)
    lo = np.full(price.shape, 1e-3)
    hi = np.full(price.shape, 5.0)
    for _ in range(iterations):
        mid = 0.5 * (lo + hi)
        val = np.where(is_call, black_76_value_array(fwd, strike, tau, mid, rate, "U"),
                       black_76_value_array(fwd, strike, tau, mid, rate, "L"))
        high = val > price
        hi = np.where(high, mid, hi)
        lo = np.where(high, lo, mid)
    return np.where(ok, 0.5 * (lo + hi), np.nan)


# ---- the estimator ----------------------------------------------------------------------------

@dataclass
class OptionEstimator:
    dte_edges: list[float] = field(default_factory=lambda: list(DTE_EDGES))
    atm_a: list[float] = field(default_factory=list)       # per DTE bucket: log ATM IV = a + b log VIX
    atm_b: list[float] = field(default_factory=list)
    smile_groups: list[float] = field(default_factory=lambda: list(SMILE_GROUPS))
    x_grid: list[float] = field(default_factory=lambda: list(X_GRID))
    smile: list[list[float]] = field(default_factory=list)  # per group: IV / ATM IV on x_grid
    carry: float = RATE                                     # forward = spot x exp(carry x tau)
    rate: float = RATE
    trained_on: dict = field(default_factory=dict)
    validation: dict = field(default_factory=dict)

    # -- IV and prices --

    def atm_iv(self, tau, vix) -> np.ndarray:
        dte = np.asarray(tau, dtype=float) * YEAR_DAYS
        i = np.clip(np.searchsorted(np.asarray(self.dte_edges), np.maximum(dte, 1.0) - 1e-9), 0, len(self.atm_a) - 1)
        a, b = np.asarray(self.atm_a)[i], np.asarray(self.atm_b)[i]
        return np.exp(a + b * np.log(np.maximum(np.asarray(vix, dtype=float), 1.0) / 100.0))

    def smile_ratio(self, x, tau) -> np.ndarray:
        x = np.asarray(x, dtype=float)
        dte = np.broadcast_to(np.asarray(tau, dtype=float) * YEAR_DAYS, x.shape)
        g = np.clip(np.searchsorted(np.asarray(self.smile_groups), np.maximum(dte, 1.0) - 1e-9), 0,
                    len(self.smile) - 1)
        grid = np.asarray(self.x_grid)
        table = np.asarray(self.smile)
        xc = np.clip(x, grid[0], grid[-1])
        out = np.empty_like(xc)
        for k in np.unique(g):
            m = g == k
            out[m] = np.interp(xc[m], grid, table[k])
        return out

    def forward(self, spot, tau) -> np.ndarray:
        return np.asarray(spot, dtype=float) * np.exp(self.carry * np.asarray(tau, dtype=float))

    def iv(self, spot, strike, tau, vix) -> np.ndarray:
        tau = np.maximum(np.asarray(tau, dtype=float), 1.0 / (YEAR_DAYS * 24 * 60))
        atm = self.atm_iv(tau, vix)
        fwd = self.forward(spot, tau)
        x = np.log(np.asarray(strike, dtype=float) / fwd) / (atm * np.sqrt(tau))
        return atm * self.smile_ratio(x, tau)

    def price(self, spot, strike, tau, vix, is_call) -> np.ndarray:
        """Premium of a call (is_call True) or put, for arrays of spot, strike, tau (years) and VIX."""
        spot, strike, tau, vix = np.broadcast_arrays(*(np.asarray(a, dtype=float) for a in (spot, strike, tau, vix)))
        is_call = np.broadcast_to(np.asarray(is_call, dtype=bool), spot.shape)
        live_tau = np.maximum(tau, 0.0)
        iv = self.iv(spot, strike, np.maximum(live_tau, 1e-9), vix)
        fwd = self.forward(spot, live_tau)
        call = black_76_value_array(fwd, strike, live_tau, iv, self.rate, "U")
        put = black_76_value_array(fwd, strike, live_tau, iv, self.rate, "L")
        return np.where(is_call, call, put)

    def delta(self, spot, strike, tau, vix, is_call) -> np.ndarray:
        """Delta by a small bump of the spot (the smile moves with it, as the estimator does)."""
        spot = np.asarray(spot, dtype=float)
        bump = spot * 1e-4
        up = self.price(spot + bump, strike, tau, vix, is_call)
        dn = self.price(spot - bump, strike, tau, vix, is_call)
        return (up - dn) / (2 * bump)

    def strike_for_delta(self, spot, tau, vix, is_call: bool, target: float, step: float = _U.strike_step) -> float:
        """The listed strike (multiple of `step`) whose |delta| is nearest `target`."""
        centre = round(float(spot) / step) * step
        strikes = centre + step * np.arange(-40, 41)
        d = np.abs(self.delta(np.full(strikes.shape, spot), strikes, tau, vix, is_call))
        return float(strikes[int(np.argmin(np.abs(d - target)))])

    # -- storage --

    def save(self, path: Path = TRAINED) -> None:
        path.write_text(json.dumps(asdict(self), indent=1), encoding="utf-8")

    @classmethod
    def load(cls, path: Path = TRAINED) -> "OptionEstimator":
        return cls(**json.loads(Path(path).read_text(encoding="utf-8")))


# ---- calibration from NSE closing chains --------------------------------------------------------

def load_eod_chain(path: Path | str, daily_csv: Path | str, clock: TradingClock | None = None) -> pd.DataFrame:
    """Option rows of the NSE closing chain file with the day's Nifty close and VIX close attached, and the
    trading time to expiry (`tau`, from `clock`, by default one built from the file's own trading days)."""
    cols = ["day", "instrument", "expiry", "strike", "kind", "close", "contracts"]
    df = pd.read_csv(path, usecols=cols, parse_dates=["day", "expiry"])
    df = df[(df["instrument"] == "OPT") & (df["close"] > 0)].drop(columns="instrument")
    daily = pd.read_csv(daily_csv, parse_dates=["day"])[["day", "close", "vix_close"]]
    daily = daily.rename(columns={"close": "spot", "vix_close": "vix"})
    df = df.merge(daily, on="day", how="inner")
    if clock is None:
        clock = TradingClock.from_store()
    pairs = df[["day", "expiry"]].drop_duplicates()
    taus = {(d, e): clock.tau_at_close(d.date(), e.date()) for d, e in zip(pairs["day"], pairs["expiry"])}
    df["tau"] = [taus[k] for k in zip(df["day"], df["expiry"])]
    df["dte"] = df["tau"] * YEAR_DAYS
    df["is_call"] = df["kind"].str.upper().eq("CE")
    return df[(df["dte"] >= 0.5) & (df["dte"] <= 45) & df["vix"].notna()]


def parity_forwards(df: pd.DataFrame, near: int = 8, rate: float = RATE) -> pd.Series:
    """Forward per (day, expiry) from put-call parity on the `near` strikes nearest the money that traded."""
    traded = df[df["contracts"] > 0]
    piv = traded.pivot_table(index=["day", "expiry", "strike"], columns="is_call", values="close", aggfunc="last")
    piv = piv.dropna()
    piv.columns = ["put", "call"]
    piv = piv.reset_index()
    first = df.groupby(["day", "expiry"])[["spot", "tau"]].first()
    piv = piv.join(first, on=["day", "expiry"])
    piv["f_k"] = piv["strike"] + np.exp(rate * piv["tau"]) * (piv["call"] - piv["put"])
    piv["dist"] = (piv["strike"] - piv["spot"] * np.exp(rate * piv["tau"])).abs()
    piv = piv.sort_values("dist").groupby(["day", "expiry"]).head(near)
    return piv.groupby(["day", "expiry"])["f_k"].median().rename("fwd")


def _otm_ivs(df: pd.DataFrame, min_contracts: int, rate: float) -> pd.DataFrame:
    fwd = parity_forwards(df, rate=rate)
    df = df.join(fwd, on=["day", "expiry"]).dropna(subset=["fwd"])
    otm = np.where(df["is_call"], df["strike"] >= df["fwd"], df["strike"] < df["fwd"])
    df = df[otm & (df["contracts"] >= min_contracts) & (df["close"] >= 0.5)].copy()
    df["iv"] = implied_vol(df["close"], df["fwd"], df["strike"], df["tau"], df["is_call"], rate)
    df = df[df["iv"].between(0.02, 3.0)]
    df["lk"] = np.log(df["strike"] / df["fwd"])
    return df


def _atm_by_chain(df: pd.DataFrame) -> pd.DataFrame:
    """ATM IV per (day, expiry): IV at ln(K/F) = 0, interpolated between the nearest strikes either side."""
    rows = []
    for (day, exp), g in df.groupby(["day", "expiry"], sort=False):
        below, above = g[g["lk"] < 0], g[g["lk"] >= 0]
        if below.empty or above.empty:
            continue
        b = below.loc[below["lk"].idxmax()]
        a = above.loc[above["lk"].idxmin()]
        if a["lk"] - b["lk"] > 0.03:
            continue
        w = -b["lk"] / (a["lk"] - b["lk"]) if a["lk"] > b["lk"] else 0.5
        rows.append((day, exp, b["iv"] * (1 - w) + a["iv"] * w, g["vix"].iloc[0], g["tau"].iloc[0],
                     g["spot"].iloc[0], g["fwd"].iloc[0]))
    return pd.DataFrame(rows, columns=["day", "expiry", "atm", "vix", "tau", "spot", "fwd"])


def calibrate(eod: pd.DataFrame, until: date | None = None, min_contracts: int = 50,
              rate: float = RATE) -> tuple[OptionEstimator, pd.DataFrame]:
    """Fit the ATM IV and smile tables on closing chains up to `until` (exclusive). Returns the estimator
    and the OTM rows used (with their IVs), for checking."""
    data = eod if until is None else eod[eod["day"] < pd.Timestamp(until)]
    otm = _otm_ivs(data, min_contracts, rate)
    atm = _atm_by_chain(otm)
    est = OptionEstimator(rate=rate)
    # carry: forward over spot
    carry = np.log(atm["fwd"] / atm["spot"]) / atm["tau"]
    est.carry = float(np.clip(np.nanmedian(carry), -0.2, 0.3))
    # ATM IV per DTE bucket: log atm = a + b log(vix/100)
    dte = atm["tau"] * YEAR_DAYS
    bucket = np.searchsorted(np.asarray(DTE_EDGES), dte - 1e-9)
    a_s, b_s = [], []
    for k in range(len(DTE_EDGES)):
        m = (bucket == k) & atm["atm"].gt(0) & atm["vix"].gt(0)
        y = np.log(atm.loc[m, "atm"].to_numpy())
        x = np.log(atm.loc[m, "vix"].to_numpy() / 100.0)
        if len(y) >= 20:
            b, a = np.polyfit(x, y, 1)
        elif a_s:
            a, b = a_s[-1], b_s[-1]
        else:
            a, b = 0.0, 1.0
        a_s.append(float(a)); b_s.append(float(b))
    est.atm_a, est.atm_b = a_s, b_s
    # smile per group on the standardised moneyness grid
    otm = otm.merge(atm[["day", "expiry", "atm"]], on=["day", "expiry"], how="inner")
    otm["x"] = otm["lk"] / (otm["atm"] * np.sqrt(otm["tau"]))
    otm["ratio"] = otm["iv"] / otm["atm"]
    grid = np.asarray(X_GRID)
    group = np.searchsorted(np.asarray(SMILE_GROUPS), otm["tau"] * YEAR_DAYS - 1e-9)
    smile = []
    for k in range(len(SMILE_GROUPS)):
        g = otm[group == k]
        table = []
        for x in grid:
            m = (g["x"] - x).abs() <= 0.125
            table.append(float(g.loc[m, "ratio"].median()) if m.sum() >= 15 else math.nan)
        table = pd.Series(table, index=grid).interpolate(limit_direction="both")
        table = table.rolling(3, center=True, min_periods=1).median()
        smile.append([round(float(v), 5) for v in table.fillna(1.0)])
    est.smile = smile
    est.trained_on = {"days": int(data["day"].nunique()), "from": str(data["day"].min().date()),
                      "to": str(data["day"].max().date()), "chains": int(len(atm)), "otm_rows": int(len(otm))}
    return est, otm


# ---- anchored surfaces: the previous close's real chain, moved with VIX and time ----------------

@dataclass(frozen=True)
class Surface:
    """One expiry's IV surface at a close: ATM IV, the carry seen in its forward, and its smile on X_GRID."""
    day: date
    expiry: date
    atm: float
    vix: float
    tau: float
    carry: float
    smile: tuple[float, ...]


class ChainSurfaces:
    """Real closing surfaces per (day, expiry), used as the starting point for the next day's prices.

    For a minute on day D the surface of the last close before D is taken (known before the open, so nothing
    from the future leaks in) and moved to the minute: ATM IV scales with the model's ATM IV for the new time
    to expiry and VIX, the smile keeps the close's shape. With no surface for that expiry (a new listing, or a
    day before the chain history starts) the plain model is used."""

    def __init__(self, est: OptionEstimator, surfaces: dict[tuple[date, date], Surface],
                 clock: TradingClock | None = None):
        self.est = est
        self.surfaces = surfaces
        self.days = sorted({d for d, _ in surfaces})
        self._days64 = np.asarray(self.days, dtype="datetime64[D]")
        self.clock = clock or TradingClock(self.days)

    @classmethod
    def build(cls, est: OptionEstimator, eod: pd.DataFrame, min_contracts: int = 10,
              clock: TradingClock | None = None) -> "ChainSurfaces":
        otm = _otm_ivs(eod, min_contracts, est.rate)
        atm = _atm_by_chain(otm)
        otm = otm.merge(atm[["day", "expiry", "atm"]], on=["day", "expiry"], how="inner")
        otm["x"] = otm["lk"] / (otm["atm"] * np.sqrt(otm["tau"]))
        otm["ratio"] = otm["iv"] / otm["atm"]
        grid = np.asarray(X_GRID)
        surfaces: dict[tuple[date, date], Surface] = {}
        atm_idx = atm.set_index(["day", "expiry"])
        for (day, exp), g in otm.groupby(["day", "expiry"], sort=False):
            g = g.sort_values("x")
            xs, rs = g["x"].to_numpy(), g["ratio"].to_numpy()
            if len(xs) < 4:
                continue
            row = atm_idx.loc[(day, exp)]
            model = est.smile_ratio(grid, np.full(grid.shape, row["tau"]))
            inside = (grid >= xs[0]) & (grid <= xs[-1])
            smile = np.where(inside, np.interp(grid, xs, rs), np.nan)
            # outside the traded strikes: the model's smile, joined to the edge of the real one
            lo_i, hi_i = np.argmax(inside), len(grid) - 1 - np.argmax(inside[::-1])
            if inside.any():
                smile[:lo_i] = model[:lo_i] * (smile[lo_i] / model[lo_i])
                smile[hi_i + 1:] = model[hi_i + 1:] * (smile[hi_i] / model[hi_i])
            else:
                smile = model
            carry = float(np.log(row["fwd"] / row["spot"]) / row["tau"])
            surfaces[(pd.Timestamp(day).date(), pd.Timestamp(exp).date())] = Surface(
                pd.Timestamp(day).date(), pd.Timestamp(exp).date(), float(row["atm"]), float(row["vix"]),
                float(row["tau"]), float(np.clip(carry, -0.5, 0.5)), tuple(round(float(v), 5) for v in smile))
        return cls(est, surfaces, clock)

    def to_frame(self) -> pd.DataFrame:
        rows = [{"day": s.day, "expiry": s.expiry, "atm": s.atm, "vix": s.vix, "tau": s.tau, "carry": s.carry,
                 **{f"s{i}": v for i, v in enumerate(s.smile)}} for s in self.surfaces.values()]
        return pd.DataFrame(rows)

    def save(self, path: Path | str) -> None:
        """Keep the surfaces (one row per close and expiry) as Parquet for the backtester."""
        frame = self.to_frame()
        frame["day"] = pd.to_datetime(frame["day"])
        frame["expiry"] = pd.to_datetime(frame["expiry"])
        frame.to_parquet(path, index=False)

    @classmethod
    def load(cls, est: OptionEstimator, path: Path | str, clock: TradingClock | None = None) -> "ChainSurfaces":
        frame = pd.read_parquet(path)
        cols = [c for c in frame.columns if c.startswith("s") and c[1:].isdigit()]
        cols.sort(key=lambda c: int(c[1:]))
        surfaces = {}
        for row in frame.itertuples(index=False):
            d = pd.Timestamp(row.day).date()
            e = pd.Timestamp(row.expiry).date()
            surfaces[(d, e)] = Surface(d, e, float(row.atm), float(row.vix), float(row.tau), float(row.carry),
                                       tuple(float(getattr(row, c)) for c in cols))
        return cls(est, surfaces, clock)

    def anchor(self, day: date, expiry: date) -> Surface | None:
        """The surface of the last close strictly before `day` for this expiry."""
        i = int(np.searchsorted(self._days64, np.datetime64(day, "D"))) - 1
        while i >= 0:
            s = self.surfaces.get((self.days[i], expiry))
            if s is not None:
                return s
            if (day - self.days[i]).days > 7:
                return None
            i -= 1
        return None

    def price_path(self, day: date, expiry: date, ts, spot, vix, strike: float, is_call: bool) -> np.ndarray:
        """Premiums of one contract along a path of minutes of `day` (arrays of datetime64, spot, VIX)."""
        tau = self.clock.tau(np.asarray(ts, dtype="datetime64[ns]"), expiry)
        s = self.anchor(day, expiry)
        if s is None:
            return self.est.price(spot, strike, tau, vix, is_call)
        return self.price_from(s, tau, spot, vix, strike, is_call)

    def price_from(self, s: Surface, tau, spot, vix, strike, is_call) -> np.ndarray:
        est = self.est
        tau = np.asarray(tau, dtype=float)
        live = np.maximum(tau, 1.0 / (YEAR_DAYS * 24 * 60))
        scale = est.atm_iv(live, vix) / est.atm_iv(s.tau, s.vix)
        atm = s.atm * scale
        fwd = np.asarray(spot, dtype=float) * np.exp(s.carry * live)
        x = np.log(np.asarray(strike, dtype=float) / fwd) / (atm * np.sqrt(live))
        grid = np.asarray(X_GRID)
        ratio = np.interp(np.clip(x, grid[0], grid[-1]), grid, np.asarray(s.smile))
        iv = atm * ratio
        tau0 = np.maximum(tau, 0.0)
        call = black_76_value_array(fwd, strike, tau0, iv, est.rate, "U")
        put = black_76_value_array(fwd, strike, tau0, iv, est.rate, "L")
        return np.where(np.asarray(is_call, dtype=bool), call, put)


def validate_anchored(surfaces: ChainSurfaces, eod: pd.DataFrame, since: date, min_contracts: int = 100) -> dict:
    """Price each traded option at day D's close from the surface of the close before D, and compare both the
    level and the day's change (the part a backtest's profit and loss depends on) with the real closes."""
    est = surfaces.est
    test = eod[(eod["day"] >= pd.Timestamp(since)) & (eod["contracts"] >= min_contracts) & (eod["close"] >= 1.0)]
    test = test.copy()
    prev = eod[["day", "expiry", "strike", "is_call", "close"]].rename(columns={"close": "prev_close",
                                                                                "day": "prev_day"})
    days = sorted(eod["day"].unique())
    prev_of = {days[i]: days[i - 1] for i in range(1, len(days))}
    test["prev_day"] = test["day"].map(prev_of)
    test = test.merge(prev, on=["prev_day", "expiry", "strike", "is_call"], how="left")
    ests, model = [], []
    for (day, exp), g in test.groupby(["day", "expiry"], sort=False):
        s = surfaces.anchor(pd.Timestamp(day).date(), pd.Timestamp(exp).date())
        model.append(est.price(g["spot"], g["strike"], g["tau"], g["vix"], g["is_call"]))
        if s is None:
            ests.append(np.full(len(g), np.nan))
        else:
            ests.append(surfaces.price_from(s, g["tau"].to_numpy(), g["spot"].to_numpy(), g["vix"].to_numpy(),
                                            g["strike"].to_numpy(), g["is_call"].to_numpy()))
    order = [idx for _, g in test.groupby(["day", "expiry"], sort=False) for idx in g.index]
    test = test.loc[order]
    test["anch"] = np.concatenate(ests)
    test["model"] = np.concatenate(model)
    test = test.dropna(subset=["anch"])
    test["err"] = test["anch"] / test["close"] - 1
    test["model_err"] = test["model"] / test["close"] - 1
    ch = test.dropna(subset=["prev_close"])
    act_ch = ch["close"] - ch["prev_close"]
    est_ch = ch["anch"] - ch["prev_close"]
    test["dte_b"] = pd.cut(test["tau"] * YEAR_DAYS, [0, 1, 3, 5, 10, 45], labels=["<=1", "1-3", "3-5", "5-10", "10-45"])
    test["prem_b"] = pd.cut(test["close"], [0, 10, 30, 75, 150, 1e9], labels=["<10", "10-30", "30-75", "75-150", "150+"])

    def summary(g: pd.DataFrame) -> dict:
        return {"rows": int(len(g)), "anchored_median_abs_pct": round(100 * float(g["err"].abs().median()), 2),
                "anchored_bias_pct": round(100 * float(g["err"].median()), 2),
                "model_median_abs_pct": round(100 * float(g["model_err"].abs().median()), 2)}

    return {"since": str(since), "all": summary(test),
            "change": {"rows": int(len(ch)), "corr": round(float(np.corrcoef(act_ch, est_ch)[0, 1]), 3),
                       "median_abs_miss_pct_of_price": round(100 * float(((est_ch - act_ch).abs()
                                                                          / ch["prev_close"]).median()), 2),
                       "median_abs_actual_change_pct": round(100 * float((act_ch.abs() / ch["prev_close"]).median()), 2)},
            "by_dte": {str(k): summary(g) for k, g in test.groupby("dte_b", observed=True)},
            "by_premium": {str(k): summary(g) for k, g in test.groupby("prem_b", observed=True)}}


def validate(est: OptionEstimator, eod: pd.DataFrame, since: date, min_contracts: int = 100,
             rate: float = RATE) -> dict:
    """Price every traded OTM option of the days from `since` with the estimator (from that day's close and
    VIX only) and compare with its real close. A flat-VIX smile is scored alongside as the baseline."""
    test = eod[eod["day"] >= pd.Timestamp(since)]
    fwd = parity_forwards(test, rate=rate)
    test = test.join(fwd, on=["day", "expiry"]).dropna(subset=["fwd"])
    otm = np.where(test["is_call"], test["strike"] >= test["fwd"], test["strike"] < test["fwd"])
    test = test[otm & (test["contracts"] >= min_contracts) & (test["close"] >= 1.0)].copy()
    test["est"] = est.price(test["spot"], test["strike"], test["tau"], test["vix"], test["is_call"])
    flat_iv = test["vix"] / 100.0
    flat_fwd = test["spot"] * np.exp(rate * test["tau"])
    test["flat"] = np.where(test["is_call"],
                            black_76_value_array(flat_fwd, test["strike"], test["tau"], flat_iv, rate, "U"),
                            black_76_value_array(flat_fwd, test["strike"], test["tau"], flat_iv, rate, "L"))
    test["err"] = test["est"] / test["close"] - 1
    test["flat_err"] = test["flat"] / test["close"] - 1
    test["dte_b"] = pd.cut(test["tau"] * YEAR_DAYS, [0, 1, 3, 5, 10, 45], labels=["<=1", "1-3", "3-5", "5-10", "10-45"])
    test["prem_b"] = pd.cut(test["close"], [0, 10, 30, 75, 150, 1e9], labels=["<10", "10-30", "30-75", "75-150", "150+"])

    def summary(g: pd.DataFrame) -> dict:
        return {"rows": int(len(g)), "median_abs_pct": round(100 * float(g["err"].abs().median()), 2),
                "bias_pct": round(100 * float(g["err"].median()), 2),
                "median_abs_rs": round(float((g["est"] - g["close"]).abs().median()), 2),
                "flat_vix_median_abs_pct": round(100 * float(g["flat_err"].abs().median()), 2)}

    out = {"since": str(since), "all": summary(test)}
    out["by_dte"] = {str(k): summary(g) for k, g in test.groupby("dte_b", observed=True)}
    out["by_premium"] = {str(k): summary(g) for k, g in test.groupby("prem_b", observed=True)}
    return out
