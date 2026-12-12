"""Expired option minutes: which days can be completed now, the per-day files and their index."""
import gzip
from datetime import date

from optionselling.option_fetch import complete_days, day_index, fetch_missing, write_day


class FakeHist:
    def __init__(self, expiries):
        self.expiries = expiries
        self.asked = []

    def _json(self, path, params):
        lo, hi = date.fromisoformat(params["expiry_from"]), date.fromisoformat(params["expiry_to"])
        return {"data": [e.isoformat() for e in self.expiries if lo <= e <= hi]}

    def contracts(self, expiry, today):
        return {(k, kind): f"N{expiry:%m%d}{int(k)}{kind}" for k in (24000.0, 24500.0, 25000.0, 26500.0)
                for kind in ("U", "L")}

    def expired_candles(self, symbols, day, interval):
        self.asked.append((day, sorted(symbols)))
        return {s: [{"ts": 1, "o": 10, "h": 11, "l": 9, "c": 10.5, "v": 5}] for s in symbols}


def test_a_day_waits_until_its_expiries_have_expired():
    expired = [date(2025, 4, 3), date(2025, 4, 9)]
    ranges = [(date(2025, 4, 1), 24400.0, 24600.0), (date(2025, 4, 7), 24400.0, 24600.0)]
    todo = complete_days(ranges, expired, have={})
    assert [(d, p) for d, _, _, p in todo] == [(date(2025, 4, 1), expired)]          # 7 Apr has one expired
    assert complete_days(ranges, expired, have={date(2025, 4, 1): 2}) == []
    assert len(complete_days(ranges, expired, have={date(2025, 4, 1): 1})) == 1       # written short: again


def test_fetch_writes_complete_days_and_the_index(tmp_path):
    hist = FakeHist([date(2025, 4, 3), date(2025, 4, 9), date(2025, 4, 17)])
    ranges = [(date(2025, 4, 1), 24400.0, 24600.0), (date(2025, 4, 7), 24400.0, 24600.0),
              (date(2025, 4, 15), 24400.0, 24600.0)]
    res = fetch_missing(hist, ranges, tmp_path, today=date(2025, 4, 18), limit=1, sleep=lambda s: None)
    assert res == {"days": 1, "candles": 12, "waiting": 1, "stored": 1}     # 3 strikes in range x 2 kinds x 2 expiries
    assert hist.asked[0][1][0] == "N040324000L" and len(hist.asked[0][1]) == 6        # 26500 is beyond the pad
    res = fetch_missing(hist, ranges, tmp_path, today=date(2025, 4, 18), sleep=lambda s: None)
    assert res["days"] == 1 and res["stored"] == 2                                     # 15 Apr: one expiry left
    assert day_index(tmp_path) == {date(2025, 4, 1): 2, date(2025, 4, 7): 2}
    with gzip.open(tmp_path / "2025-04-07.csv.gz", "rt") as fh:
        assert fh.readline().strip() == "expiry,strike,kind,ts,open,high,low,close,volume"


def test_old_files_join_the_index(tmp_path):
    write_day(tmp_path / "2025-03-24.csv.gz", [("2025-03-27", 23000.0, "U", 1, 1, 1, 1, 1, 0)])
    assert day_index(tmp_path) == {date(2025, 3, 24): 1}
    assert (tmp_path / "index.json").exists()
