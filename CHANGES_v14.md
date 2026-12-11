# optionselling v14: real past days in History

## Fetch any past day
- Pick any trading day on the History tab's calendar, even years back, and press **Open**.
- **NSE's end-of-day F&O file** gives the closing option chain of every Nifty contract: close, settlement
  price, open interest and volume, with Nifty and India VIX from NSE's index file. It is free, needs no
  login, and was checked back to December 2017. Both NSE file formats are read: the current one (from July 2024)
  and the older `fo<DD><MON><YYYY>bhav.csv`.
- **INDstocks 5-minute candles** turn that closing chain into a full replayable day: Nifty, India VIX and
  20 strikes each side of the opening price, for the nearest expiry. Expired contracts use INDstocks'
  expired-instruments endpoints. This needs INDstocks connected in Settings. How far back INDstocks keeps
  candles is not documented, so old days may come back with the closing chain only.
- Nothing is estimated. Each day shows what it has, for example
  `Nifty 5-min ✗ · VIX 5-min ✗ · options 5-min 0/82 · NSE closing chain ✓ · expiry 2017-12-28`, with notes
  saying what is missing and why.
- Candles give prices and volume only. During the day, each contract carries the previous trading day's
  NSE open interest; the closing snapshot has that day's own.
- Weekends and future days are refused. On the phone copy, which has no server, the fetch box is hidden.

## Which days stay: the last 5 trading days, plus what you fetch (until tomorrow)
- **The last 5 trading days are always on the desk** (`history_recent_days`, today included once it is stored).
  The desk fetches any that are missing (see below), and each day drops off by itself once it is older than that.
- **A day you fetch from the calendar stays until the next day**, then it is removed. Fetch as many as you like.
- **Keep** pins a day until you delete it; **Delete day** removes it now. Today is never removed.
- The line under the tabs says when a day goes: "one of the last 5 trading days · removed on 17 Dec", "removed
  tomorrow", or "kept until you delete it". This replaces the earlier "7 days after it arrived" rule.

## Day tabs and the calendar
- **Every stored day is a tab**, oldest on the left, in one row that **scrolls sideways** when they do not fit;
  the open day's tab is scrolled into view. Short names ("Thu, Dec 10"; the year only for other years), each
  with a coloured dot for where it came from (blue fetched, green recorded, orange demo; a ring when kept).
- **The calendar sits at the right end of the tab row.** A stored day opens at once, any other weekday is fetched
  first; weekends are refused on the page. On the phone copy, which cannot fetch, it still opens stored days.
- **Fetch again** next to Keep refetches the open day, for example to get 5-minute prices after connecting INDstocks.

## The index box: previous close, open, high, low, close
- **History:** the Nifty 50 box shows the snapshot's price and change, and under it the day's **Prev close, Open,
  High, Low and Close**, from the stored daily bars (NSE's index file for fetched days, the shipped daily file for
  older ones). Only Nifty is shown there: Bank Nifty and Sensex have no stored history.
- **A fetched day now stores its daily bar** when none is stored yet: NSE's open, high, low and close, or, when
  NSE has no figures, one built from that day's INDstocks 5-minute candles.
- **Live:** each index (Nifty 50, Bank Nifty, Sensex) shows Prev close, Open, High, Low and Close. Before 09:15
  open, high and low show "—"; from the open they fill in and high and low follow the price; **Close appears only
  after 15:30**. They come from the INDstocks quote, else from today's 5-minute candles (fetched at most once a
  minute).
- **Simulation tab:** the same box, with Nifty 50, Bank Nifty and Sensex, sits above the what-if panel and refreshes
  every 5 seconds while the tab is open. With a broker connected it is the live box (prices and the day's figures);
  without one, Nifty is the simulation's price. New route `GET /data/indices?for=simlab`.

## Fix: Simulation tab, sideways scroll on the phone
- A position's leg table scrolled sideways no longer jumps back to the left on each live update: the table keeps its
  scroll when the cards are redrawn, and a live update waits while you are scrolling (until 1.2 s after it stops).
  A click's own result (Exit, Update SL/Target, ...) still draws at once.

## Fix: pages that jumped or lost their scroll
- **Live (and Practice) opened half-way down the page.** The option chain brought its selected expiry button into view
  with `scrollIntoView`, which scrolls the page as well as the button row. It now scrolls only the row. The Opening
  model's table did the same when centring the at-the-money strike; it now scrolls only the table.
- **Simulation on the laptop: the page jumped while you scrolled.** Each live update rebuilds the position cards; when a
  card above the screen grew or shrank by a line, what you were reading moved. The "keep your place" step now finds a
  rebuilt card again (cards have ids) and, when no marked block starts on screen, anchors on the block that runs across
  the top of it.
- **Every chart:** a chart was emptied and then measured, so the page was a chart shorter for a moment and the browser
  pulled the scroll up. Charts are now measured first and swapped in one step.
- **Footprint:** the live refresh (every 2 s) kept resetting the chart box's own scroll; it now stays where you put it.
- The Today page, the Models page and the Simulation tab's models card and index box now also keep your place when
  they refresh.
- Checked by scrolling every page and every sideways table, then letting the market step for 9 s, at phone and
  laptop widths; and on Simulation with live updates sent through the page's stream while scrolling with the wheel.

## Strategies: 19 more, a payoff picture for each, and a new picker
- **19 strategies added** from the Options Industry Council's list (optionseducation.org, All strategies), those that
  are Nifty options on one expiry:
  - selling: short call, short call butterfly, short put butterfly, short ratio call spread, short ratio put spread,
    synthetic short futures;
  - buying: bull call spread, bear put spread, double bull spread, double bear spread, long ratio call spread and long
    ratio put spread (backspreads), synthetic long futures, long call and put butterflies, long call and put condors,
    long iron butterfly, long iron condor.
  - Not added: calendar spreads (two expiries; the desk prices one expiry per strategy) and the stock strategies
    (covered call, protective put, collar, covered strangle, stock repair, cash-secured put and call, synthetic long
    put), which need shares; Nifty has none.
  - "Single-leg sell" is now called "Short put" (same strategy).
  - The automatic trade generator keeps to the original 11 strategies unless others are named in its keys.
- **Each strategy has a picture of its own payoff at expiry**, drawn from its built legs and today's prices: green
  where it ends in profit, red where in loss, the zero line and today's spot. Its colours are set separately for the
  light and the dark theme.
- **The "Pick a strategy" card is now a gallery** of tiles grouped by outlook (range-bound, bullish, bearish, big move
  either way, your own), each with the picture, the name, the credit or debit and whether the risk is capped; a line
  under it says what the chosen strategy is for. On the phone each group is one row that scrolls sideways. The tiles
  are updated in place on each refresh, so nothing jumps.
- **The market view is sent gzipped** (about 420 KB to 120 KB per refresh with 30 strategies).
- **31 more strategies** (61 in all), from Macroption's index of option strategies and Sensibull's ready-made
  strategies, again only Nifty options on one expiry:
  - bull and bear call ladders, bull and bear put ladders; long and short box; short call and put condors; long and
    short guts; range forward and risk reversal; strap and strip; bull and bear condors, bull and bear butterflies,
    double plateau, batman; jade lizard, reverse jade lizard, big lizard; broken-wing call and put butterflies; call
    and put Christmas trees; bullish and bearish seagulls; call and put ZEBRA.
  - Each sits under Selling when it takes in a credit and under Buying when it pays a debit (the ladders went the
    other way at first).
  - Still not added: calendars, diagonals and double calendars (two expiries) and anything that needs shares or
    futures.
  - Near-zero-cost buying structures (seagulls, range forward, double spreads) get the buying side's premium-based
    stop and target, which are small numbers for them: set the stop and target yourself.
- Group headings show how many strategies each has (the phone rows scroll sideways).
- The payoff curves are rounded to the paisa before they are sent, so the view with 61 strategies is about 120 KB
  gzipped, the same as with 30.
- `test_background`: no longer fails now and then (ticks exactly one gap apart could round to just under it).

## Strategies: Best for now (the best three, suggested)
- **"Suggest the best 3"** at the top of the Strategies tab ranks all 61 strategies, both sides, for this minute's
  market and shows the top three as cards numbered 1, 2, 3. Each card has:
  - the payoff picture, the credit or debit, and whether the risk is capped;
  - the simulated chance of profit, the expected result after costs, and the bad day (average of the worst 5%);
  - the reasons, each marked + or −;
  - a **Use this** button, which switches to Selling or Buying and selects that strategy to build.
  The five next-closest are listed under the cards; the full gallery stays below for browsing. The ranking is
  worked out again on every refresh while the panel is open, so it follows the market and the clock.
- **How it ranks** (`optionselling/suggest.py`):
  1. Each strategy is built at today's prices and revalued for a typical move over the time it would be held
     (a buy for the session, a sale to expiry, at most a week; one and two typical moves), one IV point and one
     day. That gives its exposure to direction, to volatility, to a big move either way and to time decay,
     whatever its name.
  2. Those exposures are scored against what the other models read: the regime (hidden Markov model), the
     trend, IV against the GJR-GARCH forecast, the chain walls, a major event in the next day, a sharp fall
     and an IV spike, a major headline, the sessions to expiry, and the minutes left in the session (an
     intraday buy late in the day scores lower).
  3. The ten best-fitting go through the entry evaluator with the fall-response table and the premium model,
     as the trade generator uses it: simulated paths, stop and target, costs, hard rules. Its expected value
     per unit of tail loss moves the rank. A hard-rule breach puts a strategy last. The evaluator's own
     "max loss above max profit" rule turns down every credit trade, so it does not gate here.
  4. **Standing aside** is shown first when the picker's no-trade case holds on both sides, a major headline is
     in, or no front-runner has a positive expected value after costs. The three are still shown.
  5. Strategies with the same payoff at expiry (a short call condor and a short put condor, say) are shown once,
     with the others named.
- Without the trained ranker (below) nothing in it is trained on outcomes.

## Strategies: a ranker trained on history (step 25)
- **Data** (`optionselling/ranker.py`): every session from 2009 to 2026 in the shipped Nifty and India VIX closes
  is replayed. At each close all 61 strategies are built on a chain priced from that close and the VIX (the
  synthetic feed's smile around the VIX, the next weekly expiry: Thursday, Tuesday from September 2025) and run
  the way the desk runs them: a sale is held to expiry with its stop and target checked at each later close; a buy
  is held to the next close (the daily history has no intraday prices). Label: the result after costs as a share
  of the capital it ties up (the broker margin estimate; the premium for a plain buy). About 265,000 rows over
  4,350 sessions, built in about a minute on four processes.
- **Features**, all known at the close: VIX level, change and rank over the year; realised volatility over 5, 20
  and 60 sessions and the VIX against it; the 1, 5 and 20-session moves in standard moves; distance from the
  20-session average; the day's range and gap; the rule regime; sessions to expiry; weekday; a major event before
  expiry. Each strategy enters by its exposures (direction, volatility, big move, time decay, capped risk, credit
  or debit, premium and worst loss per unit of capital), not its name.
- **Model**: gradient-boosted trees (the premium model's numpy `StagedTrees`) over the six core credit trades
  (short straddle, short strangle, iron condor, iron butterfly, bull put spread, bear call spread), with a
  stand-aside gate when none of them is expected to make money. Fitted on all 61 the model chased the wildest
  payoffs: its pick averaged more but swung three times as much as a short straddle, so it was dropped.
- **Validation**, walk-forward by year (fit on every earlier year, score the next, 2014 to 2026, 3,195 days),
  per trade as a share of capital:

  | Way of choosing | Average | Swing (sd) | Average per unit of swing | Worst 5% | Days traded |
  |---|---|---|---|---|---|
  | Model, standing aside when it expects a loss | +1.61% | 11.5% | 0.140 | −27.5% | 86% |
  | Model, always trading its best | +1.49% | 12.1% | 0.123 | −29.0% | 100% |
  | Always the short straddle | +1.50% | 11.5% | 0.130 | −27.7% | 100% |
  | Rule-based Best for now pick (fit only) | −0.13% | 11.4% | −0.011 | −28.6% | 100% |
  | Rules, best of the six core trades | +0.81% | 10.3% | 0.078 | −24.3% | 100% |
  | Average of all 61 | −1.05% | 4.9% | −0.215 | −9.0% | 100% |

  The gated model beat the rule-based pick in 11 of 13 years and always selling a straddle in 8. Its edge over
  the straddle is small and comes mostly from standing aside in rough years (2015–2020); from 2024 it picks the
  short straddle on nearly every day. The shipped suggester with the evaluator, replayed on every fifth day from
  2014, did no better than the rules alone (+0.19%, 0.014 per unit of swing).
- **Real prices**: with `--chain-csv` (NSE's daily F&O files) the same comparison runs on trades built on that
  day's real chain and valued at real closes (intrinsic value on expiry day); the desk uses the model only if it
  beats the rules there too (`ranker.usable_for_desk`). On 590 sessions, 8 July 2024 to 10 December 2026 (99.4%
  of valuations at real closes, the rest on the smile where a contract had no price), with the model fitted on
  the synthetic history before each year:

  | Way of choosing | Average | Swing (sd) | Per unit of swing | Worst 5% |
  |---|---|---|---|---|
  | Model, standing aside when it expects a loss | +0.63% | 9.3% | 0.068 | −22.6% |
  | Always the short straddle | +0.60% | 9.3% | 0.065 | −23.1% |
  | Rule-based Best for now pick (fit only) | +0.30% | 23.2% | 0.013 | −34.7% |
  | Rules, best of the six core trades | +0.03% | 7.9% | 0.003 | −15.9% |

  By year (per unit of swing): 2024 model 0.041, straddle 0.015, rules −0.088; 2025 0.158, 0.162, −0.081;
  2026 0.007, 0.008, 0.065 (the rules' best year). It stood aside on 2% of 2024's days and on none since: on
  real prices it is, in practice, the short straddle with a different trade on a few days.
- **In Best for now**: when `trained/ranker.json` passes, the core credit trades the model expects to make money
  lead the three cards in its order (ties keep its order: short straddle first, as in the validation), each card
  shows "History model +x%", and the model decides standing aside (with a major headline or every liked trade
  breaking a hard rule). The other strategies follow, ranked by the rules. It is off for synthetic or test
  history, with under a year of bars, and on expiry day (it learnt from trades held to the next weekly expiry).
  A line under the situation says which ranking is in use.
- **Caveats**: the chains in the 2009–2026 replay are priced from the VIX, not traded prices; exits are checked
  at closes only, so intraday stops are not seen; buys are one-night holds. Retrain with
  `python -m optionselling.cli train ranker [--chain-csv nifty_fo_eod.csv]`.

## Recording
- The desk now records the live chain **every 5 minutes** (`record_interval_minutes`, was 3), about
  1.4 MB a day.

## Code
- New `optionselling/history_days.py`: NSE file download and parsing, INDstocks history calls,
  `fetch_day`, the `history_days` table, labels, keep and rotation.
- New route `POST /data/history` with actions `fetch`, `keep`, `unkeep` and `delete`; `/data/captures`
  also returns `day_info`, `recent_days` and `can_fetch`.
- New settings: `record_interval_minutes`, `history_interval_minutes`, `history_recent_days`,
  `history_strikes_each_side`, `history_autofetch_at`.

## Tests
- New `tests/test_history_fetch.py`: both NSE formats; closing-chain-only days; a full expired day with the
  previous day's OI; the live-expiry path in batches of five; missing candles reported, not invented;
  weekend and future days refused; the last-5-trading-days rule with on-demand days going the next day and Keep; the past-week backfill replacing demo days, trying
  each day once a day and getting 5-minute prices once INDstocks connects; demo days starting at the real open; labels for older days; the desk routes, with the
  fetch refused offline; the evening fetch running once; recording every 5 minutes; the index box's day figures in History, NSE's index file giving the whole day, the live box waiting for the open and the close; the Simulation tab's box.
