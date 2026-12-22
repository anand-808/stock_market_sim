"""The index a process trades and trains on: Nifty 50 (the default), Nifty Bank, or an index of the desk's
selector (Sensex, Fin Nifty, Nifty Midcap Select, Nifty Next 50).

One process works on one underlying, chosen by the OPTIONSELLING_UNDERLYING environment variable
(`nifty`, the default, `banknifty`, `sensex`, `finnifty`, `midcpnifty` or `niftynxt50`). Everything that used to be fixed to Nifty (lot, strike step, the
trained-model folder, the daily history, the minute series, the expiry calendar, point-sized settings such
as spread widths) reads it from `ACTIVE`, so with the variable unset every Nifty number stays as it was.

    $env:OPTIONSELLING_UNDERLYING = "banknifty"; python -m optionselling.cli train all

Bank Nifty differences worth knowing:
* weekly options ended with the 13 Nov 2024 expiry; since then only the monthly (last Wednesday until
  Aug 2025, last Tuesday from Sep 2025, moved earlier when that day is a holiday). Real expiries come from
  the NSE F&O bhavcopy (`expiries.csv`, written by tools/build_banknifty_data.py), the rule only beyond it.
* no volatility index of its own: India VIX is used as the market's fear gauge, the chains give Bank
  Nifty's own level over it (the option estimator learns that ratio).
* the lot changed many times (25, 15, 30, 35, 30); backtests use today's lot on every day, as the Nifty
  labs do with 65, so results read in today's rupees.

The selector's indices (rust/crates/core/src/underlyings.rs has the same table):
* Sensex: BSE (index BIDX, options BFO), weekly options on Thursday since Sep 2025 (Tuesday Jan-Aug 2025,
  Friday before), lot 20, strikes 100 apart. Past chains need BSE's F&O bhavcopy, not NSE's.
* Fin Nifty (lot 60, step 50), Midcap Select (lot 120, step 25), Next 50 (lot 25, step 100): NSE, monthly
  options only since Nov 2024 (last Tuesday from Sep 2025, last Thursday Jan-Aug 2025).
Each keeps its model files and daily history in trained/<key>/ (build them with
tools/build_index_data.py, then train with OPTIONSELLING_UNDERLYING set).
"""
from __future__ import annotations

import calendar
import csv
import os
from dataclasses import dataclass
from datetime import date, timedelta
from functools import lru_cache
from pathlib import Path

PKG = Path(__file__).resolve().parent
ROOT = PKG.parent


@dataclass(frozen=True)
class Underlying:
    key: str                # "nifty" / "banknifty"
    name: str               # index name as brokers print it
    fo_symbol: str          # symbol in the F&O bhavcopy and broker option symbols
    kite_token: int
    strike_step: float
    lot: int                # today's lot, used for every backtest day
    points_scale: float     # point-sized settings (spread wings, smallest stop) relative to Nifty
    trained_dir: Path       # model json files and the daily history
    history_name: str       # daily history csv inside trained_dir
    minute_series: str      # 1-minute series in the minute store
    lab_dir: Path           # lab outputs (data/lab or data/lab/banknifty)
    surfaces: Path          # chain surfaces anchoring the option estimator
    weekly_until: date | None   # last weekly expiry (None: still weekly)
    exchange: str = "NSE"   # "NSE" or "BSE" (Sensex)
    # expiry rule after the recorded expiries: ((from, "weekly"|"monthly", weekday), ...), the last era that
    # starts on or before a day applies to it
    expiry_rule: tuple = ()

    @property
    def history_csv(self) -> Path:
        return self.trained_dir / self.history_name

    @property
    def model_dir(self) -> Path:
        """Model inputs and signal-model outputs of the labs (data/model, or data/model/<key>)."""
        return ROOT / "data" / "model" if self.key == "nifty" else ROOT / "data" / "model" / self.key

    @property
    def is_nifty(self) -> bool:
        return self.key == "nifty"

    def points(self, nifty_points: float, grid: bool = True) -> float:
        """A Nifty point setting (spread width, stop floor) in this index's points; on its strike grid
        unless grid is False."""
        if self.points_scale == 1.0:
            return float(nifty_points)
        x = nifty_points * self.points_scale
        return max(self.strike_step, round(x / self.strike_step) * self.strike_step) if grid else x


NIFTY = Underlying(
    key="nifty", name="NIFTY 50", fo_symbol="NIFTY", kite_token=256265, strike_step=50.0, lot=65,
    points_scale=1.0, trained_dir=PKG / "trained", history_name="nifty_vix_daily.csv",
    minute_series="nifty_1m", lab_dir=ROOT / "data" / "lab", surfaces=ROOT / "data" / "option_surfaces.parquet",
    weekly_until=None)

BANKNIFTY = Underlying(
    key="banknifty", name="NIFTY BANK", fo_symbol="BANKNIFTY", kite_token=260105, strike_step=100.0, lot=30,
    points_scale=2.0, trained_dir=PKG / "trained" / "banknifty", history_name="banknifty_vix_daily.csv",
    minute_series="banknifty_1m", lab_dir=ROOT / "data" / "lab" / "banknifty",
    surfaces=ROOT / "data" / "option_surfaces_banknifty.parquet", weekly_until=date(2024, 11, 13))

_MONTHLY_FROM_NOV_2024 = date(2024, 11, 19)
_NSE_MONTHLY = ((date(2000, 1, 1), "monthly", 3), (date(2025, 9, 1), "monthly", 1))


def _selector_index(key, name, fo_symbol, kite_token, strike_step, lot, points_scale, weekly_until, exchange, rule):
    return Underlying(
        key=key, name=name, fo_symbol=fo_symbol, kite_token=kite_token, strike_step=strike_step, lot=lot,
        points_scale=points_scale, trained_dir=PKG / "trained" / key, history_name=f"{key}_vix_daily.csv",
        minute_series=f"{key}_1m", lab_dir=ROOT / "data" / "lab" / key,
        surfaces=ROOT / "data" / f"option_surfaces_{key}.parquet", weekly_until=weekly_until, exchange=exchange,
        expiry_rule=rule)


SENSEX = _selector_index(
    "sensex", "SENSEX", "SENSEX", 265, 100.0, 20, 3.0, None, "BSE",
    ((date(2000, 1, 1), "weekly", 4), (date(2025, 1, 1), "weekly", 1), (date(2025, 9, 1), "weekly", 3)))
FINNIFTY = _selector_index("finnifty", "NIFTY FIN SERVICE", "FINNIFTY", 257801, 50.0, 60, 1.0,
                           _MONTHLY_FROM_NOV_2024, "NSE", _NSE_MONTHLY)
MIDCPNIFTY = _selector_index("midcpnifty", "NIFTY MID SELECT", "MIDCPNIFTY", 288009, 25.0, 120, 0.5,
                             _MONTHLY_FROM_NOV_2024, "NSE", _NSE_MONTHLY)
NIFTYNXT50 = _selector_index("niftynxt50", "NIFTY NEXT 50", "NIFTYNXT50", 270857, 100.0, 25, 3.0,
                             _MONTHLY_FROM_NOV_2024, "NSE", _NSE_MONTHLY)

ALL = {u.key: u for u in (NIFTY, BANKNIFTY, SENSEX, FINNIFTY, MIDCPNIFTY, NIFTYNXT50)}

# Indices the algos and profiles leave alone, with why (decided 22 Dec 2026). No lab, playbook or algo model
# is made for one, and the desk's algos take no trade without those. Its prices, charts and daily models stay.
NOT_TRADED = {"niftynxt50": "most strikes near the money had no buyer or seller on 22 Dec 2026"}


def require_traded(u: Underlying | None = None) -> None:
    """Stops a tool that is about to make something the algos trade with, for an index left out of trading."""
    u = u or ACTIVE
    if u.key in NOT_TRADED:
        raise SystemExit(f"{u.name} is left out of trading: {NOT_TRADED[u.key]} (optionselling/underlyings.py NOT_TRADED)")

_ALIASES = {
    "bank": "banknifty", "niftybank": "banknifty", "nifty50": "nifty", "bsesensex": "sensex",
    "niftyfin": "finnifty", "niftyfinservice": "finnifty", "niftyfinancialservices": "finnifty", "fin": "finnifty",
    "midcap": "midcpnifty", "midcapselect": "midcpnifty", "niftymidcapselect": "midcpnifty",
    "niftymidselect": "midcpnifty", "next50": "niftynxt50", "niftynext50": "niftynxt50", "niftyjr": "niftynxt50",
}


def get(key: str | None = None) -> Underlying:
    key = (key or os.environ.get("OPTIONSELLING_UNDERLYING") or "nifty").strip().lower()
    key = key.replace(" ", "").replace("-", "").replace("_", "")
    key = _ALIASES.get(key, key)
    if key not in ALL:
        raise ValueError(f"unknown underlying {key!r}: use one of {', '.join(ALL)}")
    return ALL[key]


ACTIVE = get()


# ---- Bank Nifty expiries -------------------------------------------------------------------------

@lru_cache(maxsize=None)
def recorded_expiries(u: Underlying = BANKNIFTY) -> tuple[date, ...]:
    """Real option expiries from the bhavcopy (expiries.csv in the trained folder), oldest first."""
    path = u.trained_dir / "expiries.csv"
    if not path.exists():
        return ()
    with open(path, newline="", encoding="utf-8") as fh:
        return tuple(sorted(date.fromisoformat(r["expiry"]) for r in csv.DictReader(fh)))


def _last_weekday(year: int, month: int, weekday: int) -> date:
    d = date(year, month, calendar.monthrange(year, month)[1])
    while d.weekday() != weekday:
        d -= timedelta(days=1)
    return d


def banknifty_expiry_calendar(trading_days, start: date | None = None, end: date | None = None) -> list[date]:
    """Bank Nifty expiries between start and end: the recorded ones, then the monthly rule (last Tuesday,
    the trading day before when it is a holiday) for months after the last recorded expiry."""
    days = sorted(trading_days)
    known = set(days)
    # recorded expiries up to ~2 months past the data (the near months are listed); the rule after that,
    # since only quarterly long-dated contracts are listed further out
    horizon = (days[-1] if days else date.today()) + timedelta(days=75)
    rec = [e for e in recorded_expiries(BANKNIFTY) if e <= horizon]
    out = [e for e in rec if (start is None or e >= start) and (end is None or e <= end)]
    last = rec[-1] if rec else date(2025, 8, 31)
    y, m = last.year, last.month
    stop = end or (days[-1] + timedelta(days=200) if days else last + timedelta(days=200))
    while True:
        m += 1
        if m > 12:
            y, m = y + 1, 1
        e = _last_weekday(y, m, 1)
        if e > stop:
            break
        if days and e <= days[-1]:
            while e not in known and e > days[0]:
                e -= timedelta(days=1)
        elif e.weekday() >= 5:
            e -= timedelta(days=e.weekday() - 4)
        if e > last and (start is None or e >= start):
            out.append(e)
    return sorted(set(out))


# ---- every index: recorded expiries, then its rule -----------------------------------------------

def _schedule_on(u: Underlying, day: date):
    out = u.expiry_rule[0] if u.expiry_rule else (date(2000, 1, 1), "weekly", 3)
    for era in u.expiry_rule:
        if day >= era[0]:
            out = era
    return out


def _nominal(kind: str, weekday: int, d: date) -> date:
    if kind == "weekly":
        return d + timedelta(days=(weekday - d.weekday()) % 7)
    return _last_weekday(d.year, d.month, weekday)


def expiry_calendar(u: Underlying, trading_days, start: date | None = None, end: date | None = None,
                    recorded=None) -> list[date]:
    """u's expiries between start and end: its recorded ones (expiries.csv), then its rule for the time after
    the last recorded expiry; a holiday moves an expiry to the session before. Bank Nifty keeps
    banknifty_expiry_calendar (same answers, its own code). Matches expiry_calendar_with in underlyings.rs."""
    if u is BANKNIFTY and recorded is None:
        return banknifty_expiry_calendar(trading_days, start, end)
    days = sorted(trading_days)
    known = set(days)
    horizon = (days[-1] if days else date.today()) + timedelta(days=75)
    rec = [e for e in (recorded_expiries(u) if recorded is None else recorded) if e <= horizon]
    out = {e for e in rec if (start is None or e >= start) and (end is None or e <= end)}
    begin = rec[-1] + timedelta(days=1) if rec else (start or (days[0] if days else date.today()))
    stop = end or ((days[-1] if days else begin) + timedelta(days=200))
    d = begin
    while d <= stop:
        era = _schedule_on(u, d)
        nominal = _nominal(era[1], era[2], d)
        later = _schedule_on(u, nominal)
        if later != era:
            nominal = _nominal(later[1], later[2], max(d, later[0]))
        if era[1] == "weekly":
            nxt = nominal + timedelta(days=1)
        else:
            nxt = date(nominal.year + (nominal.month == 12), nominal.month % 12 + 1, 1)
        if nominal > stop:
            break
        e = nominal
        if days and e <= days[-1]:
            while e not in known and e > days[0]:
                e -= timedelta(days=1)
        elif e.weekday() >= 5:
            e -= timedelta(days=e.weekday() - 4)
        # a month whose expiry is recorded (one that came early, say) has no second monthly expiry
        month_recorded = era[1] == "monthly" and rec and (rec[-1].year, rec[-1].month) == (e.year, e.month)
        if e >= begin and not month_recorded and (start is None or e >= start):
            out.add(e)
        d = nxt
    return sorted(out)
