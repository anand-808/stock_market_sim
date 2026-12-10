# optionselling v12: tab order, History replay, live practice market, page jump fix

## Tabs
- New order and names: **Live market** · **History** · **Practice market** · Simulation · Groww Orders.
  Live market is the first tab; a tab you chose before is still remembered.
- "Synthetic market" is now called Practice market and "Stored history" is now called History. The saved
  names inside the page (`synthetic`, `stored`) are unchanged, so saved choices still work.

## History: play the day
- **▶ Play day** steps through the day's snapshots one after another, at slow (2 s), normal (1 s) or fast
  (0.4 s) a step. The chain, tiles, IV smile, strategies and evaluator all follow each snapshot.
  It stops at the end of the day, and starts from the open if you press it again there.
- A **time-of-day slider** from the first to the last snapshot, beside ◀ ▶ and the time box.
- Day tabs show the last 7 recorded days, with today's labelled **Today**.
- **The desk records the live chain for History**: one snapshot every 3 minutes (the capture interval)
  while the Live market tab is open in market hours. Nothing is written when a snapshot less than
  3 minutes old is already stored, for example by the data logger, which is still the way to record
  whole days with no page open (`DeskState._record_live`).

## Practice market: change anything while it runs
- Before, changing any market input (spot, VIX, strike step, expiries, smile shape) started a new market:
  the clock went back to the open and open paper trades were abandoned. Now a change moves the
  **running** market (new view action `adjust`, `DeskState.adjust`): the time, open trades, news and the
  trade generator are kept, and the current snapshot is taken again with the new inputs.
- Open paper trades are marked at the new prices at once, so a big move can trigger their stop-loss
  straight away, as in a real market.
- Only the inputs you changed are applied. The Spot and VIX inputs show where the market is now (they
  used to show the starting values), so a change starts from there.
- A new **seed** is a different random path, so it still starts a new market. There is also a
  **Restart market** button, which asks first when paper trades are open.
- A **practice bar** at the top of the tab: Spot with −100, −50, +50 and +100 buttons, VIX, Step,
  Auto step and Restart. It stays in step with the same fields in the Inputs panel.

## Page jumping after a change
- iPhone Safari zooms in, and pans the page, when you tap a field whose text is under 16px; the desk's
  fields were 12px. On touch screens fields now use 16px text.
- Redrawing a part of the page above you changed its height. Chrome makes up for that, Safari does not,
  so the page moved. The page now keeps your place itself on every redraw (`keepPlace` in `app.js`),
  the same way in every browser.
- "Waiting for input…" and "Updating…" float in a corner instead of pushing the page down.
- Phone header: the buttons wrap under the title (the date no longer shows one word per line), and
  the tab row scrolls sideways instead of making the page wider than the screen.

## Tests
- New `tests/test_practice_and_history.py`: a change keeps the time and the open trade; a big move hits the
  stop-loss at once; only changed inputs move; a bad input is refused and changes nothing; a new seed
  still starts a new market; the live chain is recorded once per interval, only in market hours.
- `tests/test_desk.py`: after a step, the Spot input now follows the market.
