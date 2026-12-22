# Every model, checked on the shipped history

Made by `python tools/build_model_benchmarks.py`. The daily models and the chart model are run again over past days with
today's settings, which flatters them a little; the trade models' rows are their backtest's trades. The live prediction log
takes over once it has enough scored days.

| Model | Index | Benchmark | Now | Usual | Watch under | Floor | Over | Mark |
|---|---|---|---|---|---|---|---|---|
| Volatility forecast | NIFTY | Closer than the last 20 days' volatility | 38% | 27% | -10% | -42% | 2026-06-15 to 2026-12-04, 120 | steady |
| Volatility forecast | NIFTY | How far it leans (shown only) | 13% | none | none | none | 2026-06-15 to 2026-12-04, 120 | no reference |
| Volatility forecast | BANKNIFTY | Closer than the last 20 days' volatility | 25% | 19% | -22% | -58% | 2026-06-16 to 2026-12-07, 120 | steady |
| Volatility forecast | BANKNIFTY | How far it leans (shown only) | 15% | none | none | none | 2026-06-16 to 2026-12-07, 120 | no reference |
| Volatility forecast | SENSEX | Closer than the last 20 days' volatility | 38% | 26% | -9% | -61% | 2026-06-23 to 2026-12-14, 120 | steady |
| Volatility forecast | SENSEX | How far it leans (shown only) | 12% | none | none | none | 2026-06-23 to 2026-12-14, 120 | no reference |
| Volatility forecast | FINNIFTY | Closer than the last 20 days' volatility | 33% | 27% | -16% | -61% | 2026-06-23 to 2026-12-14, 120 | steady |
| Volatility forecast | FINNIFTY | How far it leans (shown only) | 16% | none | none | none | 2026-06-23 to 2026-12-14, 120 | no reference |
| Volatility forecast | MIDCPNIFTY | Closer than the last 20 days' volatility | 11% | 7% | -13% | -21% | 2026-06-23 to 2026-12-14, 120 | steady |
| Volatility forecast | MIDCPNIFTY | How far it leans (shown only) | 27% | none | none | none | 2026-06-23 to 2026-12-14, 120 | no reference |
| Volatility forecast | NIFTYNXT50 | Closer than the last 20 days' volatility | 11% | 23% | -16% | -30% | 2026-06-23 to 2026-12-14, 120 | steady |
| Volatility forecast | NIFTYNXT50 | How far it leans (shown only) | 35% | none | none | none | 2026-06-23 to 2026-12-14, 120 | no reference |
| Market regime | NIFTY | Stressed days against the rest | 1.74x | 1.50x | 1.27x | 1.20x | 2025-12-05 to 2026-12-09, 250 | steady |
| Market regime | BANKNIFTY | Stressed days against the rest | none | 1.93x | none | none | 2025-12-08 to 2026-12-10, 250 | few |
| Market regime | SENSEX | Stressed days against the rest | 1.72x | 1.48x | 1.28x | 1.19x | 2025-12-15 to 2026-12-17, 250 | steady |
| Market regime | FINNIFTY | Stressed days against the rest | 2.02x | 1.57x | 1.07x | 0.97x | 2025-12-15 to 2026-12-17, 250 | steady |
| Market regime | MIDCPNIFTY | Stressed days against the rest | 1.52x | 1.50x | 1.26x | 1.07x | 2025-12-15 to 2026-12-17, 250 | steady |
| Market regime | NIFTYNXT50 | Stressed days against the rest | 1.66x | 1.63x | 1.23x | 0.96x | 2025-12-15 to 2026-12-17, 250 | steady |
| Overnight gap | NIFTY | Opens inside its 9-in-10 range | 85% | 88% | 77% | 70% | 2026-06-18 to 2026-12-09, 120 | steady |
| Overnight gap | NIFTY | Big-gap warnings against the usual rate (shown only) | -3% | 7% | -13% | -34% | 2026-06-18 to 2026-12-09, 120 | steady |
| Overnight gap | BANKNIFTY | Opens inside its 9-in-10 range | 88% | 88% | 80% | 77% | 2026-06-19 to 2026-12-10, 120 | steady |
| Overnight gap | BANKNIFTY | Big-gap warnings against the usual rate (shown only) | 2% | 6% | -8% | -22% | 2026-06-19 to 2026-12-10, 120 | steady |
| Overnight gap | SENSEX | Opens inside its 9-in-10 range | 81% | 87% | 78% | 72% | 2026-06-29 to 2026-12-17, 120 | steady |
| Overnight gap | SENSEX | Big-gap warnings against the usual rate (shown only) | -4% | 6% | -12% | -18% | 2026-06-29 to 2026-12-17, 120 | steady |
| Overnight gap | FINNIFTY | Opens inside its 9-in-10 range | 84% | 87% | 78% | 75% | 2026-06-29 to 2026-12-17, 120 | steady |
| Overnight gap | FINNIFTY | Big-gap warnings against the usual rate (shown only) | -2% | 6% | -13% | -28% | 2026-06-29 to 2026-12-17, 120 | steady |
| Overnight gap | MIDCPNIFTY | Opens inside its 9-in-10 range | 91% | 86% | 81% | 78% | 2026-06-29 to 2026-12-17, 120 | steady |
| Overnight gap | MIDCPNIFTY | Big-gap warnings against the usual rate (shown only) | 3% | 3% | -14% | -17% | 2026-06-29 to 2026-12-17, 120 | steady |
| Overnight gap | NIFTYNXT50 | Opens inside its 9-in-10 range | 89% | 85% | 71% | 66% | 2026-06-29 to 2026-12-17, 120 | steady |
| Overnight gap | NIFTYNXT50 | Big-gap warnings against the usual rate (shown only) | 4% | 5% | -19% | -35% | 2026-06-29 to 2026-12-17, 120 | steady |
| Fall response | NIFTY | Outcomes inside its 8-in-10 range | 76% | 80% | 66% | 62% | 2026-03-02 to 2026-12-02, 50 | steady |
| Fall response | NIFTY | Closer than expecting no change (shown only) | -3% | 2% | -2% | -5% | 2026-03-02 to 2026-12-02, 50 | watch |
| Fall response | BANKNIFTY | Outcomes inside its 8-in-10 range | 92% | 78% | 70% | 68% | 2026-03-09 to 2026-12-10, 50 | steady |
| Fall response | BANKNIFTY | Closer than expecting no change (shown only) | 10% | 4% | -1% | -4% | 2026-03-09 to 2026-12-10, 50 | steady |
| Fall response | SENSEX | Outcomes inside its 8-in-10 range | 70% | 80% | 68% | 60% | 2026-03-11 to 2026-12-16, 50 | steady |
| Fall response | SENSEX | Closer than expecting no change (shown only) | 0% | 2% | -5% | -5% | 2026-03-11 to 2026-12-16, 50 | steady |
| Fall response | FINNIFTY | Outcomes inside its 8-in-10 range | 82% | 80% | 71% | 64% | 2026-03-27 to 2026-12-16, 50 | steady |
| Fall response | FINNIFTY | Closer than expecting no change (shown only) | 5% | 4% | -4% | -9% | 2026-03-27 to 2026-12-16, 50 | steady |
| Fall response | MIDCPNIFTY | Outcomes inside its 8-in-10 range | 70% | none | none | none | 2026-03-04 to 2026-12-10, 50 | no reference |
| Fall response | MIDCPNIFTY | Closer than expecting no change (shown only) | 1% | none | none | none | 2026-03-04 to 2026-12-10, 50 | no reference |
| Fall response | NIFTYNXT50 | Outcomes inside its 8-in-10 range | 80% | 80% | 70% | 64% | 2026-02-27 to 2026-12-16, 50 | steady |
| Fall response | NIFTYNXT50 | Closer than expecting no change (shown only) | 3% | 7% | 2% | 0% | 2026-02-27 to 2026-12-16, 50 | steady |
| Chart model | NIFTY | Outcomes inside its 9-in-10 ranges | 84% | 92% | 82% | 80% | 2026-09-11 to 2026-12-09, 404 | steady |
| Chart model | NIFTY | Highs and lows against the usual ones | 3% | 3% | -1% | -2% | 2026-09-11 to 2026-12-09, 344 | steady |
| Chart model | NIFTY | Stop chances against the usual rate (shown only) | 1% | 1% | -2% | -3% | 2026-09-07 to 2026-12-03, 120 | steady |
| Chart model | BANKNIFTY | Outcomes inside its 9-in-10 ranges | 85% | 89% | 83% | 81% | 2026-09-15 to 2026-12-10, 404 | steady |
| Chart model | BANKNIFTY | Highs and lows against the usual ones | 1% | 3% | -0% | -2% | 2026-09-15 to 2026-12-10, 344 | steady |
| Chart model | BANKNIFTY | Stop chances against the usual rate (shown only) | 2% | 3% | -2% | -4% | 2026-09-08 to 2026-12-04, 120 | steady |
| Intraday trade model | NIFTY | Average result of its trades | -0.07R | +0.08R | -0.23R | -0.35R | 2025-08-04 to 2026-11-02, 60 | steady |
| BTST model | NIFTY | Average result of its trades | -0.05R | +0.14R | -0.14R | -0.25R | 2026-05-27 to 2026-11-17, 60 | steady |
| BTST model, second version | NIFTY | Average result of its trades | +0.07R | +0.13R | -0.09R | -0.19R | 2026-08-07 to 2026-11-20, 60 | steady |
| Multi-day strategy model | NIFTY | Average result of its trades | +0.70R | +0.46R | -0.14R | -0.39R | 2025-06-27 to 2026-12-07, 40 | steady |

## How often the marks would have been raised

The reference taken from the years to 2023, then one check a week on 2024 to 2026, on every index together. Nothing was broken in
these years, so a mark here is a false alarm, or a market the model had not met.

| Model | Benchmark | Weekly checks | Watch | Drifted |
|---|---|---|---|---|
| Volatility forecast | Closer than the last 20 days' volatility | 613 | 11% | 8% |
| Market regime | Stressed days against the rest | 74 | 0% | 0% |
| Overnight gap | Opens inside its 9-in-10 range | 617 | 1% | 0% |
| Overnight gap | Big-gap warnings against the usual rate | 617 | 7% | 0% |
| Fall response | Outcomes inside its 8-in-10 range | 123 | 16% | 3% |
| Fall response | Closer than expecting no change | 123 | 3% | 0% |
