"""Market session clock: local time, trading days, time to expiry, capture grid."""
from __future__ import annotations

from datetime import date, datetime, timedelta, timezone

from .config import DEFAULT, Settings


def market_zone(cfg: Settings = DEFAULT) -> timezone:
    return timezone(timedelta(minutes=cfg.utc_shift_minutes))


def now_local(cfg: Settings = DEFAULT) -> datetime:
    return datetime.now(market_zone(cfg))


def localize(dt: datetime, cfg: Settings = DEFAULT) -> datetime:
    """Attach the market zone to a naive datetime, or convert an aware one."""
    zone = market_zone(cfg)
    if dt.tzinfo is None:
        return dt.replace(tzinfo=zone)
    return dt.astimezone(zone)


def session_bounds(day: date, cfg: Settings = DEFAULT) -> tuple[datetime, datetime]:
    zone = market_zone(cfg)
    return datetime.combine(day, cfg.market_open, zone), datetime.combine(day, cfg.market_close, zone)


def day_bounds(day: date, cfg: Settings = DEFAULT) -> tuple[datetime, datetime]:
    start = datetime.combine(day, datetime.min.time(), market_zone(cfg))
    return start, start + timedelta(days=1)


def is_operating_day(day: date, holidays: frozenset[date] | set[date] = frozenset()) -> bool:
    return day.weekday() < 5 and day not in holidays


def next_operating_day(day: date, holidays=frozenset()) -> date:
    nxt = day + timedelta(days=1)
    while not is_operating_day(nxt, holidays):
        nxt += timedelta(days=1)
    return nxt


def previous_operating_day(day: date, holidays=frozenset()) -> date:
    prev = day - timedelta(days=1)
    while not is_operating_day(prev, holidays):
        prev -= timedelta(days=1)
    return prev


def session_index(start: datetime, now: datetime, holidays=frozenset()) -> int:
    """1 on the entry session's day, 2 on the next operating day, and so on."""
    if now.date() <= start.date():
        return 1
    return 1 + len(trading_days(start.date() + timedelta(days=1), now.date(), holidays))


def trading_days(start: date, end: date, holidays=frozenset()) -> list[date]:
    out, day = [], start
    while day <= end:
        if is_operating_day(day, holidays):
            out.append(day)
        day += timedelta(days=1)
    return out


def previous_trading_days(end: date, count: int, holidays=frozenset()) -> list[date]:
    """The `count` trading days ending at `end` (inclusive), oldest first."""
    out, day = [], end
    while len(out) < count:
        if is_operating_day(day, holidays):
            out.append(day)
        day -= timedelta(days=1)
    return out[::-1]


def in_session(dt: datetime, cfg: Settings = DEFAULT, holidays=frozenset()) -> bool:
    dt = localize(dt, cfg)
    if not is_operating_day(dt.date(), holidays):
        return False
    open_dt, close_dt = session_bounds(dt.date(), cfg)
    return open_dt <= dt <= close_dt


def tau_years(now: datetime, expiry: date, cfg: Settings = DEFAULT) -> float:
    """Year fraction from `now` to the market close on the expiry date (zero once passed)."""
    close_dt = session_bounds(expiry, cfg)[1]
    seconds = (close_dt - localize(now, cfg)).total_seconds()
    return max(seconds, 0.0) / (cfg.year_days * 86400.0)


def capture_grid(day: date, cfg: Settings = DEFAULT) -> list[datetime]:
    """Scheduled intraday snapshot times for one session."""
    open_dt, close_dt = session_bounds(day, cfg)
    step = timedelta(minutes=cfg.capture_interval_minutes)
    out, slot = [], open_dt
    while slot <= close_dt:
        out.append(slot)
        slot += step
    return out


def slot_start(now: datetime, open_dt: datetime, interval_minutes: int) -> datetime:
    """Start of the capture slot that contains `now`."""
    width = interval_minutes * 60
    elapsed = max((now - open_dt).total_seconds(), 0.0)
    return open_dt + timedelta(seconds=int(elapsed // width) * width)
