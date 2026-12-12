"""Saved algo profiles: complete settings for the algo, each with the test it came from.

Profile 1 (the user saved it on 12 Dec 2026): the intraday trade model inside the user's limits, taking any trade it
expects to profit from (0R bar). Test 10 Aug - 11 Dec 2026: 12 trades, +Rs 8,560.

Profile 2 (built on 12 Dec 2026 from every model tested, tools/run_profiles.py): the multi-day strategy model and the
BTST model together, the intraday model only above 0.3R, at most 2 trades a day; chosen on 1 Jan 2025 - 7 Aug 2026
for the most profit with a deepest fall within 25% of capital. Test 10 Aug - 11 Dec 2026: 51 trades, +Rs 8,480.

Paper only: no profile places orders. The models behind them run on the laptop (the server cannot hold them).
"""

from __future__ import annotations

PROFILES: dict[int, dict] = {
    1: {
        "name": "Profile 1",
        "summary": "The intraday trade model inside your limits, taking any trade it expects to profit from.",
        "capital": 250_000,
        "pieces": {
            "intraday": {"model": "trade lab, LightGBM", "bar_r": {"intraday": 0.0, "overnight": 0.0},
                         "signals": "6 intraday rules 09:30-14:30, 4 daily rules and an iron condor/butterfly at 15:20",
                         "instruments": ["buy", "sell", "debit_spread", "credit_spread", "iron_condor", "iron_butterfly"]},
        },
        "limits": {"trades_a_day": 3, "multiday_open": 1, "btst_a_day": 1, "intraday_open": 1,
                   "min_reward_risk": 2.0, "risk_intraday": 0.01, "risk_overnight": 0.02, "daily_loss": 0.03,
                   "weekly_loss": 0.06, "pause_drawdown": 0.10, "one_trade_margin_share": 0.60,
                   "open_margin_share": 1.0, "max_lots": 10, "event_blackout": "60 min before to 30 min after RBI, Fed, Budget"},
        "exits": "stop on Nifty, target 2-4R picked by the model, trailing or not; no move to cost",
        "test": {"period": "2026-08-10..2026-12-11", "trades": 12, "net": 8560, "won_pct": 50.0},
    },
    2: {
        "name": "Profile 2",
        "summary": "Multi-day strategies and BTST together, chosen for the most profit before the test.",
        "capital": 250_000,
        "pieces": {
            "multiday": {"model": "multi-day strategy model, average of LightGBM and MLP", "bar_r": 0.0,
                         "what": "the best of the 61 registered strategies at the close, held to the weekly expiry",
                         "exits": "stop 1R (checked during the day), target 2R, stop moved to cost after a close at +1R"},
            "btst": {"model": "BTST model, MLP", "bar_r": 0.0,
                     "what": "the best of 48 choices at 15:20 (up or down x buy, sell, spreads x 2-4R x trailing)",
                     "exits": "stop half a daily ATR on Nifty, target 2-4R, exit by 15:15 next session"},
            "intraday": {"model": "trade lab, LightGBM", "bar_r": 0.3, "what": "intraday signals only, rarely clears the bar"},
        },
        "limits": {"trades_a_day": 2, "multiday_open": 1, "btst_a_day": 1, "intraday_open": 1,
                   "min_reward_risk": 2.0, "risk_intraday": 0.01, "risk_overnight": 0.02, "open_margin_share": 1.0},
        "test": {"period": "2026-08-10..2026-12-11", "trades": 51, "net": 8480, "won_pct": 47.1},
        "selection": {"period": "2025-01-01..2026-08-07", "trades": 257, "net": 140866, "deepest_fall": -61093},
    },
}


def profile(n: int) -> dict:
    return PROFILES[n]
