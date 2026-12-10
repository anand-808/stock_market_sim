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

## Phone build
- `tools/build_web.py` packs `optionselling/trained/` too, so the phone app imports it.
