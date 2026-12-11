# Algo trading plan: Nifty options (draft for approval, 11 Dec 2026)

Goal: the platform finds the best Nifty option trade (a strategy or a single call or put, bought or sold),
or decides to stay out; then it enters, places SL and target, trails, exits, and reports. It covers
intraday and swing trades (a few days). Other indices and stocks come later.

Rule for every step: nothing trades with real money until it has passed a backtest after costs, then
paper trading, then live trading at 1 lot with approval for each order. You approve each gate.

Each step lists what gets built, when it counts as done, and your decision where one is needed.

---

## Phase 0: Data groundwork

**0.1 Nifty 1-minute history**
- Fetch Nifty 50 and India VIX 1-minute candles from Kite, which has them from January 2015 (about 12 years, checked 12 Dec 2026), and refresh them every evening.
- Groww keeps only 90 days of 1-minute candles and INDmoney 7 days, so they are only fallbacks for recent days. TradingView has no data API, and its terms forbid automated download.
- 1-minute prices of expired option contracts aren't available from any of these. They come from our own recordings (0.3), or from a paid NSE data vendor if we decide to buy them later.
- Store them as Parquet files queried with DuckDB (the next item in the tech stack doc).
- Done when: years of 1-minute bars are stored, gaps are reported, and the refresh runs on its own.

**0.2 Option prices for backtests**
- Estimate each option's premium at any minute from Nifty and IV (VIX plus the smile, fitted on 3 years of NSE closing chains).
- Check the estimate against our recorded 5-minute live chains, and show the error.
- Full costs on every trade: brokerage, STT, exchange charges, SEBI fee, GST, stamp duty, and slippage on the bid-ask spread.
- Done when: the estimated premiums are within a stated error of the real recorded ones.

**0.3 Better live recording**
- Record ATM ±10 strikes every minute during market hours (instead of the whole chain every 5 minutes).
- This builds real intraday option history for testing later.
- Your decision: OK to use about 5 MB a day on the server?

---

## Phase 1: Indicators, rules, backtests

**1.1 Indicator engine**
- RSI, SMA and EMA, MACD, VWAP, Supertrend, Bollinger Bands, ATR, ADX, pivots and support/resistance, opening range.
- Runs on 1, 5 and 15-minute and daily candles.
- The same code runs in backtests and live, and only sees candles that have closed (no look-ahead).
- Done when: the values match a reference library in tests.

**1.2 Rule format**
Each rule states:
- the entry conditions
- the trade: buy CE or PE, or sell CE or PE
- which strike (ATM, or OTM by delta) and which expiry
- SL, target and trail, in Nifty points, ATR or premium %
- the time exit (for example 15:15 for intraday), maximum hold days for swing, and maximum trades a day

Starter set:
1. RSI reversal with a trend filter
2. EMA 9/21 crossover
3. VWAP pullback
4. Supertrend flip
5. 15-minute opening range breakout
6. Bollinger squeeze breakout

Each comes in an intraday and a swing version.

**1.3 Single-leg backtester**
- Minute by minute, with intraday SL, target and trail checks (the daily backtests can't see these).
- Walk-forward: rules are tuned on older years and tested on years they never saw.
- Report:
  - win rate, average win and average loss, and expectancy after costs
  - maximum drawdown and losing streaks, and trades per month
  - results by year and by regime
  - the trades listed, so you can look at them on the chart

**1.4 Pass gate**

A rule may trade only if all of these hold:
- it makes money after costs on unseen years
- it has at least 100 trades
- no single year carries the whole result
- it still holds on our real recorded chains

**You approve which rules pass.** Expect most rules to fail; that is the point of the gate.

Steps 1.5 to 1.7 are each built twice: an **ML** version (LightGBM on prepared features) and a **DL**
version (LSTM, TCN or a small Transformer on the raw minute sequences of Nifty, VIX and the chain). Both
use the same data, the same costs and the same tests, so they can be compared fairly.

**1.5 Trade filter on rule signals (meta-labelling), ML and DL**
- When a rule fires, the model decides whether to take the trade or skip it, and how big to make it.
- Its inputs: regime, VIX, time of day, distance from VWAP and the EMAs, recent range, days to expiry, the event calendar, and OI changes. The DL version reads the last few hours of candles directly.
- Done when: it beats the same rule with no filter, after costs, on unseen years.

**1.6 Signal model, ML and DL**
- Predicts the next 15 to 60 minutes of Nifty, and is used as a rule of its own.
- The daily move model found no edge, so expectations are modest.
- It goes through the same pass gate as every other rule.

**1.7 Exit model, ML and DL**
- From the open trade's state, estimate the chance of reaching the target before the SL.
- It can tighten the SL, extend the target, or exit early.
- It is tested against the fixed SL, target and trail.

**1.8 Model scoreboard**
- Every model (ML, DL, and the plain rule with no model) is scored on the same unseen years, then
  side by side on live data in Phases 4 and 5.
- DL is trained on the laptop's GPU (GTX 1650, 4 GB) with PyTorch and exported to ONNX, so the 1 GB
  server only runs the finished model. ML trains on the laptop's CPU.

---

## Phase 2: Charts

**2.1 Chart page**
- Built with TradingView Lightweight Charts, stored with the desk, so it works on the server and on the phone.
- Candles at 1, 5 and 15 minutes and daily, with indicator overlays and RSI and MACD panes underneath.

**2.2 Algo overlays**
- Entry and exit arrows with the reason.
- SL, target and trailing stop as lines that move live.
- Backtest trades shown on history.

**2.3 Open in Groww and Open in TradingView buttons** for the same symbol.

- Done when: you can open any backtest or live trade and see on the chart why it happened.

---

## Phase 3: One decision engine

**3.1 Indicator rules join the generator**
- Each scan compares the 61 strategies, the rules that passed, and "no trade".
- It ranks them by expected value per unit of risk, takes the best or nothing, and never opens trades that conflict.

**3.2 Risk book (your numbers)**
Limits:
- capital, risk per trade, daily loss limit
- maximum open trades, maximum lots, maximum trades a day

Checks and rules:
- a margin check before each entry
- no new intraday entries after a set time
- the event blackout (RBI, FOMC, Budget) and expiry-day rules
- swing trades go through the overnight plan

**Your decision: the limit values.** I won't choose amounts for you.

---

## Phase 4: Unattended paper trading on the server (4 to 8 weeks)

**4.1 Scheduled loop**
- Pre-open checks (broker token, data feed, server health).
- A scan every minute.
- Paper entry, then the exit guard trails and exits.
- Intraday square-off at the set time, and the evening report.
- If the server or the feed fails, no new entries, and you get an alert.

**4.2 Telegram**: entry and exit alerts with the reason, SL and target; a daily summary; the kill switch from the phone.

**4.3 Scoreboard**
- Paper results against the backtest for the same rules, rule by rule.
- The champion model against every challenger (ML, DL and the plain rule), all on the same live data.

**Your gate**: paper results consistent with the backtests. A rule that drifts is switched off.

---

## Phase 5: Live at 1 lot, approving each order (4+ weeks)

**5.0 Compliance check (your step)**
- Confirm with Groww what SEBI's retail algo rules need for your account: a static IP (the Oracle server has one), API key setup, order tagging, and order-rate limits.

**5.1 Approve each order**
- The engine proposes a trade on Telegram with Approve and Skip buttons.
- On Approve: a limit order through Groww, then the SL on the exchange where the broker allows it, otherwise held by the exit guard. The target and trail are managed by the guard.

**5.2 Matching with the broker**
- Every minute, the desk's positions and orders are compared with Groww's.
- On any mismatch: alert and no new trades.
- Rejected orders, partial fills, an expired token, a server restart and network loss each have a safe outcome, tested beforehand.

**Your gate**: live fills and results match paper within the expected slippage.

---

## Phase 6: Fully automatic

- Remove the approval step only for rules that passed Phase 5.
- The kill switch, daily loss limit and every hard limit stay.
- A rule is switched off on its own if its live results fall below its tested range.
- A monthly review of every rule: keep, retune or retire.

---

## ML and DL across the plan

Already trained and used by the desk:
- volatility, regime, fall and gap models
- the strategy ranker

Trained but kept off because they showed no edge: the premium and move models. They are retried with
the minute data, in both ML and DL versions.

**Data used**: everything that helps.
- Nifty and VIX 1-minute data from 2015 (Kite)
- Nifty and VIX daily data from 2008
- 3 years of NSE closing option chains
- our recorded live chains
- the event calendar and overseas closes
- news headlines
- the estimated intraday option prices (0.2)

**ML and DL both built, live testing decides** (your decision, 12 Dec 2026):
- One model is the **champion**: the only one whose decisions are traded, first on paper and then live.
- All the others run as **challengers in shadow**: on the same live data, every prediction is logged and
  scored as if it had traded, with costs.
- A challenger replaces the champion only when it has beaten it on live data for a set number of weeks
  and trades. You approve every switch.
- Each month the scoreboard shows, for every model, whether to keep it, improve it (retrain, more data,
  new inputs) or drop it.
- 3.1: the ranker is retrained to compare the strategies and the rules together; position size follows
  the champion filter's win probability.
- 4.3 and 6: drift checks. A champion whose live results fall below its tested range hands over to the
  plain rule or the next best model, and is retrained.

The rule for every model stays: it must beat a simple baseline after costs on data it never saw, or it
can't become champion.

**Phase 8: keep improving (runs alongside Phases 4 to 7)**
- Retrain DL on the growing 1-minute chain recordings (0.3); they are what DL needs most.
- Add market depth data once we record it.
- News: a small finance language model to tag headlines (event type, sentiment), in ML and DL versions, feeding the event pause.
- Not planned: reinforcement learning for trading decisions, which overfits easily on one instrument.

---

## Phase 7: Expand

1. Bank Nifty and Sensex options (the same engine, with their own data and their own pass gates)
2. A scanner of F&O stocks
3. Swing trades in cash stocks

---

## Rough timing

- Phases 0 to 3: build work, about 3 to 4 weeks of sessions (building ML and DL adds about a week).
- Phase 4: 4 to 8 weeks of calendar time (paper trading can't be rushed).
- Phase 5: 4+ weeks.
- Phase 6: only after that.
