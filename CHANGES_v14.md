# optionselling v14: real past days in History

## Fetch any past day
- Pick any trading day on the History tab's calendar, even years back, and press **Open**.
- **NSE's end-of-day F&O file** gives the closing option chain of every Nifty contract: close, settlement
  price, open interest and volume, with Nifty and India VIX from NSE's index file. It is free, needs no
  login, and was checked back to December 2017. Both NSE file formats are read: the current one (from July 2024)
  and the older `fo<DD><MON><YYYY>bhav.csv`.
- **INDstocks 5-minute candles** turn that closing chain into a full replayable day: Nifty, India VIX and
  20 strikes each side of the opening price, for the nearest expiry. Expired contracts use INDstocks'
  expired-instruments endpoints. This needs INDstocks connected in Settings. How far back INDstocks keeps
  candles is not documented, so old days may come back with the closing chain only.
- Nothing is estimated. Each day shows what it has, for example
  `Nifty 5-min ✗ · VIX 5-min ✗ · options 5-min 0/82 · NSE closing chain ✓ · expiry 2017-12-28`, with notes
  saying what is missing and why.
- Candles give prices and volume only. During the day, each contract carries the previous trading day's
  NSE open interest; the closing snapshot has that day's own.
- Weekends and future days are refused. On the phone copy, which has no server, the fetch box is hidden.

## Five day tabs and a calendar
- The History bar shows the **5 newest days** as tabs (short names: "Thu, Dec 10"; older years with the year),
  each with a coloured dot for where it came from (blue fetched, green recorded, orange demo; a ring when kept).
  The full label is in the tab's tooltip and in the line below the tabs.
- The **calendar sits at the right end of the tab row**, with "+N more stored" beside it. It opens any day: a stored day opens at once (and gets a tab while it is open), any other
  weekday is fetched first. Weekends are refused on the page. On the phone copy, which cannot fetch, the calendar
  still opens stored days.
- **Fetch again** next to Keep refetches the open day, for example to get 5-minute prices after connecting INDstocks.

## Seven days on the desk
- Every day in History has a label: **Recorded** (the desk's own live recording), **Fetched** or **Demo**.
- A day is deleted **7 days after it arrived** (`history_keep_days`, 0 = never). Press **Keep** to hold a day
  until you delete it yourself, or **Delete day** to remove it now. Today is never deleted. This applies
  to every day in the database, the data logger's included.
- After 18:45 on trading days the desk fetches the day by itself: the full day if nothing was recorded,
  otherwise just NSE's closing chain on top of its own recording.

## The past week fills itself with real days
- Before, the desk fetched only the day just ended, at 18:45, and only if nothing was stored for it. A day the desk
  was not running for, or a demo day (for example from `--fill-days`), stayed as it was, so History could replay
  made-up prices as if they were that day.
- Now the desk's background beat fills the last 6 days by itself, one day per beat, yesterday first: a trading day
  with nothing stored or only demo data is fetched for real; a day fetched without 5-minute prices is fetched
  again once INDstocks is connected; a recorded day with no closing snapshot gets NSE's closing chain. Each day is
  tried once a day, so a holiday or a file NSE has not published yet is not asked for over and over.
- `start_desk.sh` and `start_desk.ps1` no longer pass `--fill-days 3`.
- **Demo days start at the real Nifty open and VIX of that day** when the stored daily history has the day,
  instead of at 24,000. They are still made-up prices, and are labelled Demo.

## Recording
- The desk now records the live chain **every 5 minutes** (`record_interval_minutes`, was 3), about
  1.4 MB a day.

## Code
- New `optionselling/history_days.py`: NSE file download and parsing, INDstocks history calls,
  `fetch_day`, the `history_days` table, labels, keep and rotation.
- New route `POST /data/history` with actions `fetch`, `keep`, `unkeep` and `delete`; `/data/captures`
  also returns `day_info`, `keep_days` and `can_fetch`.
- New settings: `record_interval_minutes`, `history_interval_minutes`, `history_keep_days`,
  `history_strikes_each_side`, `history_autofetch_at`.

## Tests
- New `tests/test_history_fetch.py`: both NSE formats; closing-chain-only days; a full expired day with the
  previous day's OI; the live-expiry path in batches of five; missing candles reported, not invented;
  weekend and future days refused; rotation with Keep; the past-week backfill replacing demo days, trying
  each day once a day and getting 5-minute prices once INDstocks connects; demo days starting at the real open; labels for older days; the desk routes, with the
  fetch refused offline; the evening fetch running once; recording every 5 minutes.
