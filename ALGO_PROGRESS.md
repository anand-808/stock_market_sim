# Algo build progress

The plan is [ALGO_PLAN.md](ALGO_PLAN.md). This file says what is done, what each step found, and what is next,
so the work can be resumed from here at any time. Newest notes at the bottom of each phase.

Decisions (12 Dec 2026): build the whole plan in one go; push and deploy each phase; paper capital up to
Rs 2.5 lakh; at most 3 intraday trades a day plus 1 BTST, no minimum; risk numbers from published research;
ML (LightGBM) and DL (PyTorch) for every model step, champion and challengers decided on live data.

| Step | Status |
|---|---|
| 0.1 Nifty 1-minute history | done |
| 0.2 Option prices for backtests | done; checked on real option minutes: ~Rs 22 a trade optimistic, kept |
| 0.3 Minute recording of ATM ±10 | replaced by INDstocks expired-contract candles (420 days); the server now fetches new days after each close |
| 1.1 Indicator engine | done (pandas for research, numpy copy for the server) |
| 1.2 Rule format and starter rules | done: 10 rules (6 intraday, 4 daily swing) |
| 1.3 Single-leg minute backtester | done, with walk-forward |
| 1.4 Pass gate | done: **no rule passes** |
| 1.5 Trade filter, ML and DL | done: no filtered rule passes |
| 1.6 Signal model, ML and DL | done: neither passes |
| 1.7 Exit model, ML and DL | done: predicts, but closing early loses more than the fixed exits; not used |
| 1.8 Model scoreboard | partly: gate verdicts and the Algo page scoreboard |
| 2.1 Chart page | done |
| 2.2 Algo overlays | done: book and shadow trades, open stops and targets, a rule's backtest trades |
| 2.3 Open in Groww / TradingView | done |
| 3.1 One decision engine | done: passed rules against "no trade" (book); the ranker's credit trades as a shadow challenger |
| 3.2 Risk book | done: limits, event blackout; expiry day handled by days-to-expiry minimums |
| 4.1 Paper loop on the server | done, deployed 12 Dec 2026 (first live session Mon 14 Dec), with pre-open checks |
| 4.2 Telegram | done: book entry and exit alerts, daily report; kill switch on the Algo page |
| 4.3 Scoreboard | done: backtest against shadow trades, rule by rule |
| 5 Live with approval | to do, after paper results |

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


### 0.2 Option prices for backtests (done 12 Dec 2026)
- `option_estimator.py`: ATM IV from VIX by trading time to expiry, a smile on standardised moneyness, the
  forward from put-call parity, a trading-time clock (overnight and weekend weights measured on Nifty) and
  the Nifty expiry calendar since 2015 (matches NSE's nearest expiry on all 739 days checked).
- `ChainSurfaces`: each day starts from the previous close's real NSE surface and moves with VIX and time.
  Held-out 2026: median error 7.1% at the close (model alone 18%, flat VIX 51%).
- `charges.py`: Rs 20 an order, STT 0.15% on sells (from 1 Apr 2026), NSE 0.03553%, SEBI, stamp 0.003%,
  GST 18%; slippage max(0.25, 0.3%) on limit orders, 1.2% on stops.

- Intraday check on real option minutes (12 Dec 2026, `python tools/run_lab.py estimator`, writes
  data/lab/estimator_check.json): the six intraday rules' 2,287 out-of-sample trades since 1 Apr 2025, priced
  by the estimator and by the recorded candles. Same exits on every trade (stops and targets are Nifty
  levels). Entry premium: estimate/real median 1.011, middle half 0.945-1.086. Net: estimator -Rs 3.50 lakh,
  real -Rs 3.99 lakh, so the estimator is about Rs 22 a trade optimistic, mostly on long holds: it decays
  sold premium about 0.4 points an hour faster than real (time exits Rs 240 a trade, targets Rs 62).
  Kept as is: small, always in the optimistic direction, and the gate already re-runs every trade since
  Apr 2025 on recorded prices. Backtests before Apr 2025 should be read as slightly flattering.

### 0.3 Real option minutes (decided 12 Dec 2026)
- INDstocks serves 1-minute candles of expired contracts, so the desk does not need to record them.
  Fetched 420 days (24 Mar 2025 to 8 Dec 2026): 21,232,948 candles in `data/options_1m/` (22 monthly
  Parquet files); raw copies in `Downloads\optionselling_training_data\options_1m_raw`. Some candles are
  flat with volume 0 (filled forward by the source).
- Done 12 Dec: `optionselling/option_fetch.py` runs on the server after 16:05 each day (with the desk's INDstocks
  token): it fetches every day whose two nearest expiries have now expired, 25 days a run at most, into
  /opt/optionselling/data/expired_1m/days (index.json records each day's expiries; a day written short, as
  the last 8 were, is fetched again once complete). On the laptop `python tools/pull_option_minutes.py` copies
  the new files to Downloads\optionselling_training_data\options_1m_raw and merges them into data/options_1m.

## Phase 1

### 1.1-1.4 Indicators, rules, backtester, pass gate (done 12 Dec 2026)
- `indicators.py`, `rules.py`, `backtest.py`, `walkforward.py`, `option_store.py` (see commit 6a93413).
- Walk-forward: exits (stop 0.75/1.25 ATR intraday, 1/1.5 daily; target 1.5R, 2.5R or none; buy or sell)
  chosen each year on the years before it; out of sample 2018 to 2026.
- Gate: profitable after costs out of sample, at least 100 trades, no single year carries the result, and
  still holds on recorded option prices (from Apr 2025). Run: `python tools/run_lab.py rules|models|filter|gate`;
  verdicts in `data/lab/verdicts.json` and `verdicts.csv`.

Out of sample after costs (1 lot, estimated prices; last column on real recorded prices from Apr 2025):

| Rule | Trades | Net Rs | PF | Avg R | Years up | Real prices: trades, net |
|---|---|---|---|---|---|---|
| rsi_reversal_5m | 1,711 | -313,510 | 0.66 | -0.23 | 0/9 | 348, -94,439 |
| ema_cross_5m | 2,926 | -357,364 | 0.73 | -0.20 | 0/9 | 539, -69,778 |
| vwap_pullback | 2,919 | -334,805 | 0.75 | -0.18 | 1/9 | 583, -74,795 |
| supertrend_15m | 859 | -48,244 | 0.93 | -0.05 | 3/9 | 163, -28,087 |
| orb_15m | 2,111 | -325,480 | 0.72 | -0.17 | 0/9 | 400, -80,186 |
| bb_squeeze_15m | 1,380 | -23,798 | 0.98 | -0.02 | 3/9 | 254, -52,039 |
| rsi_reversal_d | 13 | -2,779 | 0.95 | -0.05 | 1/3 | 8, -23,893 |
| ema_cross_d | 74 | +34,999 | 1.13 | +0.15 | 3/8 | 20, -13,912 |
| supertrend_d | 12 | +24,384 | 1.36 | +0.13 | 2/3 | 5, -8,615 |
| bb_squeeze_d | 30 | -22,742 | 0.81 | -0.08 | 3/6 | 7, -25,886 |

Finding: simple indicator rules on Nifty options lose after 2026 costs. The two daily swing rules that make
money have too few trades for the gate and lose on the real prices since Apr 2025.

### 1.5-1.6 ML and DL (done 12 Dec 2026)
- `features.py`: 67 scale-free inputs per decision bar, 60-bar sequences for DL, triple-barrier labels.
- `models.py`: LightGBM and a GRU + dense PyTorch net (GPU), trained year by year (train before Y-1, early
  stop on Y-1, test on Y).
- Signal models as rules: LightGBM 1,590 trades, -Rs 126,415, PF 0.86; DL 1,710 trades, -Rs 228,503, PF 0.77.
- Trade filter on the rules' signals: AUC 0.526 (LightGBM) and 0.518 (DL); top tenth wins 37% against a
  34% base. Best filtered rule: supertrend_15m + LightGBM filter, 74 trades, +Rs 15,186, PF 1.25, but
  under the 100-trade minimum and no recorded-price trades yet. All others lose.

### 1.7 Exit model (done 12 Dec 2026): not used
- `optionselling/exit_lab.py`, `python tools/run_lab.py exits` (and `exits_gain`). Every 5 minutes inside each
  intraday rule's out-of-sample trade: the 67 inputs plus the trade's state (minutes held and left, R so far,
  distance to stop and target in ATRs, trailing). Label: holding to the real exit beats closing now, on the
  backtest's own option prices. 87,562 checks from 11,906 trades; holding was better 46% of the time.
- Trained year by year (test 2021-2026). It predicts: AUC 0.63 (LightGBM) and 0.61 (DL), against 0.52 for
  the entry models. But the policy (close at the first check below a threshold chosen on earlier years) loses
  more: fixed exits -Rs 9.51 lakh; LightGBM -Rs 11.17 lakh (worse 6/6 years); DL -Rs 10.47 lakh (worse 4/6).
  Holding wins less often but by more (targets), so closing on the chance alone cuts winners.
- Also tried once: a LightGBM regression of the expected gain from holding (in R). Correlation with the real
  gain 0.01; policy -Rs 9.65 lakh (worse 6/6). Verdict: keep the fixed stop, target and trail.
- Dataset in Downloads\optionselling_training_data\algo_exit (tools/export_algo_training_data.py).

## Phase 2

### 2.1-2.3 Charts (done 12 Dec 2026)
- Charts page (Insight menu): Nifty 1m to daily, EMA 9/21/50, VWAP, Supertrend, Bollinger, RSI or MACD,
  the algo's book trades as arrows; Open in Groww and Open in TradingView. Bars from INDstocks while its
  token is valid (kept in table chart_bars), desk ticks otherwise.
- Overlays (12 Dec 2026): book trades (blue arrows), shadow trades (light blue, a toggle), each open trade's
  Nifty stop (red dashed, 'trail' once it moves) and target (green dashed), and any rule's backtest trades
  of the last 90 days (gold; `trained/algo_backtest_trades.json` from `tools/export_playbook.py`).
  Checked: on 11 Dec the backtest and the server's shadow run both sold the 25750 PE at 12:00 and took the
  target (backtest 12:19, +Rs 1,492; shadow 12:20, +Rs 1,564 on estimated quotes).

## Phase 3

### 3.2 Risk book (done 12 Dec 2026; values to approve on the Algo page)
- `algo_risk.py`. Your caps: capital Rs 2.5 lakh, at most 3 intraday trades and 1 BTST/swing a day, no
  minimum. The page refuses values above them.
- Researched defaults (changeable, not advice): risk 1% of capital a trade (Rs 2,500); stop for the day at
  -3%, for the week at -6%; pause new trades after a 10% fall from the peak; bought options need reward at
  least 1.5x risk; one trade's premium at most 25% of capital, a sold option's margin at most 60%; 10 lots.
- A book trade also needs a rule that passed the gate and a positive expected R. One position at a time.
- Sources: SEBI FY25 study (91% of individual F&O traders lost money:
  https://www.business-standard.com/markets/news/net-losses-of-traders-in-fo-widens-in-fy25-sebi-study-125070701221_1.html,
  https://moneylife.in/article/91-percentage-of-retail-traders-lost-money-in-derivatives-losses-in-fo-surged-41-percentage-to-rs105-lakh-crore-in-fy25-sebi-study/77613.html),
  risk per trade and daily limits (https://dhan.co/blog/intraday-trading/risk-management-in-intraday-trading/,
  https://www.sahi.com/courses/scalping-in-trading/scalping-risk-and-money-management,
  https://cn.tradingview.com/chart/BANKNIFTY/DSgPs1OA-Risk-Management-Position-Sizing-in-Options-Trading),
  costs (https://groww.in/pricing/futures-and-options, https://zerodha.com/pricing,
  https://www.businesstoday.in/markets/story/stt-hike-on-fo-trades-to-take-effect-from-april-1-trading-costs-to-rise-522428-2026-03-26,
  https://nsearchives.nseindia.com/content/circulars/FA73061.pdf).
- Event blackout (12 Dec 2026): no new book trade from 60 minutes before a high-importance calendar event
  (RBI policy, Fed decision, Budget; the desk's events table) to 30 minutes after it, nor one whose planned
  exit comes after the event. Limits on the Algo page. Shadow trades still run, as their backtests do.
- Expiry day: a contract expiring today is never traded (intraday rules need 1 trading day to expiry,
  swing rules 6, so a 5-day swing never runs into its expiry).
- To do: the overnight plan for swing trades (gap risk sizing).

## Phase 4

### 4.1-4.3 Paper loop on the server (done 12 Dec 2026)
- `npcore.py` and `nprules.py`: the indicator panel, the 67 model inputs and the ten rules in numpy only
  (the server has no pandas). Against pandas on 12 years: every column within 1e-7, no NaN differences;
  rule signals identical except one bar where the close equals VWAP to the last digit.
- `algo_auto.py`: on trading days 09:16-15:31, once a minute (worker thread, server only) it reads 30
  sessions of Nifty minutes and VIX 5-minute bars, manages open trades with each rule's tested exits
  (stop, target, trail on Nifty; premium stop on the contract's own candles; time exit), opens a 1-lot
  shadow trade for every rule signal, and at most one book trade from rules that passed the gate. Report on
  Telegram at 15:35. Paper only: it never sends an order.
- `tools/export_playbook.py` writes `optionselling/trained/algo_playbook.json` (each rule's exits chosen
  for the latest year, its record and verdict). Today: 10 rules, 0 passed, so the book stays flat and
  only shadow trades run.
- Tests: the loop reproduces the backtest's trades on the same bars (same entry minute, side, prices,
  exit reason; live stop exits one minute later, when the bar closes); the book keeps every limit.
- Algo page (Trade menu): status and on/off switch, book usage, open and closed trades, today's signals and
  decisions, scoreboard (backtest against shadow), the limits with Approve.
- Server dry run (12 Dec, numpy only, Friday 11 Dec's real minutes, estimated quotes): 374 steps, 0.57 s
  mean and 1.6 s max a step, 74 MB; 5 shadow trades, none in the book.
- Needs the INDstocks token each morning (Settings), as the charts and the chain do.
- Pre-open check at 09:00 (12 Dec 2026): INDstocks token, 30 sessions of minutes loaded (also warms the
  cache for 09:16), 250+ daily bars, the playbook, disk (1 GB) and memory (120 MB). Problems go to Telegram
  and the Algo page. In the session, no fresh bar for 5 minutes sends one alert a day; no entries meanwhile.
- To do: a Telegram command to switch it off (the Algo page switch works from the phone meanwhile).

### 3.1 The 61 strategies join (12 Dec 2026)
- The desk's ranker (trained/ranker.json) scores the six core credit trades, the ones it was validated on
  (from the 61 it chased the wildest payoffs). Its record: synthetic history 2014-2026 positive every year
  (+1.61% of capital a trade, gated), real NSE chains 2024-2026 +0.63% against +0.60% for a plain short straddle,
  better in 1 of 3 years. That fails the algo's rule (beat the simple baseline), so it is a shadow challenger.
- `optionselling/algo_credit.py` (CreditShadow, in the server's background beat after 15:45): on each day with
  NSE's closing chain stored, values the open shadows at that close and closes them at stop, target or expiry
  (as ranker.manage), then builds the six on the closing chain for the next weekly expiry, records all six
  with the ranker's expected result and marks its pick (or none). Expiry days are skipped: the stored chain
  holds only that day's expiry. Algo page: "Credit trades (shadow challenger)", the pick against the short
  straddle, each trade and no trade, 1 lot each. First run catches up the last 10 days.
- Dry run on the server's data (7-11 Dec): picks iron butterfly, (8 Dec skipped), straddle x3; the 7 Dec
  trades all made money at the 8 Dec expiry (pick +Rs 8,723, straddle +Rs 10,614).
- The ranker is small (11 trees, mostly day inputs): it often scores the six alike and the tie goes to the
  straddle, so in practice it decides whether to trade more than which.
- For the book: credit trades tie up Rs 52,000-1,75,000 a lot, and their stops (straddle about Rs 10,000,
  iron condor Rs 3,700, spreads Rs 2,700-3,300 in the dry run) are above the 1% risk per trade (Rs 2,500 of
  2.5L). Even a passing ranker would need a higher risk limit, which is your call, before the book could
  take one.

### 4.4 Redesign after the first test (12 Dec 2026, the user's review)
The first test (10 Aug - 11 Dec) traded only single sold options, mostly at 09:30, with no multi-day trades.
The user's rules: every instrument and the strategies; 3 trades a day intraday and multi-day together, only
one multi-day position at a time, one BTST on top; wait for quality (any time of day, empty days fine);
reward : risk at least 1:2, chosen per trade.
- `optionselling/trade_lab.py`: candidates (6 intraday rules 09:30-14:30; the 4 daily rules at 15:20 on the
  day so far as BTST and multi-day; an iron condor and an iron butterfly every close, to expiry), every
  instrument (buy, sell, debit spread, credit spread, condor, butterfly) and exit (target 2/3/4R, trailing
  or not; condor/butterfly target 50/80% of the credit at 2 or 3x the stop), simulated on recorded candles
  with slippage and charges per leg; the trade model (LightGBM + MLP, Huber on R) and the book runner.
- `tools/run_trade_lab.py simulate|fit`: 17,038 candidates since 2018 -> 373,700 outcomes (4 min); fits for
  validation (before 2025, predicting 2025-01 to 2026-08-07) and test (before 2026-08-10).
- `algo_risk`: the user's limits (above), min reward:risk 2.0 for every trade, 2% risk for BTST/multi-day
  (default to approve), open margin of all positions within capital; one intraday, one multi-day and one
  BTST may be open together.
- Result: bars chosen on validation (LightGBM, 0.3R intraday / 0.2R overnight) took 0 trades in the test;
  at a 0R bar 12 trades, +Rs 8,560 (11 intraday sells of bb_squeeze_15m signals + one BTST sell +6,667),
  entries spread over the day. Trade model AUC 0.60 (top-10% lose 52% vs 67% overall). Since 2018 every
  intraday instrument loses after costs (spreads worst, about -1.2R, because four orders' charges are large
  next to an intraday stop); only the rare multi-day signals were positive (buy +0.24R, sell +0.18R).
- Not yet in the live engine: algo_auto still runs the old playbook (it gets the new limits).

### 4.5 Free runs and the registered strategies (12 Dec 2026, the user asked: no trade limits, option buying, run the registered strategies, defined 1:2)
- Free run, every signal (model picks instrument and target among 1:2+ plans, only sizing and margin limit):
  302 trades, -Rs 74,920 (267 sells -18,067; 35 iron butterflies -56,853); 241 signals skipped for margin.
- Free run, option buying only: 492 trades, -Rs 87,272 (costs 39,815); intraday buys lose, 2 BTST buys +2,740.
- Registered strategies (`registered_track` in tools/test_report.py): 60 of the 61 built at every close on NSE
  closing chains, held to weekly expiry, stop and target at 1:2 checked each close. Buying strategies +Rs 5.6L
  together (strap +2.09L, long call +1.00L, long guts +0.92L), selling ones -Rs 7.7L; the ranker picked a short
  straddle on 60 of 81 days (-71,647). The edge in this period was multi-day option buying, which matches the
  evidence table (multi-day buys +0.24R since 2018). Idea: daily signals -> multi-day buying strategies.

### 4.6 Multi-day strategy model and a BTST every day (12 Dec 2026, the user asked for both, and "any other test")
- Why the old ranker always sold: ranker.manage() closes every buying strategy at the next close, so it never saw a
  buy held for days. `optionselling/multiday_lab.py` holds every strategy (buying and selling) to the weekly expiry
  with a 1:2 stop and target (risk floor 25 points a lot), on NSE closing chains since March 2019 (both F&O files in
  Downloads\optionselling_training_data\premium): 91,983 cases over 1,894 sessions (`tools/run_multiday_lab.py
  simulate|fit`, 2.5 min + 25 s). Walk-forward LightGBM/MLP by year 2021-2026.
- Model (LightGBM, bar 0R, picked on 2021-25): 406 trades +Rs 2,93,056 in 2021-25 (4 of 5 years up, 2023 -12k),
  2026 84 trades +24,920 (test window -25,937). 90% of picks selling (short strangle/guts/straddle). Buying only:
  +42,070 then -2,883. Tests: intraday stops +3.49L / 2026 -10.9k; costs doubled +2.01L; no exits +33k; random
  strategy -1.94L; always strap/straddle/call/put/short straddle/condor all negative over 2021-25. Bootstrap 5-95%
  of the 2021-25 total: -16k to +5.6L. Model AUC 0.62 (LightGBM), 0.64 (DL) in the test window.
- BTST every day (`tools/run_btst_lab.py simulate|fit|report` -> data/lab/btst/report.json, read by make_data):
  both directions x 4 instruments x 3 targets x trailing at 15:20 on 2,200 sessions, exit by 15:15 next day.
  DL model bar 0R (picked on 2020-25): +5.52L over 2020-25 (1,131 trades, all sells) but option prices before April
  2025 are the estimator; 2025 +78.6k, 2026 -25,450 on recorded prices. Forced every day: +4.42L then -46.7k.
  Buying every day -1.21L (2020-25), -40.7k (2026). Spreads lose (charges).
- Report: views "Multi-day model", "Multi-day, buying only", "BTST model", "BTST every day" + their tables.

### 4.6b Stops checked during the day (12 Dec 2026, the user saw a -45k multi-day loss on a 3.5k risk)
- Cause: the multi-day test checked stops only at each close (end-of-day chains) and not on expiry day; a short
  strangle (3 Nov, risk 3,512) lost 42,276 (-12R). Bad open/high/low prices on thin strikes also gave impossible
  marks (-66R on a hedged structure).
- Fix (multiday_lab): the model and the books now use the intraday-stop outcome (r_pess: stop judged at Nifty's day
  extremes, filled 10% past it or at a gapped open); every booked loss is clamped at the structure's maximum loss
  at expiry; gap_ok flags structures that cannot lose more than 2R even on a gap.
- Result (average of LightGBM+MLP, bar 0R): 2021-25 240 trades +1,52,911 (worst -8R), 2026 47 trades +47,991
  (worst -5R: the 3 Nov strangle, gapped through at the 5 Nov open). Bootstrap 5-95%: +19k to +2.85L. Gap-capped
  structures only: 2 trades (the model expects no profit from them after costs). Close-only checks for reference:
  worst -17R.

### 4.7 Stop moved to cost on every model (12 Dec 2026, the user asked; ratio left to Claude)
- Rule: once a trade is 0.5 / 1 / 1.5 R in profit, the stop moves to cost = the position's P and L back to 0 (the
  option's entry price, not Nifty's entry level: that lost ~0.6R a fill to theta and slippage). Intraday/BTST
  (trade_lab BE_LEVELS, columns *_be05/_be10/_be15): armed on the bar after the profit is reached. Multi-day
  (multiday_lab BE_LEVELS): armed after a close in that profit, then a dip to 0 during a later day exits.
- Same trades as each model chose; only the exit changes (`tools/run_breakeven_test.py` -> data/lab/breakeven.json).
  Ratio chosen per model before the test: intraday +1R (free run valid -1.53L vs -1.57L; test -93k vs -75k),
  BTST +1.5R (2020-25 +5.60L vs +5.52L; 2026 -28.8k vs -25.5k), multi-day +1R (2021-25 +1.90L vs +1.53L; 2026
  +49.4k vs +48.0k). It helps only the multi-day model; gaps still decide the worst trades.

### 4.8 Profiles (12 Dec 2026)
- Multi-day model book now exits with the stop moved to cost after a close at +1R (`multiday_lab.BOOK_VARIANT`);
  intraday and BTST keep no move (it hurt them in the test).
- `optionselling/algo_profiles.py`: Profile 1 = intraday algo inside the user's limits, 0R bar (test 12 trades,
  +8,560; saved at the user's request). Profile 2 = `tools/run_profiles.py`: every combination of intraday bar,
  BTST bar, multi-day bar and trades a day on 1 Jan 2025 - 7 Aug 2026, most profit with deepest fall <= 25% of
  capital -> multi-day 0R + BTST 0R (+ intraday 0.3R, which almost never fires), <= 2 trades a day: 257 trades
  +1.41L before, test 51 trades +8,480 (BTST +5,384, multi-day +3,096). Writes data/lab/profiles.json.
- Next: wire profiles into the desk algo (multi-day and BTST models are lab-only so far; paper only).

### 4.9 Multi-day entries at any time of day; Profile 3 (12 Dec 2026)
- Multi-day lab enters at 09:20, 11:00, 13:00 and the close (`multiday_lab.SLOTS`, `IntradayEntries`). Inside-day
  chains are priced by the anchored estimator (yesterday's surface + live Nifty/VIX; checked against NSE closes:
  median error 0%, middle half -7% to +7%). The entry day's P and L is measured on estimated prices only (entry
  and that day's estimated close), stops at minute highs/lows; real closes from then on. Features: previous close
  + gap/move/range/VIX change so far + minute. 366,545 cases; AUC ~0.59. Book picks in time order per slot.
  2021-25 +3.79L (close-only was +1.90L); 2026 +7.1k (was +49.4k); stop to cost now +1.5R (best on 2021-25).
  The 3 Feb 2026 gap made one sold strangle lose 24R (close entry, 1 day to expiry).
  `predicted_close_only.parquet` keeps the old version.
- Profile 2 rebuilt: multi-day 0.25R + BTST 0R, every instrument, <= 1 trade a day: before +1.61L, test 45 trades +7,711.
- Profile 3 (`run_profiles.py 3`, data/lab/profile3.json): hedged only, >= 20% buying -> BTST buying only 0R +
  multi-day hedged 0R, <= 2 a day: before 85 trades +76,186 (deepest fall -28k, worst -2R, 86% buying), test
  8 trades +23,321 (two winners of +10k and +15.7k carry it). Reports: reports/profiles/make_data.py -> profile2/, profile3/.

### 4.10 Profiles 1-4 with every year since 2021 (12 Dec 2026)
- Intraday trade model now has walk-forward predictions for 2021-2024 too (`run_trade_lab.py years` ->
  predicted_years.parquet, AUC 0.58-0.61), so every profile is booked from 2021 (`run_profiles.py`, years table).
- Profile 1 (own report): each year booked fresh with the user's limits: 2021 +15.2k, 2022 -0.9k, 2023 +22.4k,
  2024 +1.9k, 2025 +1.5k, 2026 -10.7k (test +8,560).
- Profile 2 settings (chosen on 2025-Aug 2026) made money every year 2021-2025 (+1.76L, +94k, +1.18L, +82k, +1.56L);
  2026 +13k. Profile 3 lost 2021-2024 (-37k): its test is probably luck.
- Profile 4: Profile 2 + intraday model on every signal above 0.1R, <= 3 a day, chosen on 2021-Aug 2026 with a
  deepest fall at most 10% deeper than Profile 2 alone (no intraday addition stays within 25% of capital):
  +6.81L vs +6.20L, fall -66k vs -62k; 2026 -1.5k; test 48 trades +11,360. 2-3 multi-day positions open did not help.
- Reports: reports/profiles/template.html + make_data.py -> reports/profile1..4 (artifacts in memory).

## Roadmap after the model review (12 Dec 2026, the user asked to record every task)
Review findings (out-of-sample, tools in this session): the intraday model has no edge (its best-scored tenth
still -0.04R after costs; about 0 before costs; spreads cost 0.3-0.5R a trade intraday). BTST made +0.18R a trade
on estimated option prices before April 2025 and -0.04R on real prices since: doubtful. The multi-day model ranks
well on real closing prices: selling +0.38R a trade (best-scored fifth) but a gap cost 24R once; buying -0.16R.
"Almost 0 loss" is not reachable; the aim is no single loss past 1-2R, capped bad stretches, and trading only where
a model is proven.

Tasks, in order (status in brackets):
1. [done, not adopted] Open interest features from NSE's daily F&O files (optionselling/oi_features.py ->
   data/lab/oi_features.parquet, 14 inputs: PCR, OI flow / build, call / put walls, fresh writing, max pain, wall
   room, futures OI build-up; the close's OI for close / 15:20 entries, the session before's otherwise). Added to all
   three models (fit_oi stages; tools/compare_oi.py). Result: no reliable edge. Multi-day with OI was no better than
   the same OI shuffled across days (a placebo) once the network averaged 5 seeds; BTST got worse (5.2L -> 2.7L
   before the test, the session before's OI no better, so not a leak); intraday unchanged. Simple rules agree: sold
   strikes beyond the OI walls lose big less often (3.4% vs 5.0% of trades past -1.5R) but average less; PCR and
   futures build-up move R by under 0.05R. Profiles 1-4 rerun with OI (OI=... run_profiles.py -> profile*_oi.json):
   all worse (2021-25 P2 6.24L -> 2.92L, P4 6.94L -> 3.28L; test P1 -9.1k, P2 +4.9k, P3 1 trade, P4 +1.6k).
   The saved profiles stay on the models without OI.
   Found on the way: the multi-day book swings a lot with tiny input changes (the placebo alone moved its 2021-25 net
   from 1.5L to 3.1L): its results carry much luck. fit_predict(dl_seeds=...) averages the network over seeds;
   using it for every model and re-choosing the profiles on the steadier predictions is a candidate next task.
2. [todo] Multi-day selling as the core, always hedged (strangle -> iron condor, straddle -> iron butterfly; test
   wing widths), no entry the session before expiry.
3. [todo] Nifty 50 breadth and heavyweight features (advances / declines, HDFC Bank, Reliance, ICICI, Infosys,
   TCS moves); daily history from Kite.
4. [todo] Volatility shape: IV skew across strikes, term structure across expiries, futures basis.
5. [todo] Re-test BTST on real-price months only (April 2025 on) before trusting it; intraday model kept as research,
   not traded.
6. [todo] Risk guards: daily and monthly loss limits per profile, a kill-switch when the last 20-30 trades fall
   below the tested range, regime gating.
7. [todo] Shadow the chosen profile on the server (paper only) for 2-3 months; keep recording intraday option
   prices and OI (the desk's recorder) so later tests run on real data.
8. [low] Chart-pattern recognition: the models already see 67 indicator inputs; image / pattern models are unlikely
   to add, try only after 1-4.

### Exits on option prices instead of Nifty's level (12 Dec 2026, the user asked after a BTST sale gave back +2.3k)
- Intraday and BTST directional trades set stop and target on Nifty (target 2-4 x the stop distance); the 15:20
  condor / butterfly and the multi-day model already exit on the position's rupee P and L.
- Test (`tools/run_px_exit_test.py`, outcomes_px.parquet from the labs' simulate_px; same trades the models chose,
  only the exit changed): BTST (all sales) 2020-25 / 2026 to 7 Aug / test: Nifty level +5.52L / -29k / +3.9k;
  option-level stop and target +5.17L / -38k / +16.3k; capped at 50% of the premium +5.37L / -49k / +10.2k; Nifty
  stop + take profit at 50% of the premium +5.61L / -39k / +0.3k (wins more often, 59% vs 57%, but cuts the 647
  sales that decay to the 15:15 exit). Intraday: no better (free run about the same, worse inside the limits).
  Not adopted. The 21 Aug sale would have made +1,951 instead of -2,702 with the 50% take-profit.

## Where to resume (12 Dec 2026, 11:30 IST)
- Report: `python tools/test_report.py --server-db <copy of desk.db>` then `python reports/algo_test_2026/make_data.py`;
  artifact https://claude.ai/artifact/De7opadChnPCV4DWzSGuRp (slug 665c60e7-043c-4b2d-a5bd-cc1b6088cab7).
- Next ideas: more multi-day signals (where the edge was), wire the trade model into algo_auto as a shadow.

- Training data: run `python tools/export_algo_training_data.py` after every lab stage or retrain (the
  user wants every dataset in Downloads\optionselling_training_data).
- After a few closes: `python tools/pull_option_minutes.py`, then rerun `tools/run_lab.py gate` with the new days.
- Fixed 12 Dec: Telegram getUpdates sent `hedge` instead of `offset` (read messages came back again).
- Then: the overnight plan for swing trades, a Telegram off command, Phase 5 after your compliance check (5.0).

## Live profile simulators and Profile 5 (13 Dec 2026)

The user asked for Profile 5 (every model on its own, no trade-count rules) and a live paper simulator for every
profile on the Algo page, running every trading day from 14 Dec. Trades are taken directly (no Telegram approval);
Telegram gets one line per book in the 15:35 report.

* Models: the three final models were refitted on everything up to 12 Dec 2026 (stage `final` of each lab) and
  exported to numpy (`optionselling/live_models.py`, files in `optionselling/trained/algo_models/`): the server has
  no pandas, LightGBM or torch. Checked against the originals: LightGBM 0 difference, the networks within 3e-7.
* Engine: `optionselling/algo_live.py`, called each minute from the algo loop (whether or not the main paper loop is
  on). The intraday model scores the six intraday rules' signals 09:30-14:30 and at 15:20 the four daily rules (BTST
  and multi-day holds) and the condor / butterfly; the BTST model scores both directions at 15:20; the multi-day
  model scores the 61 strategies at 09:20, 11:00, 13:00 and 15:28 on the live chain. The numpy daily rules and daily
  inputs were checked equal to the lab's pandas ones (40 of 40 signals on a test series).
* Books: Profiles 1-4 by their saved rules (`algo_profiles.PROFILES[n]["live"]`); Profile 5 as five books of Rs 2.5
  lakh each: intraday model, BTST model, multi-day model, naked selling (every model's single sold options) and naked
  buying (single bought options). Tables live_trades / live_decisions / live_state in the desk database.
* Exits: Nifty stop / target / trailing stop on the live 1-minute candles' highs and lows; premium stop, condor and
  multi-day P and L stops on the live chain's mid each minute; multi-day target, move to cost (+1.5R) and expiry at
  the close. Fills at the mid with the backtests' slippage and charges.
* Differences from the backtests: entries at the live mid; the 15:20 daily rules read earlier days' full bars (the
  lab cut every day at 15:20); the multi-day entries inside the day use the live chain (the lab used yesterday's
  surface); exits at the mid of the minute the level was crossed.
* Naked sales in the multi-day model need a credit of about 50 points (the lab's minimum stop of 25 points a lot
  and a 2R target within the credit), so far-from-the-money one-day sales are skipped, as in the backtest.
* 14 Dec 2026: exits are also checked halfway through every minute (user asked for every 30 seconds): open trades
  against the live Nifty price (websocket tick) and the live chain's mid; Nifty stop / target, premium stop, condor and
  multi-day P and L stops. Entries stay on the minute close (the models read completed candles). Multi-day trades now
  use Nifty's 65 lot (the desk's default unit_multiple is still 75).
* 14 Dec 2026: BTST v2 (entry 15:00-15:30, out by 09:30; last hour, 4-hour zones, Fibonacci, global/events/crisis,
  streaks) tested and deployed as separate live books (p2v2, p3v2, p4v2, p5v). Results in BTST_V2_RESULTS.md.

## 15 Dec 2026: exits and BTST risk after the first two live days

- Multi-day positions now take their profit target and stop on the position's P and L all day (minute step and half-minute
  check); the expiry-day close is the time exit when neither was reached. Until now the target was looked at only at 15:28
  (the backtest's rule), so the strangle of 14 Dec ran past its Rs 3,250 target to expiry.
- No position waits for options below Rs 1: it closes when every option in it is at Rs 1 or less, and a sold option is never
  booked as bought back below Rs 1.
- Test of the change (`python tools/run_multiday_exit_test.py`, same trades, minute path on the estimator): the all-day target
  wins more often but made less. Profiles 2 and 4's setting: 2021-25 Rs 2,13,104 -> 1,47,824, 2026 to 7 Aug 29,513 -> 744,
  test -4,514 -> -8,184; deepest fall 2021-25 -60,455 -> -45,237. Changed anyway at the user's request. The models are still
  trained on results with the close-only target.
- BTST: sized at 2%, but one lot may risk up to 3% (Rs 7,500). BTST v2 2020-25 Rs 7,68,214 -> 8,75,807 (deepest fall -96,413 ->
  -60,743), 2026 to 7 Aug -28,090 -> 85,673, test 9,719 -> 41,793. The first BTST model: 5,52,445 -> 6,52,718, -29,379 ->
  -66,760, 3,929 -> 10,979. Up to 4% added 22 v2 trades that lost Rs 28,053 together.
- Live bars no longer stop at 15:24 (FULL_DAY, 370 bars, counted as a complete day for today too): the 15:25 BTST v2 slot and
  the multi-day "close" slot run.
- Nothing is bought or sold after the 15:28 minute: the multi-day "close" entry and the expiry-day time exit moved from 15:28
  to 15:27, later checks wait for the next session (only a position whose time is over and had no price is still closed).

### Multi-day model retrained on the live exits (15 Dec 2026): not adopted

- `python/tools/run_multiday_retrain.py outcomes | fit | report` (data/lab/multiday_retrain.json): 366,345 lab cases walked minute by
  minute with the live exits (estimator path pulled to each day's real option closes; with the old exits it agrees with the lab,
  correlation 0.90), then five networks per target, walk-forward 2021-26, both booked on the live exits.
- Ranking of trades (rank correlation with the result) is lower for the new model in every period: 0.113 / 0.129 / 0.154 against
  0.144 / 0.155 / 0.181 (2021-25 / 2026 to 7 Aug / test).
- Net, old -> new, bar 0 (Profile 5): 2021-25 Rs 1,81,957 -> 2,17,155; 2026 to 7 Aug 18,177 -> 1,904; test 6,535 -> -25,391.
  Bar 0.25 (Profiles 2 and 4): 88,344 -> 29,984; 5,068 -> 26,898; -6,462 -> 6,422. Single networks swing more than the difference.
- The desk keeps its current model. On these prices the all-day target itself costs less than the first test showed (five networks,
  2021-25): bar 0 Rs 2,03,121 -> 1,81,957, bar 0.25 1,29,720 -> 88,344.

### Multi-day model: a second try to beat it, 15 Dec 2026 (not adopted, live model unchanged)

`python/tools/run_multiday_tune.py`: 21 recipes (strategy as a category, recent results per strategy, weight on trades one lot fits,
live exits, several exits at once, network sizes, LightGBM) and 6 blends, five networks each, scored on 2021-25 only. Chosen there:
"several exits", picking only from trades whose lot fits the 2% limit. Then ten fresh networks each, 2026 read once for this choice
(book net, both trading as often as the live model does at that bar; data/lab/multiday_tune.json):

| | 2021-25 | 1 Jan-7 Aug 2026 | Test (10 Aug-11 Dec) |
|---|---|---|---|
| Live recipe, like bar 0 | 3,05,949 | 13,608 | 8,359 |
| Chosen, like bar 0 | 2,01,335 | -16,799 | 19,109 |
| Live recipe, like bar 0.25 | 1,32,251 | -7,587 | 2,420 |
| Chosen, like bar 0.25 | 2,15,464 | -3,847 | 9,146 |

- Over every 2026 signal the chosen one earns Rs 216 less a signal at bar 0 (95%: -711 to 239) and Rs 82 less at bar 0.25 (-902 to
  429). Its 2021-25 lead at bar 0 (332,307 against 196,127 in the search) was gone with fresh networks: the choice was luck.
- Networks trained alike differ a lot: the live recipe's ten made 1,44,727 to 3,03,306 in 2021-25 at bar 0.
- Strategy as a category ranks better (0.205 against 0.173 within a minute) but did not make more money.
- 2026 has now been used for this choice too. The next honest test is live paper trades.

### The second multi-day model is live in every book (15 Dec 2026, the user's decision)

After the comparison above the user chose the new model for all profiles that trade multi-day (2, 3, 4 and 5). It is
`trained/algo_models/multiday_v2` (`run_multiday_tune.py live`: ten networks, four kinds of exit, every case to 11 Dec 2026); the
first one stays in the repository as `multiday` and for the golden tests. To go back: `MULTIDAY_MODEL` and `MULTIDAY_BAR` in
algo_live.rs, and the "lot within 2% first" filter in `take`. Bar 0.31 in Profiles 2 and 4 (as often as the first model above 0.25),
0 in Profiles 3 and 5. With the desk's rules, multi-day alone, walk-forward (first -> second):

| | 2021-25 | 1 Jan-7 Aug 2026 | Test |
|---|---|---|---|
| Profiles 2 and 4 | 1,32,251 -> 2,17,787 | -7,587 -> -3,847 | 2,420 -> 6,841 |
| Profile 5 | 3,05,949 -> 2,39,859 | 13,608 -> 7,766 | 8,359 -> 9,170 |
| Profile 3 (hedged only) | -874 (1 trade) -> -59,857 (54) | 0 -> 10,898 (7) | 0 -> 12,093 (3) |

### Strategy reviewer and fill tracking (16 Dec 2026, branch `feature/strategy-reviewer-fill-tracking`)

- Fill tracking: `dcore::fills` keeps a `fills` table in the desk's database: every leg the algo books and SimLab fill,
  the price the decision used against the price booked, with the chain's bid, ask and mid at that moment (paper,
  practice, and "real" for broker fills once wired). A market order's price is the touch, so `touch - mid` is measured
  slippage and `touch - filled` is how optimistic the book was.
- Strategy reviewer: `optionselling/reviewer.py` (8 overfitting and 8 fill checks; fail blocks, warn passes with a flag,
  missing means "incomplete"), run with `python tools/review_result.py` (`btst-v2`, `multiday-v2`, any result JSON;
  `--fills desk.db` for measured slippage). Reports in `reports/reviews/`.
- First verdicts: BTST v2 fail (2026 loses per trade against 2021-25; bootstrap deepest fall Rs 83,567 at the 5% end
  against a Rs 25,000 stand-in limit; two stops filled at 15:29). Multi-day v2 fail on the recorded evidence (test keeps
  46% a month; the choice's lead was luck); its trade-level checks wait for `run_multiday_tune.py export` on the laptop.

### Step 3: market data and the shared chart model (16 Dec 2026, branch `feature/market-data-chart-model`)

- Data layout (`optionselling/market_data.py`) under `Downloads/optionselling_training_data/chart`: `markets.csv`,
  daily and hourly bars per market, the F&O stock list, and Nifty / Bank Nifty weights (real snapshots or factsheets,
  drifted with prices between them). `python tools/fetch_chart_data.py all --out ...` fills it on the laptop: about
  50 world indices, commodities, currencies and large world stocks from Yahoo (daily since 1990, hourly for 730 days;
  no paid minute data), NSE's F&O list and each stock's Yahoo bars, and today's weights from NSE (run monthly).
  `repo` imports what the repo ships (Nifty and Bank Nifty OHLC with India VIX; S&P 500, Nasdaq 100, Nikkei and
  US VIX closes). The cloud session could not reach Yahoo or NSE, so the first training used the repo import only.
- One chart model (`optionselling/chart_model.py` data and targets, `chart_net.py` the network): a GRU over 60 daily
  bars plus scale-free summary inputs gives a 32-number chart vector; one linear head per user. Targets for the next
  1-5 sessions in sigma units: gap, next day's low and high, 5-day low, high, worst and best close (5/50/95%
  quantiles), a 2-sigma day, and the standard trade's stop, target and tail (long and short). Close-only markets
  train only the close-based heads. Pretrained on every market, then only the heads refitted per index.
- Run: `python tools/run_chart_model.py --data ...` (about 15 minutes on 4 cores). Report and reviews in
  `reports/chart_model/`. Fit to 2021, early stopping 2022-23, choose 2024, hold-out 2025, 2026 seen.
- Forecast skill over climatology (risk targets, both indexes, 2024 / 2025 / 2026): pretrained + index heads +3.3% /
  +1.1% / +3.4%; LightGBM on the index alone (the bar) +1.6% / +0.4% / +0.8%; LightGBM on every market +2.6% /
  +0.9% / +1.1%; the same network on the index alone about 0. The encoder beats the bar in every year; the gain is small.
- As a filter (value beyond as many random skips, 2025-26): on the trend trade every model loses (direction is not
  predictable): reviewer fail. On an option seller's range (strikes 2 sigma, added after the trend result) the
  model saves Rs 3.47 lakh but LightGBM on the index alone saves Rs 3.79 lakh; reviewer fail on the bootstrap only
  (5% deepest fall Rs 47,389 against the Rs 25,000 stand-in), the other 7 overfitting checks pass.
- Not done here: the chart-image challenger, Part 1 and Part 3 heads, the Rust port (weights export as `.npz`).

## Bank Nifty (branch `banknifty`, started 14 Dec 2026 03:40 IST; plan in BANKNIFTY_PLAN.md)

User rule: all of this on the local branch `banknifty` only; nothing on main, nothing pushed, nothing deployed.
(15 Dec 2026: the user asked for the branch to be pushed to GitHub; still nothing on main, nothing deployed.)

### Phase A: one process, one underlying
`optionselling/underlyings.py`: `OPTIONSELLING_UNDERLYING=banknifty` (default `nifty`) switches lot (30), strike
step (100), point settings (spread wings 200, condor 300, butterfly 400, multi-day stop floor 50 points), the model
folder (`trained/banknifty/`), daily history, minute series (`banknifty_1m`), expiry calendar (real expiries from
the bhavcopy, then last Tuesday of the month), lab folder (`data/lab/banknifty`), model-inputs folder
(`data/model/banknifty`) and option surfaces. With the variable unset every Nifty value is unchanged
(checked: lot 65, step 50, wings 100/150/200, desk default multiple 75).

### Phase B: data
- Daily: Kite NIFTY BANK (260105) 2008-01-01 to 2026-12-11, 4,680 days, India VIX joined from the Nifty file
  (`trained/banknifty/banknifty_vix_daily.csv`); Yahoo ^NSEBANK agrees within 0.5% on all days but one.
- 1-minute: Kite, 73 calls of 60 days, 9 Jan 2015 to 11 Dec 2026, 1,102,501 bars over 2,953 sessions
  (`data/minute/banknifty_1m.parquet`; raw JSON in Downloads\optionselling_training_data\banknifty\history_raw).
- Daily chains: NSE bhavcopy BANKNIFTY rows 2015-2026, 3.57M rows (Downloads\...\banknifty\premium).
- Expiries: 490 near expiries (weekly May 2016 to 13 Nov 2024, then monthly) in `trained/banknifty/expiries.csv`
  (tools/build_banknifty_data.py drops long-dated contracts listed under older weekday rules).
- Recorded option minute candles: none for Bank Nifty (INDstocks history is Nifty only here); labs use the estimator.

### Phase C: daily models on Bank Nifty (trained/banknifty/, retrained from scratch)
| model | result (walk-forward, unseen days) | used |
|---|---|---|
| volatility | GJR-GARCH beats 20-day realised in all 3 periods (QLIKE +0.77%); HAR-RV does not (-0.20%) | yes (GARCH) |
| regime | explains 25.4% of next-5-session volatility vs 5.6% for the rules (Nifty: 12.8%) | yes |
| fall | 77-83% inside the 10-90% range on 540 falls since 2019; quantile loss 5-11% better than any day | yes |
| gap | +4.0% vs all past gaps (last 1,250 nights, VIX-scaled); events / US cue add nothing | yes |
| option estimator | 2026 held out: anchored median error 7.1% (Nifty 7.1%), day-change corr 0.989, model alone 16.5% | yes (labs) |
| premium | IV change +11.6% but premium 15.1% worse than "IV unchanged" | no |
| move | 4 folds, no edge after costs vs "follow yesterday" | no |
| ranker | credit trades lose on Bank Nifty (synthetic -1.29%/trade, straddle -2.24%); real chains only 126 sessions | no |

### Phase C: labs on Bank Nifty (estimated option prices everywhere: no recorded Bank Nifty candles)
- Starter rules (walk-forward 2018-2026): every intraday rule loses (pf 0.66-0.82) except bb_squeeze_15m (flat);
  daily ema_cross_d 91 trades +2.37 lakh, pf 1.62, 7 of 9 years up; supertrend_d 12 trades +26.8k; bb_squeeze_d +19.2k.
- BTST (48 choices a day at 15:20, LightGBM + MLP walk-forward by year 2020-2026): main book 483 trades +3.11 lakh,
  58.6% won, 0.15R, deepest fall -56.9k, but 2026 -78.0k (28 trades, 25% won). Nearly all sold options; random
  choice -16.4 lakh. Fine-tuning the Nifty network (pretrain on Nifty's 105k BTST rows before each year, then
  Bank Nifty at lr 3e-4) did not beat the network trained on Bank Nifty alone (daily best above 0: 0.016R vs 0.056R
  a trade; rank correlation the same 0.238): not adopted.
- Intraday trade lab: 17,344 candidates 2018-2026 (14,710 intraday, 2,200 condor/butterfly, 217 BTST, 217 swing),
  381k outcomes; LightGBM + MLP fitted for validation, test and 2021-2024. Profile 1 (intraday model inside the
  user's limits, 0R bar): 2021 +10.6k, 2022 -25.1k, 2023 -23.1k, 2024 +1.2k, 2025 +12.2k, 2026 to Aug -8.2k,
  test 10 Aug-11 Dec 2026 9 trades +1.7k. No edge on Bank Nifty intraday.
- Multi-day lab (after the expiry fix: real Bank Nifty expiries, weekly to Nov 2024 then monthly): 376,257
  cases over 1,862 sessions 2019-2026; sold structures +0.03..0.07R on average, bought ones -0.04..-0.06R.
- Profiles on Bank Nifty (same search rules and periods as Nifty; Bank Nifty lot 30; multi-day column p_dl as
  Nifty's report chose before its test). Year results (trades, net Rs, deepest fall):
  | profile | 2021 | 2022 | 2023 | 2024 | 2025 | 2026 | test 10 Aug-11 Dec 2026 |
  |---|---|---|---|---|---|---|---|
  | 1 intraday | 50 +10.6k | 27 -25.1k | 65 -23.1k | 18 +1.2k | 50 +12.2k | 36 -6.4k | 9 +1.7k |
  | 2 combined | 124 +2.19L | 185 +2.42L | 213 +1.12L | 125 +62.7k | 92 +34.0k | 46 +4.3k | 20 -37.9k |
  | 3 hedged | 19 -63.6k | 17 -3.7k | 18 +30.1k | 5 -10.0k | 23 +49.2k | 7 +25.9k | 2 +11.3k |
  | 4 combined+intraday | 129 +2.42L | 184 +2.65L | 216 +1.12L | 128 +77.7k | 96 +38.2k | 55 +24.7k | 21 -41.5k |
  Reading: the edge is in the weekly-expiry years and fades in the monthly-only era (2025-26), as the plan warned;
  the unseen test loses on Profiles 2 and 4 (BTST -34.8k). Nothing here passes the gate for live use; at most
  shadow books. Profile 3 (hedged) is the only one positive in the monthly era, on 30 trades.
- Live models exported to trained/banknifty/algo_models (intraday 210 trees, BTST and multi-day 5-seed MLPs,
  numpy matches the source to 5e-7); loading all three adds 17 MB (fits the 1 GB server, not deployed).
- Desk (local check only): Bank Nifty desk runs from the same code with OPTIONSELLING_UNDERLYING=banknifty on
  its own db; Models and Algo pages serve Bank Nifty numbers. Not deployed (user rule for this branch).
- Datasets: Downloads\optionselling_training_data\banknifty\ (daily models, premium chains, minute bars, model
  inputs, every lab's cases and predictions, profiles, live models; about 0.7 GB for the algo part).

## Trade management: exits, adjustments, a filter and the master manager (22 Dec 2026)

- 28 exits and adjustments on the replayed books and 8,189 replayed sold trades: none passes the reviewer. Rolling the
  tested side 4 strikes at -0.4R and moving the stop to cost at +1.25R look best on the replays, not on the real books.
- Trade filter on the overnight gap risk at entry: fails, and makes both real books worse in 2025-26.
- Master manager (stage 1 on 264 markets, stage 2 three chances for an open trade): a small gain on every book in both
  periods, fails the reviewer. The 264 markets did not help the trade model. It does not cut the worst overnight losses.
- Today's exits stay on every profile but 6. On Profile 6 the manager acts on Nifty's multi-day trades, and a copy of each trade keeps today's exits.
- On the others the desk runs the manager in watch-only mode (crate `master`, `opening::master_watch`, switch
  `OPTIONDESK_MASTER_WATCH=1`, GET /data/master_manager): 0.9 MB of memory; books other than Profile 6 trade the same with it on or off.
- Report and how to run it again: python/reports/manage/README.md.
