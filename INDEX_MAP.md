# What moves the index

The map on Today, F&O side: every stock of Nifty or Bank Nifty as a box. The size is its weight, the colour its move since
the last close, the number the index points it adds or takes. **Information only.** It explains the move so far and is not a
forecast: a model that tried to predict Nifty from its stocks failed the reviewer. No trade, algo or order reads it.

## The sum

points = the index's last close x the stock's weight at that close x the stock's move

The weights are the last full list of an index fund (`python/optionselling/trained/stocks/index_weights.csv`, 30 November 2026),
moved with each stock's price since. That needs each stock's close on the list's day: `index_weight_closes.csv` beside it.

Checked on the closes of the 14 trading days from 1 to 18 December 2026: the stocks added up to Nifty's own move to 0.05
points on average (0.16 at worst), Bank Nifty's to 0.10 (0.30 at worst). Without moving the weights it was 1.2 and 5.7.
The page adds up points rounded to a tenth, so its sum can be a few tenths off. It shows both numbers and hides nothing.

- A stock the broker gives no price for is named, and the others keep their size. Under 90% of the weight there is no map.
- A price 30% or more from the last close is a changed share (a split), not a move, and is left out for the day.
- Sensex, Fin Nifty and Midcap Select have no weight list, and the card says so.

**A new weight list** (every few months, and when the index changes its stocks, next at the end of March 2027) is a few rows
in `index_weights.csv` and that day's closes in `index_weight_closes.csv`. A test fails when a close is missing.

## What it asks the broker

One quotes call for all 59 stocks and both indices, at most every 5 seconds, and only while someone has Today's F&O side on
the screen. All pages and both indices share it, so it is at most one call in 5 seconds, 12 a minute, of the 5 a second
INDstocks allows. After a refusal it waits 10 seconds and shows the last prices, marked old. With the market closed: once in
10 minutes. It runs in the first desk whichever index is open; the other engines are not asked.

## Where it is

`rust/crates/app/src/index_map.rs` (`GET /data/index_map?index=nifty`), `rust/ui_static/indexmap.js`. Tests:
`rust/crates/app/tests/test_index_map.rs`, `rust/ui_tests/indexmap.test.js`.
