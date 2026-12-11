# optionselling v15: opening model fixes, errors in %

## Scored from the true first trades
- The opening model is now scored from each contract's **09:15 one-minute candle open** (INDstocks history),
  the first trade, which is what NSE calls an option's open. Before, the score read the live chain whenever the
  scorer got to it: 09:15:17 on 10 Dec, but 09:21:51 on 11 Dec, six minutes into the session, so the two days
  were not measured against the same thing.
- Contracts with no trade in the first minute are left out rather than scored against a stale price.
- **Catch-up:** opens from the last 7 days that were never scored, or were scored from a chain, are scored
  again from the candles by themselves (when INDstocks is connected). This re-scores 10 and 11 Dec on the
  first run after the deploy. Each open is tried at most 3 times.
- A score now uses the prediction saved before the open, never a re-run with newer code.
- Without a broker that has candle history, scoring falls back to the live chain as before.

## Two pricing bugs
- **Stale in-the-money closes.** A deep in-the-money option that did not trade near the close can have a
  last price under its intrinsic value. Its implied volatility then came out near zero, and through the
  smile slope its neighbour's came out negative (on 10 Dec, 25000CE had IV −6.6%). Each strike's IV now
  comes from its out-of-the-money side (the call above the futures, the put below); IVs under 1% are
  left out of the smile fit, and no IV goes below 3%.
- **Forward.** Put-call parity was averaged over every strike, stale far strikes included. It is now the
  median over the 12 strikes nearest the futures.
- The guide's own method is still available (`OpeningParams(iv_from="contract", parity_strikes=0)`), and the
  worked-example test checks it still gives the guide's numbers.

## Errors in %
- The Opening page shows every error as a share of the price: **the sum of the misses over the sum of the
  first trades**, so a ₹1 miss on a ₹5 option does not count as 20%. **Typical contract** is the median
  miss. Rupee figures stay alongside, in small type.
- Each contract in the chain shows its own miss in %, next to the actual price.
- The error history shows one batch per open (the automatic run when it was scored) and where the score
  came from (`09:15 candles`, or `chain at 09:21 (late)`).

## Results on the two opens so far (09:15 candles)
| Open | Model | Previous close | Model, old method | Earlier score (chain) |
|---|---|---|---|---|
| 10 Dec (gap −92) | 5.8% | 9.4% | 5.9% | 2.9% (chain at 09:15:17) |
| 11 Dec (gap −103) | 4.2% | 15.3% | 4.7% | 5.1% (chain at 09:21:51) |

The first trade is noisier than a price a few seconds later: on 10 Dec the chain at 09:15:17 sat closer to the
model than the 09:15 first trades did. The candles are still the fair yardstick, being the same moment every day.

On 10 Dec calls came in about 4–6% low and puts about 3–6% high, all in one direction: the open landed
above where the 09:10 futures pre-open pointed. On 11 Dec there is no lean either way.

## Quieter log
- A page that closes its connection before the answer arrives no longer writes "desk request failed" with
  two tracebacks; that was every error line on 11 Dec.
