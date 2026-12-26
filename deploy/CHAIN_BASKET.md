# Basket beside every option chain: laptop guide

Branch `feature/chain-basket`. Pages only: no trading code, model, setting or database changed. **Real orders stay off.**

- Tap a price in a chain to buy it, again to sell it, once more to take it out. The panel beside the chain (a sheet on a phone,
  behind the Basket button) shows the options, the lots and the profit at expiry. **Review** opens the order window with all of
  them; nothing is placed from the panel.
- Each index and each stock has its own basket. Before, one index basket was shared by all six.
- The chain shows half strikes in full (292.50, not 293).

## Deploy

On a day off, or after 15:45 on a trading day.

```bash
export SSH_OPTS="-i <key>" S1=ubuntu@<server 1> S2=ubuntu@<server 2>
ENGINES_HOST=$S2 bash deploy/deploy_oracle.sh $S1         # server 2 first, then server 1
```

Go on only after `SERVER 2 DONE`, `SERVER DONE` and `DEPLOY OK`. Restart Bharat's desk after Anand's checks out. Server 2 takes
about 6 minutes to settle. The recorders and the sync need nothing. Only the servers' program (x86_64) was rebuilt.

## Check

- The same open trades before and after on every desk; real orders off.
- `/basket.js` answers with `deskBasket` in it, on both desks and at the public address.
- 200 MB or more free on each server once settled.

## Undo

The two "to roll back later" lines the deploy prints. `70-master-watch.conf` on server 1 stays.
