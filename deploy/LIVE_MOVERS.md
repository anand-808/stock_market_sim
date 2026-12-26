# Live movers list: laptop guide

Branch `feature/live-movers`. What it is and what the tests said: [LIVE_MOVERS.md](../LIVE_MOVERS.md). A new recorder job, one data
route and one tab on the Breakouts page. **No trade, book, model, setting or existing database is touched, and real orders stay off.**

## Deploy

On a day off, or after 15:45 on a trading day.

```bash
export SSH_OPTS="-i <key>" S1=ubuntu@<server 1> S2=ubuntu@<server 2>
ENGINES_HOST=$S2 bash deploy/deploy_oracle.sh $S1    # server 2 first, then server 1
bash deploy/recorders/deploy_recorders.sh            # needed this time: the new job runs from the recorders' own program
```

Go on only after `SERVER 2 DONE`, `SERVER DONE` and `DEPLOY OK`; the last command ends with `RECORDERS DONE` for each server.
Restart Bharat's desk after Anand's checks out. Server 2 takes about 6 minutes to settle. Only the servers' program (x86_64) was
rebuilt.

## Check

- The same open trades before and after on every desk; real orders off.
- `sudo recorders status` on server 2 lists `optiondesk-record-movers.timer`, next at 9:14:20 AM. Server 1 has none.
- `/movers.js` answers with `deskMovers` in it, on both desks and at the public address.
- 200 MB or more free on each server once settled. The job used 12 MB with 1,161 stocks on a stand-in broker.

The page says "The live list starts with the next session" until the first round, at 9:16:30 on the next trading day. On that
day look at the job after 9:20 and at 15:35: `sudo recorders status` shows its rounds, its stocks (about 1,150) and any refusal.

## Undo

- Only this list: `sudo systemctl disable --now optiondesk-record-movers.timer` and `sudo systemctl stop
  optiondesk-record-movers.service` on server 2.
- Everything: the two "to roll back later" lines the deploy prints. The old program ignores `movers.db`.
