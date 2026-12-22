# Phase 4: one redesign of the desk, as pictures first

**Built** (22 Dec, after Anand's yes to the pictures): the pages are in `rust/ui_static` (`areas.js`, `shell.js`, `style.css`), tested by
`rust/ui_tests/areas.test.js`. What differs from the pictures: the range on Today is 9 in 10 nights (the gap model has no 8 in 10), an index
card without a live price opens its desk, Market's old figures and the watch list are folded at the bottom, and Option trades shows both
rankings' picks side by side. The files here stay as the design's record.

`desk.html` opens in a browser with no server and shows every new screen on sample data, with the desk's own
`style.css` and `desk.css` for the new pieces.

`desk.html#PAGE?theme=dark&state=empty&open=KEY`, pages: `today breakouts calls trades market algo models`.
`shoot.sh ELECTRON_DIR OUT_DIR` takes all the pictures.

## The menu

One switch, **Stocks | F&O**, at the top of the side menu. On a phone it sits at the bottom of the screen, every page is in the left menu, and
the top bar with the menu button is always visible (Anand, 22 Dec). With the menu open, the switch swaps the menu's first group. It changes only that group:

| Stocks | F&O | Both |
|---|---|---|
| Breakouts, Option trades, Option chain | Market, Strategies, Algo, Opening prices, Footprint | Today, Simulation, Journal, Charts, Models, News |

The stock option chain moves from Market to Stocks. The index selector becomes six cards on Market. Pages not drawn here keep today's look.

## Screens and the data they need

| Screen | The question it answers | Data | Still to write |
|---|---|---|---|
| Today | How will the market open, and does it change anything? | `/data/recorder/cues`, the gap model's range, `/data/recorder/calendar` | nothing new |
| Breakouts | Which stocks could move big in the next 5 sessions? | `stock_forecaster::lists` | a route for the two lists, and the evening job |
| How past calls did | Can I trust these lists? | `/data/recorder/prediction_rows`, test scores from `reports/stock_models/summary.json` | logging every forecast |
| Option trades | Do trades on those stocks make money after real costs? | `/data/stock_picks`, `/data/recorder/costs` | one book each for today's rule and the learned ranking; no caps; one lot a pick |
| Market | Where is option money sitting, and what does a trade cost? | the live chain's bid and ask, `/data/recorder/flow`, `/participants` | nothing new |
| Algo | Would the trade manager have done better? | the master crate's watch-only log | its route (`/data/master_manager`) |
| Models | What do they say now, and can I still trust each one? | `/data/models/says`, `/list`, `/one` | entries for the three new models |

## Decisions made here

- Forecasts and trades are separate pages. A forecast row only links to its trade.
- Confidence bars carry a tick for what any stock does, because 31% means little without the 12%.
- The down list says to trust its order, not its percent (it said 27% and 15% happened).
- A down breakout on a stock without F&O is listed as "Watch only". The forecaster learned from F&O stocks alone, so such
  forecasts are untested.
- Models are shown as one strip each: where the score is now, its usual score, and the weak and drifted zones.
- A trade model that is in its usual range but losing money is marked "Usual range, losing" in yellow, not green. On 22 Dec that is
  the intraday model (-0.07R a trade) and the BTST model (-0.05R) on Nifty.
- Overnight cues and option flow are for reading. The page says that no model uses them yet.
- Position adjustments are left out: none passed the reviewer.
- States for the first days (nothing recorded, nothing scored, no NSE file) are drawn too.

## What is real in the pictures

Real: the model list, their questions, scores, usual ranges and two-year paths (`model_data.js`, from `feature/model-benchmarks`), the
forecaster's yearly test bars, and the "Tried and left out" reasons. Everything else is made up, prices and stock names' numbers included.
