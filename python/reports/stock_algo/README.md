# Stock algo: what the tests say

Made by `python/tools/train_stock_algo.py`. One lot a trade, the best 3 a day expected to make 0.10R or more, one a stock, after costs and
slippage, on years the models had not seen. Rupees.

**Every book fails the reviewer.** Profile 5's six books and Profile 6 run on paper all the same, by choice (22 Dec 2026).

## The test to go by: only what is known when the order goes in

Every input stops at 15:15 (in the session, at the hour), and the order is filled at the next price, the open of the bar after. India VIX is
the last close, volume the hours' so far. A trade held to its last session goes at 15:15. Hourly prices exist since January 2024, so this covers
2024 to 18 Dec 2026 (intraday 2025 and 2026) and nothing earlier.

The first test looked at the day's whole candle and traded at its close, so the 15:20 trades had seen the last minutes. On the same years:

| Book | Trades | A trade | First test | Profit kept | Deepest fall | A trade in 2026 | Filled one price later | Options 13% cheaper | Failed checks |
|---|---|---|---|---|---|---|---|---|---|
| Intraday | 950 | 161 | 198 | 81% | -111,868 | 485 | 149 | 132 | Nearby settings, Chosen period against the later one, Seeds, Concentration, Bootstrap, Slippage on every leg |
| BTST | 977 | 937 | 1,954 | 81% | -148,901 | 1,143 | 1,218 | 1,037 | Nearby settings, Bootstrap, Look-ahead |
| BTST v2 | 1,859 | 610 | 945 | 75% | -173,089 | 311 | 766 | 724 | Nearby settings, Chosen period against the later one, Bootstrap, Look-ahead |
| Multi-day | 2,131 | 974 | 1,114 | 87% | -384,708 | 825 | 1,057 | 953 | Nearby settings, Bootstrap, Look-ahead |
| Naked selling | 2,074 | -35 | 28 | none | -799,765 | -539 | 134 | -693 | Chosen period against the later one, Seeds, Concentration, Bootstrap, Look-ahead, Slippage on every leg, Costs |
| Naked buying | 2,070 | 1,143 | 1,276 | 88% | -381,830 | 753 | 1,088 | 1,588 | Nearby settings, Chosen period against the later one, Bootstrap |
| Profile 6 | 2,117 | 416 | 478 | 90% | -236,430 | 56 | 525 | 444 | Nearby settings, Chosen period against the later one, Bootstrap, Look-ahead |

- **BTST** loses the most by it: about half of its profit a trade. It takes more trades, so it keeps 81% of the total.
- **Intraday** is not proven: one of three seeds loses, and so does a slightly lower bar.
- **Naked selling** makes nothing, and loses when options are cheaper than estimated.
- Picking at random from the same candidates loses in nearly every run, so the picking adds something.

### The reviewer's 16 checks

- **Could not run, in every book (3):** the estimates against real option prices, thin or stale option prices, and order size against the
  option's volume. All three need real option quotes; the recorder starts saving them on 23 Dec 2026.
- **Filled since the first review (4):** look-ahead, gaps through stops, fill times and impossible marks. No fill is after 15:27 or on its signal's
  own bar, no stop was booked better than the morning's open, and no trade lost more than it could.
- **Look-ahead** fails in 5 of the 7 books. Here the check fills one price later and expects a worse result. It got a better one, so the profit does not come from
  the minutes before the order; it also shows how much a result moves by chance.
- **Bootstrap** fails in all: a year can fall by more than the Rs 25,000 set as the biggest acceptable fall.

## The first test on all its years (2019 to 2026), for reference only

It cannot be repeated on 2019 to 2023, which have no hourly prices here. Expect less, as the table above shows.

| Book | Trades | A trade | Deepest fall |
|---|---|---|---|
| Intraday | 951 | 198 | -90,886 |
| BTST | 1,767 | 1,620 | -236,749 |
| BTST v2 | 4,291 | 1,337 | -250,788 |
| Multi-day | 5,704 | 1,310 | -641,674 |
| Naked selling | 5,097 | 162 | -1,450,563 |
| Naked buying | 5,391 | 1,345 | -635,546 |
| Profile 6 | 5,278 | 1,151 | -465,138 |

## The trade manager (multi-day trades, 2024 to 2026, the stricter test)

| | A trade | Deepest fall |
|---|---|---|
| Today's exits | 1,032 | -345,862 |
| It leaves at 15:15 when it expects to lose 0.15R more (6% of trades) | 968 | -327,454 |

It hardly changes the result. On Profile 6 it acts, and a copy of each trade keeps today's exits, so the live record will show what it is worth.

## How far to trust it

- **Option prices are estimates.** No history of stock option quotes exists here. The estimate was checked on 385 real closes of 17 stocks
  (16 Nov to 18 Dec 2026) and was 13 to 16% dear, so everything was run again with options 13% cheaper. The estimate at 15:15 uses that day's
  closing VIX as the market's level.
- Today's F&O list only: stocks that left it are missing, which flatters the results.
- The models were fitted on whole-day candles; live, at 15:20, they see a day that is ten minutes short, as in the stricter test.
- Intraday looks are hourly in the tests and every five minutes live. Stop times within a day are approximate.
- Live, a quote must be two-sided and at most 8% wide, and a trade is opened at the real bid or ask. The tests assume 1% each side.
- Live, strikes come from the real list; the tests use a usual spacing.
- The strangles and other neutral trades are in Multi-day, Naked selling and Profile 6. A bought straddle looked good under every
  estimate and could not be checked, so it is left out.
