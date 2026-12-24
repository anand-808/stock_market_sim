# INDstocks' request limit

INDstocks allows one login 5 calls a second for option chains, candles and instrument lists, and 5 a second for quotes.
Above that it answers 429, "too many requests". The desk, the five index engines and the recorders use one login.

**Why it was exceeded.** Every index takes its step at second 4 of each minute, and its half-minute check at second 30.
A step is 4 calls (1-minute candles, VIX candles, two expiries' chains), so six indices ask for 24 at the same moment, on two
servers that do not know of each other. A refused call was tried again after 1, 2.5 and 5 seconds, by all of them
together. What comes on top of a busy second (the stock picks' 20 chains at 9:20, a page being opened) could make one
fail all four tries, and that is the message on Telegram.

**What keeps it inside now** (`rust/crates/feeds/src/pace.rs`):

- Every call takes its turn from a small file in the desk's shared folder that all programs on that server use, the desk,
  engines, exit guards and recorders. One file a login and kind of call, so another person's login is not held up.
- Each server has a fixed share: `shared/indstocks_share` holds its calls a second. Server 2 has 3 (`update_server2.sh`
  writes it); without the file it is 2, as on server 1. **The shares of all machines on one login must add up to 5 or less.**
- After a 429 all programs on that server pause, for the time the broker names (1 to 10 seconds), and the journal says
  which program and call it was: `journalctl -u 'optiondesk-*' -u optionselling-desk | grep 429`.
- Pages and checks that want the chain at the same time share one fetch. A refused look at the open stock trades no
  longer turns into one call a trade.

No strategy, stop, target or time of a check is changed.

## Deploy

Paper only: live orders stay off. After 15:45 on a trading day, or on a day off, as in RELEASE_DEC24.md: `deploy_oracle.sh`
(server 2 first), then `recorders/deploy_recorders.sh`, because the recorders run from a program of their own.

Check: `shared/indstocks_share` on server 2 holds 3, `shared/indstocks_turns_*` changes during the session on both servers, and
the journal has no "429" from 9:15 to 9:45. Undo: the deploy's rollback lines; the old program ignores the files.
