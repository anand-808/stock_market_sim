# Profile 5: a book for what the intraday model holds past the day (29 Dec 2026)

The intraday trade model scores signals from 9:30 to 14:30 and leaves those by 15:15 the same day. At 15:20 it also takes daily
signals and condors / butterflies, and holds them to the next day, up to 5 sessions or to expiry. Until now both sat in "Profile 5 ·
Intraday model", so its total mixed them.

| Book | Trades |
|---|---|
| `p5i` Profile 5 · Intraday model | Same-day trades only |
| `p5d` Profile 5 · Multi-day (daily signals), new | What the same model holds past the day |

- The model, the sizes, the entries, the stops, the targets and the exit times are the same: a test runs two weeks both ways and gets the
  same trades. The naked books and Profiles 1, 4 and 6 still take these signals as before.
- The pages name such a trade by its hold ("Next-day hold", "Multi-day hold", "Condor / butterfly") in every book, not "Intraday".
- **At its first start** the program moves the older held trades of `p5i` to `p5d`, with their decisions, advice and fills. Only the book's
  name changes. A later start finds nothing to move.

## Deploy

On Anand's yes of 28 Dec. As in RELEASE_DEC28.md, without `replay_unseen`: keep that file as it is on server 2. Not between 7:00 and 15:45,
nor near 21:00.

1. Copy the databases on both servers and save the rows of `live_trades`.
2. `ENGINES_HOST=$S2 bash deploy/deploy_oracle.sh $S1`: server 2 first, then server 1, then Bharat's desk. The recorders keep their program.
3. Compare `live_trades`: only `sim` may differ, from `p5i` to `p5d`, on Nifty 92, 93, 112 and Midcap Select 15, 16. The same open trades,
   real orders off, no failed units, 200 MB free once settled.
4. The same checks again 10 minutes later. If one fails, or anything but those five names differs, put the previous program back.

The programs, before packing: x86_64 `47b2f74aade1acc7`, aarch64 `558681567a4959a4` (first 16 of the sha256); the gz files' sha256 are beside
them in `deploy/bin`.

Tests: 971 pass. `what_an_import_refuses` (backups) fails between 23:45 and midnight, on the code before this change too: it opens a made-up
market until 23:30 of the real day.

## For the next release

Keep the book `p5d` in `sims()`, `move_held_trades` in `LiveSims::new`, and the hold names (`kindOf`) in algo.js and algo_report.html.

## Undo

Put the previous program back first (the "to roll back later" lines). It does not list `p5d`, so give the trades their old book in each
index's database, with the desk stopped:

```sql
UPDATE live_trades SET sim = 'p5i' WHERE sim = 'p5d';
UPDATE live_decisions SET sim = 'p5i' WHERE sim = 'p5d';
UPDATE live_advice SET sim = 'p5i' WHERE sim = 'p5d';
UPDATE fills SET book = 'p5i' WHERE book = 'p5d';
```
