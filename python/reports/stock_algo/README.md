# Stock algo: what the tests say

Made by `python/tools/train_stock_algo.py`. Years the models had not seen: 2019 to 18 Dec 2026, intraday 2025 and 2026. One lot a trade,
the best 3 a day expected to make 0.10R or more, one a stock, after costs and slippage. Rupees.

**No book passes the reviewer.** Every one fell by more than the Rs 25,000 set as the biggest acceptable fall. BTST and naked buying fail
nothing else. Full reviews: `*_review.md` beside this file.

| Book | Trades | A trade | In R | Deepest fall | Worst trade | A trade since 2025 | A trade in 2026 | Options 13% cheaper | Failed checks |
|---|---|---|---|---|---|---|---|---|---|
| Intraday | 951 | 198 | +0.041 | -90,886 | -13,732 | 198 | 507 | 186 | Nearby settings, Chosen period against the later one, Seeds, Concentration, Bootstrap, Slippage on every leg |
| BTST | 1,767 | 1,620 | +0.245 | -236,749 | -46,850 | 1,971 | 1,438 | 1,820 | Bootstrap |
| BTST v2 | 4,291 | 1,337 | +0.214 | -250,788 | -35,476 | 369 | -6 | 1,447 | Nearby settings, Chosen period against the later one, Bootstrap |
| Multi-day | 5,704 | 1,310 | +0.153 | -641,674 | -78,894 | 1,345 | 911 | 1,390 | Nearby settings, Bootstrap |
| Naked selling | 5,097 | 162 | +0.086 | -1,450,563 | -89,553 | 139 | -509 | -424 | Nearby settings, Concentration, Bootstrap, Slippage on every leg |
| Naked buying | 5,391 | 1,345 | +0.106 | -635,546 | -78,894 | 919 | 763 | 1,893 | Bootstrap |
| Profile 6 | 5,278 | 1,151 | +0.172 | -465,138 | -78,894 | 87 | -303 | 1,294 | Nearby settings, Chosen period against the later one, Bootstrap |

Three trades a day picked at random from the same candidates lose in every book, so the picking adds something.

- **Intraday** is not proven: one of three seeds loses, and so does a slightly lower bar.
- **Naked selling** earns next to nothing, had the deepest fall, and loses when options are 13% cheaper.
- **BTST v2** and **Profile 6** made nothing or lost in 2026.

## The trade manager (multi-day trades, 2021 to 2026)

| | A trade | Deepest fall | Worst trade |
|---|---|---|---|
| Today's exits | 1,543 | -363,410 | -52,691 |
| It leaves at the close when it expects to lose 0.15R more | 1,484 | -311,993 | -45,383 |

It closes 11% of trades early. It costs a little of the profit and makes the deepest fall smaller.

## How far to trust it

- **Option prices are estimates.** No history of stock option quotes exists here. The estimate was checked on 385 real closes of 17 stocks
  (16 Nov to 18 Dec 2026) and was 13 to 16% dear, so everything was run again with options 13% cheaper.
- Today's F&O list only: stocks that left it are missing, which flatters the results.
- The trade at 15:20 uses the whole day's candle; intraday looks are hourly in the tests and every five minutes live.
- Live, a quote must be two-sided and at most 8% wide, and a trade is opened at the real bid or ask. The tests assume 1% each side.
- Live, strikes come from the real list; the tests use a usual spacing.
- The strangles and other neutral trades are in Multi-day, Naked selling and Profile 6. A bought straddle looked good under every
  estimate and could not be checked, so it is left out.
