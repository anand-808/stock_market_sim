# optionselling v14: real past days in History

## Fetch any past day
- The History tab has a **Fetch a real day** box. Pick any trading day, even years back, and press **Fetch**.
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

## Seven days on the desk
- Every day in History has a label: **Recorded** (the desk's own live recording), **Fetched** or **Demo**.
- A day is deleted **7 days after it arrived** (`history_keep_days`, 0 = never). Press **Keep** to hold a day
  until you delete it yourself, or **Delete day** to remove it now. Today is never deleted. This applies
  to every day in the database, the data logger's included.
- After 18:45 on trading days the desk fetches the day by itself: the full day if nothing was recorded,
  otherwise just NSE's closing chain on top of its own recording.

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
  weekend and future days refused; rotation with Keep; labels for older days; the desk routes, with the
  fetch refused offline; the evening fetch running once; recording every 5 minutes.
