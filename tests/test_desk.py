import json
import threading
import urllib.error
import urllib.request
from datetime import timedelta

import pytest

from optionselling.desk import desk_view, jsonable
from optionselling.feeds import SyntheticFeed
from optionselling.strategies import FULL_LIBRARY, LIBRARY, template_to_dict
from optionselling.webui import make_server


def test_desk_view_is_strict_json(frame, now, cfg):
    feed = SyntheticFeed(seed=11, cfg=cfg)
    prev = feed.fetch_frame(now - timedelta(minutes=3))
    view = desk_view(feed.fetch_frame(now), cfg, prev=prev, now=now)
    text = json.dumps(view, allow_nan=False)
    assert len(text) > 10_000
    assert view["has_prev"] is True
    assert len(view["chain"]) == 25
    assert {s["key"] for s in view["strategies"]} == set(FULL_LIBRARY)
    assert all("error" not in s for s in view["strategies"])
    for s in view["strategies"]:            # each tile's picture: the strategy's own payoff at expiry
        icon = s["icon"]
        assert s["outlook"] in ("neutral", "bullish", "bearish", "volatile") and s["about"]
        assert len(icon["prices"]) == len(icon["pnl"]) == 41 and icon["prices"][0] < icon["spot"] < icon["prices"][-1]
        strikes = [leg["strike"] for leg in s["legs"]]
        assert icon["prices"][0] < min(strikes) and max(strikes) < icon["prices"][-1]
    s = next(s for s in view["strategies"] if s["key"] == "short_straddle")
    assert len(s["curve"]["prices"]) == len(s["curve"]["at_expiry"]) == len(s["curve"]["today"]) == 121
    assert s["max_loss"] is None  # unbounded becomes null
    assert [r["move_pct"] for r in s["table"]] == [-3, -2, -1, 0, 1, 2, 3]
    assert view["curve"]["rmse"] < 0.001
    assert sum(view["buildup_counts"].values()) > 0


def test_jsonable_handles_special_values():
    assert jsonable({"a": float("nan"), "b": float("inf"), "c": [1.5, None]}) == {"a": None, "b": None, "c": [1.5, None]}


@pytest.fixture
def desk(tmp_path, cfg):
    server = make_server(cfg, "127.0.0.1", 0, str(tmp_path / "desk.db"), seed=5)
    thread = threading.Thread(None, server.serve_forever, daemon=True)
    thread.start()
    base = f"http://127.0.0.1:{server.server_address[1]}"
    yield base
    server.shutdown()
    server.server_close()


def fetch(url, method="GET"):
    req = urllib.request.Request(url, method=method)
    with urllib.request.urlopen(req, timeout=30) as res:
        return res.status, res.headers.get("Content-Type"), res.read()


def test_server_serves_page_and_assets(desk):
    status, ctype, body = fetch(desk + "/")
    assert status == 200 and ctype.startswith("text/html") and b"Option selling desk" in body
    assert fetch(desk + "/app.js")[0] == 200
    assert fetch(desk + "/style.css")[0] == 200
    with pytest.raises(urllib.error.HTTPError) as err:
        fetch(desk + "/nope")
    assert err.value.code == 404


def test_server_synthetic_steps(desk):
    first = json.loads(fetch(desk + "/data/synthetic")[2])
    assert first["mode"] == "synthetic" and first["has_prev"] is True  # a fresh market starts with two frames
    assert sum(first["buildup_counts"].values()) > 0
    second = json.loads(fetch(desk + "/data/synthetic?advance=1")[2])
    assert second["has_prev"] is True and second["ts"] > first["ts"]
    reseeded = json.loads(fetch(desk + "/data/synthetic?seed=9")[2])
    assert reseeded["seed"] == 9 and reseeded["has_prev"] is True


def post_view(base, body):
    req = urllib.request.Request(base + "/data/view", data=json.dumps(body).encode(), method="POST",
                                 headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=30) as res:
        return json.loads(res.read())


def test_view_applies_market_settings_and_strategy_inputs(desk):
    template = template_to_dict(LIBRARY["iron_condor"])
    template["specs"][1]["rule"]["value"] = 6          # wider upper wing
    template["exit"]["sl_multiple"] = 0.8
    template["units"] = 2
    view = post_view(desk, {
        "source": {"mode": "synthetic", "action": "reset", "seed": 4,
                   "market": {"spot": 51000, "vix": 18, "strike_step": 100, "strikes_each_side": 15}},
        "settings": {"unit_multiple": 30, "carry_rate": 0.06, "exposure_pct": 0.03},
        "templates": {"iron_condor": template},
    })
    assert abs(view["spot"] - 51000) < 500 and view["strike_step"] == 100
    assert view["market"]["vix"] == 18 and view["seed"] == 4
    assert view["settings"]["unit_multiple"] == 30
    s = next(x for x in view["strategies"] if x["key"] == "iron_condor")
    assert s["edited"] is True and s["units"] == 2
    assert s["legs"][1]["strike"] - s["legs"][0]["strike"] == 600
    assert all(c["units"] == 2 for c in s["legs"])
    assert s["exit"]["sl_gd"] == pytest.approx(max(-0.8 * s["net_premium"], s["max_loss"]))
    untouched = next(x for x in view["strategies"] if x["key"] == "short_straddle")
    assert untouched["edited"] is False
    stepped = post_view(desk, {"source": {"mode": "synthetic", "action": "step"}, "settings": {"unit_multiple": 30}})
    # The Spot input follows the market as it moves, so a change starts from where it is now;
    # the other market inputs stay as they were set.
    assert stepped["ts"] > view["ts"] and stepped["market"]["spot"] == stepped["spot"]
    assert stepped["market"]["strike_step"] == 100


def test_view_custom_strategy(desk):
    base = post_view(desk, {})
    c = base["central_strike"]
    step = base["strike_step"]
    custom = {"legs": [
        {"kind": "L", "side": "inverse", "strike": c - 2 * step, "units": 1, "entry": ""},
        {"kind": "L", "side": "direct", "strike": c - 6 * step, "units": 1, "entry": 5.5},
    ], "exit": {"sl_multiple": 1.0, "target_fraction": 0.6, "time_exit_minutes": 45}}
    view = post_view(desk, {"custom": custom})
    s = view["strategies"][-1]
    assert s["key"] == "custom" and "error" not in s
    assert s["defined_risk"] is True
    assert s["legs"][1]["entry"] == 5.5
    assert s["max_loss"] == pytest.approx(s["net_premium"] - 4 * step * view["unit_multiple"])
    assert s["exit"]["time_exit"].endswith("14:45:00+05:30")
    broken = post_view(desk, {"custom": {"legs": []}})
    assert broken["strategies"][-1]["error"] == "add at least one leg"


@pytest.mark.parametrize("body, message", [
    ({"settings": {"unit_multiple": 0}}, "unit_multiple"),
    ({"settings": {"spare": 1}}, "unknown setting"),
    ({"source": {"mode": "synthetic", "action": "reset", "market": {"vix": 900}}}, "vix"),
    ({"source": {"mode": "synthetic", "action": "reset", "market": {"expiry_days": 9, "second_expiry_days": 3}}}, "second expiry"),
    ({"templates": {"nonexistent": {}}}, "unknown strategy"),
    ({"source": {"mode": "sideways"}}, "source mode"),
])
def test_view_rejects_bad_inputs(desk, body, message):
    with pytest.raises(urllib.error.HTTPError) as err:
        post_view(desk, body)
    assert err.value.code == 400
    assert message in json.loads(err.value.read())["error"]


def test_server_stored_history(desk):
    empty = json.loads(fetch(desk + "/data/stored")[2])
    assert empty.get("empty") is True
    filled = json.loads(fetch(desk + "/data/fill-demo?days=1", method="POST")[2])
    assert len(filled["written_days"]) == 1
    caps = json.loads(fetch(desk + "/data/captures")[2])
    assert len(caps["captures"]) == 127 and caps["days"] == filled["written_days"]
    pick = caps["captures"][40]["ts"]
    view = json.loads(fetch(desk + "/data/stored?at=" + urllib.request.quote(pick))[2])
    assert view["mode"] == "stored" and view["ts"] == pick and view["has_prev"] is True
    coverage = json.loads(fetch(desk + "/data/coverage")[2])
    assert coverage["reports"][0]["ok"] is True
    again = json.loads(fetch(desk + "/data/fill-demo?days=1", method="POST")[2])
    assert again["written_days"] == []


def test_server_reports_bad_input(desk):
    with pytest.raises(urllib.error.HTTPError) as err:
        fetch(desk + "/data/stored?at=not-a-time")
    assert err.value.code == 400


def test_view_sides_after_days_and_implied_move(desk):
    view = post_view(desk, {"after_days": 2})
    families = {s["key"]: s["family"] for s in view["strategies"]}
    assert families["long_call"] == "buying" and families["short_straddle"] == "selling"
    s = next(x for x in view["strategies"] if x["key"] == "long_straddle")
    assert s["curve"]["after_days"] == 2 and len(s["curve"]["after"]) == len(s["curve"]["prices"])
    assert view["implied_move"]["points"] > view["implied_move_day"]["points"] > 0


def test_view_paper_simulator(desk):
    # defined risk: an open-risk straddle can be refused by the step 11 hard rules (tail loss per trade)
    view = post_view(desk, {"simulator": {"action": "place", "key": "iron_condor"}})
    sim = view["simulator"]
    assert sim["available"] and "Placed" in sim["message"]
    trade = sim["positions"][0]
    assert trade["status"] == "open" and trade["family"] == "selling"
    view = post_view(desk, {"simulator": {"action": "place", "key": "long_call", "holding": "intraday"}})
    assert view["simulator"]["positions"][-1]["family"] == "buying" or \
        any(p["family"] == "buying" for p in view["simulator"]["positions"])
    for _ in range(3):
        view = post_view(desk, {"source": {"mode": "synthetic", "action": "step"}})
    marked = [p for p in view["simulator"]["positions"] if p["mark"]]
    assert all(p["mark"]["days_held"] > 0 for p in marked if p["status"] == "open")
    view = post_view(desk, {"simulator": {"action": "exit_all"}})
    assert all(p["status"] != "open" for p in view["simulator"]["positions"])
    assert view["simulator"]["journal"][0]["action"] == "exit"
    view = post_view(desk, {"risk_limits": {"capital": 50_000},
                            "simulator": {"action": "place", "key": "long_straddle", "holding": "btst"}})
    assert view["simulator"]["message"].startswith(("Refused by risk limits", "Refused by hard rules"))
    stored = post_view(desk, {"source": {"mode": "stored"}})
    assert stored.get("simulator", {}).get("available") is False or stored.get("empty")


def test_view_volatility_and_edges(desk):
    view = post_view(desk, {"edge_window_days": 2})
    v = view["volatility"]
    assert v["model"] == "gjr_garch" and v["bars"] == 300
    assert v["window_days"] == 2 and 0 < v["window_sigma"] < 1
    assert v["gap"]["verdict"] in ("rich", "fair", "cheap")
    assert len(v["edges"]) == 6 and {e["verdict"] for e in v["edges"]} <= {"rich", "fair", "cheap"}
    with pytest.raises(urllib.error.HTTPError):
        post_view(desk, {"edge_window_days": 0})


def test_view_carry_decision_and_place(desk):
    view = post_view(desk, {"carry_sessions": 3})
    c = view["carry"]
    assert c is not None and c["sessions"] == 3 and c["holding"] == "swing"
    assert isinstance(c["reasons"], list) and c["reasons"]
    placed = post_view(desk, {"simulator": {"action": "place_carry", "sessions": 1}})
    msg = placed["simulator"]["message"]
    assert msg.startswith(("Carry decision says skip", "Placed", "Refused by risk limits"))
    with pytest.raises(urllib.error.HTTPError):
        post_view(desk, {"carry_sessions": 9})


def test_view_regime_and_evaluation(desk):
    view = post_view(desk, {"evaluate": {"key": "iron_condor"}})
    assert view["regime"]["regime"] in ("calm", "trending", "stressed") and 0 < view["regime"]["probability"] <= 1
    e = view["evaluation"]
    assert e["key"] == "iron_condor" and isinstance(e["take"], bool)
    assert {"prob_profit", "prob_sl", "expected_value", "tail_loss", "margin_used"} <= set(e["numbers"])
    assert len(e["checks"]) == 5
    proc = post_view(desk, {"evaluate": {"key": "long_call", "holding": "btst"}})["evaluation"]
    assert proc["side"] == "buying" and proc["holding"] == "btst"
    placed = post_view(desk, {"simulator": {"action": "place", "key": "short_straddle"}})
    assert placed["simulator"]["message"].startswith(("Placed", "Refused by hard rules"))


def test_evaluation_reads_the_fall_table(frame, now, cfg):
    from datetime import date

    from optionselling.volatility import synthetic_daily_bars

    raw = synthetic_daily_bars(date(2025, 1, 6), 300, seed=3, long_trade_vol=0.12)
    k = frame.spot / 0.978 / raw[-1]["close"]              # the frame sits 2.2 percent below the last close
    bars = [dict(b, open=b["open"] * k, high=b["high"] * k, low=b["low"] * k, close=b["close"] * k) for b in raw]
    view = desk_view(frame, cfg, now=now, evaluation_context={"key": "short_strangle", "bars": bars, "paths": 400})
    checks = {c["name"]: c for c in view["evaluation"]["checks"]}
    assert "after a fall of 2.2%" in checks["Fall response"]["detail"]
    assert view["evaluation"]["numbers"]["fall_response"]["band"] == "2-3%"
    json.dumps(jsonable(view), allow_nan=False)


def test_view_strategy_picker_both_sides(desk):
    view = post_view(desk, {})
    picks = view["picks"]
    assert picks["rank"] is False
    for side in ("selling", "buying"):
        p = picks[side]
        assert p["side"] == side and p["situation"]["regime"] in ("calm", "trending", "stressed")
        assert p["situation"]["iv_verdict"] in ("rich", "fair", "cheap")
        keys = [c["key"] for c in p["candidates"]]
        assert keys and all(k == "no_trade" or FULL_LIBRARY[k].family == side for k in keys)
        assert all(c["evaluation"] is None for c in p["candidates"])
    ranked = post_view(desk, {"picker": {"rank": True}})["picks"]
    assert ranked["rank"] is True
    assert any(c["evaluation"] for c in ranked["selling"]["candidates"] + ranked["buying"]["candidates"])
    with pytest.raises(urllib.error.HTTPError):
        post_view(desk, {"picker": "yes"})


def test_view_suggests_the_best_three_when_asked(desk):
    assert "suggest" not in post_view(desk, {})["picks"]
    sg = post_view(desk, {"picker": {"suggest": True}})["picks"]["suggest"]
    assert len(sg["top"]) == 3 and sg["considered"] == len(FULL_LIBRARY)
    assert all(x["key"] in FULL_LIBRARY and x["family"] in ("selling", "buying") and x["reasons"] for x in sg["top"])
    assert sg["situation"]["regime"] in ("calm", "trending", "stressed") and "minutes_left" in sg["time"]


def test_view_paper_exit_manager(desk):
    view = post_view(desk, {"exit_manager": {"on": True, "wall_break": "tighten", "event_action": "hedge"}})
    rm = view["simulator"]["exit_manager"]
    assert rm["wall_break"] == "tighten" and rm["event_action"] == "hedge"
    placed = post_view(desk, {"simulator": {"action": "place", "key": "iron_condor"}})
    assert placed["simulator"]["exit_manager"] is not None
    for _ in range(4):
        view = post_view(desk, {"source": {"mode": "synthetic", "action": "step"}})
    for p in view["simulator"]["positions"]:
        assert p["sl_gd"] >= min(j["detail"].get("sl", p["sl_gd"]) for j in view["simulator"]["journal"]
                                    if j["trade_id"] == p["trade_id"] and j["action"] == "place")  # never widened
    assert post_view(desk, {"exit_manager": {"on": False}})["simulator"]["exit_manager"] is None
    with pytest.raises(urllib.error.HTTPError):
        post_view(desk, {"exit_manager": {"on": True, "wall_break": "sometimes"}})


def test_view_news_alert_pauses_paper_and_feeds_the_evaluator(desk):
    view = post_view(desk, {"simulator": {"action": "place", "key": "iron_condor"}})
    trade = view["simulator"]["positions"][0]
    news = view["news"]
    assert news["items"] == [] and news["paused_until"] is None and "next_major" in news["calendar"]
    view = post_view(desk, {"news": {"headline": "Shares plunge as oil shock hits, panic selloff"},
                            "evaluate": {"key": "iron_condor"}})
    news = view["news"]
    assert news["items"][0]["major"] and news["items"][0]["topic"] == "global" and news["paused_until"]
    assert view["simulator"]["message"].startswith("Major headline")
    tightened = next(p for p in view["simulator"]["positions"] if p["trade_id"] == trade["trade_id"])
    assert tightened["sl_gd"] > trade["sl_gd"]
    assert [c for c in view["evaluation"]["checks"] if c["name"] == "News"][0]["status"] == "fail"
    assert view["evaluation"]["take"] is False
    assert view["picks"]["selling"]["candidates"][0]["key"] == "no_trade"
    refused = post_view(desk, {"simulator": {"action": "place", "key": "iron_condor"}})
    assert refused["simulator"]["message"].startswith("Paused by news")
    quiet = post_view(desk, {"news": {"headline": "Traders await data", "importance": "auto"}})
    assert [i["major"] for i in quiet["news"]["items"] if i["headline"] == "Traders await data"] == [False]
    for bad in ({"headline": ""}, {"headline": "x", "importance": 7}, "text"):
        with pytest.raises(urllib.error.HTTPError):
            post_view(desk, {"news": bad})


def test_view_overnight_plan_shown_and_applied(desk):
    assert post_view(desk, {})["simulator"]["overnight"] == []
    post_view(desk, {"simulator": {"action": "place", "key": "iron_condor"}})
    view = post_view(desk, {})
    plans = view["simulator"]["overnight"]
    assert len(plans) == 1 and plans[0]["side"] == "selling"
    assert plans[0]["action"] in ("hold", "hedge", "exit", "none")
    assert view["simulator"]["overnight_decide_at"] == "15:10"
    applied = post_view(desk, {"simulator": {"action": "apply_overnight"}})
    assert applied["simulator"]["message"].startswith(("Overnight plan applied", "No trade to plan"))
    if plans[0]["action"] != "none":
        assert any(j["action"] == "overnight_plan" for j in applied["simulator"]["journal"])


def test_view_trade_generator_stages_proposals_and_shutdown(desk):
    view = post_view(desk, {})
    status = view["generator"]["status"]
    assert status["stage"] == "proposals" and status["halted"] is None and view["generator"]["generation"] is None
    shown = post_view(desk, {"generator": {"show": True, "sizing": "fixed_fraction", "max_open": 3,
                                           "daily_loss_limit": 8000}})
    gen = shown["generator"]["generation"]
    assert set(gen) >= {"best", "no_trade", "proposals", "rejected", "counts", "situation"}
    assert (gen["best"] is None) == bool(gen["no_trade"])
    st = shown["generator"]["status"]
    assert st["sizing"] == "fixed_fraction" and st["max_open"] == 3 and st["daily_loss_limit"] == 8000
    placed = post_view(desk, {"simulator": {"action": "generator_place"}})
    assert placed["simulator"]["message"].startswith("Trade generator")
    staged = post_view(desk, {"simulator": {"action": "generator_stage", "stage": "paper"}})
    assert staged["generator"]["status"]["stage"] == "paper"
    assert staged["simulator"]["message"].startswith("Trade generator: stage B")
    stopped = post_view(desk, {"simulator": {"action": "generator_shutdown"}})
    assert stopped["generator"]["status"]["halted"] == "by hand"
    assert stopped["simulator"]["message"].startswith("Kill switch")
    assert not [p for p in stopped["simulator"]["positions"] if p["status"] == "open"]
    assert any(j["action"] == "generator" for j in stopped["simulator"]["journal"])
    resumed = post_view(desk, {"simulator": {"action": "generator_resume"}})
    assert resumed["generator"]["status"]["halted"] is None
    for bad in ({"simulator": {"action": "generator_stage", "stage": "live"}}, {"generator": {"sizing": "by feel"}},
                {"generator": {"max_open": 0}}, {"generator": "on"}):
        with pytest.raises(urllib.error.HTTPError):
            post_view(desk, bad)


def test_chain_for_a_later_expiry_and_the_index_strip(desk):
    view = post_view(desk, {"source": {"mode": "synthetic"}})
    assert view["chain_expiry"] == view["expiry"] and len(view["chain_expiries"]) >= 2
    later = view["chain_expiries"][1]
    other = post_view(desk, {"source": {"mode": "synthetic"}, "chain_expiry": later})
    assert other["chain_expiry"] == later and other["expiry"] == view["expiry"]
    assert other["chain"] and other["chain_central_strike"] is not None and other["chain_futures"] > 0
    assert other["chain"] != view["chain"]
    # An expiry the market does not have falls back to the nearest.
    assert post_view(desk, {"source": {"mode": "synthetic"}, "chain_expiry": "2001-01-01"})["chain_expiry"] == view["expiry"]

    strip = view["indices"]
    assert not strip["live"] and [i["key"] for i in strip["items"]] == ["NIFTY", "BANKNIFTY", "SENSEX"]
    assert strip["items"][0]["ltp"] == view["spot"] and strip["items"][1]["ltp"] is None


def test_broker_index_quotes():
    from types import SimpleNamespace

    from optionselling.feeds import IndstocksFeed

    calls = []

    def http_get(url, params=None, headers=None, timeout=None):
        calls.append(params)
        data = {"NIDX_40000001": {"live_price": 26100.0, "prev_close": 26000.0},
                "NIDX_40000003": {"live_price": 59000.0, "prev_close": 59500.0},
                "BIDX_40000006": {"live_price": 85000.0}}
        return SimpleNamespace(status_code=200, headers={}, json=lambda: {"data": data}, text="",
                               raise_for_status=lambda: None)

    feed = IndstocksFeed(token="t", http_get=http_get, auto_stream=False)
    items = {i["key"]: i for i in feed.fetch_indices()}
    assert calls[0]["scrip-codes"] == "NIDX_40000001,NIDX_40000003,BIDX_40000006"
    assert items["NIFTY"]["change"] == 100.0 and abs(items["NIFTY"]["change_pct"] - 100 / 260) < 1e-9
    assert items["BANKNIFTY"]["change"] == -500.0
    assert items["SENSEX"]["ltp"] == 85000.0 and items["SENSEX"]["change"] is None
    # A stream tick wins over the REST price.
    feed._ticks["40000003"] = {"ltp": 59100.0}
    assert {i["key"]: i for i in feed.fetch_indices()}["BANKNIFTY"]["change"] == -400.0
