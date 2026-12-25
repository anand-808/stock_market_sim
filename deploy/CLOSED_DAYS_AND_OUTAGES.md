# Closed days, missed tokens, outages and real stops: laptop guide

Branch `feature/closed-days-and-outages`. **Real orders stay off**: nothing here passes `--allow-live-orders`, and no real
order was sent to test it. Groww and INDstocks were stand-ins in every test.

## What the desk does now

| When | What happens |
|---|---|
| Weekend, NSE holiday (2026 and 2027 lists built in) | Nothing trades, records or warns. The next opening shows in Settings > Market days. |
| Muhurat, any short session | Prices are shown and recorded and stops are watched. The algos open nothing. Muhurat 29 Oct 2027 is in as a closed day until its hours are entered; the desk asks on Telegram 7, 2 and 1 days before. |
| Full special session (a Budget Saturday) | A normal trading day, once it is entered as "Open as usual". |
| A closed day nobody entered | Prices have not moved from the last session, so no trade opens. |
| No token at 8:30 | Telegram every 15 minutes until it works. With the automatic login set, the desk fetches it at 7:05. |
| Token typed at 12:00, or the desk was off | Every open paper trade is replayed minute by minute. What should have closed closes at the price of now, with what it was then. Signals that passed are listed, not taken. The latest multi-day decision is made again if it is under 2 hours old and before 15:00. One Telegram message; the list is on the Algo page, "Time without prices". |
| A server stops | Server 1 tells about server 2 as before. New: server 2 tells about server 1 after 3 minutes, and about a desk that is down after 7. If both are down nobody can tell. |
| A real trade (only with real orders on) | It needs both tokens, an open market, moving prices and a stop. The stop waits at Groww: with the target for one option (NRML) or intraday shares; alone for delivery shares; a buy-back of each sold option for several legs. A trade that can't lose more than its stop gets none. |
| A real trade after an outage | Groww's own positions are read first. A missing stop is put back, a leftover one is taken away, and the summary says what is open. The desk never opens or closes a real position by itself. |

Profiles 1 to 5 are unchanged on a normal day: 60 made-up sessions gave the same 159 trades and the same decisions with the old
and the new program.

## Deploy

After 15:45 on a trading day, or on a day off. Merge to `main` first, and only on Anand's yes.

```bash
export SSH_OPTS="-i <key>" S1=ubuntu@<server 1> S2=ubuntu@<server 2>
ENGINES_HOST=$S2 bash deploy/deploy_oracle.sh $S1         # 1. the program, server 2 first
bash deploy/engines_server2/update_sync.sh                # 2. the settings sync (needed for the calendar and the outage alert)
bash deploy/recorders/deploy_recorders.sh                 # 3. the recorders, whose timers now run every day
```

Go on only after `SERVER 2 DONE`, `SERVER DONE`, `DEPLOY OK` and `SYNC DONE`. Restart Bharat's desk after Anand's checks out.

Only the servers' program (x86_64) was rebuilt.

## Check

- The same open trades as before on every desk; "Real orders are off" on the Groww orders page.
- Settings > Market days shows today and the next opening. Add a day far ahead, wait 20 seconds, and
  `cat /opt/engines/data/shared/market_calendar.json` on server 2 has it. Remove it again.
- `cat /opt/engines/data/shared/server1.json` on server 2 says `"desk": "up"` and its time moves.
- `sudo recorders status` on both servers.
- 200 MB or more free on each server.
- After the restart the Algo page may list one short "desk off" stretch: that is this deploy.

## What only Anand can set up, on his own desk

1. **INDstocks automatic login** (Settings > Automatic login): turn on the authenticator code (TOTP) on INDstocks' API page, then
   enter the client id, PIN and authenticator secret. INDstocks allows one working token: a login must be set on one desk only,
   and a token made elsewhere ends the desk's.
2. **Groww automatic login**: only for real orders. Make a TOTP API key on Groww's API page. Groww's pages disagree on whether such
   a key still needs a tap each day: watch the first two mornings.
3. **Before real orders are ever switched on**: Groww's smart orders (GTT and OCO) must be allowed for the key, and brokers now ask
   for a fixed server address for orders. Try one small trade by hand first, and check its stop in Groww's own app.

## Undo

The two "to roll back later" lines of the deploy, the two lines `update_sync.sh` prints, and for the recorders
`sudo recorders off` or the old `deploy_recorders.sh` from `main`. The old program ignores the new tables and files.
The saved login is in `.config/optionselling/brokers/*.login.json` on server 1; Settings > Automatic login > Remove deletes it.

## Known limits

- A stop at Groww is a limit order 10% beyond its trigger for options (2% for shares): in a bigger jump it may not fill. The desk
  says so on Telegram within a few minutes.
- When a position is closed in Groww's own app, its waiting stop is taken back within about a minute while the desk runs. With the desk
  off, cancel it there too.
- For several options the stop is worked out from today's prices and volatility, so the loss at that moment is close to the
  stop, not exactly it.
