# The Stocks simulator, 23 Dec 2026: laptop guide

Branch `fix/stocks-simulator`, off main `631d6d1`. Only after Anand's yes. It adds a Groww option to stock orders, and
live orders stay off, so nothing can reach Groww after the deploy.

What changes: the Stocks side has a simulator of its own (the same page as F&O's, stock trades only) and no index drop-down on any
page, and every stock order goes through the same order gateway as an index order. Profiles 1 to 6, the stock algo's books, the
models and the recorders are not touched.

Also in it, since the evening of 23 Dec:

- **Groww on a stock order.** The order box has "Send to Groww, real money" under the simulator button. It asks Groww for the margin and
  shows the order. The server takes the order itself only when the desk was started with `--allow-live-orders` and the request carries the
  yes from the Groww window, the same two locks as an index order. The option must be on Groww's own list, in whole lots of Groww's
  size, at a real price. No algo, profile or picker has a way there (`only_the_page_reaches_groww_orders` in `test_groww.rs`).
- **A page for each stock** (`/data/stock_chart`): the price, a graph from a day to all INDstocks has (about 3 years), and its option chain
  in the index chain's layout. It opens from Option trades, Breakouts, Today, News and the search. A chain is read only when it is opened.
- **Today, Journal, Charts, Models, News and Groww orders** show each side its own things (`/data/journal?book=stocks`).

**Both servers**: server 1 holds the stock trades, and the engines on server 2 hand over the ones opened while another index was
picked. The recorders and the stock algo don't need a new install.

## Deploy

After 15:45 on a trading day, or on a day off: both desks restart, and while they do no practice stop is watched. About 10 minutes.

```bash
export SSH_OPTS="-i <key>" S1=ubuntu@<server 1> S2=ubuntu@<server 2>
ssh $SSH_OPTS $S1 "systemctl show optionselling-desk -p ExecStart | grep -c -- --allow-live-orders"   # must print 0
git fetch origin && git checkout main && git pull --ff-only && git merge --ff-only origin/fix/stocks-simulator && git push origin main
ENGINES_HOST=$S2 bash deploy/deploy_oracle.sh $S1          # server 2 first, then server 1
```

Before it, note the open trades on F&O Simulation (baskets and "Stocks and other options") for each index that has some. Go on only
after `SERVER 2 DONE`, `SERVER DONE` and `DEPLOY OK`, and save the two "to roll back later" lines.

Bharat's desk runs the same program. Restart it (`sudo systemctl restart <its service>`) **only after** the check below shows every
stock trade on Anand's desk: a desk that is served by the same engines would otherwise take over the ones not moved yet.

## Check

- F&O, Simulation: the same baskets and the same profit and loss as before. Options of other indices are under "Other indices".
- Stocks, Simulation: every stock trade noted before, also those opened with another index picked. These arrive within about a minute
  of the start, or once that engine is up; the log has "moved into the Stocks simulator".
- Stocks, any page, computer and phone: no index drop-down. Tap F&O: it is back.
- With the market open: search a stock option, open it, see a live price, a stop, a target and the chances; place it; it opens in the
  Stocks simulator.
- Stocks, Option trades: tap a stock. Its chain opens with live prices, Graph shows the day and the past year, and back returns to the list.
- Groww: with the token saved in Settings, a stock order's Groww window shows the margin and "Real orders are off". Don't turn real orders
  on as part of this deploy: that is Anand's own step, later.

## Undo

The two saved lines. Every trade stays: the older program reads the same file and leaves out what it doesn't know. It drops the stops
set on a whole spread and the waiting stock GTTs, and shows no stock what-if.
