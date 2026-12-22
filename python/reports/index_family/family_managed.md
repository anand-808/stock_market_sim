# Strategy review: index family, managed

Reviewed 2026-12-22 06:07. **Fail: at least one check failed, so the result is blocked.**

Checks: 3 pass, 1 warn, 5 fail, 7 missing

Acceptable fall: Rs 75,000 (10% of Rs 2.5 lakh for each of 3 indices).

* one book an index, added up: sensex, finnifty, midcpnifty

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 197 test trades (at least 100 needed); 91 trades per tuned setting (272 trades, 3 settings; at least 20). |
| Nearby settings | missing | Not checked: needs the results of the settings next to the chosen one (evidence.nearby). |
| Chosen period against the later one | fail | 2021-01-01 to 2023-12-31 -Rs 462 a trade, 2024-01-01 to 2026-12-11 -Rs 1,751 (the chosen period lost). |
| Many tries against luck | missing | Not checked: needs the search rerun on shuffled labels, or a fresh-seed rerun of the chosen one against the one it replaced (evidence.shuffled or evidence.lead). |
| Seeds | missing | Not checked: needs the result of each of 5-10 seeds (evidence.seeds). |
| Concentration | fail | total -Rs 3,79,649; without the best 5 trades: -Rs 4,37,550, best month (2026-04): -Rs 4,45,512, best year (2022): -Rs 3,92,579. |
| Bootstrap | fail | 10,000 resampled years of 46 trades: deepest fall -Rs 1,39,671 at the 5% end (median -Rs 81,264); the year's total -Rs 1,31,034 to Rs 5,425, below zero 94% of the time; acceptable fall Rs 75,000. |
| Look-ahead | missing | Not checked: needs the result rerun with the inputs shifted one bar later (evidence.shifted). |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | fail | 272 trades: -Rs 3,79,649 with the model's slippage (Rs 1,12,808 of it), -Rs 4,92,457 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | missing | Not checked: needs overnight trades with their stop, side, exit reason and exit spot. |
| Costs | fail | 272 trades: -Rs 3,79,649 after Rs 2,08,392 of costs; -Rs 4,83,845 at 1.5x costs, -Rs 5,88,041 at 2x. |
| Fill timing | pass | 272 trades: 0 fills after 15:27; 0 filled on the signal bar itself. |
| Size against liquidity | warn | 0 of 272 trades need more margin than the Rs 2,50,000 capital (largest Rs 2,49,890); minute volumes not given, so order size against volume is not checked. |
| Impossible marks | pass | 272 trades with a maximum loss; 0 marked or closed beyond it. |

