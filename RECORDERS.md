# Data recorders and prediction log

What can't be fetched again later is saved from the day this is deployed: what stock options cost to trade, option flow,
the overnight cues, the F&O ban list and results dates; and every prediction the models make, scored once its outcome is
known. **Nothing here changes a trade**: the jobs only read the desk's database, write their own files, and the desk
only shows what they saved. The one exception is `closes`: BTST v2 decides with the overseas closes it keeps.

| Job | When (IST, trading days) | What it saves | Calls |
|---|---|---|---|
| `quotes` | 09:15 to 15:31, every 5 min | Bid, ask, size, volume and OI of every F&O stock's options, 5 strikes each side of the price, the nearest expiry (the next one too in the nearest one's last week). One cost row a stock and day. | INDstocks quotes: 13 a round, 25 in expiry week; about 1,000 to 1,900 a day of the 100,000 allowed |
| `movers` | 09:16 to 15:32, every 2.5 min | Every liquid NSE stock that is up 4% or more: when it was first seen, its price at 10:15, high, close, value traded (LIVE_MOVERS.md) | INDstocks quotes: 3 a round and about 6 after the close; about 460 a day |
| `flow` | 15:40 from the broker, 19:45 from NSE | Per underlying: OI and its change, put/call ratios, at-the-money IV, skew, biggest call and put strikes, futures OI. FII, DII, client and broker positions. | INDstocks chains: about 215, 430 in expiry week; NSE 2, BSE 1 |
| `cues` | 08:00, 08:30, 08:45, 09:00, 09:07, 15:31, 15:35 | GIFT Nifty, S&P 500, Nasdaq 100, Dow, US VIX, S&P future, Brent, WTI, USD/INR, Nikkei, Hang Seng | NSE 2, Yahoo 10 |
| `closes` | 07:45, 08:50, 12:20, 12:50, 14:30, holidays too | The finished closes of the S&P 500, Nasdaq 100, US VIX and Nikkei, for BTST v2: `world_closes.csv` in the folder the desks share. On both servers | Yahoo 4 |
| `calendar` | 08:10, 20:00 | NSE's F&O ban list; results dates from BSE, NSE's event calendar and NSE's daily archive | NSE 4, BSE 1 |
| `predictions` | 16:10 | Every model's predictions, and the scores of the earlier ones | none |
| `stocks` | 16:25, 18:40 if that failed | The stock models' forecast of every F&O stock, the top 10 of the picker's rule and of the learned ranking, and the scores of the earlier ones | INDstocks candles: about 90 (5 stocks and a year a call) |
| `stock_algo` | 08:50 to 15:31 | The stock algo's paper books: trades, decisions and signals (STOCK_ALGO.md) | INDstocks candles about 90; quotes 1 to 5 a look, a look every minute with a trade open and every five otherwise |
| `benchmarks` | Saturday 07:30 | How good every model is now, and whether it has drifted (MODELS.md) | none |

The code is `rust/crates/recorder`; each job is `optionselling-rs [--underlying INDEX] record JOB --db DATABASE`. A job is
a process of its own that ends when it is done, so a fault in it cannot stop the desk and it holds no memory between
its times. It waits at least 1.5 seconds between calls to INDstocks (5 a second are allowed on the login the desk
shares), takes its turn with the server's other programs (deploy/REQUEST_LIMIT.md), and ends a round when the broker says "too many requests". It stops saving when the disk has under 700 MB left.

## Files

`<the desk's database folder>/recorder/`:

- `recorder.db`: `quote_days` (cost a stock and day), `stock_days` (each F&O stock's own day), `flow_days`,
  `participant_oi`, `cues`, `ban_list`, `results_dates`, `job_runs` (each run: status, calls, memory, processor time)
- `quotes/quotes-YYYY-MM-DD.csv.gz`: every reading of the day
- `predictions.db`: the prediction log
- `benchmarks.db`: the weekly checks of the models
- `movers.db`: the live movers of each day, and each NSE stock's usual day's trade

## The prediction log

One row a prediction (`predictions`): day, time, model and version, instrument, target, horizon, value, range, confidence,
the simple rule's value for the same thing (`baseline`), then the outcome, the error, and whether it fell inside the
range. The first prediction stands: logging it again changes nothing. `source` is `live` when it was made before what it
is about, `replay` when a model was run on past days.

| Model | Predictions | Scored against | The simple rule |
|---|---|---|---|
| volatility | volatility until the expiry | the days until then | the last 20 days' |
| regime | calm, trending or stressed | the next day's move, by label | |
| gap | the next open, chances of 0.5% and 1% | the next open | no gap; how often it happens |
| fall | volatility and VIX after a fall | the next day | no change |
| opening | each option's first price | its first trade | yesterday's close |
| chart | next close, open, high, low, 5-day extremes, chances of the standard trade's stop and target; "take" or "skip" on trades | the next 5 days; the trade's result | the usual outcome in that day's volatility |
| stock_forecaster | each F&O stock: chances of a close 3 normal days up or down within 5 sessions, the best and worst close | the next 5 closes | how often it happens |
| picker_rule, picker_learned | the top 10 stocks of each ranking | the standard trade on the stock, in R (not on its option) | each other |
| intraday, btst, btst_v2, multiday | the expected R of **every signal**, taken or not, and of each trade | the signal followed to its stop, target, trail or time on the index's minutes and the 5-minute chain; the trade's result | 0 R |
| ranker | the result of each of its six credit trades a day, in % of the capital tied up | the desk's own paper record of them (`algo_credit`), closed at the stop, target or expiry | |

The signals come from a table the live simulator fills after the books have decided (`live_candidates`), kept 45 days.

Other models log from outside: one JSON object a line, then `record log --file FILE --db DATABASE`.
`python/optionselling/recorded.py` writes such files and reads everything back for fine-tuning. The targets
`move_pct`, `max_up_pct`, `max_down_pct`, `up_chance`, `down_chance`, `touch_up_chance` and `touch_down_chance` with a
number of `sessions` are scored by themselves, for an index or any F&O stock; that is what the stock forecaster uses.

## Data routes (behind the desk's login)

- `/data/recorder`: each job's last run on this server and the other
- `/data/recorder/costs?symbol=&days=5`: what each stock's options cost to trade, tightest first
- `/data/recorder/flow?symbol=&days=30`: the last day of every underlying with its IV rank, or one underlying's days
- `/data/recorder/participants?days=20`, `/data/recorder/cues`
- `/data/recorder/calendar?days=14`: also gives `banned` and `results_soon`, the two lists the stock options picker takes
- `/data/recorder/movers?days=60`: the day's live movers, and how those of the last finished days ended
- `/data/recorder/stock_algo`: the stock algo's books, open and closed trades and decisions
- `/data/recorder/picker`: last evening's picks of the rule and of the learned ranking, and how each has done so far
- `/data/recorder/predictions?model=&instrument=&target=&source=&from=&to=`: how good each model is: error, bias,
  against the simple rule, share inside the range, the last 20 days against the days before
- `/data/recorder/prediction_rows?...&status=open&limit=200`: the predictions themselves

The main desk answers for both servers.

## On the servers

`deploy/recorders/recorders.conf` says which job runs on which server. `predictions` and `benchmarks` run on both, as each index's
predictions sit in its own desk's database; the other four belong together on either one.

```bash
S1=ubuntu@<server 1> S2=ubuntu@<server 2> bash deploy/recorders/deploy_recorders.sh
```

This puts a binary of its own next to the desk's and starts the timers. The desk and the engines are neither replaced
nor restarted. Until the desk itself is deployed from this code, the routes above and the signals taken by no book are
missing; everything else is saved.

- `sudo recorders check` asks every source once from that server and says which answer
- `sudo recorders flow --backfill 252`, once: a year of option flow from NSE, so the IV rank works from the first day
- `sudo recorders nifty predictions --backfill 250`, once an index: the models' past year
- `sudo recorders status`: when each job runs next, and what the last runs said
- `sudo recorders off` undoes it: no recorder runs any more, the recorded files stay

If NSE turns the server away, the ban list, FII and DII positions and GIFT Nifty stay empty, and flow comes from the
broker alone (Sensex too), with the IV rank building up over 20 trading days.

## Trying it without the sites

`rust/crates/recorder/tests/standin_server.py` stands in for all of them at about the real size; how is at its top.
