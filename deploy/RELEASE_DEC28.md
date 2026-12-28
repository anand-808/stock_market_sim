# Release of 28 Dec 2026: four changes, one deploy

| Change | Guide |
|---|---|
| Open algo trades keep a price however far the index moves; the stuck ones close at the price they missed | STUCK_PRICES.md |
| Strategies on the expiry you pick, and more expiries | STRATEGY_EXPIRY.md |
| A payoff with a slider and a day strip on every simulator basket | BASKET_PAYOFF.md |
| Opening prices: predicted, actual and the difference side by side | below |

**Opening prices.** With candles, the day is scored from 9:16:05 (9:15:20 before), and not saved without the nearest expiry's first
trades. A day of the last week that misses them, as 28 Dec does, is read again when the desk starts, three tries at most.

## Deploy

As in RELEASE_DEC27.md, after 15:45 and finished by 20:30 (backup at 21:00). Paper only: real orders stay off, no setting changes.

1. Show the owner the list of stuck trades first.
2. Copy the databases on both servers.
3. **Before the new program starts:** an empty file `shared/replay_unseen` in the data folder of each server, owned by the desk's user.
4. `ENGINES_HOST=$S2 bash deploy/deploy_oracle.sh $S1`: server 2 first, then server 1. The recorders keep their program.
5. The same open trades before and after, real orders off, no failed units, 200 MB free once settled.

Next session from 9:16: `shared/replay_unseen_<index>.json`, a price on every open trade, no new "429".

**Undo:** the "to roll back later" lines. The old program ignores the new column and the file.
