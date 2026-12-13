"""Saved algo profiles: complete settings for the algo, each with the test it came from.

Profile 1 (the user saved it on 12 Dec 2026): the intraday trade model inside the user's limits, taking any trade it
expects to profit from (0R bar). Test 10 Aug - 11 Dec 2026: 12 trades, +Rs 8,560.

Profile 2 (built on 12 Dec 2026 from every model tested, tools/run_profiles.py; rebuilt the same day when the
multi-day model learned to enter at any time of day): the multi-day strategy model (above 0.25R) and the BTST model
(above 0R), every instrument, at most 1 trade a day; chosen on 1 Jan 2025 - 7 Aug 2026 for the most profit with a
deepest fall within 25% of capital. Test 10 Aug - 11 Dec 2026: 45 trades, +Rs 7,711.

Profile 3 (12 Dec 2026, the user asked for hedged trades with option buying): built the same way from hedged
trades only (no sold option without a bought one), with at least a fifth of its trades option buying: BTST buying
only (a bought option or a debit spread) and multi-day hedged strategies, at most 2 trades a day. Test: 8 trades,
+Rs 23,321.

Profile 4 (12 Dec 2026, the user asked for Profile 2 with intraday trades and any other strategy that performs
well): Profile 2's multi-day and BTST settings kept; the intraday model on every signal (intraday rules, daily rules,
the 15:20 iron condor / butterfly) above 0.1R and up to 3 trades a day added, chosen on 2021 - 7 Aug 2026 (up to 3
multi-day positions open was tried; 1 stayed best). Test: 48 trades, +Rs 11,360.

Profile 5 (13 Dec 2026, the user asked): every model on its own (intraday, BTST, multi-day), each with Rs 2.5 lakh and
no trade-count rules, run live on the desk from 14 Dec to watch in real time. No backtest selection.

Each profile's "live" entry is what the desk's live simulators (optionselling/algo_live.py) run.

Paper only: no profile places orders. The desk runs the models in numpy (optionselling/live_models.py).
"""

from __future__ import annotations

PROFILES: dict[int, dict] = {
    1: {
        "name": "Profile 1",
        "live": {"user_limits": True, "intraday": {"mode": "all", "bar": 0.0, "styles": ["intraday", "btst", "swing", "neutral"]}},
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
        "live": {"per_day": 1, "md_open": 1, "intraday": {"mode": "all", "bar": 0.3, "styles": ["intraday"]},
                 "btst": {"mode": "all", "bar": 0.0}, "multiday": {"mode": "all", "bar": 0.25}},
        "summary": "Multi-day strategies and BTST together, every instrument, chosen for the most profit before the test.",
        "capital": 250_000,
        "pieces": {
            "multiday": {"model": "multi-day strategy model, MLP", "bar_r": 0.25,
                         "what": "the best of the 61 registered strategies at 09:20, 11:00, 13:00 or the close, held to the weekly expiry",
                         "exits": "stop 1R (checked during the day), target 2R, stop moved to cost after a close at +1.5R"},
            "btst": {"model": "BTST model, MLP", "bar_r": 0.0,
                     "what": "the best of 48 choices at 15:20 (up or down x buy, sell, spreads x 2-4R x trailing)",
                     "exits": "stop half a daily ATR on Nifty, target 2-4R, exit by 15:15 next session"},
            "intraday": {"model": "trade lab, LightGBM", "bar_r": 0.3, "what": "intraday signals only, rarely clears the bar"},
        },
        "limits": {"trades_a_day": 1, "multiday_open": 1, "btst_a_day": 1, "intraday_open": 1,
                   "min_reward_risk": 2.0, "risk_intraday": 0.01, "risk_overnight": 0.02, "open_margin_share": 1.0},
        "test": {"period": "2026-08-10..2026-12-11", "trades": 45, "net": 7711, "won_pct": 51.1},
        "selection": {"period": "2025-01-01..2026-08-07", "trades": 246, "net": 161153, "deepest_fall": -61093},
    },
    3: {
        "name": "Profile 3",
        "live": {"per_day": 2, "md_open": 1, "btst": {"mode": "buying", "bar": 0.0}, "multiday": {"mode": "hedged", "bar": 0.0}},
        "summary": "Hedged trades only, mostly option buying: every loss is capped by a bought option.",
        "capital": 250_000,
        "pieces": {
            "btst": {"model": "BTST model, MLP", "bar_r": 0.0, "trades": "buying only",
                     "what": "the best bought option or debit spread at 15:20 (up or down x 2-4R x trailing)",
                     "exits": "stop half a daily ATR on Nifty, target 2-4R, exit by 15:15 next session"},
            "multiday": {"model": "multi-day strategy model, MLP", "bar_r": 0.0, "trades": "hedged only",
                         "what": "the best hedged registered strategy (spreads, iron condors and butterflies, bought "
                                 "options) at 09:20, 11:00, 13:00 or the close, held to the weekly expiry",
                         "exits": "stop 1R (checked during the day), target 2R, stop moved to cost after a close at +1.5R"},
        },
        "limits": {"trades_a_day": 2, "multiday_open": 1, "btst_a_day": 1, "min_reward_risk": 2.0,
                   "risk_overnight": 0.02, "open_margin_share": 1.0, "naked_selling": "never"},
        "test": {"period": "2026-08-10..2026-12-11", "trades": 8, "net": 23321, "won_pct": 50.0},
        "selection": {"period": "2025-01-01..2026-08-07", "trades": 85, "net": 76186, "deepest_fall": -28383,
                      "buying_pct": 85.9},
    },
    4: {
        "name": "Profile 4",
        "live": {"per_day": 3, "md_open": 1, "intraday": {"mode": "all", "bar": 0.1, "styles": ["intraday", "btst", "swing", "neutral"]},
                 "btst": {"mode": "all", "bar": 0.0}, "multiday": {"mode": "all", "bar": 0.25}},
        "summary": "Profile 2 with the intraday model's trades added, chosen on 2021 to Aug 2026 for the most profit.",
        "capital": 250_000,
        "pieces": {
            "multiday": dict({
                "model": "multi-day strategy model, MLP", "bar_r": 0.25,
                "what": "the best of the 61 registered strategies at 09:20, 11:00, 13:00 or the close, held to the weekly expiry",
                "exits": "stop 1R (checked during the day), target 2R, stop moved to cost after a close at +1.5R"}),
            "btst": {"model": "BTST model, MLP", "bar_r": 0.0,
                     "what": "the best of 48 choices at 15:20 (up or down x buy, sell, spreads x 2-4R x trailing)",
                     "exits": "stop half a daily ATR on Nifty, target 2-4R, exit by 15:15 next session"},
            "intraday": {"model": "trade lab, LightGBM", "bar_r": 0.1, "trades": "every instrument",
                         "what": "every signal: 6 intraday rules 09:30-14:30, 4 daily rules and the iron condor / "
                                 "butterfly at 15:20; the best instrument and target for each",
                         "exits": "stop on Nifty, target 2-4R picked by the model, trailing or not"},
        },
        "limits": {"trades_a_day": 3, "multiday_open": 1, "btst_a_day": 1, "intraday_open": 1,
                   "min_reward_risk": 2.0, "risk_intraday": 0.01, "risk_overnight": 0.02, "open_margin_share": 1.0},
        "test": {"period": "2026-08-10..2026-12-11", "trades": 48, "net": 11360, "won_pct": 50.0},
        "selection": {"period": "2021-01-01..2026-08-07", "trades": 1209, "net": 681496, "deepest_fall": -66143},
    },
    5: {
        "name": "Profile 5",
        "summary": "Each model on its own: the intraday, BTST and multi-day models each trade everything they expect to "
                   "profit from, with no trade-count rules, on their own Rs 2.5 lakh; and two more books of every "
                   "model's single-option trades, one naked selling and one naked buying.",
        "capital": 250_000,
        "live": {"independent": True, "naked": ["naked_sell", "naked_buy"], "intraday": {"mode": "all", "bar": 0.0, "styles": ["intraday", "btst", "swing", "neutral"]},
                 "btst": {"mode": "all", "bar": 0.0}, "multiday": {"mode": "all", "bar": 0.0}},
        "pieces": {
            "intraday": {"model": "trade lab, LightGBM", "bar_r": 0.0, "what": "every signal, every instrument"},
            "btst": {"model": "BTST model, MLP", "bar_r": 0.0, "what": "the best of 48 choices at 15:20"},
            "multiday": {"model": "multi-day strategy model, MLP", "bar_r": 0.0,
                         "what": "the best of the 61 strategies at 09:20, 11:00, 13:00 and the close"},
        },
        "limits": {"risk_intraday": 0.01, "risk_overnight": 0.02, "margin": "within each model's own capital",
                   "trades_a_day": None, "multiday_open": None},
        "test": None,
    },
}


def profile(n: int) -> dict:
    return PROFILES[n]
