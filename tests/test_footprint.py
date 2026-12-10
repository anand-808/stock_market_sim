from datetime import date, datetime, timedelta

from optionselling.footprint import DEMO_CODE, FootprintBook, auto_row, classify, demo_book

T0 = datetime(2026, 12, 9, 9, 15)


def test_classify_quote_rule_then_tick_rule():
    assert classify(100.5, 100.0, 100.5, None, 0) == 1      # at the ask: buyer
    assert classify(100.0, 100.0, 100.5, None, 0) == -1     # at the bid: seller
    assert classify(100.4, 100.0, 100.5, None, 0) == 1      # above mid
    assert classify(100.25, 100.0, 100.5, 100.3, 0) == -1   # at mid: tick rule, down
    assert classify(100.0, None, None, 99.0, 0) == 1        # no quote: up tick
    assert classify(100.0, None, None, 100.0, -1) == -1     # unchanged: keeps the last side


def test_volume_is_the_change_in_cumulative_volume_at_the_last_price():
    book = FootprintBook()
    book.add_tick("X", T0, 100.0, 99.95, 100.05, 1000)                         # baseline only
    book.add_tick("X", T0 + timedelta(seconds=5), 100.05, 99.95, 100.05, 1300)  # 300 bought at the ask
    book.add_tick("X", T0 + timedelta(seconds=9), 99.95, 99.95, 100.05, 1500)   # 200 sold at the bid
    book.add_tick("X", T0 + timedelta(seconds=12), 99.95, 99.95, 100.05, 1500)  # no new volume
    v = book.view("X", tf=1, row=0.05)
    (c,) = v["candles"]
    by_price = {lv["p"]: (lv["sell"], lv["buy"]) for lv in c["levels"]}
    assert by_price[100.05] == (0, 300)
    assert by_price[99.95] == (200, 0)
    assert c["volume"] == 500 and c["delta"] == 100
    # The baseline tick traded before counting began, so the candle opens at the first counted trade.
    assert (c["o"], c["h"], c["l"], c["c"]) == (100.05, 100.05, 99.95, 99.95)


def test_cumulative_reset_starts_a_new_baseline():
    book = FootprintBook()
    book.add_tick("X", T0, 50.0, 49.9, 50.0, 5000)
    book.add_tick("X", T0 + timedelta(seconds=1), 50.0, 49.9, 50.0, 5100)
    book.add_tick("X", T0 + timedelta(seconds=2), 50.0, 49.9, 50.0, 40)   # new session count
    book.add_tick("X", T0 + timedelta(seconds=3), 50.0, 49.9, 50.0, 90)
    assert book.view("X", tf=1)["candles"][0]["volume"] == 150


def test_timeframes_merge_from_the_open_and_rows_group_prices():
    book = FootprintBook()
    cum = 0
    for m in range(10):
        for s, (px, side_buy) in enumerate([(200.0 + m, True), (199.5 + m, False)]):
            cum += 100
            bid, ask = (px - 0.05, px) if side_buy else (px, px + 0.05)
            book.add_tick("X", T0 + timedelta(minutes=m, seconds=s * 10), px, bid, ask, cum)
    v = book.view("X", tf=5, row=1)
    assert [c["t"][11:16] for c in v["candles"]] == ["09:15", "09:20"]
    first = v["candles"][0]
    assert all(round(lv["p"]) == lv["p"] for lv in first["levels"])
    assert first["volume"] == 1000 - 100   # first tick is the baseline


def test_diagonal_imbalance_and_stacks():
    book = FootprintBook()
    cum = 0
    # Buyers lift 10.00..10.15 heavily, sellers barely touch the rows below.
    for i, px in enumerate([9.95, 10.0, 10.05, 10.1, 10.15]):
        cum += 10
        book.add_tick("X", T0 + timedelta(seconds=i), px, px, px + 0.05, cum)        # small sell
        cum += 500
        book.add_tick("X", T0 + timedelta(seconds=i, milliseconds=500), px + 0.05, px, px + 0.05, cum)  # big buy
    c = book.view("X", tf=1, row=0.05, ratio=3)["candles"][0]
    buys = [lv["p"] for lv in c["levels"] if lv["bi"]]
    assert len(buys) >= 3
    assert any(s["side"] == "buy" for s in c["stacks"])
    assert c["delta"] > 0
    assert any("Stacked buy" in n["text"] for n in c["notes"])


def test_auto_row_fits_the_window():
    assert auto_row([100.0], [101.0]) == 0.1
    assert auto_row([24000.0] * 3, [24030.0, 24020.0, 24180.0]) in (2, 2.5)
    assert auto_row([], []) == 0.05


def test_demo_book_is_reproducible_and_readable():
    a = demo_book(date(2026, 12, 9), seed=3).view(DEMO_CODE, tf=5)
    b = demo_book(date(2026, 12, 9), seed=3).view(DEMO_CODE, tf=5)
    assert a == b
    assert len(a["candles"]) == 12
    assert all(c["notes"] for c in a["candles"])
    assert a["candles"][-1]["cum_delta"] == sum(c["delta"] for c in a["candles"])


def test_desk_records_live_ticks(tmp_path):
    from optionselling.webui import DeskState, handle_request

    state = DeskState(db_path=str(tmp_path / "desk.db"))
    for i, (px, vol) in enumerate([(120.0, 1000), (120.5, 1450), (120.0, 1600)]):
        state._on_live_tick({"id": "42", "ws_code": "NSE_FO:42", "symbol": "NIFTY 24000 CE", "ltp": px,
                             "bid": 120.0, "ask": 120.5, "volume": vol,
                             "ts": (T0 + timedelta(seconds=i)).isoformat()})
    status, body = handle_request(state, "GET", "/data/footprint?tf=1")
    assert status == 200
    assert body["code"] == "NSE_FO:42" and body["live"]
    assert body["candles"][0]["volume"] == 600
    status, demo = handle_request(state, "GET", "/data/footprint?code=DEMO&tf=15&row=auto")
    assert status == 200 and demo["candles"] and not demo["live"]
