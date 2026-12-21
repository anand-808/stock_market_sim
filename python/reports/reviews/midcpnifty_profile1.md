# Strategy review: midcpnifty profile 1

Reviewed 2026-12-21 02:38. **Fail: at least one check failed, so the result is blocked.**

Checks: 1 pass, 1 warn, 5 fail, 9 missing

Acceptable fall: Rs 25,000 (stand-in: the desk's pause at a fall of 10% of the Rs 2.5 lakh capital).

* profile 1 on NIFTY MID SELECT: the same search rules and periods as Nifty's profiles (tools/run_profiles.py); estimated option prices (no recorded candles for this index)

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | fail | 9 test trades (at least 100 needed); 144 trades per tuned setting (144 trades, 1 settings; at least 20). |
| Nearby settings | missing | Not checked: needs the results of the settings next to the chosen one (evidence.nearby). |
| Chosen period against the later one | fail | 2025-01-01 to 2026-08-07 Rs 88 a trade, 2026-08-10 to 2026-12-11 -Rs 735 (it loses). |
| Many tries against luck | missing | Not checked: needs the search rerun on shuffled labels, or a fresh-seed rerun of the chosen one against the one it replaced (evidence.shuffled or evidence.lead). |
| Seeds | missing | Not checked: needs the result of each of 5-10 seeds (evidence.seeds). |
| Concentration | fail | total Rs 517; without the best 5 trades: -Rs 35,390, best month (2024-10): -Rs 12,890, best year (2025): -Rs 10,074. |
| Bootstrap | fail | 10,000 resampled years of 52 trades: deepest fall -Rs 34,695 at the 5% end (median -Rs 17,322); the year's total -Rs 27,534 to Rs 29,369, below zero 50% of the time; acceptable fall Rs 25,000. |
| Look-ahead | missing | Not checked: needs the result rerun with the inputs shifted one bar later (evidence.shifted). |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | missing | Not checked: needs each trade's legs with entry and exit prices, or its slippage in rupees. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | missing | Not checked: needs overnight trades with their stop, side, exit reason and exit spot. |
| Costs | fail | 9 trades: -Rs 6,616 after Rs 757 of costs; -Rs 6,994 at 1.5x costs, -Rs 7,373 at 2x. |
| Fill timing | pass | 9 trades: 0 fills after 15:27; 0 filled on the signal bar itself. |
| Size against liquidity | warn | 0 of 9 trades need more margin than the Rs 2,50,000 capital (largest Rs 1,43,828); minute volumes not given, so order size against volume is not checked. |
| Impossible marks | missing | Not checked: needs each trade's maximum loss (a defined-risk structure), with its worst mark. |

