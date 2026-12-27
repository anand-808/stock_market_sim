# BTST v2 (built, not tested, not deployed)

Branch `btst-v2` only. Nothing here runs on the desk or the server.

## The trade
* Enter between 15:00 and 15:30: candidates at 15:00, 15:15 and 15:25, both directions, every instrument
  (buy, sell, debit spread, credit spread), target 2/3/4x a 0.5-ATR Nifty stop, trailing or not.
* Exit the next session between 09:15 and 09:30: stop, target and trail are live from entry; anything still open
  is closed at 09:30 (`btst_am` style in `trade_lab._hold`).
* One BTST a day, risk at most 2% of capital (as BTST v1).

## What the model reads (optionselling/btst_v2.py, numpy only)
1. **Last hour**: the last 60 minutes and the last complete hourly candle on the exchange grid; does it carry into
   the next morning?
2. **Critical zones on 4-hour candles**: swing highs and lows of 25 sessions grouped into support and resistance;
   distance to the nearest of each (ATRs), how often each held, a critical-zone flag (held twice, within 0.3 ATR).
3. **Fibonacci**: last swing on 4-hour candles (30) and daily bars (20): retracement, nearest level, 50-61.8 zone.
4. **Global events and crisis**: last US session (S&P 500, Nasdaq 100, US VIX), Nikkei today, FOMC / RBI /
   Budget / results overnight or the next day, a crisis flag (US VIX >= 30, India VIX >= 25, S&P 500 -5% in 5
   sessions, Nikkei or S&P 500 -3% in a day).
5. **Direction and streaks**: sessions in a row the same way (today at entry counted), week's move, weekend or
   holiday in the hold; a turn signal after 3+ sessions one way (e.g. falling into a Monday -> up).

All of it on top of BTST v1's market inputs; directional readings are also given times the trade's side. A plain
rule book (last hour, turned by a 3-session streak; no trade in a crisis or with a held zone within 0.5 ATR ahead)
is reported beside the model as a baseline.

## How to test it (when you say so)
```
python tools/run_btst_v2_lab.py simulate   # long: every candidate in every instrument
python tools/run_btst_v2_lab.py ideas      # each of the five ideas alone on Nifty's next-morning move
python tools/run_btst_v2_lab.py fit        # walk-forward LightGBM + network, 2020-2026
python tools/run_btst_v2_lab.py report     # v2 model vs rule book vs random vs BTST v1
python tools/run_btst_v2_lab.py final      # only if it earns a place: the live model, exported for numpy
```
Code checks: `python -m pytest tests/test_btst_v2.py` (made-up bars; no look-ahead, each reading).

## Overnight prices on the live desk (27 Dec 2026)

The model reads the last US session and Tokyo's close of the day. The live desk took them from `global_daily.csv`, which ends on
the day of the training (9 Dec 2026), and a session counts only when it is at most 5 days old: from 15 Dec the model decided with
every overnight reading at 0, a US VIX of 0 among them, which it never saw in training. The recorders' `closes` job now keeps the
days after the training (`world_closes.csv`, RECORDERS.md), by the training file's own rule: the exchange's date, finished
sessions only. Without a US close the book's decisions say so. The model itself is unchanged.
