# Payoff slider on every simulator basket: laptop guide

Branch `feature/simulator-basket-payoff`. Pages only: no trading code, model, setting or database changed. **Real orders stay off.**

- Simulated payoff (all baskets): on live prices the marker moves, stays where it was left while the prices update, and only
  reads. **Back to now** returns it. Before, each price update redrew the chart and put the marker back. In What-if letting go
  still moves the simulated price.
- Every open basket, on the F&O and the Stocks simulator, has its own payoff with a slider (`payoff.js`), in the look of the
  chain's basket panel. It never changes anything, in What-if either. It starts closed, one line under the
  options; pressing the line opens or closes that basket alone.
- A strip of dates under each graph, from today to the first expiry: sliding it shows the P and L at that day's 15:30 close, with
  each option's IV as it is now. Worked out in the page with the desk's own formula.
- It uses the curves the desk already sends: no extra call to the desk or the broker.
- On a phone, a scroll that began on a basket used to stop its numbers updating until the next tap. Fixed.

## Deploy

After 15:45 on a trading day, not around the 21:00 backup.

```bash
export SSH_OPTS="-i <key>" S1=ubuntu@<server 1> S2=ubuntu@<server 2>
ENGINES_HOST=$S2 bash deploy/deploy_oracle.sh $S1         # server 2 first, then server 1
```

Go on only after `SERVER 2 DONE`, `SERVER DONE` and `DEPLOY OK`. Restart Bharat's desk after Anand's checks out. Server 2 takes
about 6 minutes to settle. The recorders and the sync need nothing.

## Check

- The same open trades before and after on every desk; real orders off.
- `/payoff.js` answers 401 signed out, like `/app.js`; signed in, the Simulation page shows a payoff on each open basket.

## Undo

The two "to roll back later" lines the deploy prints. `70-master-watch.conf` on server 1 stays.

**Rows of tabs on a phone (29 Dec 2026).** Each price used to replace the tabs of the big payoff's row, so a phone lost the tap and the
scroll under the finger. `tabRow` in app.js now keeps the buttons and writes only what changed; the expiries (chain, Strategies, a
stock's chain, Opening prices) and the stock algo's books use it too. "All open" stays at the left edge. A finger going up or down on
the big chart scrolls the page, sideways it moves the marker.
