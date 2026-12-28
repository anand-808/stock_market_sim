# Open trades without a price: what changed

**Before.** The algo priced its open trades from the chain the models read: 20 strikes each side of the money. A trade held for
days whose option ended up further away had no price. Its P and L stood still, and its stop, target and last-day exit were passed
unseen. Found on 28 Dec 2026 on three Bank Nifty 65,900 calls sold on 16 Dec.

**Now.**

- An open trade gets the price of its own option: from the 50 strikes each side the broker already sends, and past those from one
  quote call (only then). The models still choose from the same 20 each side.
- The option's price shows under "Now" on the Algo page. A trade without one for 10 minutes says since when.
- A sold option's target asks for at most its premium less Rs 1. The stop stays half the target. Only trades that would have needed the last
  rupee are left out; no other trade, stop or target changes.

## The trades that were stuck (28 Dec 2026: the replay was chosen)

The first step with live prices sees them again. What happens then:

- **Nothing set:** they close at the price of that moment.
- **With the file `replay_unseen`** in the shared folder of the server (`<folder of the database>/shared/replay_unseen`, empty, owned by
  the desk's user): each is first taken through the minutes nobody saw, on its option's own 1-minute prices, and closed at the minute
  and price it would have ended. Once for a database. The list is written beside it as `replay_unseen_<index>.json`. If the broker's
  history does not come, the books wait up to 10 minutes and then go on without it.

Create the file on both servers before the new program starts, not after: without it the first step with prices closes them at the
price of that moment. Keep a copy of the databases first. The release of 28 Dec goes out with STRATEGY_EXPIRY.md in one deploy.

## Deploy

After 15:45 on a trading day (not around the 21:00 backup) or on a day off, as in RELEASE_DEC27.md. Paper only: live orders stay off.

## Check

The next session after 9:16: the journal has `unseen minutes: trade ...` lines once, `replay_unseen_*.json` lists the same trades, and every
open trade has a "Now" price. Undo: the deploy's rollback lines; the old program ignores the new column and the file.
