# optionselling v13: models trained on real Nifty history

Until v12 no model had seen real data. The stored history was empty (0 daily bars on the laptop and on the
server), so the live desk made up 300 synthetic days scaled to today's spot and VIX and fitted every model on
those. v13 ships the real history and trains the models on it, one at a time.

## The training data
- `optionselling/trained/nifty_vix_daily.csv`: Nifty 50 daily open, high, low and close with the India VIX
  close, **4,648 sessions from 3 Mar 2008 to 10 Dec 2026**, from Kite daily candles. It holds the 2008 crash,
  the 2009 election day (+16%), the 2020 COVID fall (−13.9% on 23 Mar 2020) and the calm years in between.
  VIX is missing for most of 2008, early 2009 and 8 days of 2013 (Kite has none, and neither does the NSE
  history server for those years); the models handle a missing VIX.
- `tools/merge_daily_history.py` builds and refreshes it from broker candle files (new days added, old kept).
- **The desk copies it into its `daily_bars` table every time it starts** (`trained.seed_daily_bars`):
  a day already imported stays; a day the desk only built itself is replaced by the broker's bar.
- **After each close the desk adds that day's bar** from its own live snapshots (source `own`, server only),
  so the history keeps growing between refreshes (`DeskState._own_daily_bar`).
- The live desk now uses the stored history (it has well over 60 days), so the "calibrated fallback"
  synthetic history is no longer used on the live market.

## How models are trained and saved
- `python -m optionselling.cli train <model>` (or `train all`): fits on all the history, validates
  walk-forward (fit on data up to each day, score the following days, never look ahead) against a simple
  baseline, prints what it learnt and writes `optionselling/trained/<model>.json`.
- Every model file is plain JSON: what it is, the history it saw (first and last day, rows, a hash of the
  CSV), its fitted numbers and its validation scores. No pickle. `optionselling/trained/README.md` lists them.
- The desk uses the trained numbers on the stored history instead of refitting. The regime model takes
  91 seconds to fit on the laptop and would take minutes on the server's small processor, so this also
  keeps the server responsive. Synthetic and test histories still get a fresh fit.
- The fitted models (volatility, regime, fall table, gap model) are cached on the bars list. The desk now
  hands out the same list until a day is added (`DeskState.stored_bars_before`); before, every refresh made a
  new list and so refitted everything.

## Model 1: volatility forecasts (step 6) — `volatility.json`
- GJR-GARCH on 2008–2026: a fall adds 0.113 to the shock weight on top of 0.034 for any move, so **falls
  raise volatility about 4× more than rises**. Persistence 0.986: a shock halves in about 51 sessions.
  Long-run volatility 18.8% a year.
- HAR-RV: next-day variance ≈ 0.09 × last day + 0.43 × last week + 0.43 × last month.
- Walk-forward over 3,647 unseen days (fit on the first 1,000, refit every 60): **GJR-GARCH beats the
  20-day realised volatility in all three periods** (2012–17 +0.64%, 2017–22 +0.91%, 2022–26 +0.59% QLIKE;
  +0.71% overall). HAR-RV +0.25% overall, behind the baseline in 2012–17.
- After 10 Dec 2026: GJR-GARCH forecasts 14.7% for the next day and 15.3% over 20 sessions (VIX 14.5).
- New: `to_dict` / `from_dict` / `refilter` on both forecasters; `volatility.trained_forecaster`.

## Model 2: regime (step 8) — `regime.json`
- On real Nifty the three hidden states split by **volatility level, not trend**: quiet (volatility 9.7%,
  VIX 13.3, lasts about 39 sessions), normal (14.1%, VIX 18.5, about 24 sessions) and stressed (25.5%,
  VIX 30.7, about 26 sessions). Their trend scores are almost the same (0.81, 0.79, 1.02 sd), so the old
  naming called the quietest state "trending", which would have made the picker suggest trend trades in a
  quiet market.
- New naming rule (`HiddenMarkovModel._name_states`): when the two quieter states differ in trend by less
  than 0.2 standard units (real Nifty 0.02; a synthetic market with a true trend regime 0.43), both are
  calm, the model still decides stressed, and a non-stressed day is trending when its own 5-day move is at
  least 1 sd. Regime callers now use `model.calls(X)`, which applies that split.
- Walk-forward over 3,883 days (each day's regime from a model fitted only on data before it): the regime
  explains **12.8%** of the next 5 sessions' realised volatility, against 5.4% for the rule-based tags.
  Stressed calls were followed by 27.0% volatility (rules 22.8%), and the model was already stressed before
  25% of the wildest tenth of weeks (rules 14%).
- Stressed spells it finds: 2008–09, 2011 (euro crisis), Aug–Oct 2013 (taper), Aug 2015, Feb–Jul 2020
  (COVID), Feb–Mar 2022 (Ukraine), Apr 2025 (tariffs), Mar–Apr 2026. After 10 Dec 2026: calm.
- The desk uses the trained model on the stored history (`regime.trained_regime_model`) in the regime view,
  picker, trade generator and overnight planner. A fresh fit takes 91 s on the laptop and minutes on the
  server; filtering with the trained model takes 0.1 s.

## Model 3: fall-response table (step 7) — `fall.json`
- 1,180 of 4,626 sessions fell 0.5% or more. Regimes come from the trained regime model (the regime at the
  previous close), so the table's regime cells match what the desk shows.
- **The next session's VIX usually eases after a fall** (median −0.10 after 0.5–1%, −0.26 after 1–2%, −0.49
  after 2–3%, −1.29 after 3% or more): VIX has already jumped on the fall day. **Realised volatility rises with
  the fall**: the next session runs at ×0.81 of the previous 20 after no fall, ×1.01 after 1–2%, ×1.10 after 3%
  or more.
- Out of sample (built on 2008–2018, scored on 449 falls in 2019–2026): 79% (VIX) and 76% (volatility) of
  outcomes fell inside the table's 10–90% range, against 80% aimed for; quantile loss better than "what follows
  any session" by 4% (VIX), 12% (next-session volatility) and 8% (5 sessions).
- Not stable: the per-percent fall effect differs by more than half between the three periods and the VIX
  effect is not clearly different from zero. The lookup uses the band cells (at least 15 falls) before the
  regression, so the desk reads the empirical table.
- The desk reads the trained table on the stored history (`fall_response.trained_fall_table`).

## Model 4: overnight gap model (steps 14 and 23) — `gap.json`
- **Nifty's daily open before 2011 is mostly the previous close** (35–50% of 2008–2010 gaps are zero; NSE's
  pre-open auction started in late 2010), which hides overnight risk. The gap model uses nights from 2011 only
  (`carry.GAP_HISTORY_START`), also when it fits on stored history without a trained file.
- 3,950 nights: a gap beyond 0.5% on 25% of nights and beyond 1% on 7%. Stressed regime: sd 1.11% and beyond
  0.5% on 51% of nights, against 0.47% and 20% when calm. After a weekend or holiday: beyond 0.5% on 31%.
- Out of sample (records to 2020, scored on 1,473 nights from 2021): conditioning on regime and close strength
  is 1.9% better than all past gaps, rescaling to today's VIX 3.0% better. **But the VIX-scaled range is too
  narrow**: 70% of nights inside its 10–90% range (aim 80%), and it expects a gap beyond 0.5% on 18% of nights
  against 25% that happened.
- **Calibrated: the desk now draws from the last 1,250 nights (about 5 years) only** (`GapModel.recent`,
  `recent_nights` in gap.json). Chosen on 2016–2020 among all / 750 / 1,250 nights and widening multipliers
  1.0–1.4, then scored on 2021–2026: 75% inside the 10–90% range (was 70%) and a gap beyond 0.5% expected on
  23% of nights (was 18%; actual 25%), at the same quantile loss. Gaps have grown relative to VIX in recent
  years, so older nights made the range too narrow.
- Not in the history yet: the event calendar (RBI, budget, results) and global cues (GIFT Nifty, US close), so
  every record has no event and no cue; the desk adds them for nights it records from now on.
- The overnight planner and the carry decision use the trained records plus the nights after them
  (`carry.trained_gap_model`, `carry.gap_model_for`).

## Daily Nifty option chains: NSE F&O bhavcopy
- `tools/fetch_nse_fo_bhavcopy.py` downloads NSE's public end-of-day F&O files (UDiFF from 8 Jul 2024, the
  older format before) and keeps the Nifty futures and options rows in one layout. 11 Dec 2023 to 10 Dec 2026:
  739 sessions, 1,232,348 rows (zips in `Downloads\nse_fo_bhavcopy`, the combined file in the premium and move
  dataset folders).
- `training.chain_history` turns it into one chain per session at the close: options that traded that day on
  the 4 nearest expiries (an untraded contract only carries NSE's old close), the near futures, the Nifty close
  as spot and the VIX close. Checked: ATM IV 14.3% with VIX at 14.7% on 26 Dec 2023.

## Model 5: premium model (step 9) — `premium.json`, trained, **not used by the desk**
- Staged regression trees predicting each out-of-the-money option's IV change to the next close, from 59,470
  rows over 698 sessions (2 nearest expiries). Walk-forward from session 250, every 20-session block predicted
  by a model fitted only on what was known before it.
- IV change: squared error 19.8% below "IV unchanged", ahead in 95% of 22 blocks (t 7.95), +18.3% without the
  best blocks. The gain is mostly on options 2–5 days from expiry (+35.8%); 5–10 days +4.1%, 10+ days +7.7%,
  and the typical (absolute) error is slightly worse (1.84 vs 1.83 vol points).
- The evaluator turns the IV change into a premium change (vega times change). Scored that way, the premium at
  the next close is **26% further off** than with IV unchanged, because the gains are on options with little
  vega. So the desk only uses a trained premium model when it beats "IV unchanged" on the premium too
  (`premium_model.usable_for_desk`); this one does not, and `used_by_desk` is false in the file.
- Tried: training with each row weighted by its vega (`PremiumModel(weighting="vega" | "vega2")`, row weights in
  `StagedTrees.fit`). Premium error against "IV unchanged", first / second half of the test period: no weights
  -22.5% / -28.7%, vega -4.4% / -1.0%, vega squared -0.9% / +0.3%. The more the model aims at the premium,
  the closer it gets to "IV unchanged", never clearly better: end-of-day chains hold no premium edge for it.
  Stays off the desk (results in `weighting_tried` in premium.json).

## Model 6: move model (step 21) — `move.json`, trained, **no edge**
- Calibrated tree classifier and quantile models on 28 features at each close (trend, range, chain walls and
  OI build-up, ATM IV, VIX, regime, days to expiry) for the move to the next close; 718 sessions, 4 expanding
  folds, after costs, against "follow yesterday's direction".
- It made 23 calls in 3 years and hit 48%, losing 23.7 points a call after costs in the first fold, and
  stayed silent after; the rule beat it on Brier score in 3 of 4 folds. Buyer direction stays rule-based.
  `move.build_samples` now takes real daily bars and model regimes, so it works on one snapshot a day.

## Gap model calibration
- The desk draws gaps from the last 1,250 nights only (see Model 4).

## Ranges calibrated from the track record; correct day bars
- The gap model's 90% range and the fall model's 10-90% range are widened around their medians by the factor
  that would have made them hold as often as they claim over the last 250 nights (gap) and 112 falls (fall),
  worked out from the scored track record (`optionselling/calibration.py`, kept in the desk's memory, reset at
  each start from the database). Gap: Models page, overnight risk of each SimLab position, overnight planner,
  carry decision. Fall: display only (decisions use its median, which was right). Training and the track
  record's own forecasts use the raw ranges.
- Walk-forward check over two years (each day widened only from nights before it): gap 90% range held on 88%
  of 439 nights (86% raw), fall 10-90% range on 80% of 82 falls (71% raw). Now ×1.23 (gap) and ×1.21 (fall).
- Replay covers 500 days (two years) so the calibration has a year to learn from and a year to be tested on.
- Volatility card: the QLIKE error (the model's training measure) replaces "closer than the 20-day average",
  which counted wins and hid that the 20-day average misses badly in wild weeks. Over two years the forecast's
  error is 32% lower than the 20-day average's and the same as VIX's; its average (13.9%) matches what happened
  (13.5%, root mean square).
- Day bars: after the close the desk takes the exchange's open, high, low and close of Nifty and the VIX close
  from the broker (`fetch_day_bar`, Indstocks /market/quotes/full), retried every 5 minutes. Without a broker
  it builds the bar from its own ticks only when they cover the whole session: on 11 Dec the ticks (from page
  visits, 09:21 to 13:46) gave an open 71 points and a close 35 points off. A broker bar replaces the desk's own,
  never an import. The track record's forecast for the day is saved again when its bar changes.
- The stored-bars cache now also keys on the last bar's figures, so a replaced day bar reaches the models.

## Track record of the models
- After every close (once today's own bar is in) the desk saves what the gap, volatility, regime and fall models
  said, in the SQLite table `model_forecasts`. Scores are worked out from the daily bars when the page asks, so
  each forecast is scored as soon as the bars it needs arrive.
- At start the desk replays the past year (250 trading days) in a low-priority background thread, so there is a
  record from day one; it is redone only after a retrain (and fills missing days otherwise). Each replayed day
  sees only the bars up to it. The models' fitted settings came from the full history, so the replay flatters
  them; the live record is the real test. Days after the training cut-off show as their own group.
- Fix: the trained gap model now uses only the stored nights up to the last bar it is given (a history cut at
  an earlier day no longer sees later gaps). Live use is unchanged.
- Models page: "Track record: did the models get it right?" with a card per model (verdict and the numbers
  behind it) and a day-by-day table; the Today page shows the gap model's record in the market read.
  `GET /data/track_record`.
- First replay (Dec 2025 to Dec 2026): the gap model's 90% range held on 84% of nights (too narrow); the
  volatility forecast's ±1 sd range held on 73% (about right, but realized volatility was a median 0.77× the
  forecast and the forecast was closer than the 20-day average only 46% of the time); stressed regime days were
  followed by more volatility than calm ones (18.8% against 11.8%); the fall model's 10-90% range held on 68% of
  63 falls (too narrow).

## Page redesign
- Menu in three groups: Trade (Today, Market, Strategies, Simulation, Paper trader), Insight (Models, Opening model,
  Footprint, News), Account (Groww orders, Settings). On phones the bottom bar is Today, Market, Strategies,
  Simulation, More. "Positions" is now **Paper trader** (the generator's paper trades), so it is not mixed up with
  the SimLab positions.
- New **Today** home page: Nifty with the expected move, IV against the forecast, the next open's range and
  today's move; your open SimLab positions with P and L, SL, target, best so far, legs, exit guard and the models'
  overnight and expiry reading; the market read; scheduled events coming up; desk status (broker, exit guard,
  paper trader, history); what happened while you were away. Refreshes every 20 s.
- Market: the option chain comes right after the market tiles.
- Strategies: four steps instead of one long card: 1 pick, 2 build and payoff, 3 should I take it (evaluator, edge
  and carry; shown when one of them has something to say), 4 order basket.
- Simulation: your positions, then the models' reading of them, then the payoff, then GTT orders.
- Element ids are unchanged, so every control works as before.

## Remove one SimLab position
- Each SimLab position has a **Remove** button (asks first): it deletes that position only, open or exited,
  without an exit; its P and L is not kept and Undo cannot bring it back. "Clear all" still removes everything.

## Models page, and the trained models where they were missing
- New **Models** page (menu, and the phone's bottom bar in place of Orders, which stays in the menu):
  - What the models say now, on the real stored history (after the close with today's bar): regime with its
    probability, volatility forecast and expected range to the nearest expiry, ATM IV against it, realized
    volatility, today's move and the fall model's reading, the gap distribution for the next open with the
    conditions behind it, scheduled events ahead.
  - Every SimLab position through the models (also on the Simulation page): P and L at the next open's bad 5% and
    median gap, chance the open is already beyond the SL, chance of a profit at expiry from the volatility forecast,
    breakevens, and warnings (fall response on selling positions, stressed regime, events before expiry). Reading
    only: nothing changes a position.
  - Trained models: what each answers, its out-of-sample result, the data, and where the desk uses it; premium and
    move shown as trained but not used, with why.
  - What runs where: processes, memory, SQLite and files, with the exit guard's live status.
  - `GET /data/models` (`optionselling/models_view.py`).
- Fixes in how the models were used:
  - SimLab positions (the ones traded on the desk) had no model reading at all; now they do (above).
  - The paper exit manager was built without the fall-response model and never given the regime, so its fall rule
    could not fire; it now gets both (`DeskState._feed_exit_manager_models`).
  - The paper trade generator evaluated entries without the fall-response model (the evaluation view had it); it
    now uses the same models as the view.
- Fix: logout replied without reading the request body, which on Windows could reset the connection.

## Exit guard: SL and target exits in a process of their own — `optionselling/exit_guard.py`
- Before, the SimLab live positions' SL and target were checked only inside the web server, in its background
  thread: a restart (every deploy), a crash or a long request left them unwatched.
- `optionselling exit-guard --db data/desk.db` (on the server: the `optionselling-exits` service) checks them
  every 15 s in market hours: it reads the broker connection the desk saved, values each position at the legs'
  mid prices, trails the SL with the desk's own rule (`simlab.trail_levels`) and records an exit, with its
  prices, in `exit_events`. Telegram alert from the guard itself when the desk is down.
- What lives where:
  - in the desk's memory (and its session file): the positions, as before;
  - in SQLite, shared: `exit_book` (what the desk holds, republished on change), `exit_events` (exits the
    guard found, until the desk applies them), `process_heartbeats` (desk and guard alive, what the guard
    watches);
  - in the guard's memory: the highest P and L seen per position (rebuilt from the book after a restart).
- The desk applies recorded exits on its next beat, after a restart too, so an exit found while the desk was
  down happens at the price seen then. An exit is dropped when the trader changed that position after the
  guard's check (`levels_version`, bumped by every trader change: levels, exits, reopen).
- Hand-off: the desk leaves a position to the guard only while the guard checked it in the last 45 s at its
  current version; otherwise (guard stopped, token expired, a leg without a quote) the desk exits it itself, as
  before. The "while you were away" card says when the guard takes over or lets go. Paper only.

## Event calendar and overseas closes — `events_history.csv`, `global_daily.csv`
- `tools/fetch_market_history.py` builds both from public sources, keeping the raw pages
  (`Downloads\optionselling_training_data\history_raw`):
  - 257 scheduled events 2011–2027, all importance 3, each with its IST time: 135 FOMC decisions
    (federalreserve.gov; 14:00 New York = 23:30 or 00:30 IST; unscheduled meetings and notation votes left out;
    2027 is the Fed's published schedule), 100 RBI policy decisions (rbi.org.in press releases, read year by year;
    the three off-cycle decisions of 2020 and 2022 left out), 19 Union Budgets with the interim ones (Wikipedia), 3
    Lok Sabha results days (Wikipedia; counting from 08:00).
  - Meetings still to come: the RBI's published MPC schedule (2026-27: decision on 5 Feb 2027) and the next
    Union Budget, expected on 1 February 2027 (every regular Budget since 2017) until its date is notified.
  - S&P 500, Nasdaq 100, US VIX and Nikkei 225 daily closes from 2008 (Yahoo Finance chart data).
- The desk copies them into its `events` and `global_cues` tables when it starts
  (`trained.seed_events_and_cues`): the US close stored for an Indian day is the last US close before it, which
  is what the data logger records live. The carry rule "no carry trade into a scheduled event" now has a real
  calendar to check.
- Fix: that rule only looked at events dated after today, so an FOMC decision at 23:30 IST tonight did not
  count. It now compares times, as the overnight planner already did.
- What they tell about the next open (2011–2026): the US move known at the Indian close does not predict the
  gap's direction (correlation -0.04), though gaps are wider after a US day beyond 1%; the US move after the
  Indian close does (+0.53), but it is not known when the desk decides at the close. FOMC and election nights
  have a gap beyond 0.5% on 39% of nights against 24%.

## Gap model with events and the US cue
- Each night's record now says whether an event moves that open (`carry.gap_exposed_opens`: after the close ->
  next open, before the open -> that open, inside the session -> no gap) and the US cue lean.
- Four variants scored as the desk draws (last 1,250 nights, VIX-scaled), chosen on 2016–2020, reported on
  2021–2026 (quantile loss, choose / test): none 14.19 / 13.59 bp; event 14.22 / 13.61 bp; cue 14.18 / 13.65 bp; event and cue 14.19 / 13.64 bp. The best gained 0.05%, under the 0.5% a condition must earn,
  so the desk uses neither (`conditions_used` in gap.json, honoured by `GapModel.use_event` / `use_cue`): VIX
  scaling already carries what these nights add.

## Move model with the US cue and events
- `us_ret`, `event_next` and `event_in_window` are now filled from the history. Still no edge: 27 calls, 48% hit,
  loses after costs; the rule beats it in 3 of 4 folds.

## Training datasets, one folder per model
- `python -m optionselling.cli training-data --out <folder> --chain-csv <nifty_fo_eod.csv>` writes each
  model's own dataset (the rows and features it learnt from) into `<folder>/<model>/`, with a copy of the raw
  history and of the trained model file, plus a README describing every column. Written for this release to
  `C:\Users\anand\Downloads\optionselling_training_data`: volatility 4,648 rows, regime 4,633, fall 4,626,
  gap 3,950, premium 59,470 (plus the F&O file), move 718 (plus the F&O file).

## The simulation survives deploys
- Each deploy changed the code fingerprint and the desk set the saved session aside, so SimLab positions,
  GTTs and the synthetic market were lost on every restart. A session from older code is now carried over:
  attributes the new code added are filled in, the page's main reads must work on it, and only if that fails
  is it set aside (now 20 kept, not 5). The lost session of 10 Dec (an Iron butterfly) was restored.

## Phone build
- `tools/build_web.py` packs `optionselling/trained/` too, so the phone app imports it.
