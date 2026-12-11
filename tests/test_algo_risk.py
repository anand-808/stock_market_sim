from datetime import datetime

from optionselling.algo_risk import AlgoRiskBook, RiskLimits, TradePlan, choose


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
    assert not ok and "3 intraday" in why
    assert book.check(plan(style="btst"), NOW)[0]                   # the BTST slot is separate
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
    best, why = choose([plan(expected_r=-0.1), plan(source="good", expected_r=0.3)], book, NOW)
    assert best is not None and best.source == "good" and why[0][0] == "r"
    none, reasons = choose([plan(expected_r=-0.1)], book, NOW)
    assert none is None and reasons
