"""The Models page (optionselling/models_view.py) and the model wiring fixed with it."""
from datetime import datetime

from optionselling import generator as gen_mod
from optionselling.clock import market_zone
from optionselling.models_view import market_now, model_cards, position_insights, runtime_map
from optionselling.trained import history_bars, load_model_json
from optionselling.webui import DeskState, handle_request

AFTER_CLOSE = datetime(2026, 12, 9, 18, 0, tzinfo=market_zone())


def test_model_cards_say_which_models_the_desk_uses():
    cards = {c["key"]: c for c in model_cards()}
    assert set(cards) == {"volatility", "regime", "fall", "gap", "premium", "move"}
    for key in ("volatility", "regime", "fall", "gap"):
        if load_model_json(key):
            assert cards[key]["used"] and cards[key]["uses"], key
    for key in ("premium", "move"):
        if load_model_json(key):
            assert not cards[key]["used"] and "not used" in cards[key]["score"]


def test_market_now_from_the_real_history():
    bars = history_bars()
    if len(bars) < 300:
        return
    m = market_now(bars, float(bars[-1]["close"]), 14.0, AFTER_CLOSE)
    assert m["regime"]["regime"] in ("calm", "trending", "stressed")
    v = m["volatility"]
    assert 0.03 < v["to_expiry"] < 1.0 and v["range_1sd"][0] < bars[-1]["close"] < v["range_1sd"][1]
    q = m["gap"]["quantiles_pct"]
    assert q["q05"] < q["q25"] <= q["q50"] <= q["q75"] < q["q95"]
    assert 0 <= m["gap"]["beyond_one_pct"] <= m["gap"]["beyond_half_pct"] <= 1


def test_position_insights_for_a_simlab_condor(tmp_path, cfg):
    bars = history_bars()
    if len(bars) < 300:
        return
    state = DeskState(cfg, str(tmp_path / "desk.db"), seed=7)
    try:
        view = state.view({"source": {"mode": "synthetic", "action": "none"}})
        condor = next(s for s in view["strategies"] if s["key"] == "iron_condor")
        state.simlab_action({"action": "execute", "title": condor["title"], "legs": condor["legs"],
                             "sl_gd": -3000.0, "target_gd": 5000.0})
        lab = state.simlab
        market = market_now(bars, lab.sim_spot, lab.sim_vix, AFTER_CLOSE)
        (item,) = position_insights(lab, market, AFTER_CLOSE, cfg)
        assert item["side"] == "net seller"
        lo, hi = item["expiry_odds"]["breakevens"]
        assert lo < lab.sim_spot < hi                      # a condor profits between its breakevens
        assert 0 < item["expiry_odds"]["chance_profit"] < 1
        o = item["overnight"]
        assert o["pnl_worst_1pct"] <= o["pnl_q05"] <= o["pnl_median"]
    finally:
        state.close()


def test_models_route_and_runtime_map(tmp_path, cfg):
    state = DeskState(cfg, str(tmp_path / "desk.db"), seed=7)
    try:
        status, payload = handle_request(state, "GET", "/data/models")[:2]
        assert int(status) == 200 and len(payload["models"]) == 6 and payload["runtime"]
    finally:
        state.close()
    parts = {r["part"] for r in runtime_map({"status": "watching 1 position(s)"})}
    assert {"Desk (web server)", "Exit guard", "Trained models"} <= parts


def test_exit_manager_gets_the_fall_model_and_regime(tmp_path, cfg):
    state = DeskState(cfg, str(tmp_path / "desk.db"), seed=7)
    try:
        state.view({"source": {"mode": "synthetic", "action": "none"}})
        state.set_exit_manager({"on": True}, cfg)
        em = state.sim.exit_manager
        assert em.fall_table is not None and em.regime in ("calm", "trending", "stressed")
    finally:
        state.close()


def test_trade_generator_evaluates_with_the_fall_model(monkeypatch):
    seen = {}

    def fake_evaluate(*a, **kw):
        seen.update(kw)
        return None

    monkeypatch.setattr(gen_mod, "evaluate_entry", fake_evaluate)
    bars = history_bars()
    if len(bars) < 300:
        return
    gen_mod.TradeGenerator()._evaluate(None, None, bars, AFTER_CLOSE, "intraday", "calm", (), None, ())
    assert seen["fall_table"] is not None
