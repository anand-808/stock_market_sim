# What moves the index: laptop guide

Branch `feature/index-map`. What it is and how close the sums are: [INDEX_MAP.md](../INDEX_MAP.md). One data route and one card on
Today, F&O side. **No trade, book, model, setting or existing database is touched, and real orders stay off.**

## Deploy

On a day off, or after 15:50 on a trading day.

```bash
export SSH_OPTS="-i <key>" S1=ubuntu@<server 1> S2=ubuntu@<server 2>
ENGINES_HOST=$S2 bash deploy/deploy_oracle.sh $S1    # server 2 first, then server 1
```

Go on only after `SERVER 2 DONE`, `SERVER DONE` and `DEPLOY OK`. Restart Bharat's desk after Anand's checks out. Server 2 takes
about 6 minutes to settle. The recorders are not changed, so their deploy is not needed. Only the servers' program (x86_64)
was rebuilt.

## Check

- The same open trades before and after on every desk; real orders off.
- 200 MB or more free on each server once settled.
- `/indexmap.js` needs a login like the other page files (401 signed out).
- No new `429` in `journalctl -u optionselling-desk` on server 1 while Today is open.

With the market closed the card says "Market closed" and shows the last session. Its first live prices are at 9:15 on the next
trading day.

## Undo

The two "to roll back later" lines the deploy prints. Nothing was stored, so there is nothing to clean up.

## Second release: Sensex, Fin Nifty and Midcap Select

Branch `feature/index-map-rest`. The same steps, checks and undo as above, and only the servers' program (x86_64) was rebuilt.
Not between 21:00 and 21:15: the daily backup runs then. The recorders are not changed. What changes for the broker: the one
call every 5 seconds asks for 123 codes instead of 61.

With live prices, open Today with Sensex: the line under the map must say "BSE prices" and name no stock that BSE gave no price for.
