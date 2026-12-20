# New indices: history, models and the reviewer

Run 20 Dec 2026 on Claude's cloud machine: Kite daily history and the daily models; no option chains or labs here (NSE, BSE and Yahoo are blocked there)

## SENSEX (sensex)
- Daily history: 2008-01-01 to 2026-12-18, 4698 days, from shipped history (Kite daily candles)
- Option chains: not run
- Models in trained/sensex/: volatility, regime, fall, gap, ranker (not used: the reviewer failed it)
- Minute bars: not run
- Reviewer: fail on 386 ranker trades (synthetic prices), failed checks: Chosen period against the later one, Concentration, Bootstrap
- Strategy labs: not run

## NIFTY FIN SERVICE (finnifty)
- Daily history: 2012-02-27 to 2026-12-18, 3670 days, from shipped history (Kite daily candles)
- Option chains: not run
- Models in trained/finnifty/: volatility, regime, fall, gap, ranker (not used: the reviewer failed it)
- Minute bars: not run
- Reviewer: fail on 153 ranker trades (synthetic prices), failed checks: Choices against trades, Chosen period against the later one, Concentration, Bootstrap
- Strategy labs: not run

## NIFTY NEXT 50 (niftynxt50)
- Daily history: 2008-01-01 to 2026-12-18, 4698 days, from shipped history (Kite daily candles)
- Option chains: not run
- Models in trained/niftynxt50/: volatility, regime, fall, gap, ranker (not used: the reviewer failed it)
- Minute bars: not run
- Reviewer: fail on 10 ranker trades (synthetic prices), failed checks: Choices against trades, Concentration
- Strategy labs: not run

## NIFTY MID SELECT (midcpnifty)
- Daily history: 2022-01-10 to 2026-12-18, 1226 days, from shipped history (Kite daily candles)
- Option chains: not run
- Models in trained/midcpnifty/: regime
- Minute bars: not run
- Reviewer: no ranker picks at /home/claude/stock_market_sim/python/data/lab/midcpnifty/ranker_picks.json: train the ranker first
- Strategy labs: not run
