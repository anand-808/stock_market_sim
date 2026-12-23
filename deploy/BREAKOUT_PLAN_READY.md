# Breakout plan: ready to merge (branch `feature/breakout-plan`, off main 3856863)

What it is, its rules and its tests: BREAKOUT_PLAN.md. Information only: no order, no new paper book, no change to the profiles, the stock
algo, the models or any threshold.

## What changed

- **Recorder** (server 2): `crates/recorder/src/plan.rs` is new; small changes in `jobs.rs` and `quotes.rs`. A new file
  `breakout_plan.db` in the recorder folder. The `quotes` job's stock price call asks for the day's open, high and low too.
- **Desk**: `crates/app/src/breakout_plan.rs` is new (Telegram), the route `/data/recorder/breakout_plan`, one line each in `lib.rs`,
  `background.rs`, `state.rs`, `recorders.rs`. `crates/server`: one more page file, `plan.js` (the two list lengths go up by one).
- **Page**: `ui_static/plan.js` is new; `areas.js` (Breakouts part only), `index.html` (one script line), `style.css` (a block at the end).
- No program files are in the branch: rebuild after the merge. No Python on the servers changes.

**Jobs: no new timer, no config line.** The evening `stocks` job writes the plan; `calendar` (8:10 AM) and `quotes` (from 9:15 AM) write it if it is missing.
**Broker calls added a day: 0.** If INDstocks ever refuses the fuller price call for another reason than a limit, that round asks once
more for last prices only; a 429 is never followed by a second call.

## Deploy

1. The desk on both servers, as usual (server 2 first).
2. **The recorders on server 2 as well** (`deploy/recorders/deploy_recorders.sh`): they run from their own copy of the program, and
   the plan is written there. Before 9:15 AM, not while a job runs.
3. On server 2, before 9:15 AM: `sudo recorders plan`. It should say how many plans it wrote for today's session, or that no stock is strong enough. Without
   it, the 8:10 AM job does the same.

Memory: a job run with nothing to do peaked at 11 MB on a test machine (x86). The plan adds one small file to jobs that run already.
Not measured on the servers: the `quotes` job with the fuller answer (one answer for about 200 stocks a round).

## Check

- `/data/recorder/breakout_plan` on the main desk: `ready: true`, `day` is today's session. If it says "on this machine", step 2 or 3 is missing.
- Stocks, Breakouts: tabs Today's plan, Day by day, How past calls did; the record card says "Not passed".
- 8:45 AM: one Telegram message. It goes out only if the category "opening" is on in the saved Telegram settings. Each morning is sent once, also after a
  restart. A second desk with Telegram settings of its own sends it to its own chat.
- From 9:16 AM: `read_at` moves every 5 minutes, and `sudo recorders status` shows no more calls for `quotes` than the day before.

Tests run on the branch: recorder, server and app crates all pass; `python/tests/test_breakout_plan.py`; the real page against three
running desks (`design/breakout_plan/check.js`); the new route with 32 readers at once: 8 ms median, 29 ms worst.

## Undo

Put back the older programs (the desk's and the recorders'). They don't read the new files, so nothing else is needed. To clean up, delete
`breakout_plan.db*` in the recorder folder and `breakout_plan_told.json` beside the desk's databases.
