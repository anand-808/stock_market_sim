# Trade models for every traded index, 24 Dec 2026: laptop guide

Paper only: live orders stay off, and nothing here can reach a broker.

What changes:

- **Fin Nifty, Sensex and Midcap Select**: Profiles 1 to 5 trade there on paper. Each index has intraday, BTST, BTST v2 and
  multi-day models of its own in `python/optionselling/trained/<index>/algo_models`.
- **BTST v2 on Bank Nifty**, on both desks (built into the program). Nifty's models and Bank Nifty's other models are the same files as before.
- These models did not pass the strategy reviewer (the three indices' profiles failed it; the new BTST v2 models were not put
  through it). They run by choice, and the Models page says so.
- Pages: overnight readings on the first load, open stock trades shown before the scan, the opening card's words after the close.
- The quotes and stock algo recorders no longer show "failed" for a second start after the close.
- Entry, stop and target messages name their own index.

## Deploy

After 15:45 on a trading day, or on a day off. Server 2 first; the recorders afterwards, for the third fix above:

```bash
export SSH_OPTS="-i <key>" S1=ubuntu@<server 1> S2=ubuntu@<server 2>
ENGINES_HOST=$S2 bash deploy/deploy_oracle.sh $S1
bash deploy/recorders/deploy_recorders.sh          # reads S1, S2 and SSH_OPTS
```

Go on only after `SERVER 2 DONE`, `SERVER DONE` and `DEPLOY OK`. Restart Bharat's desk after Anand's checks out.

## Check

- The same open trades as before on every desk.
- Algo page of each index: no "has no trade model" and no "has no BTST v2 model".
- Memory: 200 MB or more available on each server.

## Undo

The two "to roll back later" lines of the deploy, and on server 2 the old model folders from `backup-<stamp>/trained-<index>`.
To stop only the new indices' trading: move `algo_models` out of `trained/<index>` on server 2 and restart that engine.

## Also in this release

- The morning breakout plan: `deploy/BREAKOUT_PLAN_READY.md` has its own steps, checks and undo.
- Only the servers' program (x86_64) was rebuilt. The aarch64 and Windows programs are still 23 Dec's.
