# Every model: its card, its weekly check and its drift mark

The Models tab reads all of this from three data routes. **A mark changes no trade.**

## Where it lives

| File | What | Who writes it |
|---|---|---|
| `python/optionselling/trained/models.json` | One entry a model: what it is in plain words, its architecture, how it was built (`built`), where it is used, its training scores, its benchmarks | by hand |
| `python/optionselling/trained/model_facts.json` | Built from the entries and the model files: training set, scores, what is usual, the last check on past data | `python tools/build_model_benchmarks.py` (one to three minutes) |
| `<database folder>/recorder/benchmarks.db` | Every weekly check | the `benchmarks` job |
| `python/reports/model_benchmarks/summary.md` | The checks on past data as a table, and how often a mark would have been a false alarm | the same tool |

## The weekly check

`optionselling-rs record benchmarks --db DATABASE`, on Saturdays at 07:30, on each server for the indices whose
predictions it holds (deploy/recorders). For every benchmark of every model it takes the last days in the prediction log
(or results, for trades), works out one number, and holds it against what is usual:

- **as good as usual** (`steady`)
- **weaker than usual** (`watch`): worse than 19 in 20 past stretches of the same length
- **drifted** (`drifted`): worse than every past stretch, at two weekly checks in a row
- **too few results** (`few`), or **nothing to compare with** (`no_reference`)

What is usual comes from the model's own run over 2015 to 2025 (the chart model: 2024 and 2025, which it was not fitted
on), or from the trades of its backtest to the end of 2025. The run uses today's settings on past days, so it flatters
the models a little. The opening model
and the strategy ranker have no such history: they are held against their own earlier weeks once there are enough.

Only the current version's predictions count, live ones before replayed ones. After a retrain, run the build tool; until
then the card says that its usual score belongs to the older version (`usual_is_older`).

Until the log has enough scored days, the card shows the check on past data and says so (`basis`: `past` or `live`).

Measured on a made-up log far larger than a real year (2.95 million scored predictions, 282 days, six indices, 1.07 GB):
44 MB of memory at its peak, 8 seconds, 6 of them processor time, and 40 KB written a week (about 2 MB a year). A model
that speaks about 207 stocks: 35 MB. Between runs it holds nothing. The four routes below answer in 6 to 20 ms there.

## Adding a model

1. Log its predictions under a name of its own (RECORDERS.md, `record log`).
2. Add one entry to `models.json` with that name as `key`.
3. Run `python tools/build_model_benchmarks.py`.

The shortest entry that works, for a model that speaks about many stocks:

```json
{"key": "stock_forecaster", "name": "Stock forecaster", "group": "Stocks", "pool": true,
 "question": "...", "plain": "...", "architecture": "...", "inputs": "...", "used_in": ["..."],
 "built": [{"part": "Type", "text": "..."}, {"part": "Inputs", "text": "..."}, {"part": "Target and loss", "text": "..."},
   {"part": "Data", "text": "..."}, {"part": "Unseen test", "text": "..."}, {"part": "Settings", "text": "..."},
   {"part": "Score to trade", "text": "..."}, {"part": "Live", "text": "..."}],
 "training": {"none": "..."}, "says": null, "says_where": "...",
 "benchmarks": [{"id": "up", "label": "Up chances against the usual rate", "help": "...", "targets": ["touch_up_chance"],
   "metric": "chance_closer", "unit": "%", "window": 20, "least": 10, "main": true, "reference": {"kind": "own"}}]}
```

`built` is the "How it's built" part of the card, for someone who builds models: these eight parts, in this order, a few
lines each. Take every number from the training code, the saved files or a report, write "not recorded" where there is
none, and for a formula say that nothing is trained. After a retrain, bring it up to date: `tests/test_benchmarks.py`
holds its layers, weights, trees, inputs and rows against the saved files.

`pool` puts all its stocks in one score. The kinds of `metric`: `closer` (average miss against the simple rule's),
`chance_closer`, `vol_closer`, `held` (share inside the range), `lean`, `apart` (one label's days against the rest),
`mean_r`, `ranking` (winners scored above losers). `training` can name the model's file and the paths in it, as the
other entries do. `used: {"always": false}` with `off_why` shows a model as switched off.

## Data routes (behind the desk's login)

- `/data/models/list`: a short card a model: state, one current score beside the usual one, its training score, the
  reviewer's verdict, the state on each index, and one readable line where it has something to tell
- `/data/models/one?key=chart`: everything about one model, for when someone opens it: architecture, how it was built, training set and
  scores, every benchmark on every index with its path over two years, every weekly check
- `/data/models/says`: only the readable lines, all models
- `/data/models/here`: this server's part; the main desk asks the other server for its own and joins the two

The older `/data/models` is unchanged.

## What has no current score

- **Option price estimator** runs, but does not log its prices.
- **Strategy ranker** gets its first score with the first check after the recorders are on: the desk already follows its six
  trades a day on paper, and the log now reads them.
- **Premium change** and **next-day direction** are switched off: neither beat its simple rule.
