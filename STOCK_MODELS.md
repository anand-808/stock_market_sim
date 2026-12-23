# Stock forecaster, index weights and what was tested on them (expansion plan, phase 2)

Built on `feature/stock-forecaster`. **Nothing here is live, places an order or changes profiles 1 to 5.** The numbers come from
`python/tools/train_stock_forecaster.py`; all of them are in `python/reports/stock_models/summary.json`, the reviewer's papers beside it.

Two separate things, on purpose:

1. **The forecast**: which stocks can move big in the next 5 sessions, as two lists (up, down) ranked by the model's confidence, no limit
   on how many. Every row can be logged and scored later.
2. **The trade**: which of those, if any, is worth an option trade in the simulator. That is the picker's job (`STOCK_PICKER.md`).

"Big" is a close at least 3 normal days away within 5 sessions; a normal day is the stock's own volatility (20 and 250 days together).
All scores are from forecasts for years the model had not seen: each year's model is fitted on the years before it. 2024 is the year
choices were made on, 2025 the hold-out, 2026 the check.

## What stays

### Forecaster (`stock_forecaster.py`, `trained/stocks/forecast_*.npz`)

218 F&O stocks, 712,885 stock-days since 2007, 78 inputs (trend, breakout distance, volume, volatility, sector and market).

| Top 10 a day | 2014-23 | 2024 | 2025 | 2026 |
|---|---|---|---|---|
| Up list went big up (any stock) | 19.7% (11.8%) | 20.7% (13.4%) | 15.7% (10.2%) | 18.8% (12.0%) |
| Down list went big down (any stock) | 14.0% (9.4%) | 13.5% (11.0%) | 13.0% (8.6%) | 14.7% (11.9%) |

* Plain rules did little better than any stock: a 20-day breakout on volume, momentum and volume spikes had 9 to 15% on the up list. The best plain rule, stocks
  in an unusually quiet spell, had 13.7%, 15.9%, 12.3% and 17.5% on the up list, so in 2026 the forecaster's lead over it was small.
* It is better at finding stocks that will move than at the direction: listed stocks also go big the other way a little more than usual.
* The down list's highest confidences are too high (said 27%, happened 15%). Read the down list as a ranking. The prediction log is what
  should correct this.
* A list is not a trade. See the reviewer's verdicts below for what blindly trading each list's top 10 made.
* A down breakout on a stock without F&O comes out as `watch_only`. The models saw only today's F&O stocks; a stock outside that list gets a
  forecast from a model that never trained on its kind.

### Index weights (`index_weights.py`, `trained/stocks/index_weights.csv`)

13 full constituent lists from index funds' own filings with NSE (Nifty 8, Bank Nifty 5, latest 30 Nov 2026), carried from one list to the next by each
stock's price. Rebuilt daily index moves match the real ones with correlation 0.984 to 1.000 (Nifty) and 0.972 to 0.998 (Bank Nifty)
every year 2012-26. Carried 3 to 4 months without a new list, 0.2 to 1.6% of the weight is in the wrong place; Bank Nifty's
re-capping moves more (7 to 15%), so add a new list after each half-yearly review. niftyindices.com and nseindia.com refuse the cloud
computer; the servers in India can try them once a day. A new list is a few rows in `index_weights.csv`.

### Picker version 1 (`picker_rank.py`, `trained/stocks/picker_rank.*`)

Average result of the top 5 a day, in units of the risk at the stop, after costs, priced on the stock:

| | 2017 | 2018 | 2019 | 2020 | 2021 | 2022 | 2023 | 2024 | 2025 | 2026 |
|---|---|---|---|---|---|---|---|---|---|---|
| Version 1, with the forecasts | .065 | .058 | .009 | .155 | .146 | .089 | .069 | .008 | .061 | .003 |
| Same ranking without them | .031 | .006 | -.059 | -.012 | .073 | .039 | .065 | -.037 | -.035 | -.086 |
| Version 0 (today's rule) | -.110 | -.084 | -.066 | -.064 | .002 | .001 | -.024 | -.032 | -.079 | -.042 |
| Biggest volume spikes | -.075 | .015 | -.021 | -.016 | .037 | -.047 | -.042 | -.011 | .018 | .028 |
| Random | -.064 | -.025 | -.060 | -.078 | -.043 | -.033 | -.054 | -.033 | .022 | -.091 |

Ahead of version 0 and random every year, but close to nothing in 2024 and 2026, where volume spikes beat it in 2026. Options cost more than
the 0.1% used here, so this margin may not survive on real option prices.

## What failed

* **Roll-up of the stock forecasts into Nifty and Bank Nifty: no gain.** Skill with and without it: 2024 -0.009 / -0.004, 2025
  +0.040 / +0.038, 2026 -0.157 / -0.160. As a filter on short ranges it saved Rs 4,06,279 in 2025-26, the same model without it
  Rs 4,06,183, and with the roll-up columns shuffled Rs 4,27,298. Reviewer: **fail** on both books. It stays out of the index models.
* **Chart image model: weaker than the forecaster.** It ranks a day's stocks better than chance (0.53 to 0.56 where 0.5 is chance; the forecaster has 0.58 to 0.61) and
  adds nothing when blended in. Not shipped. The laptop's chart encoder with new heads was also a little below the forecaster.
* **Results-night rule: not proven.** Bank Nifty's overnight gap is 1.48 times an ordinary night's when banks holding 20% or more of the
  weight report before the next open (52 nights since 2018), and the same before and after 2024. Nifty shows no clear effect. Half size on
  those nights saved money in both periods on the stand-in, but the reviewer says **fail**: 17 nights since 2024 where it wants 100, and
  the saving more than halves if the limit is moved to 28%. `results_night_size` exists in Rust and nothing calls it.

## Not tested yet

* **Filing tags** (`filings.py`): 13 tags by plain rules, plus a risk flag. NSE's archive refuses the cloud computer, so there is no
  history to test on. Run the two commands under "On the laptop". Tags may only cut risk, never open a trade.
* **The minute-based models** (intraday, overnight and multi-day) with the roll-up columns: their data is on the laptop. The daily test above
  gives little reason to expect a gain.
* **Real option prices**: no stock option quotes are recorded yet, so every trade result is on the stock itself.
* The stock list is today's F&O list, so results lean towards stocks that did well enough to stay on it.

## Reviewer's verdicts

Everything ends in **fail**, so nothing here may trade for real. Capital Rs 2.5 lakh, Rs 2,500 at risk per trade, 2025-26 unless said.
The reviewer also lists 5 checks as missing for the first three rows, because no real option fills exist yet.

| What was judged | 2025-26 result | Why it fails |
|---|---|---|
| Up list, top 10 a day bought blindly | -Rs 2,68,969 | Loses, and sits inside the range that shuffled outcomes give. The up list is a forecast to read, not a rule to buy. |
| Down list, top 10 a day sold blindly | +Rs 7,53,192 | Beats shuffled outcomes (95th percentile Rs 4,78,709), 5 seeds and late inputs, but it lost in 2024 and the falls (about Rs 2.1 lakh) are far past the Rs 25,000 limit. Double costs wipe it out. |
| Picker version 1, top 5 a day | +Rs 1,97,425 | Shuffled outcomes reach Rs 2,30,836, so it could be luck; the falls reach Rs 1.9 lakh. Double costs wipe it out. |
| Roll-up as a filter (trend book, short range book) | no gain | See above. |
| Half size on results nights | +Rs 4,889 | 17 nights; see above. |

The Rs 25,000 limit is the owner's own figure for the biggest acceptable fall on the stock trades (set 22 Dec 2026). The index rows still use it as a stand-in. These books hold 25 to 50 trades at once, far more than the picker's own limit of 5, so
their falls are larger than the simulator's would be.

## Server load

All live models together, measured with the Rust version on one core: 220 stocks in 131 ms, once an evening. About 0.9 MB of files, 1 MB
of memory for the models and 3 MB for the candles while it runs. The forecaster, the picker ranking and the weights can go on either
server. It needs about 420 sessions of daily candles per stock (the evening job reads them; the picker card fetches 125 days for the rule), plus Nifty and India VIX closes.
With fewer, the 250-day inputs differ from training.

## What runs, and what is left for the combined release

1. `record stocks` (rust/crates/recorder/src/stocks.rs) runs after the close: it reads 645 days of candles, forecasts every F&O stock and
   writes **every** forecast, listed or not, to the prediction log; each is scored 5 sessions later. The move against the average
   stock (`ret1`) is not logged, because only the dropped roll-up used it.
2. The Breakouts page shows the two lists and scores past calls from `/data/recorder/prediction_rows`. The strongest of the
   up list also get a plan for the next morning (BREAKOUT_PLAN.md).
3. Picker version 1 runs beside version 0, both logged, each with its own book in the simulator (STOCK_PICKER.md). Version 1 may take over
   the `rank` order once its recorded results are better. They are on the stock's price; checking them on option prices waits for the
   option quotes that the `quotes` recorder starts to save. The option chooser, sizing and limits stay as they are.
4. Refit about once a quarter: the two commands below, then the Rust tests. Old forecasts must keep the version they were made with.

## Run it

From `python/`, with the `chart` and `parquet` extras installed (`pip install -e ".[chart,parquet]"`):

    python tools/train_stock_forecaster.py --chart-dir ~/Downloads/optionselling_training_data/chart   # tests, a few hours; a stopped run carries on
    python tools/export_stock_models.py --chart-dir ~/Downloads/optionselling_training_data/chart      # fits on everything, writes the desk's files

On the laptop, for what the cloud computer could not do:

    python tools/fetch_filings.py --chart-dir ~/Downloads/optionselling_training_data/chart
    python tools/train_stock_forecaster.py --chart-dir ~/Downloads/optionselling_training_data/chart --steps panel,filings
    python tools/train_stock_forecaster.py --chart-dir ~/Downloads/optionselling_training_data/chart --steps panel,image --image-seeds 5 --image-rows 450000 --image-epochs 12

The last one is optional: five times the pictures on the laptop's GPU, to see whether the image model closes the gap.
Checks: `python -m pytest tests/test_stock_forecaster.py`, and in `rust/`: `cargo test -p opening --test golden_stock_forecaster`.
