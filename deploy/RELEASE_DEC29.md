# Release of 29 Dec 2026: three fixes, one deploy

**Not approved yet: merge and deploy only on Anand's yes.** On top of main 31db044, branch `release/dec29-three-fixes`. Paper only: real
orders stay off, no setting, token or database changes, no trade is opened, closed or edited by this release.

| Change | Where to look |
|---|---|
| The simulator's payoffs, Greeks and opening times count from today, not from the chain loaded on 21 Dec | PAYOFF_TODAY.md |
| Multi-day trades of four strategies get a target and a stop they can reach, so often 3 lots where it was 1 | REACHABLE_TARGETS.md |
| Groww's connection shows on every index, asked from server 1; orders and tokens go to it from the Nifty page only | below |

**Groww.** The token stays on server 1. `GET /data/groww` from any index is answered by the main desk; `POST /data/groww` from another
index (without `book=stocks`) answers 400 and reaches neither Groww nor that index's engine. **Never pass that POST on to the main desk**: it
would read another index's options as Nifty contracts. The page reads the badge again every minute, from the desk and not from Groww.

## Deploy

After 15:45 IST on 29 Dec: done before 20:45, or started after 21:30 (the backup runs at 21:00). On another day the same, and no restart between
7:00 and 7:20 nor after 8:00. The laptop has to be on. Server 2 needs about 6 minutes to settle.

1. Check that main is still 31db044, then merge this branch into it.
2. On both servers copy the databases **and each desk's session file** (`desk.session.pickle`, it holds the simulator). Save the rows of
   `live_trades`, the stock algo's trades, and every simulator trade, index and stock.
3. `ENGINES_HOST=$S2 bash deploy/deploy_oracle.sh $S1`: server 2 first, then server 1, then Bharat's desk. The recorders keep their program.
4. Keep `indstocks_share` at 2 and `replay_unseen` on server 2, and `70-master-watch.conf` on server 1.

The programs, before packing (first 16 of the sha256): x86_64 `82aa18328e4b133e`, aarch64 `90a8df95186eebaa`. The gz files' sha256 are beside
them in `deploy/bin`. They replace the ones named in REACHABLE_TARGETS.md. The Windows program was not rebuilt.

## Check, right after and again 10 minutes later

- The new program on every desk, engine and exit guard; no failed units; no errors or 429s in the logs; real orders off; 200 MB free once settled.
- **Every row of `live_trades` and of the stock algo's trades is the same as in step 2**, all columns.
- **Every index simulator trade is the same** in `trade_id`, `opened_at`, `spot_at_entry`, `margin_required`, `sl_gd`, `original_sl_gd`, `target_gd`,
  `max_profit`, `max_loss`, status, and each leg's entry, status and exit price; the stock trades too. Unless Anand changed or closed one
  himself. `entry_iv`, `base_mark` and the session's `base_*` do change, that is the fix.
- No open leg of a simulator trade on live prices without a `live_mark`. If there is one, its price is an estimate: name it.
- The simulator's answer holds `day_from` with today's date (for a desk whose simulator has had live prices).
- `ls` finds no `desk.groww.json` on server 2. `/data/groww` and `/payoff.js` answer 401 or the login when signed out.
- Send no test message to Telegram.
- To tell Anand, nothing to change: the simulator trades whose `opened_at` is 2026-12-21 10:01 though they were opened later (the old desk
  saved them so).

If a check fails or a trade differs, put the previous program back (`a85049d3a9441ae4`) and leave the databases alone.

At the next session: no new multi-day trade has `pnl_target` above Rs 1 lakh (after 9:20, 11:00, 13:00 and the close, both servers); every
index shows the same Groww badge as Nifty, and its INDstocks badge says "Live stream"; a payoff's first day is that day.

Tests on the joined code: 993 Rust tests pass. Python: 178 pass, 3 could not run (they need scipy, not on that computer; no Python file changed). Page
tests: all pass but five, which fail the same way on main in that cloud browser (four in basket.test.js, the price chart's colours in
settings.test.js). The payoff and Groww page tests also pass on the packed x86_64 program. A practice session saved by today's live program reads
back the same in this one, and the other way round. Not tried: live prices, the live servers' own saved sessions, a real phone, the aarch64 program.

## Undo

The "to roll back later" lines, server 2 first, then server 1 and Bharat's desk. The old program reads a session the new one saved. Trades opened
meanwhile keep their levels.
