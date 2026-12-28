# Night release of 29 Dec 2026: three fixes, one deploy

On Anand's yes of 28 Dec, 23:48 and 23:55 IST. On top of main 559305f. Paper only: real orders stay off, no setting changes, no trade
is opened, closed or edited by this release.

| Change | Where to look |
|---|---|
| The same trade taken again while the first is open is one row with a count; results with and without the repeats | below |
| A stock pick whose option price does not fit its stop gets the stop and target on the stock's price; the daily picks fold in the simulator | ../STOCK_PICKER.md |
| One Telegram message at 10:20 AM on every trading day: the day's breakout stocks, or that there are none | DAILY_BREAKOUT_MESSAGE.md |

**Repeats.** The algo takes, sizes and closes every trade as before. `opening/src/repeats.rs` only reads the saved trades: a repeat is the
same strategy with the same options bought and sold on the same expiry, in the same book, opened while the first of them is open. The Algo
page and the full report add up all trades, the first entries and the repeats. The half-hour Telegram message counts the repeats.

## Deploy

As the release of 28 Dec, 23:57. **No restart between 7:00 and 7:20, and none after 8:00.** Server 2 needs about 6 minutes to settle.

1. Copy the databases on both servers, and save the rows of `live_trades`, the stock algo's trades and the simulator's stock trades.
2. `ENGINES_HOST=$S2 bash deploy/deploy_oracle.sh $S1`: server 2 first, then server 1, then Bharat's desk.
3. **The recorders keep their program.** DAILY_BREAKOUT_MESSAGE.md offers a new one for a rare wrong date; the message works without it,
   and it can wait for a day with more time to look.
4. Keep `indstocks_share` at 2 and `replay_unseen` on server 2, and `70-master-watch.conf` on server 1.

The programs, before packing (first 16 of the sha256): x86_64 `a85049d3a9441ae4`, aarch64 `d362812714ed9ffc`. The gz files' sha256 are beside them in `deploy/bin`.

## Check, right after and again 10 minutes later

- The new program on every desk, engine and exit guard; no failed units; no errors or 429s in the logs; real orders off; 200 MB free once settled.
- **Every row of `live_trades` and of the stock algo's trades is the same as in step 1**, all columns: this release changes none.
- The same stock trades in the simulator, with the same entries, stops and targets (25 open and 5 closed on 28 Dec). BOSCHLTD 3100 CE is
  open with no stop: leave it so, it is Anand's choice.
- `/algo.js` and `/algo-report` answer 401 or the login when signed out, and the program holds the text `ab-repeats`.
- Send no test message to Telegram.

If a check fails or a trade's row differs, put the previous program back (`47b2f74aade1acc7`) and leave the databases alone. It knows the
book p5d, so nothing else has to be undone.

After 10:20 AM on 29 Dec: one line `the day's breakout message: ...` in the Nifty desk's log.

Tests on the joined code: 978 Rust tests pass. Page tests: 123 pass on this program; one fails as it does on main in a cloud browser (the
price chart's colours in settings.test.js). Not tried: live prices, a real phone.

## Undo

The "to roll back later" lines, server 2 first, then server 1 and Bharat's desk.
