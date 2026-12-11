"""Chart data: the algo's trades as markers, open trades' levels, a rule's backtest trades."""
import json
import sqlite3

from optionselling import chart_data
from optionselling.algo_auto import SCHEMA as ALGO_SCHEMA
from optionselling.chart_data import ChartBars, backtest_trades


def test_markers_levels_and_backtest(tmp_path):
    conn = sqlite3.connect(":memory:")
    conn.executescript(ALGO_SCHEMA)
    cols = "source, style, shadow, side, trade, expiry, strike, kind, lots, qty, entry_ts, stop, target, moved, status"
    conn.execute(f"INSERT INTO algo_trades ({cols}, exit_ts, reason, net) VALUES "
                 "('ema_cross_5m', 'intraday', 1, 1, 'sell', '2026-12-15', 25750, 'PE', 1, 65, 1000, 25600, 25900, 0, "
                 "'closed', 1600, 'target', 1491.9)")
    conn.execute(f"INSERT INTO algo_trades ({cols}) VALUES ('orb_15m', 'intraday', 0, -1, 'buy', '2026-12-15', 25700, "
                 "'PE', 2, 130, 2000, 25800, 25500, 1, 'open')")
    bars = ChartBars(conn, lambda: None)
    marks = bars.markers(0)
    assert [(m["kind"], m["shadow"]) for m in marks] == [("entry", True), ("exit", True), ("entry", False)]
    assert "target +1492" in marks[1]["text"] and "sell 25750 PE" in marks[0]["text"]
    lv = bars.levels()
    assert lv == [{"source": "orb_15m", "shadow": False, "side": -1, "stop": 25800.0, "target": 25500.0,
                   "trailing": True}]
    f = tmp_path / "bt.json"
    f.write_text(json.dumps({"built": "2026-12-12T02:00:00", "columns": ["entry", "exit", "side", "reason", "net"],
                             "trades": {"ema_cross_5m": [[900, 950, 1, "stop", -10.0], [1500, 1600, -1, "target", 20.0]]}}))
    names, built, got = backtest_trades(1000, "ema_cross_5m", f)
    assert names == ["ema_cross_5m"] and built.startswith("2026-12-12") and [t["entry"] for t in got] == [1500]
    assert backtest_trades(1000, None, f)[2] == [] and backtest_trades(1000, "nope", f)[2] == []
    assert backtest_trades(0, "x", tmp_path / "missing.json") == ([], None, [])


def test_shipped_backtest_file_reads():
    names, built, _ = backtest_trades(0, None)
    if chart_data.BACKTEST_TRADES.exists():
        assert "ema_cross_5m" in names and built
