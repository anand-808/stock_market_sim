# Multi-day trades: a target and a stop that can be reached

On top of main 31db044. Paper only: real orders stay off, no setting changes, no trade is opened, closed or edited by this release.
**Not approved yet: deploy only on Anand's yes.**

**Before.** A strategy that takes in premium aims for half of the most it can make, with the stop at half the target. Four of the 61
strategies earn more the further the index falls: bull put ladder, put backspread, synthetic short and risk reversal. Their "most" was
with the index at zero, so target and stop came out in lakhs, and the trade ran to its expiry with neither. It happened on all five
indices whenever one of them took in premium (never when it was paid for). Nifty's books seldom take one: they ask for a lot within 2% first.

**Now.** Half the credit is the target and half of that the stop, never under the smallest stop (25 Nifty points a lot, scaled to the
index). The strategies that earn more the further the index rises have had this rule all along.

| | |
|---|---|
| Changes | target, stop and lots of new trades in those four strategies, when they take in premium |
| Stays | every other strategy's levels; the model's inputs and scores; which strategy is picked; every trade already open |
| Lots | sized by the real stop, so often 3 where it was 1 |
| Books | Profile 5 took them. Profiles 2, 3, 4 and 6 refused them, as one lot "would risk" lakhs. They can take them now |

In the code: `rr_exit` in `opening/src/algo_live.rs` gives a trade its levels; `trained_levels` is the old rule, kept for what the model
reads. The stock algo has its own rule, which was right.

Known and left as it is:
- The model learned these four with the wrong risk, so its score for them is near zero whatever they do. Correct scores need a new training.
- On the last two days before the expiry the smallest target can ask for a rare move when the credit is small, for put ladders as for call ladders.
- Cheap butterflies, condors and Christmas trees can lose less than their stop: they end at their own most, as before.

## Deploy

After 15:45 on a trading day, not between 20:45 and 21:30 (the backup), nor 7:00 to 7:20 or after 8:00 in the morning. Server 2 needs about 6 minutes to settle.

1. Merge the branch `fix/reachable-targets` into main.
2. Copy the databases on both servers, and save the rows of `live_trades`, the stock algo's trades and the simulator's stock trades.
3. `ENGINES_HOST=$S2 bash deploy/deploy_oracle.sh $S1`: server 2 first, then server 1, then Bharat's desk. The recorders keep their program.
4. Keep `indstocks_share` at 2 and `replay_unseen` on server 2, and `70-master-watch.conf` on server 1.

The programs, before packing (first 16 of the sha256): x86_64 `13227a27436ecc79`, aarch64 `4506ebbe2aa3b20c`. The gz files' sha256 are
beside them in `deploy/bin`. The Windows program was not rebuilt.

## Check, right after and again 10 minutes later

- The new program on every desk, engine and exit guard; no failed units; no errors or 429s in the logs; real orders off; 200 MB free once settled.
- **Every row of `live_trades` and of the stock algo's trades is the same as in step 2**, all columns.
- Send no test message to Telegram.

If a check fails or a trade's row differs, put the previous program back (`a85049d3a9441ae4`) and leave the databases alone.

After the next session's looks (9:20, 11:00, 13:00, the close), on both servers: no new multi-day trade has `pnl_target` above Rs 1 lakh.

Tests: 984 Rust and 170 Python tests pass, the recorded Python sessions among them. New: `app/tests/test_reachable_levels.rs`, every
strategy on all five indices. On 480 made-up looks with the real models, main and this branch pick the same strategies with the same scores.
Not tried: live prices; the past test with the new levels. No page changed, so the page tests were not run.

## Undo

The "to roll back later" lines, server 2 first, then server 1 and Bharat's desk. Trades opened meanwhile keep their levels.
