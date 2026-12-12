from datetime import datetime

from optionselling.algo_risk import AlgoRiskBook, EventTime, RiskLimits, TradePlan, choose, event_block


def plan(**kw) -> TradePlan:
    base = dict(source="r", style="intraday", side=1, buying=True, premium=100.0, loss_per_unit=10.0,
                gain_per_unit=20.0, expected_r=0.2)
    base.update(kw)
    return TradePlan(**base)


NOW = datetime(2026, 12, 14, 10, 0)


def test_sizing_keeps_the_stop_loss_within_one_percent():
    book = AlgoRiskBook()
    assert book.lots(plan()) == 3                               # Rs 2,500 / (10 x 65) = 3.8 -> 3
    assert book.lots(plan(loss_per_unit=50.0)) == 0             # one lot would risk Rs 3,250
    assert book.lots(plan(premium=400.0, loss_per_unit=2.0)) == 2   # premium cap: 25% of 2.5L / (400 x 65)


def test_trade_counts_and_loss_limits():
    book = AlgoRiskBook()
    for _ in range(3):
        ok, why = book.check(plan(), NOW)
        assert ok, why
        book.opened(plan(), NOW)
        book.closed_trade("intraday", -100.0, NOW)
    ok, why = book.check(plan(), NOW)
    assert not ok and "3 trades today" in why
    assert book.check(plan(style="btst"), NOW)[0]                   # the BTST slot is separate
    assert not book.check(plan(style="swing"), NOW)[0]               # a multi-day trade counts in the 3
    book2 = AlgoRiskBook()
    book2.closed_trade("intraday", -7600.0, NOW)
    ok, why = book2.check(plan(), NOW)
    assert not ok and "daily loss" in why
    ok, _ = book2.check(plan(), datetime(2026, 12, 15, 10, 0))      # next day, same week: 6% not reached
    assert ok


def test_no_edge_or_poor_reward_means_no_trade():
    book = AlgoRiskBook(RiskLimits())
    assert not book.check(plan(expected_r=0.0), NOW)[0]
    assert not book.check(plan(gain_per_unit=12.0), NOW)[0]          # 1.2x reward
    assert not book.check(plan(gain_per_unit=19.0, buying=False, margin_per_lot=1000.0), NOW)[0]   # 1.9x, sold too
    assert not book.check(plan(gain_per_unit=0.0), NOW)[0]           # no target
    best, why = choose([plan(expected_r=-0.1), plan(source="good", expected_r=0.3)], book, NOW)
    assert best is not None and best.source == "good" and why[0][0] == "r"
    none, reasons = choose([plan(expected_r=-0.1)], book, NOW)
    assert none is None and reasons


def test_event_blackout_and_holding_through_an_event():
    lim = RiskLimits()
    rbi = [EventTime(datetime(2026, 12, 14, 10, 0), "RBI policy", 3)]
    assert "blackout" in event_block(rbi, datetime(2026, 12, 14, 9, 5), None, lim)       # 55 min before
    assert "blackout" in event_block(rbi, datetime(2026, 12, 14, 10, 25), None, lim)     # 25 min after
    assert event_block(rbi, datetime(2026, 12, 14, 10, 35), datetime(2026, 12, 14, 15, 15), lim) is None
    # a Fed decision at 00:30: an intraday trade is out by then, a BTST would be held through it
    fed = [EventTime(datetime(2026, 12, 15, 0, 30), "FOMC decision", 3)]
    assert event_block(fed, datetime(2026, 12, 14, 9, 20), datetime(2026, 12, 14, 15, 15), lim) is None
    assert "held through" in event_block(fed, datetime(2026, 12, 14, 9, 20), datetime(2026, 12, 15, 15, 15), lim)
    low = [EventTime(datetime(2026, 12, 14, 10, 0), "data release", 2)]
    assert event_block(low, datetime(2026, 12, 14, 9, 30), None, lim) is None              # high only by default
    assert event_block(low, datetime(2026, 12, 14, 9, 30), None, RiskLimits(event_min_importance=2))
    book = AlgoRiskBook()
    best, why = choose([plan(until=datetime(2026, 12, 14, 15, 15))], book, datetime(2026, 12, 14, 9, 30), rbi)
    assert best is None and "blackout" in why[0][1]
    best, _ = choose([plan(until=datetime(2026, 12, 14, 15, 15))], book, datetime(2026, 12, 14, 11, 0), rbi)
    assert best is not None


def test_one_of_each_open_together_and_one_multiday_at_a_time():
    book = AlgoRiskBook()
    sw = plan(style="swing", loss_per_unit=20.0, gain_per_unit=40.0)
    assert book.lots(sw) == 3                                       # 2% for multi-day: Rs 5,000 / (20 x 65)
    assert book.check(sw, NOW)[0]
    book.opened(sw, NOW)
    ok, why = book.check(sw, NOW)
    assert not ok and "multi-day" in why
    assert book.check(plan(), NOW)[0]                               # an intraday trade beside it
    book.opened(plan(), NOW)
    ok, why = book.check(plan(), NOW)
    assert not ok and "intraday position" in why
    assert book.check(plan(style="btst"), NOW)[0]                   # and the BTST
    book.closed_trade("swing", 500.0, NOW)
    assert book.check(sw, NOW)[0]                                   # the slot is free again (2 of 3 used)


def test_total_margin_of_open_positions():
    book = AlgoRiskBook()
    sold = plan(buying=False, margin_per_lot=130_000.0, loss_per_unit=5.0, gain_per_unit=10.0)
    assert book.lots(sold) == 1                                     # 60% of capital for one trade
    book.opened(sold, NOW)
    ok, why = book.check(plan(style="btst", buying=False, margin_per_lot=130_000.0, loss_per_unit=5.0,
                              gain_per_unit=10.0), NOW)
    assert not ok and "margin" in why
