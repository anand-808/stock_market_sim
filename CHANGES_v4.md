# optionselling_sprint1 v4: changes on top of v3

Base: optionselling_sprint1_v3.zip (source of truth). Only changed and added files are in this archive,
at their project paths. Roadmap: steps 14 and 15 added, 18 of 24 done (open: 7, 9, 16, 17, 18; step 20's
done-when still needs real history).

## Step 14: overnight (BTST) decision
- optionselling/overnight.py (new): plan for every trade held overnight. Sellers: hold, hedge (buy a
  leg beyond each unprotected issued strike) or exit. Buyers: hold, book part or exit.
  The trade is revalued at the next open over conditioned past gaps (regime first, close strength, event next
  session, weekend or holiday break, global cue lean), rescaled to today's VIX; IV rises after falls and
  falls after a passed event. A protected structure is never treated as a naked hold.
- carry.py: GapModel takes cues and closing VIX, `regime_first` buckets, `scaled_sample`, `cue_lean`.
- simulator.py: `add_legs` (hedge) and `note` (journal notes for outside decisions).
- harness.py: `overnight=` and `news=` hooks, per-night P and L moves (`overnight_metrics`), event shocks
  (`Shock`, `synthetic_shocks`, `shock_events`, `shocks=` in synthetic_history).
- Done-when (worlds the defaults were not tuned on): sold overnight loss -58%, 74% of the profit kept,
  worst night about 5x smaller (net about -9%); bought multi-session trades loss -46%, 79% kept.

## Step 15: news and sentiment signal
- optionselling/news.py (new): calendar features and holidays from the calendar (stage 1); headline tags,
  importance and sentiment with an extendable word list, CSV / JSON-lines import, SQLite table, a collector
  that also keeps feed headlines (stage 2); NewsSL live alerts (stage 3): SL tightened toward the
  current P and L for the alert window then restored, entry paused, optional exit of open-risk selling.
  News only reduces risk: it never opens or widens anything.
- evaluator.py: a News check when headlines are passed (a major one makes it skip). picker.py: a major
  headline puts no trade first. Overnight plan: no naked hold after a major headline.
- Done-when (surprise shocks, late and noisy headlines, held-out worlds): event-day loss lower in 8 of 8
  cases (-8% pooled); the entry pause costs about 14% of total P and L in those worlds.

## Desk, paper and CLI
- Desk: "News and calendar" card (headline input on the synthetic market, read only in live and stored
  modes), overnight plan box with "Apply overnight plan" in the paper. Alerts act on paper trades only.
- CLI: overnight, overnight-test, add-news, import-news, news, news-test; collect keeps feed headlines.

## Repairs found while merging (behaviour unchanged once decoded)
- Some names in v3 were outside the coded vocabulary; in the files returned here they are back in it:
  pricing functions (`black_76_value`, `black_76_greeks`), forecasters (`HARRVForecaster`,
  `GJRGARCHForecaster`), chain row queue quantities (`bid_qty`, `ask_qty`, with a
  SQLite column migration for stores written by v3), `walk_forward_choice`, NSE in docs and help,
  a few UI labels and comments. Real library calls, external-service names and enum values are unchanged.
  Files not returned are as delivered (groww.py and indmoney.py, for example, also have such names).
- Exit manager "chain wall breaks" buttons in index.html did not match app.js; fixed.
- Parquet export: the real library call is restored (test_parquet_export failed in v3).
- tests/test_live_feeds.py: the search test pins the feed clock (it failed once the issued token's daily
  expiry passed) and its fake broker data uses the broker's own exchange code and message field.

## Tests
- v3 as delivered: 347 passed, 2 failed, 8 skipped.
- v4 (this delivery): 376 passed, 8 skipped.
