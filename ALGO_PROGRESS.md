# Algo build progress

The plan is [ALGO_PLAN.md](ALGO_PLAN.md). This file says what is done, what each step found, and what is next,
so the work can be resumed from here at any time. Newest notes at the bottom of each phase.

Decisions (12 Dec 2026): build the whole plan in one go; push and deploy each phase; paper capital up to
Rs 2.5 lakh; at most 3 intraday trades a day plus 1 BTST, no minimum; risk numbers from published research;
ML (LightGBM) and DL (PyTorch) for every model step, champion and challengers decided on live data.

| Step | Status |
|---|---|
| 0.1 Nifty 1-minute history | done |
| 0.2 Option prices for backtests | next |
| 0.3 Minute recording of ATM ±10 | to do |
| 1.1 Indicator engine | to do |
| 1.2 Rule format and starter rules | to do |
| 1.3 Single-leg minute backtester | to do |
| 1.4 Pass gate | to do |
| 1.5–1.8 ML and DL models, scoreboard | to do |
| 2 Charts | to do |
| 3 Decision engine and risk book | to do |
| 4 Paper loop on the server | to do |
| 5 Live with approval (built, switched off) | to do |

## Phase 0

### 0.1 Nifty 1-minute history (done 12 Dec 2026)
- Source: Kite historical through the Kite MCP (60 days per call for 1-minute, 100 for 5-minute). Big results
  land in the session's tool-results folder; `tools/merge_minute_history.py <folder>` turns them into the store.
- Store: `data/minute/nifty_1m.parquet` (1,102,548 bars, 2,953 days, 9 Jan 2015 to 11 Dec 2026, 20 short days
  such as Muhurat sessions) and `data/minute/vix_5m.parquet` (220,436 bars). Copy kept in
  `Downloads\optionselling_training_data\minute`. Not in git (data/ is ignored).
- Code: `optionselling/minute_store.py` (MinuteStore: merge, load with DuckDB, coverage; resample anchored at
  09:15; daily). Tests: `tests/test_minute_store.py`.
- Checked against the stored official daily bars: open, high and low match (median error under 0.002%);
  the close differs by 0.05% median because NSE's official close is the last-30-minute average, not the last bar.
- Index bars carry no volume, so VWAP needs another source (futures volume) or a proxy.
- Refresh: fetch the newest 60 days through the Kite MCP and run the merge tool again.
