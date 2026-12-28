# What moves the index

The map on Today, F&O side: every stock of Nifty, Bank Nifty, Sensex, Fin Nifty or Midcap Select as a
box. The size is its weight, the colour its move since the last close, the number the index points it adds or takes. **Information only.** It explains the move so far and is not a
forecast: a model that tried to predict Nifty from its stocks failed the reviewer. No trade, algo or order reads it.

## The sum

points = the index's last close x the stock's weight at that close x the stock's move

Every weight list is in `python/optionselling/trained/stocks/index_weights.csv` and is moved with each stock's price since its
day. That needs each stock's close on that day: `index_weight_closes.csv` beside it.

| Index | Stocks | List | Where it comes from |
|---|---|---|---|
| Nifty, Bank Nifty | 50, 14 | 30 Nov 2026 | Axis Nifty 50 and Nifty Bank ETF portfolios, filed with NSE |
| Fin Nifty | 20 | 30 Nov 2026 | Tata Nifty Financial Services Index Fund's portfolio; the Mirae ETF's ten biggest agree |
| Midcap Select | 25 | 30 Nov 2026 | No fund's own list was found. The 25 members' weights in the SBI Nifty Midcap 150 Index Fund, scaled to 100: both indices weigh by the same free-float value. NSE's factsheet of that day prints the ten biggest, and they agree to 0.02 points of weight |
| Sensex | 30 | 24 Dec 2026 | Axis BSE Sensex ETF portfolio of 30 Nov (DSP's and UTI's agree), moved by price to 24 Dec. Shriram Finance took Trent's place on 21 Dec. Its weight, about 1.25%, is **worked out** from its Nifty 50 weight, not published |

How far the stocks' sum was from the index's own move:

| Index | Days checked | On average | At worst |
|---|---|---|---|
| Nifty | 14 (1 to 18 Dec 2026) | 0.05 points | 0.16 |
| Bank Nifty | 14 | 0.10 | 0.30 |
| Fin Nifty | 14 | 0.04 | 0.10 |
| Midcap Select | 14 | 0.11 | 0.30 |
| Sensex, BSE prices | 1 (24 Dec 2026) | 0.5 | |
| Sensex, NSE prices | 14 | 80 | 365 |

**Sensex needs BSE prices.** It is made from them, and a share's last close differs between the exchanges (UltraTech on 24 Dec:
down 0.12% on BSE, 1.11% on NSE). So its stocks are read on BSE by the codes in `bse_codes.csv`. Only one day of BSE closes could
be had for the check; between mid-mornings, on NSE prices, the same weights were 10 points off on average over 13 days (33 at worst). A BSE price more than 3% from NSE's, or none, is not used: NSE's stands in, and the page says for which stock.

The page adds up points rounded to a tenth, so its sum can be a few tenths off. It shows both numbers and hides nothing.

- A stock the broker gives no price for is named, and the others keep their size. Under 90% of the weight there is no map.
- A price 30% or more from the last close is a changed share (a split), not a move, and is left out for the day.
- An index without a weight list says so on the card.

**A new weight list** (every few months, and when an index changes its stocks: the NSE ones next at the end of March 2027, Sensex in June 2027)
is a few rows in `index_weights.csv` and that day's closes in `index_weight_closes.csv`. A new Sensex stock also needs its row in
`bse_codes.csv`. A test fails when one of them is missing.

## What it asks the broker

One quotes call for all 88 stocks, the 30 of Sensex on BSE as well, and the five indices (123 codes of the 400
a call takes), at most every 5 seconds, and only while someone has Today's F&O side on the screen. All pages and all indices share it, so it is at most one call in 5 seconds, 12 a minute, of the 5 a second
INDstocks allows. After a refusal it waits 10 seconds and shows the last prices, marked old. With the market closed: once in
10 minutes. It runs in the first desk whichever index is open; the other engines are not asked.

## Where it is

`rust/crates/app/src/index_map.rs` (`GET /data/index_map?index=nifty`), `rust/ui_static/indexmap.js`. Tests:
`rust/crates/app/tests/test_index_map.rs`, `rust/ui_tests/indexmap.test.js`.
