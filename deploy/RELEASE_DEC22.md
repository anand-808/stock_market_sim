# The combined release of 22 Dec 2026: laptop guide

Branch `release/expansion-dec22`. Part 1 first: Anand looks at it on localhost. Parts 2 to 4 wait until all the phases are done and Anand says yes to this deploy.
Live orders stay off all the way: nothing here adds `--allow-live-orders`, and every new trade is in the simulator.

**Since 22 Dec, 23:15 IST:** Anand said yes to the live deploy without waiting for part 1. The release now also holds
- the **stock algo**: its own paper books on stocks (a job of its own on server 2, page "Stock algo"), both profiles on;
- the **trade manager acting on F&O Profile 6** (Nifty, multi-day, paper). Profiles 1 to 5 trade as before.

## 1. Check it on the laptop with the real broker

On a trading day, best from 9:00 to 10:00. In Git Bash, in the `stock_market_sim` folder:

```bash
git fetch origin release/expansion-dec22
git worktree add --detach ../stock_market_sim_release origin/release/expansion-dec22
cd ../stock_market_sim_release
bash deploy/run_preview_windows.sh
```

When the branch has a newer build, run this in `stock_market_sim_release`. It stops the running preview, starts the new one and keeps
its data; then reload the page:

```bash
git fetch origin release/expansion-dec22 && git checkout --detach origin/release/expansion-dec22 && bash deploy/run_preview_windows.sh
```

Open http://localhost:8771. In Settings, enter the day's INDstocks token (Anand types it; it is the same one the live desk uses).
The preview has its own database and sends no Telegram messages. A Linux laptop runs the same thing with
`gunzip -c deploy/bin/optionselling-rs-x86_64.gz > /tmp/desk && chmod +x /tmp/desk && mkdir -p ~/optiondesk_preview/data && OPTIONSELLING_TRAINED_DIR=$PWD/python/optionselling/trained OPTIONSELLING_SECRETS_DIR=~/optiondesk_preview/home/.config/optionselling /tmp/desk ui --port 8771 --no-login --no-telegram --db ~/optiondesk_preview/data/preview.db --indices sensex,finnifty,midcpnifty,niftynxt50`.

Then load the stock pages once. These jobs only read from the broker and NSE:

```bash
cd ~/optiondesk_preview
export OPTIONSELLING_SECRETS_DIR="$(cygpath -w "$HOME/optiondesk_preview/home/.config/optionselling")"
DB="$(cygpath -w "$HOME/optiondesk_preview/data/preview.db")"
bin/optionselling-rs.exe record check --db "$DB"       # one line a source, ok or FAIL
bin/optionselling-rs.exe record calendar --db "$DB"
bin/optionselling-rs.exe record quotes --now --db "$DB"
bin/optionselling-rs.exe record stocks --db "$DB"      # after 15:30; about 90 calls
```

| Check | Good | Not good: stop and tell Anand |
|---|---|---|
| **Order box** | Search `RELIANCE`, open an option: the price has a time, moves within a few seconds and is within a tick or two of the INDstocks app. Try 3 options, one of them rarely traded | A price that stays still while the app's moves, or one more than 1% off |
| **Stock picker** | Option trades shows a list within about a minute. The log has no `daily candles failed` | `INDstocks did not return daily candles`, or more than 5 stocks missing |
| **Many trades at once** | Open 3 stock option trades in the simulator: all three prices change within 30 seconds | One stays at its entry price |
| **Broker limit** | `grep -ciE "429\|too many" ~/optiondesk_preview/run/nifty.log` stays under 5 in half an hour | It keeps growing |
| **Opening prices** | Before 9:15 Fetch again gives a new time; at 9:15 it switches off. After it Score again shows a figure, and "How far off has it been?" does not change | A second row for the same day |
| **Index chains** | All six indices show an option chain | One stays empty |
| **Index switch** | A drop-down at the top with Nifty, Bank Nifty, Sensex, Fin Nifty, Midcap Select and Next 50; picking one opens it | Fewer than six |
| **Light and dark** | Settings, Light or dark: every page and the price chart follow, and a reload keeps it | A page that stays in the old colours |
| **Phone width** | Nothing runs off the side; the switch is at the bottom | |

Expected use of the INDstocks limit of 100,000 calls a day, on top of today's desk:

| What | Calls a day |
|---|---|
| Quotes recorder | about 1,000, 1,900 in expiry week |
| Option flow | 215, 430 in expiry week |
| Stock forecasts | 90 |
| Stock algo | about 500 |
| Prices of open stock option trades | up to 1,500 |
| Stock picker scan | 42 a scan, one every 5 minutes while the page is open: up to 3,200 |

Stop the preview: `bash deploy/run_preview_windows.sh stop`

## 2. Deploy, after Anand's yes

After 15:45 on a trading day, or on a day off, so that the new version is up before the next 9:00. About 10 minutes.
Part of it is tied to the clock: the step "Once, that evening" needs the day's INDstocks token, which ends at **7:00 AM**.

The test copy on server 1 uses memory and shows an older build. Once the live desk is checked, or before the deploy if
`free -m` shows under 350 MB available there, take it down: `bash deploy/deploy_preview.sh $S1 remove` (its data folder stays).

```bash
export SSH_OPTS="-i <key>" S1=ubuntu@<server 1> S2=ubuntu@<server 2>
# what is there now: keep this output
for h in $S1 $S2; do ssh $SSH_OPTS $h 'hostname; free -m; systemctl list-units --type=service --state=running "option*"'; done
ssh $SSH_OPTS $S1 "systemctl show optionselling-desk -p ExecStart | grep -c -- --allow-live-orders"   # must print 0

git fetch origin && git checkout main && git pull --ff-only && git merge --ff-only origin/release/expansion-dec22 && git push origin main
ENGINES_HOST=$S2 bash deploy/deploy_oracle.sh $S1          # server 2 first, then server 1
bash deploy/recorders/deploy_recorders.sh                  # uses S1 and S2
```

Go on only after `SERVER 2 DONE`, `SERVER DONE`, `DEPLOY OK` and, for each server, `RECORDERS DONE`. **Save the two "to roll back later" lines**, one a server.

Bharat's desk runs the same program and is not restarted by the script: take its service name from the list above and
`sudo systemctl restart <it>`.

Nothing extra is copied for the stock algo: its models are inside the program, `recorders.conf` already has it on server 2, and it
makes its own database (`stock_algo.db` in the recorder folder there). `deploy_recorders.sh` must run: without it there is no stock algo.

**Once, that evening, on server 2. Don't skip it: without it the stock algo decides nothing the next day.**

```bash
sudo recorders stocks        # about a minute; before 7:00 AM, while the token still works
sudo recorders calendar      # the day's ban list and results dates
```

Good: `stocks: ok` (or `partly`, when a few stocks had no candles) with the date of the last session and `predictions for ... stocks`. If it says the token is expired, run it
again the next morning after the new token is saved and **before 9:15**; after 9:15 it waits for the close, and the stock algo
starts one day later.

Then, on both servers: `sudo recorders benchmarks`. The two long backfills (a year of option data on server 2, a year of past
predictions on both) were done on 22 Dec and are not needed again:

```bash
sudo recorders flow --backfill 252                                                                                    # server 2
for i in banknifty finnifty midcpnifty niftynxt50 sensex; do sudo recorders $i predictions --backfill 250; done       # server 2
sudo recorders nifty predictions --backfill 250                                                                       # server 1
```

## 3. Checks after it

Right after:
- The desk opens and all six indices show a chain. Models lists 16 running models. Bharat's desk opens.
- Algo shows the same open trades and the same profit and loss for Profiles 1 to 6 as before the deploy. From the next session the
  trade manager may close, or move the levels of, Profile 6's multi-day trades; trades opened after the deploy also show how the
  old exits did.
- `sudo recorders status` on server 2 lists eight timers, `optiondesk-record-stock_algo` at 8:50 AM among them.
- The page Stock algo opens and says that it has not run yet and starts at 8:50 AM on a trading day.
- `sudo recorders status` on both servers lists the next times. `free -m`: at least 350 MB available on server 1 and 250 MB on server 2.

The next trading day:

| Time | What to see |
|---|---|
| Before 9:15 | The day's INDstocks token saved in Settings, as every day. The stock algo looks for it every 5 minutes from 8:50, so a late token only delays it |
| 9:10 and 9:16 | Opening prices: a forecast, then its score |
| 9:20 | Option trades: one lot of every pick opened in the simulator, in both books |
| 9:20 | Stock algo shows seven books (six for Profile 5's models, one for Profile 6), says "Running" and how many stocks it watches (about 210). "Last evening's forecasts are missing" means the evening step above was not run |
| 9:30 | `sudo recorders status` on server 2: quotes has done 3 rounds |
| 10:15 and later | Stock algo: its first decisions, each with a reason, also when it takes nothing. The overnight and multi-day trades are decided at 15:20 |
| 11:00 | `free -m` again. Under 150 MB available on server 2: `sudo recorders off` there and tell Anand |
| 16:30 | Predictions and stock forecasts are logged; Breakouts shows new lists |
| Saturday 7:30 | The weekly model check fills "now" on the Models tab |

## 4. Undo

Each part on its own; data stays.

1. **Only the stock algo**, on server 2: `sudo bash /usr/local/sbin/recorders-install quotes flow cues calendar predictions stocks benchmarks`
   (every job but stock_algo). Its trades stay in its file and nothing prices them while it is off. On again: the same line with `stock_algo` added.
2. **Only the trade manager on Profile 6**, on server 1:
   `sudo rm /etc/systemd/system/optionselling-desk.service.d/70-master-watch.conf && sudo systemctl daemon-reload && sudo systemctl restart optionselling-desk`.
   Open trades go on by the old exits, from the stop and target they have.
3. **All the recorders:** `sudo recorders off` on that server. The desk is not touched. On server 2 this also stops the stock algo.
4. **The desk:** run server 2's "to roll back later" line on server 2, then server 1's on server 1. Both take a minute. Then restart Bharat's desk.
5. **Only the 9:20 trades:** Option trades, "How many to take", choose Within limits.
6. **The code:** `git revert` on main or a deploy of `b938a9d` (the version before this one); do not rewrite main.

The old version reads the new version's database: the release only adds tables and two columns. Tried on 22 Dec with a database that held
a managed Profile 6 trade and its copy: the old version started and showed the same trades and the same profit as the new one. It
closes a copy still open by the old exits; no book counts it, but Telegram may send one line about it.
The recorders are a program of their own, so undoing the desk leaves them and the stock algo running: do 1 or 3 as well if they should stop.

## What runs where

Measured on 22 Dec with the release's own server program and stand-in market data; the live feed adds to both versions alike.

| Server | Runs | Memory against today |
|---|---|---|
| 1 | Web, Nifty desk, Bharat's desk, trade manager (acts on Profile 6, watches the others), Models tab, prediction log (16:10, 23 MB for a second), weekly check (44 MB for 8 seconds) | 1 to 4 MB more a desk |
| 2 | Five index engines, quotes recorder (all session, up to 29 MB), flow, cues, calendar, stock forecasts (16:25, about 20 MB), stock algo (8:50 to 15:31, 23 MB in a test with 215 stocks, 160 MB at most), prediction log, weekly check | up to 28 MB more for the five engines, about 52 MB more in the session |

Free memory last read on the servers: 525 MB and 421 MB. That leaves about 500 MB on server 1, and about 340 MB on server 2 while the recorder and the stock algo run. Moving a
job is one word in `deploy/recorders/recorders.conf`.
