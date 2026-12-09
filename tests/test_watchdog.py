from datetime import datetime, time, timedelta

from optionselling.clock import market_zone
from optionselling.feeds import SyntheticFeed
from optionselling.telemetry import TelemetryStore
from optionselling.watchdog import Watchdog, WatchdogRules, check


class FakeNotifier:
    def __init__(self):
        self.sent = []
        self._recent = {}

    def notify(self, category, text, key=None, cooldown=None):
        self.sent.append((category, text, key))
        return True


def _at(day, hh, mm, cfg):
    return datetime.combine(day, time(hh, mm), market_zone(cfg))


def _store_with_snapshot(tmp_path, cfg, ts):
    db = tmp_path / "logger.db"
    store = TelemetryStore(db, cfg)
    store.save_frame(SyntheticFeed(seed=3, move_spot=False, cfg=cfg).fetch_frame(ts))
    store.close()
    return db


def test_quiet_outside_market_hours_and_on_weekends(tmp_path, cfg, session_day):
    db = _store_with_snapshot(tmp_path, cfg, _at(session_day, 10, 0, cfg))
    assert check(db, _at(session_day, 8, 0, cfg), cfg).in_session is False
    assert check(db, _at(session_day, 9, 20, cfg), cfg).ok          # inside the grace period
    assert check(db, _at(session_day, 16, 0, cfg), cfg).ok
    saturday = session_day + timedelta(days=(5 - session_day.weekday()) % 7)
    assert check(db, _at(saturday, 11, 0, cfg), cfg).reason == "not a trading day"
    assert check(tmp_path / "missing.db", _at(session_day, 8, 0, cfg), cfg).ok


def test_alerts_on_silence_repeats_once_per_spell_and_reports_recovery(tmp_path, cfg, session_day):
    db = _store_with_snapshot(tmp_path, cfg, _at(session_day, 10, 0, cfg))
    assert check(db, _at(session_day, 10, 5, cfg), cfg).ok
    late = check(db, _at(session_day, 10, 30, cfg), cfg)
    assert not late.ok and late.in_session and round(late.silence_minutes) == 30

    notifier = FakeNotifier()
    dog = Watchdog(db, cfg, WatchdogRules(max_silence_minutes=10), notifier)
    dog.tick(_at(session_day, 10, 30, cfg))
    dog.tick(_at(session_day, 10, 31, cfg))
    assert [c for c, _, _ in notifier.sent] == ["feed", "feed"]
    assert notifier.sent[0][2] == notifier.sent[1][2]       # same key: the notifier's cooldown limits repeats
    assert "Data logger silent" in notifier.sent[0][1]

    store = TelemetryStore(db, cfg)
    store.save_frame(SyntheticFeed(seed=3, move_spot=False, cfg=cfg).fetch_frame(_at(session_day, 10, 32, cfg)))
    store.close()
    dog.tick(_at(session_day, 10, 33, cfg))
    assert "again" in notifier.sent[-1][1] and dog.alerting is False


def test_yesterday_snapshot_does_not_hide_a_silent_open(tmp_path, cfg, session_day):
    db = _store_with_snapshot(tmp_path, cfg, _at(session_day - timedelta(days=1), 15, 20, cfg))
    health = check(db, _at(session_day, 9, 40, cfg), cfg)
    assert not health.ok and "since the open" in health.reason
    assert not check(tmp_path / "missing.db", _at(session_day, 11, 0, cfg), cfg).ok
