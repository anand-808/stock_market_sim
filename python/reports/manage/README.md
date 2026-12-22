# Trade management: exits, adjustments, a trade filter and the master manager (22 Dec 2026)

Points 15, 16 and 17 of the plan. Today's exits stay (Anand, 22 Dec 2026): Profiles 1 to 5 trade as before, and the
manager only watches.

**No idea passes the strategy reviewer.** The master manager comes closest: a small gain on every book in both periods.

| idea | Profile 5's book, 2025-26 (today -38,609) | Profiles 2 and 4, 2025-26 (today -27,050) | reviewer |
|---|---|---|---|
| 15 master manager | -23,013 | -15,150 | fail |
| 16 roll the losing side 4 strikes at -0.4R | -12,757 (worse to 2024) | +4,005 (worse to 2024) | fail |
| 16 buy wings when tested, or for the night | worse or the same | mixed | fail |
| 17 stop to cost at +1.25R | -29,263 (about the same to 2024) | -28,288 | fail |
| 17 close before weekends and holidays when the gap risk is over 2R | -23,199 (worse to 2024) | -27,798 (worse to 2024) | fail |
| 17 book half at +1R | -35,218 (worse to 2024) | -24,378 (worse to 2024) | fail |
| filter: skip a trade when its overnight risk is over 5R | -70,855 | -37,736 | fail |

Details: [rules.md](rules.md), [trade_filter.md](trade_filter.md), [master.md](master.md); the reviewer's full answers are in
the .json files.

## How it was tested

* **Trades.** The real multi-day books (Profile 5: 465 of 471 trades, Profiles 2 and 4: 242 of 250), and the structures they
  sell most opened on every session since 2019 (8,189 trades), all managed on Nifty's five-minute bars.
* **Prices are stand-ins.** No option minutes were at hand, so each leg starts at the premium it was opened at and moves with
  the desk's option estimator. Today's exits replayed this way end like the recorded book in about 92% of trades, but the
  book's total comes out lower than recorded (the 3 Feb 2026 gap is filled at the open). So compare a rule with "today" in the
  same table, not with the recorded book. This is why the reviewer's measured-price check can never pass here, and why the
  manager should be watched on live prices first.
* **Periods.** Rules and lines were chosen on entries to 2024. 2025-26 was read once for what had been chosen. 2026 had been
  seen by earlier work on these books, so it can only confirm.
* **Limits outside any model** (`manage_lab.GUARDS`): a stop is never widened, size is never added, a target only comes
  closer unless a stop that locks profit moves with it, and an adjustment may not make the worst loss bigger.

## The master manager

Two steps: a model of daily moves trained on 264 markets (1.3 million days), and three chances for an open trade, looked at
each half hour: a loss past 2R, the stop within 30 minutes, the target. Every year is scored by models of earlier years only.

| chance (AUC, 0.5 is a coin) | 2020-24, one year at a time | 2025 | 2026 |
|---|---|---|---|
| loss past 2R | 0.59 to 0.75 | 0.56 | 0.58 |
| stop within 30 minutes | 0.90 to 0.94 | 0.93 | 0.92 |
| target reached | 0.68 to 0.74 | 0.74 | 0.71 |

* The model of 264 markets did not help: its chances made the three answers worse, so they are only written to the log.
* It cannot see the overnight gaps that make the worst losses: the worst 5% of trades are as bad as before (-7.87R on
  Profile 5's book in 2025-26). Most of the gain comes from letting winners run with a trailed stop.
* In use: close at a chance of a big loss over 10%, close for the night over 8%, let it run when the target is over 90%
  likely. Tightening the stop early and taking a nearer target lost money to 2024, so both are off.

## On the desk: it acts on Profile 6 and watches the others (`rust/crates/master`)

Since 22 Dec 2026 (the user's choice: Profile 6 is the testing ground) its advice is carried out on Profile 6's Nifty
multi-day trades (`LiveSims::act`, books `p6` and `p6v2`), while Profiles 1 to 5 are only watched:

* A close is asked for and filled at the next check (at most a minute later), at that moment's prices, with the reason
  `manager` or `manager_night`. A request that found no price on its own day is dropped.
* A stop only moves up. A target only moves away together with a stop that locks a profit. Both limits are checked again on
  the row when the advice is carried out.
* Each managed trade gets a copy at its entry (`live_trades.sim` = `p6~plain`, `twin` = the trade's id) that keeps today's
  exits. The copy has no fills, no messages and no place in a book; the Algo page shows its result beside the trade, and the
  book's totals for the pairs that are over both ways.


After the profile books finish a minute's step, `opening::master_watch` looks at their open multi-day trades once per
five-minute bar and appends the manager's advice to `master_watch.tsv` in the desks' shared folder. It reads copies and changes
no trade of Profiles 1 to 5. When a trade closes, its result is written too, and `Log::outcomes` works out what the advice
would have made of it on the live P and L.

* **Switch:** `OPTIONDESK_MASTER_WATCH=1`, Nifty's desk only; without it nothing runs. `deploy/server_side.sh` sets it for the
  Nifty service, so the combined deploy starts the watch. To stop it, delete `70-master-watch.conf` and restart.
* **Data route:** `GET /data/master_manager`: its last word on every open trade, and today's exits against the manager's for
  the closed ones, by book, Profile 6 left out (its copies answer that).
* **Checked:** the same day run through the desk's minute step with the switch off and on leaves every trade of Profiles 1 to 5 the
  same (`app/tests/test_master_watch.rs`, `test_algo_live.rs`); the Rust model answers like the Python one on 40 recorded cases.
* **Cost, measured with the desk's own estimator and history** (12 open trades, one day): 0.9 MB of memory, 0.35 s of CPU,
  6 ms for the longest look, 60 KB of log, so about 2 MB in six weeks. It runs where the Nifty desk runs (server 1).

After 4 to 6 weeks, compare `closed` and `books` on the data route. That record uses live prices, which these tests did not.

## Run it again

`bash python/tools/manage_all.sh TRADES.json CHART_DIR OUT_DIR` does everything, in about ten minutes on four cores. The
laptop is not needed for it. `ROWS=0` trains the 264-market model on every row, which takes hours.
