"""The index list the laptop tools train on: Nifty and Bank Nifty unchanged, and the desk's selector indices with
their lots, strike steps and expiry rules (the same table as rust/crates/core/src/underlyings.rs)."""
from datetime import date, timedelta

from optionselling import underlyings as U


def sessions(a, b, holidays=()):
    d, out = a, []
    while d <= b:
        if d.weekday() < 5 and d not in holidays:
            out.append(d)
        d += timedelta(days=1)
    return out


def test_registry_and_aliases():
    assert set(U.ALL) == {"nifty", "banknifty", "sensex", "finnifty", "midcpnifty", "niftynxt50"}
    assert (U.NIFTY.lot, U.NIFTY.strike_step, U.BANKNIFTY.lot) == (65, 50.0, 30)
    assert (U.SENSEX.lot, U.SENSEX.strike_step, U.SENSEX.exchange) == (20, 100.0, "BSE")
    assert (U.FINNIFTY.lot, U.MIDCPNIFTY.strike_step, U.NIFTYNXT50.lot) == (60, 25.0, 25)
    assert U.get("Next 50") is U.NIFTYNXT50 and U.get("midcap-select") is U.MIDCPNIFTY and U.get("bank") is U.BANKNIFTY
    assert U.SENSEX.trained_dir.name == "sensex"


def test_sensex_weekly_thursday():
    days = sessions(date(2026, 12, 1), date(2027, 1, 29), {date(2026, 12, 25)})
    got = U.expiry_calendar(U.SENSEX, days, date(2026, 12, 17), date(2027, 1, 8), recorded=())
    assert got == [date(2026, 12, 17), date(2026, 12, 24), date(2026, 12, 31), date(2027, 1, 7)]


def test_nse_monthly_last_tuesday_moves_before_a_holiday():
    days = sessions(date(2026, 12, 1), date(2027, 3, 31), {date(2027, 2, 23)})
    got = U.expiry_calendar(U.FINNIFTY, days, date(2026, 12, 17), date(2027, 3, 31), recorded=())
    assert got == [date(2026, 12, 29), date(2027, 1, 26), date(2027, 2, 22), date(2027, 3, 30)]


def test_recorded_expiries_come_first():
    days = sessions(date(2026, 12, 1), date(2027, 1, 29))
    got = U.expiry_calendar(U.MIDCPNIFTY, days, date(2026, 12, 1), date(2027, 1, 31), recorded=[date(2026, 12, 28)])
    assert got == [date(2026, 12, 28), date(2027, 1, 26)]
