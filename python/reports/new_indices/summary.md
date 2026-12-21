# New indices: history, models and the reviewer

Run 2026-12-21 02:55

## SENSEX (sensex)
- Daily history: 2008-01-01 to 2026-12-18, 4698 days, from shipped history (Kite daily candles)
- Option chains: Sensex options trade on BSE, whose daily F&O file this project cannot download yet
- Models in trained/sensex/: volatility, regime, fall, gap, ranker (not used: the reviewer failed it)
- Minute bars: 2019-01-01 to 2026-12-18, 734,124 bars
- Reviewer: fail on 386 ranker trades (synthetic prices), failed checks: Chosen period against the later one, Concentration, Bootstrap
- Strategy labs: no option estimator for this index (it needs the option chains): labs not run

## NIFTY FIN SERVICE (finnifty)
- Daily history: 2012-02-27 to 2026-12-18, 3670 days, from shipped history (Kite daily candles)
- Option chains: 2021-01-11 to 2026-12-18, 1465 sessions, 230 expiries
- Models in trained/finnifty/: volatility, regime, fall, gap, ranker (not used: the reviewer failed it), premium, move, option_estimator
- Minute bars: 2019-01-01 to 2026-12-18, 737,534 bars
- Reviewer: fail on 621 ranker trades (real prices), failed checks: Chosen period against the later one, Concentration, Bootstrap
- Strategy labs run: inputs, starter rules, trade lab simulate, trade lab fit, trade lab years, btst simulate, btst fit, btst report, multiday simulate, multiday fit, profiles (rerun after the p_mean and combos fixes)
  - reviewer on profile 1: fail (134 trades)
  - reviewer on profile 2: fail (440 trades)
  - reviewer on profile 3: fail (121 trades)
  - reviewer on profile 4: fail (836 trades)

## NIFTY MID SELECT (midcpnifty)
- Daily history: 2022-01-10 to 2026-12-18, 1226 days, from shipped history (Kite daily candles)
- Option chains: 2022-01-24 to 2026-12-18, 1209 sessions, 176 expiries
- Models in trained/midcpnifty/: regime, premium, move, option_estimator
  - volatility failed: exit 1: python.exe -m optionselling.cli train
  - fall failed: exit 1: python.exe -m optionselling.cli train
  - gap failed: exit 1: python.exe -m optionselling.cli train
  - ranker failed: exit 1: python.exe -m optionselling.cli train
- Minute bars: 2022-01-21 to 2026-12-18, 454,201 bars
- Reviewer: no ranker picks at C:\Users\anand\OneDrive\Documents\Claude_code_projects\stock_market\stock_market_sim_laptop_run\python\data\lab\midcpnifty\ranker_picks.json: train the ranker first
- Strategy labs run: inputs, starter rules, trade lab simulate, trade lab fit, trade lab years, btst simulate, btst fit, btst report, multiday simulate, multiday fit, profiles (rerun after the p_mean and combos fixes)
  - reviewer on profile 1: fail (144 trades)
  - reviewer on profile 2: fail (187 trades)
  - reviewer on profile 3: fail (42 trades)
  - reviewer on profile 4: fail (290 trades)

## NIFTY NEXT 50 (niftynxt50)
- Daily history: 2008-01-01 to 2026-12-18, 4698 days, from shipped history (Kite daily candles)
- Option chains: 2024-04-24 to 2026-12-18, 656 sessions, 34 expiries
- Models in trained/niftynxt50/: volatility, regime, fall, gap, ranker (not used: lost to the rules), premium, move, option_estimator
- Minute bars: 2019-07-02 to 2026-12-18, 691,413 bars
- Reviewer: the ranker stood aside on every day: nothing to review
- Strategy labs run: inputs, starter rules, trade lab simulate, trade lab fit, trade lab years, btst simulate, btst fit, btst report, multiday simulate, multiday fit, profiles (rerun after the p_mean and combos fixes)
  - reviewer on profile 1: fail (223 trades)
  - reviewer on profile 2: fail (375 trades)
  - reviewer on profile 3: fail (154 trades)
  - reviewer on profile 4: fail (421 trades)
