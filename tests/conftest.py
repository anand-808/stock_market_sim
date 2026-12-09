from datetime import date, datetime, time, timedelta

import pytest

from optionselling.clock import market_zone, is_operating_day
from optionselling.config import DEFAULT
from optionselling.feeds import SyntheticFeed
from optionselling.pricing import price_chain
from optionselling.telemetry import TelemetryStore


def next_operating_day(start: date) -> date:
    day = start
    while not is_operating_day(day):
        day += timedelta(days=1)
    return day


@pytest.fixture(autouse=True)
def _private_files_in_tmp(tmp_path, monkeypatch):
    """Broker settings written by a test go to its own folder, never ~/.config/optionselling."""
    from optionselling.private_files import SECRETS_DIR_ENV

    monkeypatch.setenv(SECRETS_DIR_ENV, str(tmp_path / "private"))


@pytest.fixture
def cfg():
    return DEFAULT


@pytest.fixture
def session_day():
    return next_operating_day(date(2026, 11, 30))


@pytest.fixture
def now(cfg, session_day):
    return datetime.combine(session_day, time(10, 30), market_zone(cfg))


@pytest.fixture
def frame(now, cfg):
    return SyntheticFeed(seed=11, move_spot=False, cfg=cfg).fetch_frame(now)


@pytest.fixture
def priced(frame, now, cfg):
    return price_chain(frame, cfg, now)


@pytest.fixture
def store(tmp_path, cfg):
    s = TelemetryStore(tmp_path / "telemetry.db", cfg)
    yield s
    s.close()


# ---- fixed-expiry frames for the simulator, buyer and limit tests ----------------------

SIM_EXPIRIES = [date(2026, 12, 2), date(2026, 12, 9)]


def priced_at(when, spot, seed=3, cfg=DEFAULT, vix=13.0):
    feed = SyntheticFeed(spot=spot, vix=vix, expiries=SIM_EXPIRIES, move_spot=False, seed=seed, cfg=cfg)
    return price_chain(feed.fetch_frame(when), cfg, when)


def at(month, day, hh, mm, cfg=DEFAULT):
    return datetime(2026, month, day, hh, mm, tzinfo=market_zone(cfg))


@pytest.fixture
def t0():
    return at(11, 30, 10, 0)


@pytest.fixture
def p0(t0):
    return priced_at(t0, 24000)
