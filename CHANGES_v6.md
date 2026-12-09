# optionselling_sprint1 v6: changes on top of v5

Base: optionselling_sprint1_v5.zip. Only changed and added files are in this archive, at their project
paths. Roadmap: step 16 added, 21 of 24 done. Steps 17 and 18 are left for a later plan. Step 20's
done-when still needs real history.

## Step 16: trade generator
- optionselling/generator.py (new).
  - **Candidates.** Every template of the selling and the buying library:
    - delta strikes set ATM, ITM or OTM;
    - buyers both intraday and BTST;
    - builds that land on the same strikes are kept once.
  - **Scoring.** Each candidate goes through the entry evaluator (step 11). The fall table and the
    premium model are used when given.
  - **Filters.** The hard rules, which include the capital (margin share) and the loss per trade and
    per day. Buyers also pass the step 24 risk book: premium per trade, day and week, open risk,
    cool-off, and no averaging down.
  - **Size.**
    - Selling, `volatility`: units so the planned loss (the SL or the tail loss, whichever is
      larger) stays within 1% of the capital.
    - Selling, `fixed_fraction`: units so the margin stays within 5% of the capital.
    - Buying: the premium at risk through `RiskBook.max_units`, cut after a losing streak.
    - At most 10 units. A unit above the cap is rejected, with the reason.
  - **Ranking.** tanh of the evaluator edge (expected value per unit of tail loss), plus half the
    picker's (step 12) fit for the strategy minus its score for no trade. When nothing clears the bar
    the proposal is no trade, with the reasons.
  - **Regime and forecast.** Taken from completed sessions only. The forecaster is refitted every 20
    sessions and brought up to date every session, as in the picker builder.
  - **Stage A** (`proposals`): the generator proposes and you decide. `approve()` generates again at
    that minute and places the chosen proposal only if it still passes.
  - **Stage B** (`paper`): `PaperTrader.on_capture()` places the top proposal on its own at the
    entry times (10:00 by default).
  - **Stage C** (small live size with approval for each order) is not built. Asking for it is an error.
  - **Safety.**
    - Kill switch: exits every open trade and starts none until resumed.
    - Daily loss limit: realized plus open P and L. Once it is reached, open trades are exited and
      no new trade starts that day.
    - Maximum open trades.
    - Full logging: every decision is a "generator" action in the simulator journal, and in the
      SQLite when one is attached. A placed trade carries its trade id.
  - **Unattended paper.** `PaperCollector` trades the collector and the trader together, so every
    snapshot the paper acted on is kept in the SQLite.
  - **Replay with the same rules.** `generator_plan()` / `generator_builder()` give a harness plan
    whose loss limit trades at every capture.
  - **Done-when check.**
    - `paper_trades()` reads the paper's own trades back from the SQLite.
    - `consistency()` compares them with the replay over the same sessions: trade rate, expectancy
      (within 2 standard errors), win rate, drawdown, and same day and strategy.
    - "Consistent" also needs at least 60 sessions (about three months).
    - Trades still open at the end are left out on both sides.
    - `desk_paper_study()` drives the desk's own paper and checks it the same way.
- harness.py: `backtest(..., on_capture=)`, a hook after the marks at every capture. A builder can
  carry one as `builder.on_capture`. Nothing changes for existing plans.
- webui.py: the desk has a trade generator on the paper.
  - Stage switch, show proposals, selling size, maximum open trades and daily loss limit.
  - Place a proposal (stage A), kill switch, and resume.
  - Stage B acts as the market steps. A news pause stops new trades.
- index.html, app.js, style.css: the trade generator box in the paper card. Exit reasons
  "daily loss limit" and "kill switch" are added to the trade table.

## Done-when
- The design asks for months of paper trading whose results match the backtests. Real months
  can only come from running it. The check is ready: trade `paper` on the feed, then `generator-test
  --db`.
- Synthetic check of the whole path over 63 sessions (three months):
  - Desk paper (stage B), seed 7: 22 trades. Paper and replay are the same: expectancy 1,026,
    win rate 50%, drawdown 20,608, 100% same day and strategy. Verdict: consistent.
  - Desk paper, seed 11: 16 trades, expectancy 1,529, win rate 69%, drawdown 12,190 on both sides.
    Verdict: consistent.
  - Unattended paper on stored snapshots (`paper --simulate-days 63`, then
    `generator-test --db`): 19 trades on both sides, all checks pass. Verdict: consistent.
  - That last world lost money: expectancy -3,066 per trade, 16% win rate. Matching the replay is what
    step 16 asks for. Whether the trades pay is for the backtests and steps 10 to 13 to judge, and
    should be looked at before any live stage.
- `consistency()` flags a paper that does worse than its replay (expectancy and drawdown checks).
  It also flags one with fewer trades (trade-rate check) and one with too little history ("consistent
  so far").

## CLI
- `generate`: candidates on a synthetic market, ranked, with the proposal and reasons. Options:
  `--sides`, `--sizing`, `--rejected`.
- `generator-test`: the done-when report. Either the desk paper over `--days` synthetic sessions,
  or the stored paper trades with `--db --start --end`.
- `paper`: unattended stage B on a feed (`--once`, `--poll`), or `--simulate-days` on the
  synthetic feed's own clock. Broker credentials come from the environment or the settings file,
  as for `collect`.

## Tests
- Added: tests/test_generator.py (17 tests).
- Changed: tests/test_desk.py, with the trade generator box, stages and shutdown on the desk.
- v5: 397 passed, 8 skipped. v6 (this delivery): 415 passed, 8 skipped.
