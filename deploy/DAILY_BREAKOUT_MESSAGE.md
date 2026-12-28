# The day's breakout message: guide

Branch `feature/daily-breakout-message`. One Telegram message at 10:20 AM on every trading day: the day's breakout stocks, "No breakout
stocks", or that the list could not be read. The 8:45 message stays only for mornings with a plan. Rules: [BREAKOUT_PLAN.md](../BREAKOUT_PLAN.md).
**No trade, book, model, setting or broker call changes. Safety alerts are untouched. Real orders stay off.**

## Deploy

1. The desk on server 1 (its Nifty process sends the message). The others can take the same program.
2. The recorders on server 2 (`deploy/recorders/deploy_recorders.sh`), for the wrong-date fix alone. Without this step the message works,
   and only a plan written for a surprise holiday would still be lost. Not while a job runs.

No new file, table, timer or setting. Send no test message.

## Check

- The same open trades before and after.
- `sudo recorders status` on server 2: all timers there, `movers` next at 9:14:20 AM.
- 10:20 to 10:41 AM on the next session: one line `the day's breakout message: ...` in the Nifty desk's log, and `"<day> breakouts"` in
  `shared/breakout_plan_told.json`.

## Undo

Put back the older programs. They ignore the new line in `breakout_plan_told.json`.
