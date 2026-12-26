# BTST v2's overnight prices, orders to 15:30, no Next 50: laptop guide

Branch `fix/overnight-prices-hours-next50`. Paper only: real orders stay off, and no order setting changes.

## What changes

- **BTST v2** gets last night's US closes and Tokyo's close back (BTST_V2.md, last section). A new recorder job, `closes`, on both
  servers. No model file, rule or limit changed, but the picks of the BTST v2 books can, on every index that has that model.
- **15:30**: nothing opens or closes on the desk by itself after it, as before. New: prices go on to 15:45, as option prices do at
  the exchange since 7 Dec. Open simulator and algo trades are valued on them, and a stop, target or GTT that is crossed then
  waits for the next session.
- An option that expired while the desk was off settles at the average of 15:00 to 15:30, the exchange's rule since 7 Dec.
- **Next 50** has no page, no place in the drop-down, no engine and no model cards. The search finds it ("next 50 69000 CE"), and
  such an option trades in the simulator. Its database, session and records stay on server 2.

## Deploy

On a day off, or after 15:45 on a trading day. Server 2 takes about 6 minutes to settle.

```bash
export SSH_OPTS="-i <key>" S1=ubuntu@<server 1> S2=ubuntu@<server 2>
ENGINES_HOST=$S2 bash deploy/deploy_oracle.sh $S1       # server 2 first, then server 1
bash deploy/recorders/deploy_recorders.sh               # needed: `closes` runs from the recorders' own program
ssh $SSH_OPTS $S1 sudo recorders closes                 # fills the file now; the timer's first run is 07:45
ssh $SSH_OPTS $S2 sudo recorders closes
```

Go on only after `SERVER 2 DONE`, `SERVER DONE`, `DEPLOY OK` and `RECORDERS DONE` for each server.

If server 2 stops with "the Next 50 desk still has N open paper trade(s)", nothing was changed: tell the owner and leave them alone.
`RETIRE_ANYWAY=1` goes on without looking; use it only on the owner's word.

The second desk on server 1 has a folder of its own, which the job does not fill. Link the file there, then restart that desk after
the first one checks out:

```bash
sudo ln -sfn <first desk's folder>/shared/world_closes.csv <second desk's folder>/shared/world_closes.csv
sudo -u <second desk's user> head -2 <second desk's folder>/shared/world_closes.csv      # it must be able to read it
```

Without the link its BTST v2 decides as it does today, without overnight prices, and says so among its decisions.

## Check

- The same open trades before and after on every desk; real orders off.
- `tail -3 <data folder>/shared/world_closes.csv` on each server ends with the last US session (24 Dec for Monday 28 Dec).
- `sudo recorders status` on each server lists `optiondesk-record-closes.timer`.
- The drop-down has five indices. On server 2 `systemctl is-enabled optiondesk-engine-niftynxt50` says disabled and
  `desk_niftynxt50.db` is still there.
- 200 MB or more free on each server once settled (one engine less than before on server 2).

On the next session: a price on the Simulator page still moves at 15:35, and the 15:01 decisions of a BTST v2 book do not say that the
US close is missing.

## Undo

- Everything: the "to roll back later" lines the deploy prints. The old program ignores `world_closes.csv`.
- Only the closes: `sudo systemctl disable --now optiondesk-record-closes.timer` and move `world_closes.csv` away.
- Next 50 back: the line server 2 printed, then the old program, then `INDICES=sensex,finnifty,midcpnifty,niftynxt50` with the deploy.

Only the servers' program (x86_64) was rebuilt.
