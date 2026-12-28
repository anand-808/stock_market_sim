# The expiry picked on Strategies

**What was wrong.** Every buying strategy (37 of the 61) carried a rule of its own, "the nearest expiry for a trade of a day",
and that rule came before the expiry picked on the page. So with 5 Jan picked they were still built, added to the basket and
ordered on 29 Dec. The selling strategies followed the pick. The page showed only the two expiries the desk had prices for.

**Now**

- The picked expiry decides, for every strategy, its payoff, margin, the entry evaluator, the edge check, the picker and the
  suggestions. A strategy's own rule counts only where nothing is picked (tests, the trade generator, the algo: unchanged).
- The desk's answer names the expiry it used. If that is not the picked one (no prices yet, a refused call), the page shows no
  legs and adds nothing. The basket says which day it expires and warns when that is not the picked day or is two days. The
  order window says it too.
- Offered: every expiry in the next 100 days, at least four (`strategy_expiries` in `rust/crates/app/src/live.rs`).
- A later expiry's strategies also use the strikes 21 to 50 steps away, which the broker already sends; without them an
  iron condor a month out could not be built.
- The pick is kept per index in the browser.

**Broker calls.** Offering an expiry asks for nothing. One that is looked at is one more call at each fetch (every 15 s) until
two minutes after the last look, at most two beside the ones on show. An expiry with an open simulator trade or a waiting
order is always fetched, so its stop has a price. All calls still take their turn (`REQUEST_LIMIT.md`). A refused later expiry
no longer fails the nearest ones' fetch.

No trade, stop, target or algo rule changes. No database change.

## Deploy

After fix/stuck-option-prices (both touch `live.rs`; they merge without a conflict). Rebuild `deploy/bin` on the merged main,
then as in RELEASE_DEC27.md: after 15:45, not around 21:00, server 2 needs about 6 minutes. Undo: the rollback lines.

Check, signed in, on Strategies in market hours: pick the second and a later expiry, a buying strategy, add it to the basket:
the legs, the basket and the order window show that day. The journal shows no new "429".
