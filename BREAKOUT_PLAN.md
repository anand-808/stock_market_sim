# The morning breakout plan (24 Dec 2026, paper only)

Every evening the stock forecaster ranks the F&O stocks. This turns the top of its "could jump" list into a plan for the next morning:
the price to buy above, the price past which it is too late, the stop, the target, the last day to sell and one or two sentences on why.
It is information. It places no order, opens no paper trade and is read by no profile, the stock algo included.

**The strategy reviewer fails it** (python/reports/breakout_plan/plan_review.md): at Rs 2,500 lost on each stop its deepest fall in 2025-26
was about Rs 51,000, and a bad year falls Rs 39,000, against an acceptable Rs 25,000. The page and the morning message say so.

## The rules

| | |
|---|---|
| Which stocks | the top 10 of the up list, and only those the model gives 25% or more (any stock: about 12%) |
| Buy | when the price goes above the list day's high, within 3 sessions |
| Too late | when it opens more than half an average day (ATR 14) past that price |
| Stop, target | 1.5 average days under the price paid, 3 above it (typically 4% and 8%) |
| Time | out at the close of the 10th session |
| Sell plans | none: on the "could drop" list almost every plan tested lost, and the best one was still at -0.04R |

A stop counts before a target when one look cannot tell them apart. A stock already held gets no second plan. One still waiting is replaced
by the newer plan. A split or a bonus drops a plan that is waiting.

## The tests

`python tools/run_breakout_plan.py` replayed 837 entry, stop, target and holding rules on the lists of 2014 to 2026: daily candles to 2023, hourly ones
from 2024. The rule was picked on 2014-24 alone. Results are on the share's own price after 0.1% of costs, on years the model had not seen.

| | Trades | Won | A trade | In R |
|---|---|---|---|---|
| 2014-23 | 2,063 | 52% | +1.26% | +0.27 |
| 2024 | 156 | 53% | +1.76% | +0.36 |
| 2025 | 120 | 52% | +1.47% | +0.35 |
| 2026 | 169 | 41% | +0.58% | +0.07 |
| 2025-26 | 289 | 46% | +0.95% | +0.19 |

- About 1 morning in 3 has a plan. The other two have none, and the page says so.
- Listed stocks under 25% made about nothing in 2025-26 (+0.01R over 1,623 trades), so they are "Watch only".
- Two in three of the strong stocks are bounces after a fall. Only about 1 in 10 is at its 20-day high.
- Waiting for the 20-day high, the level the page showed before, lost money.
- Against luck: the plan made Rs 1,35,656 in 2025-26 at one risk unit of Rs 2,500, random lists at most Rs 62,366 (19 times in 20).
- Not tested: option prices, real fills. Results in options would differ.

**Why the model is not run again during the day:** at 1 PM, on 39 sample days, its top 10 shared 68% of names with the closing list, and its calls of
25% or more came true 14% of the time against 19% for the evening list. So the plan is fixed in the evening and only its prices are refreshed.

## A day

| | |
|---|---|
| Evening | `record stocks` forecasts, settles yesterday's plans on the day's candles, writes the next morning's plan |
| 8:10 AM, 9:15 AM | the `calendar` and `quotes` jobs write it when the evening did not (no broker call) |
| 8:45 AM | the Nifty desk sends it by Telegram, in the category "opening", when it has a stock to buy or a last session |
| 10:20 AM | every trading day: the day's breakouts by Telegram, with a line on last evening's plan (below) |
| 9:15 AM to 3:30 PM | every 5 minutes the `quotes` job's own stock price call also moves the plans on; a message when one is bought, reaches its target or stop, or opened too far away |

**Broker calls added: none.** The quotes job already asks for every stock's price once a round. It now asks for the day's open, high and low in
the same call. A plan is only judged on what a round saw, so its times are to the round.

## The day's breakout message (29 Dec 2026)

At 10:20 AM on **every** trading day one message lists the stocks up 4% or more then (LIVE_MOVERS.md): those with options first, then
shares only, without the ones that gave back half of their rise. With no such stock it says "No breakout stocks". When the list has no
prices of the last 10 minutes it is tried again each minute, and at 10:40 AM the message says that there is no list. So silence means
that the desk or Telegram is down. It takes the place of the 8:45 message on the two mornings in three that have no plan.

Why: on 28 Dec 2026 nothing was sent. The plan of 24 Dec had been written for 25 Dec, because the desk did not know the holiday yet, and
a plan for another day was skipped without a word. A plan written for a day that turns out closed now moves to the next session (`redate`).

## Where things are

- `rust/crates/recorder/src/plan.rs`: the rules, the reasons, `<recorder folder>/breakout_plan.db` (tables mornings, plans, facts)
- `rust/crates/app/src/breakout_plan.rs`: the messages. What was sent is in `breakout_plan_told.json` beside the desk's databases
- `/data/recorder/breakout_plan?days=30`, and the Breakouts page (`rust/ui_static/plan.js`, `areas.js`)
- `record plan --db <desk database>`: writes the next morning's plan by hand, if there is none
- Tests: `rust/crates/recorder/tests/test_plan.rs` (276 past plans end as in Python), `python/tests/test_breakout_plan.py`,
  `design/breakout_plan/check.js` (the real page against a running desk); `shoot.py` there draws the page without a browser
