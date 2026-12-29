# Release of 30 Dec 2026: one guest login that can only look

Branch `release/dec30-guest-account`: one commit, its parent is main 11abdf2. Paper only: real orders stay off, no trade is opened, closed or edited by
this release, no model changes, no database changes. **No guest exists after the deploy.** Anand makes the one there can be himself, in
Settings on his own desk, with a username and a password of his. Create none, and no password, on either server.

**READY**: every test passed, and each one of what a guest may do or see. The one page test that fails on main too is named under Tested.

| What | How |
|---|---|
| Settings > Guest account | On Anand's desk only (the one with `OPTIONSELLING_LOGIN_GUARD=1`). One guest: username, password, Active or Inactive, change password, remove. Bharat's desk has no such card and refuses the requests behind it. |
| What a guest may ask | A list in `server/src/guest.rs`. Everything not on it answers 403 before it reaches the desk, on server 1 and again in each engine on server 2 (the header `X-Desk-Guest`). |
| What a guest never gets | Broker tokens and keys, the account at Groww, login history, Telegram, backups, automatic login, export, file paths and addresses. |
| Logging in | Username and password. No location, no IP saved, no line in the history, no Telegram message. Wrong tries are slowed as for Anand, counted apart from his, in memory only. |
| INDstocks | A guest never takes one of the desk's turns. All guests together get at most 15 quote and 15 data requests a minute on each server, after a few at once; the two servers send theirs at different moments, so with the desk's 2 + 2 the broker's 5 a second are not passed. A refusal (429) to a guest's request makes only guests wait. |

## Deploy

As the last ones: no restart between 7:00 and 7:20 nor after 8:00; server 2 needs about 6 minutes to settle. Both servers get the new program
in the same deploy: an engine on the old one shows a guest nothing ("this index is starting"), which is safe.

1. Check that main is still 11abdf2, then merge this branch into it.
2. On both servers copy the databases and each desk's session file. Save the rows of `live_trades`, the stock algo's trades, and every simulator
   trade, index and stock.
3. `ENGINES_HOST=$S2 bash deploy/deploy_oracle.sh $S1`: server 2 first, then server 1, then Bharat's desk. The recorders keep their program.
4. Keep `indstocks_share` at 2 and `replay_unseen` on server 2, and `70-master-watch.conf` on server 1.

`server_side.sh` adds one line to `80-login-guard.conf`: `OPTIONSELLING_OTHER_LOGINS`, the usernames Caddy sends to another person's desk, so
that a guest can't be called one of them. It prints none of them. Caddy itself is not changed.

The programs, before packing (first 16 of the sha256): x86_64 `676ebbcd78c167aa`, aarch64 `11606644e31ab42d`. The gz files' sha256 are beside them in
`deploy/bin`. The Windows program was not rebuilt.

## Check, right after and again 10 minutes later

- The new program on every desk, engine and exit guard; no failed units; no errors or 429s in the logs; real orders off; 200 MB free once settled.
- **The same rows as in step 2**: every row of `live_trades` and of the stock algo's trades, all columns; every simulator trade in `trade_id`,
  `opened_at`, `sl_gd`, `target_gd`, status, and each leg's entry, status and exit price. Unless Anand changed or closed one himself.
- `systemctl show <Anand's service> -p Environment` has `OPTIONSELLING_LOGIN_GUARD=1` and `OPTIONSELLING_OTHER_LOGINS=`; Bharat's has neither.
- `curl -s https://<the desk>/guest.js` answers 401 when signed out, `/auth/status` has `"guard": true` and no `"guest"`.
- No file ending in `.guest.json` in `.config/optionselling/login_codes/`: nobody made a guest yet.
- An engine on server 2 refuses a guest: `curl` it on its own port with its internal key and `X-Desk-Guest: 1`, `POST /data/simlab` with
  `{"action":"state"}` answers 403, `GET /data/underlying` answers 200 with the header `X-Desk-Guest: 1`.
- Send no test message to Telegram. Making a guest sends Anand one message, a guest's login none.

If a check fails or a trade differs, put the previous program back (`82aa18328e4b133e`) and leave the databases alone.

## Switch the guest off

- Anand: Settings > Guest account > Inactive. Every guest is logged out at once, on every index and on open pages (within a second).
- On server 1 without his login: delete the file ending in `.guest.json` in `.config/optionselling/login_codes/` and restart his desk.

## Tested

On this code: all 1,017 Rust tests pass. (In an earlier run, beside two builds, `a_new_pair_of_servers` of the backups failed once with a broken
pipe in the test itself; it has passed every time since.) Page tests: all but one, the price chart's colours in settings.test.js, which fails the
same way on main in that cloud browser and has nothing to do with the guest. Python: not run, no Python file changed.

For the guest: every route of the desk asked for as a guest, on the desk and on an engine; the list is what a guest may ask, a route added
later is refused by itself. The desk's session, database rows and files are the same before and after a guest opens everything. 285 answers on
five indices hold no token, name, path or address. `guest.test.js` on a computer and a phone, on practice prices from a stand-in broker, and
without a broker on the packed x86_64 program. By hand on that program: other methods, spellings, headers and paths all refused.

Not tried: real INDstocks prices, the live servers and their Caddy, a real phone, the aarch64 program.

Measured with a stand-in broker on one computer, main desk and four engines together, one owner looking all the time:

| Guests | Processor (one core) | INDstocks requests a minute, quotes / data | Busiest second, quotes / data | Owner's page, middle time |
|---|---|---|---|---|
| 0 | 1.8% to 2.7% | 26 to 54 / 30 to 107 | 2 / 2 | 18 ms |
| 1 | 1.9% | 31 / 110 | 3 / 3 | 19 ms |
| 5 | 3.4% to 3.6% | 54 to 60 / 43 to 46 | 3 / 3 | 18 ms |

Memory with 5 guests, set against a second desk with none: about 60 MB more over all five programs, 10 MB of it on the main desk. It is what an
engine loads when anyone first opens that index, and it did not grow under a stream of guest requests.

## Undo

The "to roll back later" lines, server 2 first, then server 1 and Bharat's desk. The old program knows no guest: one that was made can't log in,
and its file does nothing. Saved sessions and databases are the same in both.
