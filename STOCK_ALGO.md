# Stock algo (22 Dec 2026, paper only)

A program of its own that picks stocks and trades their options on paper. It copies the F&O algo's two profiles and shares nothing with
it: its own file, capital, margin and rules. It cannot place an order.

## What it does in a day

`optionselling-rs record stock_algo --db <desk database>`, one process from 08:50 to 15:31.

1. **Before the open:** the F&O stocks and their contracts, 645 days of candles, last evening's forecasts (`record stocks`), the ban list.
2. **10:15 to 14:20, every five minutes:** one call reads every stock. A stock is a signal when it goes through its 20-day high or low, moves
   one average day, opened far away, or is on last evening's list. **Each signal is decided on once, when it is first seen**, on its own.
3. **15:20:** every breakout, move and gap that still stands is decided on for the night (BTST, BTST v2, multi-day).
4. **A decision:** the real quotes of the stock's options are read; the models give each possible trade (up or down; bought, sold, debit or
   credit spread; strangle, straddle, condor, butterfly) its expected result in R. The best one of each stock at 0.10R or more is a trade, at
   most 3 a day a book. Stocks in the F&O ban and quotes wider than 8% are left out.
5. **Every minute with a trade open:** stops, targets and time. Bought at the ask, sold at the bid.

There are no entries at 9:15: the tests know the gap only once it has happened.

## The books

| Book | Trades | Out |
|---|---|---|
| P5 Intraday | from 10:15 | stop 0.4 of an average day on the stock, target 2 to 4 times that, 15:15 |
| P5 BTST | 15:20 | stop 0.5 of an average day, target, next session 15:15 |
| P5 BTST v2 | 15:20 | next session from 9:20 |
| P5 Multi-day, P5 Naked selling, P5 Naked buying | from 10:15 and at 15:20 | on the trade's own result: stop at 1R, target, stop to cost after a close at +1.5R, 5 sessions |
| Profile 6, **off** | all of the above in one book, at most 3 multi-day trades open | the same, and the trade manager |

**Capital:** Rs 2.5 lakh a book. 2% of it is risked on a trade, and never less than one lot: a stock is not skipped because its lot is
large. The margin is shown, not refused.

**Profile 6 is switched off** in the release of December 2026 (`on: false` in `book.rs`); its page says so. `OPTIONDESK_STOCK_P6=1` in the job's
environment runs it.

**Trade manager (Profile 6):** looks at each multi-day trade at 15:20 and closes it when it expects to lose 0.15R more. A copy of the trade
keeps today's exits, so the page shows what the manager is worth.

## Where things are

- `rust/crates/recorder/src/stock_algo/`: `mod.rs` (the day), `book.rs` (books, file), `maths.rs` (inputs, prices, models)
- `<recorder folder>/stock_algo.db`: trades, decisions, signals seen
- `/data/recorder/stock_algo` and the **Stock algo** page (`rust/ui_static/stockalgo.js`)
- `python/optionselling/stock_algo.py`, `python/tools/train_stock_algo.py`, results in `python/reports/stock_algo/README.md`

Test results in short: **every book fails the reviewer**, and 3 of its 16 checks could not run. Profile 5 runs on paper all the same, by choice.

## Train it again

    python tools/train_stock_algo.py tables --chart-dir ~/Downloads/optionselling_training_data/chart
    python tools/train_stock_algo.py walk --model btst --seed 0      # each model, seeds 0 to 2
    python tools/train_stock_algo.py strict --chart-dir ...           # the test to go by: inputs stop before the order is filled
    python tools/train_stock_algo.py books                           # the reviewer, on that test
    python tools/train_stock_algo.py manager
    python tools/train_stock_algo.py export                          # writes the desk's models and the Rust test's numbers

`tables` also needs `forecasts.pkl` (the forecaster's walk-forward chances) and `lots.csv` in the work folder.

Checks: `python -m pytest tests/test_stock_algo.py`; in `rust/`: `cargo test -p recorder --test test_stock_algo`.

## On the servers

One word in `deploy/recorders/recorders.conf`, on the server that has `stocks` and `calendar`. Not deployed.
