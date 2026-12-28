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
- Each server has a fixed share: `shared/indstocks_share` holds its calls a second. Server 2 has 2 (`update_server2.sh`
  writes it); without the file it is 2, as on server 1. **The shares of all machines on one login must add up to 4 or less.**
- After a 429 all programs on that server pause, for the time the broker names (1 to 10 seconds), and the journal says
  which program and call it was: `journalctl -u 'optiondesk-*' -u optionselling-desk | grep 429`.
- Pages and checks that want the chain at the same time share one fetch. A refused look at the open stock trades no
  longer turns into one call a trade.

**Why 4 and not 5.** Until 28 Dec 2026 server 2 had 3. That day INDstocks refused 701 option chains, 297 on server 1 and 404
on server 2, nearly all in the seconds when every index asks for its chains. The calls leave evenly, but the two servers
use the limit up between them, and a delay of about 150 ms on the way is enough to put six into one second. That is the
likely cause, not a proven one: the journal shows refused calls only. Each refused call got through on a later try (three
refusals in a row at most, four end a fetch), so prices came seconds late and none was lost. With 2 and 2, server 2's calls
are 0.56 s apart instead of 0.37 s: its chains come a few seconds later in a busy minute.

No strategy, stop, target or time of a check is changed.

## Deploy

Paper only: live orders stay off. After 15:45 on a trading day, or on a day off, as in RELEASE_DEC24.md: `deploy_oracle.sh`
(server 2 first), then `recorders/deploy_recorders.sh`, because the recorders run from a program of their own.

Check: `shared/indstocks_share` on server 2 holds 2, `shared/indstocks_turns_*` changes during the session on both servers, and
the journal has no "429", or only a few, in the whole session. Undo: `echo 3` into that file (it is read at every call, no
restart), and the deploy's rollback lines; the old program ignores the files.
