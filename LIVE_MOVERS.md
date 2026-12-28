# Live movers

The first tab of the Breakouts page: every busy NSE stock that is up 4% or more today, whether it keeps going, and how
the earlier ones ended. **Information only.** It opens no trade in any book and no order can come from it.

## Why it is there

A breakout here means a stock that is up 5%, 10% or more on the day. From 10 to 23 December 2026 liquid stocks did that
266 times, and 18 of those were F&O stocks, the only ones the breakout plan looks at. None of the 18 got a plan: the
evening before, the model gave each less than 25%. So most movers were never looked at, and the rest could not be seen
the evening before. They can be seen in the first hour.

## What it does

- The recorder job `movers` reads about 1,150 stocks every two and a half minutes of the session, in 3 calls: NSE
  shares in the normal segment, Rs 10 or more, with Rs 5 crore or more traded on a usual day (the last 20 days).
- A stock up 4% gets a row with the time and the price, and is followed to the close, also when it falls back.
- At 2 minutes after the close it reads every NSE share once (about 6 calls). That gives the closing prices and brings
  each stock's usual day up to date, so new busy stocks join by themselves. The first day starts from
  `python/optionselling/trained/stocks/liquid.csv`, made from NSE's daily files up to 23 December 2026.
- Left out: funds, the trade-for-trade and SME segments, and a share that opens more than 30% up (a changed face value).

The words on the page: *At its limit* is at the day's price limit with nobody selling, *At its high* is within 0.5% of
the day's high, *Fading* has given back half of its best rise or is under 4% again, *Holding* is anything else.

The Nifty desk sends the list once a day by Telegram, at 10:20 AM, also when it is empty or missing (BREAKOUT_PLAN.md).

## What the test says

F&O stocks up 4% or more at 10:15 AM, on the hourly prices of 2024 to 2026:

| Year | A day | Closed up 5% or more | Of all that closed up 5%, seen this way |
|---|---|---|---|
| 2024 | 3.9 | 55% | 42% |
| 2025 | 2.5 | 58% | 43% |
| 2026 | 3.2 | 55% | 47% |

Bought at 10:15 and sold at the close they made about 0.1% to 0.2% after costs, which is no edge. A trained model on the
same prices did no better than the plain 4% rule. Stocks outside F&O were not tested at 10:15, because there are only
daily prices for them. The list keeps its own record for all of them: how many of those up 4% at 10:15 closed up 5%, and
what buying them at 10:15 made.

## Where it is

`rust/crates/recorder/src/movers.rs` (the job in `jobs.rs`), `/data/recorder/movers`, `rust/ui_static/movers.js`. Its file
is `recorder/movers.db`. It runs on one server, beside `quotes`. Off: `sudo systemctl disable --now
optiondesk-record-movers.timer` on that server; the page then shows the last day it has.
