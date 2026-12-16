# Strategy review: Multi-day v2 (Profiles 2 and 4 at bar 0.31; Profiles 5 and 3 alongside)

Reviewed 2026-12-16 12:29. **Fail: at least one check failed, so the result is blocked.**

Checks: 1 warn, 2 fail, 13 missing

Acceptable fall: Rs 25,000 (stand-in: the desk's pause at a fall of 10% of the Rs 2.5 lakh capital, until the acceptable day and month losses are set).

* The trade lists are on the laptop (data/lab/multiday): run `python tools/run_multiday_tune.py export` there, then this with --trades, for the concentration, bootstrap and fill checks.
* Profiles 2 and 4, 1 Jan-7 Aug 2026: -Rs 3,847; Profile 5: +Rs 7,766. That stretch was read to make the choice.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | missing | the number of test trades is not known. |
| Nearby settings | missing | Not checked: needs the results of the settings next to the chosen one (evidence.nearby). |
| Chosen period against the later one | fail | Profiles 2 and 4, 2021-25 Rs 3,630 a month, test 10 Aug-11 Dec 2026 Rs 1,669 (46% kept); Profile 5, 2021-25 Rs 3,998 a month, test Rs 2,237 (56% kept); Profile 3 (hedged), 2021-25 -Rs 1,108 a trade, test Rs 4,031. |
| Many tries against luck | fail | 27 tries. Chosen from 21 recipes and 6 blends on 2021-25. With ten fresh networks its 2021-25 lead over the first model at bar 0 (Rs 3,32,307 against Rs 1,96,127 in the search) was gone: the notes call the choice luck. Over every 2026 signal it earned Rs 216 less a signal at bar 0 (95% range -711 to 239). |
| Seeds | warn | 10 seeds from Rs 1,44,727 to Rs 3,03,306 (spread Rs 1,58,579), against a result of Rs 2,39,859 (the first model's recipe, ten networks, 2021-25 at bar 0, against Profile 5's v2 book; the second model's ten networks were not booked one by one). |
| Concentration | missing | Not checked: needs the trade list. |
| Bootstrap | missing | Not checked: needs the trade list. |
| Look-ahead | missing | Not checked: needs the result rerun with the inputs shifted one bar later (evidence.shifted). |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | missing | Not checked: needs each trade's legs with entry and exit prices, or its slippage in rupees. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | missing | Not checked: needs overnight trades with their stop, side, exit reason and exit spot. |
| Costs | missing | Not checked: needs each trade's costs. |
| Fill timing | missing | Not checked: needs entry and exit times. |
| Size against liquidity | missing | Not checked: needs each order's minute volume and margin. |
| Impossible marks | missing | Not checked: needs each trade's maximum loss (a defined-risk structure), with its worst mark. |

