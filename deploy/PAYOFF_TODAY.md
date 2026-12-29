# The simulator counts from today (29 Dec 2026)

Anand, 29 Dec 2026: the payoff's "Today" was 21 Dec. "When day is done the previous day should go, only that current day
onwards till expiry should be there. If it is expiry day then there will be only 1."

## What was wrong

The simulator kept the option chain it was first loaded with (`base_frame` in `sim/src/simlab.rs`) for as long as it had any
trade, the archive included, and the session is saved, so it lasted for weeks. Live prices were laid over it, but the time to
expiry, the index and the VIX it counted from stayed those of that day.

- Wrong on open index baskets: the days of the payoff, the white "P and L now" line and the figures at another price or day,
  the Greeks, and the IV column (it had the VIX's move since that day added to an IV that was already live).
- Wrong on baskets opened later: the opening time and the entry index were those of the old chain, and the margin was worked
  out at the old index and time. The same for the margin in the order window.
- Wrong in What-if after live prices: it started from the old chain.
- Right all along: the live option prices, P and L, stops, targets, trailing, exits, the exit guard, the most you can make or
  lose, the P and L at expiry, stock baskets, and the basket of the option chain (it has no days).

## What changes

- Every live chain becomes the one the simulator counts from (`count_from`). Each leg's IV is the one its price has now, so
  the white line goes through the P and L now. A session saved by an older desk comes right when it is read back.
- A live trade is opened at the real time and the index now, a GTT that opens by itself too.
- The days: today, then each day to the first expiry that has not passed, weekends included as before. Expiry day is one entry,
  also after the close. Once every option has expired there are no days, and a line says so.
- An option past its expiry keeps its last live price, so a basket left open cannot exit on the index of a later day.
- What-if starts at the last live prices. The live tile shows the VIX in place of points "from entry", which were counted from
  the old chain.
- The practice market keeps its own day.

No saved trade is edited. Baskets saved with the wrong opening time, entry index and margin keep them.
No setting, database or server file changes. The pages are inside the program: both programs need a rebuild.

## Tests

`sim/tests/test_payoff_today.rs` (a session loaded on 21 Dec and read back on the 29th, expiry day and the days after, a
weekend, What-if, the practice market), and "the days start at the real day" in `ui_tests/payoff.test.js`. The golden tests
leave out only what is worked out from the live chain now. Every price, P and L, stop, target and exit still has to match.
