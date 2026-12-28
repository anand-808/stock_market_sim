# Stock options picker (expansion plan Part 2b)

Picks which F&O stocks' options to trade, **in the simulator only**. Nothing here sends a broker order.

## What it does

On the Market page, the **Stock picks** card (below the stock option chain):

1. **Scan.** Every F&O stock from INDstocks' instrument list, with ~85 sessions of daily candles from
   `/market/historical/1day` (5 codes per call, the broker's limit; kept 5 minutes in market hours, until the next session otherwise;
   **Scan now** fetches again).
   * Hard filters: price at least Rs 50, average daily turnover at least Rs 25 crore over 20 sessions.
   * Movement scan: volume at least 1.5x its 20-day average, range at least 1.5 ATR, gap at least 0.75 ATR, move at
     least 1 ATR, or a close past the 20-day high or low.
   * Rank, version 0: expected move in ATRs times confidence, from chart measures (day's move, 5-day move, 20- and
     55-day breakouts, close in the day's range, volume). This stands in for Part 1's stock forecaster, which does
     not exist yet. Top 10 shown.
2. **Option chooser**, per pick: the first expiry that leaves room to hold 5 sessions and still close before expiry
   week. A long call or put at the money; a debit spread out to the 2-ATR target only when at-the-money IV is 1.25x
   the stock's own volatility or more; or no trade. Each is valued at the stock's 1-ATR stop and 2-ATR target
   (Black-Scholes, half the holding time gone, chance of the target 1/3 plus a quarter of the confidence), and the
   best expected result per rupee at risk wins if it clears +0.05. Live contracts must have OI of 50 lots and a
   spread under 5% of the price where the chain shows them.
3. **Size and book.** Bucket Rs 2.5 lakh; risk per trade 0.5% of it (the loss if the stock hits its stop, never more
   than the premium); at most 5 open stock trades, 1 per stock, 2 per sector; one trade's premium at most a fifth of
   the bucket. These are editable under "Stock options book settings" (saved in the shared folder,
   `stock_picker.json`).
4. **Trade** opens the pick in the simulator as trades on other instruments, titled `Picker · SYMBOL · Sector ·
   trade`, after checking the book again. A bought option gets the option's prices at the stock's stop and target
   as its stop and target. A spread's legs have no levels yet.

If the broker can't give a pick's chain, a simulated one at the stock's own volatility stands in; its prices then
move only with time (as on the stock chain card), so such a trade does not follow the stock.

## Version 1 (Python)

`python/optionselling/stock_picker.py` holds the same scan (the Rust module is checked against it by
`python/golden/gen_stock_picker.py` -> `rust/golden/data/stock_picker.json`), the standard trade's label (enter at the
next open, 1 ATR stop, 2 ATR target, 5 sessions, 0.1% costs, stop first when a bar touches both), the training data,
a LightGBM ranking model (lambdarank, one group per day) and the walk-forward test: top 5 picks' average R against
5 random stocks from the same list and the 5 biggest volume spikes, year by year.

On the laptop, after `tools/fetch_chart_data.py`:

    python tools/train_stock_picker.py

writes `optionselling/trained/stock_picker/` (picks.json, walkforward.json and .md, and ranker.txt only if version 1
beats version 0, random picks and volume spikes on the test years). The desk serves version 0 until then;
serving version 1 needs the ONNX step from the plan.

## The learned ranking beside the rule

The desk keeps serving the rule. Beside it, the evening job `record stocks` (RECORDERS.md) ranks the same stocks with the
model trained in phase 2 (STOCK_MODELS.md) and logs the top 10 of both, each scored five sessions later. `/data/stock_picks`
carries the learned ones under `learned`: `picks` with an option trade each, `so_far` for the running comparison, and a
book of their own. `{"action": "trade", "symbol": ..., "ranking": "learned"}` opens one in the simulator, titled
`Learned picker · SYMBOL · ...`. The Option trades page shows both side by side.

## Not covered yet

* F&O ban list and results dates: no live source is wired, so neither filter runs on the desk (the card says so).
* Cash-only stocks and breakout suggestions (Telegram, Groww link).
* Beta-weighted direction across stock and index trades.
* The chart data's F&O list is today's, so v1's training has survivor bias until each day's list comes from the
  F&O bhavcopy.

## Every pick, one lot (phase 4, the default)

Anand's plan: no limits for now on how many trades, so that every pick can be compared. With `every_pick: 1` in the picker's settings
(`stock_picker.json`, or "How many to take" on the Option trades page):

* On trading days at 9:20 the Nifty desk opens one lot of each pick that both rankings logged the evening before, each in its own simulator
  book. The bucket, risk, open-trade and sector limits are off; one trade a stock and book still holds.
* A stock in the F&O ban list, or with results due while the trade would be held, is left out. The desk log says which and why.
* A pick's stop and target are the option's prices at one normal day against it and two for it. When the option's real price does not
  fit them (it costs less than its worth at the stop, seen on 24 Dec 2026), they go on the stock's own price
  instead, as a pair of GTT exits, and the desk log says so. Before 29 Dec 2026 such a trade opened with neither.
* The Stocks simulator and the Option trades page fold each list's trades into one row: how many, how many lose, how many hold the same
  option as the other list's, how many have no stop, and what they come to.
* At 15:20, trades held for `hold_days` sessions, or whose expiry is `exit_before_expiry_days` away, close. Single options also
  have their stop and target. A spread has none in the simulator, so it runs to its last session.
* `every_pick: 0` brings back the limits, and nothing opens by itself.

Nothing here reaches the broker. Code: `DeskState::picker_beat` in `crates/app/src/stock_picks.rs`.
