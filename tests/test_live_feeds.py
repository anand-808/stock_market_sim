import json
from datetime import date, datetime, timedelta

import pytest

from optionselling.clock import market_zone
from optionselling.feeds import (
    IndstocksFeed,
    TokenExpiredError,
    available_brokers,
    create_broker_feed,
    next_daily_reset,
    parse_ws_message,
)
from optionselling.model import Kind
from optionselling.webui import DeskState


class _FakeResp:
    def __init__(self, status_code=200, text="", json_data=None):
        self.status_code = status_code
        self._text = text
        self._json = json_data

    @property
    def text(self):
        return self._text if self._text else json.dumps(self._json or {})

    def json(self):
        return self._json if self._json is not None else json.loads(self._text)


def _next_week() -> str:
    """An expiry still ahead whenever the test runs (the desk-state tests read the real clock)."""
    return (date.today() + timedelta(days=7)).isoformat()


def _sample_http(exp_iso="2026-12-10"):
    index_csv = "EXCH,SEGMENT,SECURITY_ID\nNSE,NIFTY 50,40000001\nNSE,India VIX,40000107\n"
    equity_csv = (
        "EXCH,SEGMENT,SECURITY_ID,TRADING_SYMBOL,SYMBOL_NAME\n"
        "NSE,E,2885,RELIANCE,RELIANCE INDUSTRIES LTD\n"
        "NSE,E,11536,TCS,TATA CONSULTANCY SERVICES LTD\n"
    )
    fno_csv_lines = [
        "EXCH,SEGMENT,SECURITY_ID,INSTRUMENT_NAME,EXPIRY_CODE,TRADING_SYMBOL,STRIKE_PRICE,OPTION_TYPE",
    ]
    strikes_dict = {}
    sid = 50000
    for i in range(-6, 7):
        strike = 24000 + i * 50
        ce_id = str(sid)
        pe_id = str(sid + 1)
        sid += 2
        fno_csv_lines.append(f"NSE,D,{ce_id},OPTIDX,{exp_iso},NIFTY-{exp_iso}-{strike}-CE,{strike},CE")
        fno_csv_lines.append(f"NSE,D,{pe_id},OPTIDX,{exp_iso},NIFTY-{exp_iso}-{strike}-PE,{strike},PE")
        strikes_dict[str(strike)] = {
            "ce": {"security_id": ce_id, "last_price": max(5.0, 24050 - strike + 60), "top_bid_price": 59.0, "top_ask_price": 61.0, "oi": 100000, "volume": 50000, "iv": 13.5},
            "pe": {"security_id": pe_id, "last_price": max(5.0, strike - 24050 + 60), "top_bid_price": 59.0, "top_ask_price": 61.0, "oi": 120000, "volume": 45000, "iv": 14.0},
        }
    fno_csv = "\n".join(fno_csv_lines) + "\n"

    def http_get(url, headers=None, params=None, timeout=20):
        if url.endswith("/market/instruments"):
            src = (params or {}).get("source")
            if src == "index":
                return _FakeResp(200, text=index_csv)
            if src == "equity":
                return _FakeResp(200, text=equity_csv)
            if src == "fno":
                return _FakeResp(200, text=fno_csv)
        if url.endswith("/market/option-chain"):
            return _FakeResp(200, json_data={
                "status": "success",
                "data": {
                    "underlying_ltp": 24050.0,
                    "expiry": exp_iso,
                    "strikes": strikes_dict,
                }
            })
        if url.endswith("/market/quotes/ltp"):
            return _FakeResp(200, json_data={"status": "success", "data": {"NIDX_40000107": {"live_price": 15.4}}})
        if url.endswith("/market/quotes/full"):
            code = (params or {}).get("scrip-codes", "")
            return _FakeResp(200, json_data={
                "data": {
                    code: {
                        "live_price": 2955.5,
                        "prev_close": 2920.0,
                        "bid_price": 2955.0,
                        "ask_price": 2956.0,
                        "volume": 123456,
                    }
                }
            })
        return _FakeResp(404, text="not found")

    return http_get


def test_indstocks_daily_token_expiry(tmp_path, cfg):
    zone = market_zone(cfg)
    before_reset = datetime(2026, 12, 4, 6, 15, tzinfo=zone)
    assert next_daily_reset(before_reset, cfg=cfg) == datetime(2026, 12, 4, 7, 0, tzinfo=zone)

    issued = datetime(2026, 12, 4, 10, 30, tzinfo=zone)
    assert next_daily_reset(issued, cfg=cfg) == datetime(2026, 12, 5, 7, 0, tzinfo=zone)

    feed = IndstocksFeed(
        token="tok-123456",
        token_set_at=issued,
        cache_dir=tmp_path,
        cfg=cfg,
        http_get=_sample_http(),
        auto_stream=False,
    )
    assert feed.token_status(issued + timedelta(hours=2)) == "active"
    next_morning = datetime(2026, 12, 5, 7, 0, tzinfo=zone)
    assert feed.token_status(next_morning) == "expired"
    with pytest.raises(TokenExpiredError):
        feed.fetch_frame(next_morning)


def test_indstocks_401_marks_token_expired(tmp_path, cfg):
    def unauthorized(url, headers=None, params=None, timeout=20):
        return _FakeResp(401, text="expired")

    feed = IndstocksFeed(
        token="bad-token",
        cache_dir=tmp_path,
        cfg=cfg,
        http_get=unauthorized,
        auto_stream=False,
    )
    with pytest.raises(TokenExpiredError):
        feed.ensure_instruments()
    assert feed.status()["token_status"] == "expired"


def test_indstocks_search_quote_and_ws_overlay(tmp_path, cfg, monkeypatch):
    zone = market_zone(cfg)
    now = datetime(2026, 12, 4, 10, 30, tzinfo=zone)
    # The token is issued "today"; pin the feed's clock so the daily token expiry does not depend on the trade date.
    monkeypatch.setattr("optionselling.feeds.now_local", lambda cfg=None: now)
    ticks_seen = []
    feed = IndstocksFeed(
        token="valid-token-xyz",
        token_set_at=now,
        cache_dir=tmp_path,
        cfg=cfg,
        http_get=_sample_http("2026-12-10"),
        on_tick=ticks_seen.append,
        auto_stream=False,
    )

    eq_hits = feed.search_instruments("RELIANCE")
    assert eq_hits and eq_hits[0]["symbol"] == "RELIANCE" and eq_hits[0]["ws_code"] == "NSE:2885"

    idx_hits = feed.search_instruments("NIFTY 50")
    assert idx_hits and idx_hits[0]["ws_code"] == "NIDX:40000001"

    opt_hits = feed.search_instruments("NIFTY 24000 CE")
    assert opt_hits and opt_hits[0]["strike"] == 24000.0 and opt_hits[0]["option_type"] == "CE"

    quote = feed.fetch_quote(eq_hits[0])
    assert quote["ltp"] == pytest.approx(2955.5)
    assert quote["change"] == pytest.approx(35.5)

    # Double-encoded JSON WebSocket tick (real Indstocks mode=quote uses data.close + data.prev_close).
    raw_rel = json.dumps(json.dumps({"instrument": "2885", "timestamp": 1796361000000, "data": {"close": 2962.0, "prev_close": 2920.0}}))
    assert parse_ws_message(raw_rel)["instrument"] == "2885"
    feed._handle_ws_raw(raw_rel)
    assert len(ticks_seen) == 1
    assert feed.fetch_quote(eq_hits[0])["ltp"] == pytest.approx(2962.0)

    ce_id = opt_hits[0]["id"]
    feed._handle_ws_raw(json.dumps({"instrument": "40000001", "data": {"close": 24088.0, "prev_close": 24000.0}}))
    feed._handle_ws_raw(json.dumps({"instrument": "40000107", "data": {"close": 15.65}}))
    feed._handle_ws_raw(json.dumps({"instrument": ce_id, "data": {"close": 148.25, "bid": 148.0, "ask": 148.5}}))

    from datetime import date
    frame = feed.fetch_frame(now)
    assert frame.spot == pytest.approx(24088.0)
    assert frame.vix == pytest.approx(15.65)
    ce_row = frame.lookup(date.fromisoformat(opt_hits[0]["expiry"]), 24000.0, Kind.UPPER)
    assert ce_row is not None and ce_row.ltp == pytest.approx(148.25)
    assert ce_row.iv == pytest.approx(0.135)  # normalized from 13.5%


def test_broker_registry_and_desk_state_live_mode(tmp_path, cfg):
    brokers = {b["key"]: b for b in available_brokers()}
    assert {"indstocks", "kite", "groww"} <= set(brokers)
    assert brokers["indstocks"]["implemented"] is True

    def factory(broker, credentials=None, cfg=cfg, **kwargs):
        if broker == "indstocks":
            return IndstocksFeed(
                token=(credentials or {}).get("token", ""),
                cache_dir=tmp_path / "inst",
                cfg=cfg,
                http_get=_sample_http(_next_week()),
                auto_stream=False,
                **kwargs,
            )
        return create_broker_feed(broker, credentials=credentials, cfg=cfg)

    state = DeskState(cfg, str(tmp_path / "desk.db"), seed=5, feed_factory=factory)
    try:
        missing = state.view({"source": {"mode": "live"}})
        assert missing["mode"] == "live" and missing["live_ready"] is False and missing["needs_token"] is True

        res = state.configure_broker({"action": "connect", "broker": "indstocks", "credentials": {"token": "live-tok-999"}})
        assert res["status"]["token_status"] == "active"

        live = state.view({"source": {"mode": "live"}})
        assert live["mode"] == "live" and live["live_ready"] is True
        assert live["spot"] == pytest.approx(24050.0)

        hits = state.search("TCS")["results"]
        assert hits and hits[0]["symbol"] == "TCS"
        watched = state.watch_action({"action": "add", "instrument": hits[0]})["watched"]
        assert len(watched) == 1 and watched[0]["ltp"] == pytest.approx(2955.5)

        # Simulate live WS tick pushing updated price to watched item.
        state.live_feed._handle_ws_raw(json.dumps({"instrument": "11536", "data": {"ltp": 2970.0}}))
        snap = state.stream_snapshot()
        assert snap["watched"][0]["ltp"] == pytest.approx(2970.0)

        # Switch broker to Kite (unwired SDK) cleanly.
        kite_st = state.configure_broker({"action": "connect", "broker": "kite", "credentials": {}})
        assert kite_st["broker"] == "kite" and kite_st["status"]["implemented"] is False
    finally:
        state.close()


def test_desk_state_synthetic_search_and_watch(tmp_path, cfg):
    state = DeskState(cfg, str(tmp_path / "desk.db"), seed=7)
    try:
        res = state.search("NIFTY")
        assert res["source"] == "synthetic" and len(res["results"]) > 0
        opt = next(r for r in res["results"] if r["instrument_type"] == "OPT")
        added = state.watch_action({"action": "add", "instrument": opt})
        assert len(added["watched"]) == 1 and added["watched"][0]["ltp"] > 0
        removed = state.watch_action({"action": "remove", "ws_code": opt["ws_code"]})
        assert removed["watched"] == []
    finally:
        state.close()


def test_live_picker_evaluator_and_simlab_whatif_exit_undo(tmp_path, cfg):
    def factory(broker, credentials=None, cfg=cfg, **kwargs):
        if broker == "indstocks":
            return IndstocksFeed(
                token=(credentials or {}).get("token", ""),
                cache_dir=tmp_path / "inst",
                cfg=cfg,
                http_get=_sample_http(_next_week()),
                auto_stream=False,
                **kwargs,
            )
        return create_broker_feed(broker, credentials=credentials, cfg=cfg)

    state = DeskState(cfg, str(tmp_path / "desk.db"), seed=5, feed_factory=factory)
    try:
        state.configure_broker({"action": "connect", "broker": "indstocks", "credentials": {"token": "tok-123"}})
        live = state.view({
            "source": {"mode": "live"},
            "evaluate": {"key": "short_straddle"},
            "picker": {"rank": False},
        })
        assert live["live_ready"] is True
        assert live["picks"] is not None and live["evaluation"] is not None
        assert live["bars_source"] == "calibrated_fallback"

        straddle = next(s for s in live["strategies"] if s["key"] == "short_straddle")
        sim = state.simlab_action({
            "action": "execute",
            "title": straddle["title"],
            "legs": straddle["legs"],
            "source_mode": "live",
        })
        assert len(sim["positions"]) == 1
        pos = sim["positions"][0]
        assert len(pos["legs"]) == 2
        ce_leg = next(l for l in pos["legs"] if l["option_type"] == "CE")
        pe_leg = next(l for l in pos["legs"] if l["option_type"] == "PE")
        assert ce_leg["action"] == "SELL" and pe_leg["action"] == "SELL"

        # Move Nifty spot up +250 pts: short CE loses (mark rises), short PE gains (mark falls), SL auto-exits.
        moved = state.simlab_action({"action": "set_market", "spot": sim["base_spot"] + 250.0})
        ce_after = next(l for l in moved["positions"][0]["legs"] if l["leg_id"] == ce_leg["leg_id"])
        pe_after = next(l for l in moved["positions"][0]["legs"] if l["leg_id"] == pe_leg["leg_id"])
        assert ce_after["mark"] > ce_leg["entry"]
        assert pe_after["mark"] < pe_leg["entry"]
        assert moved["has_open"] is False and moved["positions"][0]["level_status"] == "sl_hit"

        # Undo that SL auto-exit -> position reopens and pauses auto-exit until reset back inside levels.
        undone_sl = state.simlab_action({"action": "undo_exit"})
        assert undone_sl["has_open"] is True and undone_sl["positions"][0]["auto_exit_armed"] is False

        # Move spot back to +50 pts (inside SL/Target): auto-exit re-arms and single-leg exit/undo works.
        state.simlab_action({"action": "set_market", "spot": sim["base_spot"] + 50.0})
        exited = state.simlab_action({"action": "exit_leg", "trade_id": pos["trade_id"], "leg_id": ce_leg["leg_id"]})
        assert exited["has_exited"] is True and exited["has_open"] is True and exited["can_undo"] is True
        assert exited["realized_pnl"] != 0.0

        # Undo that leg exit -> back to open, realized P and L returns to 0.
        undone = state.simlab_action({"action": "undo_exit"})
        assert undone["has_exited"] is False and undone["realized_pnl"] == pytest.approx(0.0)

        # Exit all, then undo all exits.
        all_out = state.simlab_action({"action": "exit_all"})
        assert all_out["has_open"] is False and all_out["has_exited"] is True
        reopened = state.simlab_action({"action": "undo_all_exits"})
        assert reopened["has_open"] is True and reopened["has_exited"] is False

        # Enable Live market monitoring: manual set_market is blocked, live ticks trail SL & trigger target.
        live_sim = state.simlab_action({"action": "set_live_mode", "live_mode": True})
        assert live_sim["live_mode"] is True
        with pytest.raises(ValueError, match="uncheck Live market"):
            state.simlab_action({"action": "set_market", "spot": 24500.0})

        # Simulate live option ticks dropping option prices (profit for short straddle):
        # First reach ~60% of target -> SL trails to breakeven (0.0), then hit target -> auto-exit.
        ce_contract = state.live_feed.search_instruments(f"NIFTY {int(ce_leg['strike'])} CE")[0]
        pe_contract = state.live_feed.search_instruments(f"NIFTY {int(pe_leg['strike'])} PE")[0]
        state.live_feed._handle_ws_raw(json.dumps({"instrument": ce_contract["id"], "data": {"close": ce_leg["entry"] * 0.65}}))
        state.live_feed._handle_ws_raw(json.dumps({"instrument": pe_contract["id"], "data": {"close": pe_leg["entry"] * 0.65}}))
        snap_mid = state.stream_snapshot()["simlab"]
        assert snap_mid["positions"][0]["sl_gd"] >= 0.0  # trailed to cost

        state.live_feed._handle_ws_raw(json.dumps({"instrument": ce_contract["id"], "data": {"close": ce_leg["entry"] * 0.2}}))
        state.live_feed._handle_ws_raw(json.dumps({"instrument": pe_contract["id"], "data": {"close": pe_leg["entry"] * 0.2}}))
        snap_hit = state.stream_snapshot()["simlab"]
        assert snap_hit["has_open"] is False and snap_hit["positions"][0]["level_status"] == "target_hit"

        # Uncheck Live market -> manual Nifty edits work again.
        state.simlab_action({"action": "undo_all_exits"})
        manual_sim = state.simlab_action({"action": "set_live_mode", "live_mode": False})
        assert manual_sim["live_mode"] is False
        edited = state.simlab_action({"action": "set_market", "spot": 24300.0})
        assert edited["sim_spot"] == pytest.approx(24300.0)
    finally:
        state.close()


def test_basket_max_profit_loss_sl_target_and_gtt_orders(tmp_path, cfg):
    state = DeskState(cfg, str(tmp_path / "desk.db"), seed=7)
    try:
        view = state.view({"source": {"mode": "synthetic", "action": "none"}})
        iron_condor = next(s for s in view["strategies"] if s["key"] == "iron_condor")
        assert len(iron_condor["legs"]) == 4

        preview = state.simlab_action({
            "action": "preview_basket",
            "legs": iron_condor["legs"],
            "sl_multiple": 1.0,
            "target_fraction": 0.5,
        })
        assert preview["max_profit"] == pytest.approx(iron_condor["max_profit"], abs=1.0)
        assert preview["max_loss"] == pytest.approx(iron_condor["max_loss"], abs=1.0)
        assert preview["sl_gd"] == pytest.approx(iron_condor["exit"]["sl_gd"], abs=1.0)
        assert preview["target_gd"] == pytest.approx(iron_condor["exit"]["target_gd"], abs=1.0)
        assert iron_condor["margin"]["gross_exposure"] > 0
        assert iron_condor["margin"]["buy_premium"] > 0
        assert iron_condor["margin"]["broker_total"] > iron_condor["margin"]["total"]
        assert preview["margin_required"] == pytest.approx(iron_condor["margin"]["broker_total"], rel=0.05)
        assert preview["margin_required"] > 40_000

        sim = state.simlab_action({
            "action": "execute",
            "title": iron_condor["title"],
            "legs": iron_condor["legs"],
            "sl_multiple": 1.0,
            "target_fraction": 0.5,
        })
        p = sim["positions"][0]
        assert p["max_profit"] == pytest.approx(iron_condor["max_profit"], abs=1.0)
        assert p["max_loss"] == pytest.approx(iron_condor["max_loss"], abs=1.0)
        assert p["sl_gd"] == pytest.approx(iron_condor["exit"]["sl_gd"], abs=1.0)
        assert p["target_gd"] == pytest.approx(iron_condor["exit"]["target_gd"], abs=1.0)
        assert p["margin_required"] == pytest.approx(preview["margin_required"], rel=0.05)
        assert sim["margin_required"] == pytest.approx(p["margin_required"], abs=1.0)

        # Place a GTT order with custom SL & Target (overriding default).
        trig_spot = round(sim["base_spot"] + 250.0, 2)
        gtt_res = state.simlab_action({
            "action": "place_gtt",
            "title": "Breakout Iron condor",
            "trigger_type": "spot_above",
            "trigger_value": trig_spot,
            "legs": iron_condor["legs"],
            "sl_gd": -2500.0,
            "target_gd": 6000.0,
        })
        gtt = gtt_res["gtts"][0]
        assert gtt["status"] == "pending"

        # Cancel & re-arm GTT.
        cancelled = state.simlab_action({"action": "cancel_gtt", "gtt_id": gtt["gtt_id"]})
        assert cancelled["gtts"][0]["status"] == "cancelled"
        rearmed = state.simlab_action({"action": "rearm_gtt", "gtt_id": gtt["gtt_id"]})
        assert rearmed["gtts"][0]["status"] == "pending"

        # Move Nifty spot past trigger -> GTT fires and opens position with custom SL/Target.
        after_trig = state.simlab_action({"action": "set_market", "spot": trig_spot + 25.0})
        assert after_trig["gtts"][0]["status"] == "triggered"
        assert len(after_trig["positions"]) == 2
        gtt_pos = after_trig["positions"][1]
        assert gtt_pos["sl_gd"] == pytest.approx(-2500.0)
        assert gtt_pos["target_gd"] == pytest.approx(6000.0)
    finally:
        state.close()


def test_undo_and_reopen_after_live_auto_exit(tmp_path, cfg):
    state = DeskState(cfg, str(tmp_path / "desk.db"), seed=7)
    try:
        view = state.view({"source": {"mode": "synthetic", "action": "none"}})
        iron_condor = next(s for s in view["strategies"] if s["key"] == "iron_condor")
        # Execute with an SL above 0 so live evaluation immediately trips SL when live_mode=True.
        state.simlab_action({
            "action": "execute",
            "title": iron_condor["title"],
            "legs": iron_condor["legs"],
            "sl_gd": 100.0,
            "target_gd": 5000.0,
        })
        state.simlab.set_live_mode(True)
        live_frame = state.frame
        state.simlab.sync_live_frame(live_frame, cfg)
        pos_view = state.simlab.state()["positions"][0]
        assert pos_view["status"] == "exited"
        assert pos_view["level_status"] == "sl_hit"

        # Undo last exit must reopen legs AND pause auto-exit so subsequent ticks stay open.
        assert state.simlab.undo_exit() == len(iron_condor["legs"])
        state.simlab.sync_live_frame(live_frame, cfg)
        after_undo = state.simlab.state()["positions"][0]
        assert after_undo["status"] == "open"
        assert after_undo["auto_exit_armed"] is False

        # Even if _undo_stack is emptied manually, undo_exit still falls back to exited legs.
        state.simlab.exit_position(after_undo["trade_id"])
        state.simlab._undo_stack.clear()
        assert state.simlab.undo_exit() >= 1
        assert all(l["status"] == "open" for l in state.simlab.state()["positions"][0]["legs"])

        # Re-arming SL via set_levels re-enables auto-exit on live ticks.
        after_rearm = state.simlab_action({
            "action": "set_levels",
            "trade_id": after_undo["trade_id"],
            "sl_gd": 200.0,
            "target_gd": 5000.0,
        })
        assert after_rearm["positions"][0]["auto_exit_armed"] is True
        assert after_rearm["positions"][0]["status"] == "exited"
    finally:
        state.close()


def test_index_strip_day_figures_from_the_quote_else_from_todays_candles(tmp_path, cfg, monkeypatch):
    import optionselling.feeds as feeds_mod

    zone = market_zone(cfg)
    monkeypatch.setattr(feeds_mod, "now_local", lambda cfg=None: datetime(2026, 12, 11, 11, 0, tzinfo=zone))
    calls = []

    def http_get(url, headers=None, params=None, timeout=20):
        calls.append(url)
        if url.endswith("/market/quotes/full"):
            return _FakeResp(200, json_data={"data": {
                "NIDX_40000001": {"live_price": 25900.0, "prev_close": 25719.45, "day_open": 25800.0,
                                  "day_high": 25950.0, "day_low": 25750.0},
                "NIDX_40000003": {"live_price": 64000.0, "prev_close": 63518.4},
                "BIDX_40000006": {"live_price": 84000.0, "prev_close": 83647.5}}})
        if "/market/historical/5minute" in url:
            assert params["scrip-codes"] == "NIDX_40000001,NIDX_40000003,BIDX_40000006"
            candles = [{"ts": 1, "o": 63600.0, "h": 63900.0, "l": 63550.0, "c": 63800.0, "v": 0},
                       {"ts": 2, "o": 63800.0, "h": 64100.0, "l": 63700.0, "c": 64000.0, "v": 0}]
            return _FakeResp(200, json_data={"data": {"NIDX_40000003": {"candles": candles}}})
        return _FakeResp(404, text="not found")

    feed = IndstocksFeed(token="t", cache_dir=tmp_path / "inst", cfg=cfg, http_get=http_get, auto_stream=False)
    got = {i["key"]: i for i in feed.fetch_indices()}
    assert (got["NIFTY"]["open"], got["NIFTY"]["high"], got["NIFTY"]["low"]) == (25800.0, 25950.0, 25750.0)
    assert (got["BANKNIFTY"]["open"], got["BANKNIFTY"]["high"], got["BANKNIFTY"]["low"]) == (63600.0, 64100.0, 63550.0)
    assert got["SENSEX"]["open"] is None                       # neither the quote nor a candle: left blank
    feed.fetch_indices()
    assert sum("/market/historical/" in u for u in calls) == 1   # the candles are asked for once a minute
