from optionselling.charges import Charges, Slippage


def test_buy_and_sell_charges_match_the_2026_rates():
    c = Charges()
    # 1 lot of 65 at Rs 100: turnover 6,500
    fees = 20 + 6500 * 3553e-7 + 6500 * 10e-7
    buy = c.order(100, 65, buying=True)
    sell = c.order(100, 65, buying=False)
    assert abs(buy - (fees * 1.18 + 6500 * 0.00003)) < 1e-9
    assert abs(sell - (fees * 1.18 + 6500 * 0.0015)) < 1e-9
    assert sell > buy                       # STT on the sell side outweighs stamp duty on the buy side
    assert c.order(0, 65, buying=True) == 0.0


def test_round_trip_puts_each_tax_on_the_right_leg():
    c = Charges()
    long = c.round_trip(100, 150, 65, long=True)
    assert abs(long - (c.order(100, 65, True) + c.order(150, 65, False))) < 1e-12
    short = c.round_trip(100, 50, 65, long=False)
    assert abs(short - (c.order(100, 65, False) + c.order(50, 65, True))) < 1e-12


def test_slippage_floors_and_stop_orders_cost_more():
    s = Slippage()
    assert s.points(2.0) == s.cheap_floor
    assert s.points(40.0) == s.floor
    assert s.points(200.0) == 200.0 * s.limit_share
    assert s.points(200.0, stop=True) > s.points(200.0)
    assert s.fill(100.0, buying=True) > 100.0 > s.fill(100.0, buying=False)
    assert s.fill(0.3, buying=False) == 0.05
