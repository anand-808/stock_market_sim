"""Tests for Groww order execution, margin preview, order management, and DeskState /data/groww routes."""
from __future__ import annotations

import hashlib
import urllib.request
import json

import pytest

from optionselling.config import DEFAULT
from optionselling.groww import GrowwTrader, generate_checksum
from optionselling.webui import DeskState, make_server


SAMPLE_CSV = """exchange,exchange_token,trading_symbol,groww_symbol,name,instrument_type,segment,series,isin,underlying_symbol,underlying_exchange_token,expiry_date,strike_price,lot_size,tick_size,freeze_quantity,is_reserved,buy_allowed,sell_allowed
NSE,10001,NIFTY08DEC25750CE,NSE-NIFTY-08Dec26-25750-CE,NIFTY CE,CE,FNO,,,NIFTY,,2026-12-08,25750,75,0.05,1800,0,1,1
NSE,10002,NIFTY08DEC25750PE,NSE-NIFTY-08Dec26-25750-PE,NIFTY PE,PE,FNO,,,NIFTY,,2026-12-08,25750,75,0.05,1800,0,1,1
NSE,10003,NIFTY08DEC26050CE,NSE-NIFTY-08Dec26-26050-CE,NIFTY CE,CE,FNO,,,NIFTY,,2026-12-08,26050,75,0.05,1800,0,1,1
NSE,10004,NIFTY08DEC25450PE,NSE-NIFTY-08Dec26-25450-PE,NIFTY PE,PE,FNO,,,NIFTY,,2026-12-08,25450,75,0.05,1800,0,1,1
"""


def _mock_groww_transport(fail_buy: bool = False):
    calls: list[tuple[str, str, dict | list | None]] = []
    orders: list[dict] = []
    seq = [0]

    def http_request(method: str, url: str, *, headers=None, params=None, json_body=None, timeout=15.0):
        calls.append((method, url, json_body))
        if url.endswith("/token/api/access"):
            return 200, {"status": "SUCCESS", "payload": {"token": "groww-tok-exchanged"}}
        if url.endswith("/margins/detail/user"):
            return 200, {
                "status": "SUCCESS",
                "payload": {
                    "clear_cash": 125000.0,
                    "net_margin_used": 0.0,
                    "collateral_available": 20000.0,
                    "fno_margin_details": {"net_fno_margin_used": 0.0, "option_sell_balance_available": 125000.0},
                },
            }
        if url.endswith("/margins/detail/orders"):
            return 200, {"status": "SUCCESS", "payload": {"total_requirement": 91534.0}}
        if url.endswith("/order/create"):
            if fail_buy and json_body.get("transaction_type") == "BUY":
                return 400, {"status": "FAILURE", "error": {"message": "Insufficient funds for BUY wing"}}
            seq[0] += 1
            oid = f"GMK{seq[0]:06d}"
            rec = dict(json_body, groww_order_id=oid, order_status="OPEN", filled_quantity=0)
            orders.append(rec)
            return 200, {"status": "SUCCESS", "payload": {"groww_order_id": oid, "order_status": "OPEN"}}
        if url.endswith("/order/modify"):
            for o in orders:
                if o["groww_order_id"] == json_body["groww_order_id"]:
                    if "price" in json_body:
                        o["price"] = json_body["price"]
                    if "quantity" in json_body:
                        o["quantity"] = json_body["quantity"]
            return 200, {"status": "SUCCESS", "payload": {"groww_order_id": json_body["groww_order_id"], "order_status": "OPEN"}}
        if url.endswith("/order/cancel"):
            for o in orders:
                if o["groww_order_id"] == json_body["groww_order_id"]:
                    o["order_status"] = "CANCELLED"
            return 200, {"status": "SUCCESS", "payload": {"groww_order_id": json_body["groww_order_id"], "order_status": "CANCELLED"}}
        if url.endswith("/order/list"):
            return 200, {"status": "SUCCESS", "payload": orders}
        if url.endswith("/positions/user"):
            return 200, {
                "status": "SUCCESS",
                "payload": [
                    {"trading_symbol": "NIFTY08DEC25750CE", "product": "NRML", "segment": "FNO", "exchange": "NSE", "quantity": -75, "realised_pnl": 450.0}
                ],
            }
        if url.endswith("/holdings/user"):
            return 200, {"status": "SUCCESS", "payload": [{"trading_symbol": "INFY", "quantity": 10, "average_price": 1500.0}]}
        return 404, {"status": "FAILURE", "message": "not found"}

    return http_request, calls, orders


def test_checksum_and_token_exchange(tmp_path):
    assert generate_checksum("sec", "1700000000") == hashlib.sha256(b"sec1700000000").hexdigest()
    http_req, calls, _ = _mock_groww_transport()
    trader = GrowwTrader(
        api_key="key-1",
        api_secret="sec-1",
        cache_dir=tmp_path / "inst",
        http_request=http_req,
        http_get_text=lambda _url: SAMPLE_CSV,
    )
    assert trader.token_status() == "active"
    assert trader._access_token == "groww-tok-exchanged"
    assert calls[0][1].endswith("/token/api/access")


def test_basket_buy_first_and_abort_before_sell_on_buy_failure(tmp_path):
    # Legs supplied SELL-first; GrowwTrader must reorder BUY hedge wings before SELL legs.
    legs = [
        {"side": "inverse", "kind": "U", "strike": 25750, "expiry": "2026-12-08", "units": 1, "entry": 155.0},
        {"side": "inverse", "kind": "L", "strike": 25750, "expiry": "2026-12-08", "units": 1, "entry": 156.45},
        {"side": "direct", "kind": "U", "strike": 26050, "expiry": "2026-12-08", "units": 1, "entry": 46.6},
        {"side": "direct", "kind": "L", "strike": 25450, "expiry": "2026-12-08", "units": 1, "entry": 54.25},
    ]

    http_req, calls, orders = _mock_groww_transport(fail_buy=False)
    trader = GrowwTrader(
        access_token="tok-live",
        cache_dir=tmp_path / "inst1",
        http_request=http_req,
        http_get_text=lambda _url: SAMPLE_CSV,
    )
    res = trader.place_basket(legs, product="NRML", order_type="MARKET")
    assert res["ok"] is True and res["placed_count"] == 4
    create_txns = [body["transaction_type"] for _, url, body in calls if url.endswith("/order/create")]
    assert create_txns == ["BUY", "BUY", "SELL", "SELL"]
    assert orders[0]["trading_symbol"] == "NIFTY08DEC26050CE"
    assert orders[2]["trading_symbol"] == "NIFTY08DEC25750CE"

    # If a BUY leg fails, ZERO SELL legs should be sent.
    http_fail, calls_fail, _ = _mock_groww_transport(fail_buy=True)
    trader_fail = GrowwTrader(
        access_token="tok-live",
        cache_dir=tmp_path / "inst2",
        http_request=http_fail,
        http_get_text=lambda _url: SAMPLE_CSV,
    )
    aborted = trader_fail.place_basket(legs, product="NRML", order_type="MARKET")
    assert aborted["ok"] is False and aborted["aborted_before_sell"] is True
    assert not any(
        body.get("transaction_type") == "SELL"
        for _, url, body in calls_fail
        if url.endswith("/order/create")
    )


def test_desk_groww_endpoints_leave_market_data_independent(tmp_path):
    http_req, _, _ = _mock_groww_transport()
    server = make_server(
        DEFAULT,
        "127.0.0.1",
        0,
        str(tmp_path / "desk.db"),
        groww_factory=lambda **kw: GrowwTrader(http_request=http_req, http_get_text=lambda _u: SAMPLE_CSV, **kw),
        live_orders=True,
    )
    state = server.desk_state
    port = server.server_port
    import threading
    t = threading.Thread(target=server.serve_forever, daemon=True)
    t.start()
    try:
        # Connect Groww -> market data broker remains indstocks!
        req = urllib.request.Request(
            f"http://127.0.0.1:{port}/data/groww",
            data=json.dumps({"action": "connect", "access_token": "tok-groww"}).encode("utf-8"),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with urllib.request.urlopen(req, timeout=5) as resp:
            snap = json.loads(resp.read().decode("utf-8"))
        assert snap["status"]["connected"] is True
        assert snap["margin"]["clear_cash"] == 125000.0
        assert state.broker_name == "indstocks"

        # Preview margin + place basket + modify + cancel + square off via HTTP.
        legs = [
            {"side": "inverse", "kind": "U", "strike": 25750, "expiry": "2026-12-08", "units": 1, "entry": 155.0},
            {"side": "direct", "kind": "U", "strike": 26050, "expiry": "2026-12-08", "units": 1, "entry": 46.6},
        ]
        prev_req = urllib.request.Request(
            f"http://127.0.0.1:{port}/data/groww",
            data=json.dumps({"action": "preview_basket", "legs": legs}).encode("utf-8"),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with urllib.request.urlopen(prev_req, timeout=5) as resp:
            prev = json.loads(resp.read().decode("utf-8"))
        assert [o["transaction_type"] for o in prev["orders"]] == ["BUY", "SELL"]
        assert prev["required_margin"]["total_requirement"] == 91534.0
        assert prev["margin_summary"]["sufficient"] is True
        assert prev["margin_summary"]["available_amount"] == 125000.0
        assert prev["margin_summary"]["required_amount"] == 91534.0
        assert prev["margin_summary"]["surplus"] == pytest.approx(33466.0)

        place_req = urllib.request.Request(
            f"http://127.0.0.1:{port}/data/groww",
            data=json.dumps({"action": "place_basket", "confirm": True, "legs": legs}).encode("utf-8"),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with urllib.request.urlopen(place_req, timeout=5) as resp:
            placed = json.loads(resp.read().decode("utf-8"))
        assert placed["execution"]["ok"] is True and len(placed["orders"]) == 2
        oid = placed["orders"][0]["groww_order_id"]

        cancel_req = urllib.request.Request(
            f"http://127.0.0.1:{port}/data/groww",
            data=json.dumps({"action": "cancel_order", "confirm": True, "groww_order_id": oid}).encode("utf-8"),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with urllib.request.urlopen(cancel_req, timeout=5) as resp:
            cancelled = json.loads(resp.read().decode("utf-8"))
        assert any(o["groww_order_id"] == oid and o["order_status"] == "CANCELLED" for o in cancelled["orders"])
    finally:
        server.shutdown()
        server.server_close()
        state.close()


def test_margin_summary_blocks_when_funds_insufficient(tmp_path):
    base_req, _, _ = _mock_groww_transport()

    def low_balance_req(method, url, **kw):
        if url.endswith("/margins/detail/user"):
            return 200, {
                "status": "SUCCESS",
                "payload": {
                    "clear_cash": 10000.0,
                    "fno_margin_details": {"option_sell_balance_available": 10000.0},
                },
            }
        return base_req(method, url, **kw)

    trader = GrowwTrader(
        access_token="tok-low",
        cache_dir=tmp_path / "inst",
        http_request=low_balance_req,
        http_get_text=lambda _u: SAMPLE_CSV,
    )
    prev = trader.preview_basket([
        {"side": "inverse", "kind": "U", "strike": 25750, "expiry": "2026-12-08", "units": 1, "entry": 155.0},
        {"side": "direct", "kind": "U", "strike": 26050, "expiry": "2026-12-08", "units": 1, "entry": 46.6},
    ])
    ms = prev["margin_summary"]
    assert ms["sufficient"] is False
    assert ms["available_amount"] == 10000.0
    assert ms["required_amount"] == 91534.0
    assert ms["shortfall"] == pytest.approx(81534.0)
    assert "Insufficient Groww funds" in ms["reason"]


def test_real_orders_off_by_default_and_need_confirming(tmp_path):
    from optionselling.webui import ORDER_ACTIONS, LiveOrdersDisabled

    http_req, calls, _ = _mock_groww_transport()
    def factory(**kw):
        return GrowwTrader(http_request=http_req, http_get_text=lambda _u: SAMPLE_CSV, **kw)

    legs = [{"side": "direct", "kind": "U", "strike": 26050, "expiry": "2026-12-08", "units": 1, "entry": 46.6}]

    off = DeskState(DEFAULT, str(tmp_path / "off.db"), groww_factory=factory)
    try:
        off.groww_action({"action": "connect", "access_token": "tok-groww"})
        assert off.groww_status()["status"]["live_orders"] is False
        for action in sorted(ORDER_ACTIONS):
            with pytest.raises(LiveOrdersDisabled, match="Real orders are off"):
                off.groww_action({"action": action, "confirm": True, "legs": legs, "groww_order_id": "X",
                                  "trading_symbol": "NIFTY", "quantity": 75})
        # Reading the account and the margin preview still work.
        assert off.groww_action({"action": "preview_basket", "legs": legs})["orders"]
    finally:
        off.close()
    assert not any(url.endswith(("/order/create", "/order/modify", "/order/cancel")) for _, url, _ in calls)

    on = DeskState(DEFAULT, str(tmp_path / "on.db"), groww_factory=factory, live_orders=True)
    try:
        on.groww_action({"action": "connect", "access_token": "tok-groww"})
        with pytest.raises(LiveOrdersDisabled, match="not confirmed"):
            on.groww_action({"action": "place_basket", "legs": legs})
        assert not any(url.endswith(("/order/create", "/order/modify", "/order/cancel")) for _, url, _ in calls)
        assert on.groww_action({"action": "place_basket", "confirm": True, "legs": legs})["execution"]["ok"] is True
    finally:
        on.close()


def test_broker_settings_kept_outside_the_project(tmp_path, monkeypatch):
    from optionselling.private_files import SECRETS_DIR_ENV, broker_file
    private = tmp_path / "private"
    monkeypatch.setenv(SECRETS_DIR_ENV, str(private))
    project_data = tmp_path / "project" / "data"
    project_data.mkdir(parents=True)
    legacy = project_data / "desk.broker.json"
    legacy.write_text(json.dumps({"broker": "indstocks", "credentials": {"token": "old"}}), encoding="utf-8")

    target = broker_file(project_data / "desk.db", "broker")
    assert target == private / "brokers" / "desk.broker.json"
    assert not legacy.exists() and json.loads(target.read_text())["credentials"]["token"] == "old"
    assert broker_file(":memory:", "broker") is None

    http_req, _, _ = _mock_groww_transport()
    state = DeskState(DEFAULT, str(project_data / "desk.db"),
                      groww_factory=lambda **kw: GrowwTrader(http_request=http_req, http_get_text=lambda _u: SAMPLE_CSV, **kw))
    try:
        state.groww_action({"action": "connect", "access_token": "tok-groww"})
    finally:
        state.close()
    assert (private / "brokers" / "desk.groww.json").exists()
    assert not list(project_data.glob("*.json"))
