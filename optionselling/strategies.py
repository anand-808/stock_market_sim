"""Steps 3 and 19: strategy library and payoffs, for selling and for buying.

Each strategy is data: leg specs (kind, side, strike rule, ratio) plus default exit rules,
so the simulator, the evaluator and the backtester all use the same definitions.

For a built strategy this module gives the payoff at expiry, the payoff curve today (via the
pricing engine), maximum profit and loss, breakevens, a margin estimate, net Greeks and
the SL / target / time exit levels.

Side convention: DIRECT = leg bought, INVERSE = leg sold. Net premium is positive
when the structure takes in premium (a selling trade) and negative when it pays premium (a buying
trade). Selling and buying share this one engine: a buying template is the same data format
with the legs bought instead of sold, so the same code prices both.
"""
from __future__ import annotations

import math
from dataclasses import asdict, dataclass
from datetime import date, datetime, timedelta

import numpy as np

from .analyzer import density_levels
from .clock import session_bounds
from .config import DEFAULT, Settings
from .costs import CostModel
from .model import Kind, ChainRow, finite
from .pricing import black_76_value_array, PricedChain, Greeks, black_76_greeks, black_76_value

DIRECT = 1
INVERSE = -1
SIDE_NAMES = {DIRECT: "direct", INVERSE: "inverse"}

FAMILIES = ("selling", "buying")
HOLDINGS = ("intraday", "btst", "swing")

# Strike styles by delta magnitude (step 19): ATM near 0.5, slightly ITM for carry trades,
# OTM only for cheap event bets.
STRIKE_STYLES = {"atm": 0.5, "itm": 0.65, "otm": 0.25}

RULE_MODES = ("central", "delta", "distance_points", "distance_pct", "steps", "steps_from", "chain_level")
CHAIN_LEVELS = ("call_wall", "put_wall")
FILLS = ("mid", "ltp", "touch")


# --------------------------------------------------------------------------------------------
# Definitions (data)
# --------------------------------------------------------------------------------------------


@dataclass(frozen=True)
class StrikeRule:
    """How a leg picks its strike.

    central          strike nearest the futures
    delta         strike whose delta is nearest `value` (signed: +0.20 upper, -0.20 lower)
    distance_points  `value` points away from the futures (above for upper, below for lower)
    distance_pct     `value` fraction away from the futures (same direction rule)
    steps            `value` strike steps away from the central strike (same direction rule)
    steps_from       `value` strike steps (signed) from the strike of earlier leg `base`
    chain_level     the call wall or trough, shifted by `value` strike steps (signed)
    """

    mode: str
    value: float = 0.0
    base: int | None = None
    level: str | None = None

    def __post_init__(self) -> None:
        if self.mode not in RULE_MODES:
            raise ValueError(f"mode must be one of {RULE_MODES}")
        if self.mode == "steps_from" and self.base is None:
            raise ValueError("steps_from needs a base leg index")
        if self.mode == "chain_level" and self.level not in CHAIN_LEVELS:
            raise ValueError(f"level must be one of {CHAIN_LEVELS}")

    @classmethod
    def central(cls) -> "StrikeRule":
        return cls("central")

    @classmethod
    def by_delta(cls, value: float) -> "StrikeRule":
        return cls("delta", value)

    @classmethod
    def by_distance_points(cls, points: float) -> "StrikeRule":
        return cls("distance_points", points)

    @classmethod
    def by_distance_pct(cls, fraction: float) -> "StrikeRule":
        return cls("distance_pct", fraction)

    @classmethod
    def by_steps(cls, steps: float) -> "StrikeRule":
        return cls("steps", steps)

    @classmethod
    def steps_from(cls, base: int, steps: float) -> "StrikeRule":
        return cls("steps_from", steps, base=base)

    @classmethod
    def at_chain_level(cls, level: str, steps: float = 0.0) -> "StrikeRule":
        return cls("chain_level", steps, level=level)


@dataclass(frozen=True)
class LegSpec:
    kind: Kind
    side: int
    rule: StrikeRule
    ratio: int = 1

    def __post_init__(self) -> None:
        if self.side not in (DIRECT, INVERSE):
            raise ValueError("side must be DIRECT or INVERSE")
        if self.ratio < 1:
            raise ValueError("ratio must be at least 1")


@dataclass(frozen=True)
class ExitRules:
    """Default exit rules attached to a strategy.

    sl_multiple: exit when the loss reaches this multiple of the net premium.
    target_fraction: exit when the profit reaches this fraction of the maximum profit.
    time_exit_minutes: exit this many minutes before market close on expiry day.
    """

    sl_multiple: float
    target_fraction: float
    time_exit_minutes: int = 30


@dataclass(frozen=True)
class ExpiryRule:
    """Which expiry a strategy uses for a holding type (step 19).

    intraday: the nearest live expiry. btst / swing (carry trades): the nearest expiry
    that leaves at least `avoid_last_days` days after the planned hold, so no hold longer than a
    day trades into the last days before expiry.
    """

    holding: str = "intraday"
    hold_sessions: int = 0
    avoid_last_days: int = 2

    def __post_init__(self) -> None:
        if self.holding not in HOLDINGS:
            raise ValueError(f"holding must be one of {HOLDINGS}")


@dataclass(frozen=True)
class StrategyTemplate:
    key: str
    title: str
    specs: tuple[LegSpec, ...]
    exit: ExitRules
    defined_risk: bool
    family: str = "selling"
    expiry_rule: ExpiryRule | None = None


def template_to_dict(t: StrategyTemplate) -> dict:
    return {
        "key": t.key,
        "title": t.title,
        "defined_risk": t.defined_risk,
        "family": t.family,
        "expiry_rule": asdict(t.expiry_rule) if t.expiry_rule else None,
        "exit": asdict(t.exit),
        "specs": [
            {
                "kind": s.kind.value,
                "side": SIDE_NAMES[s.side],
                "ratio": s.ratio,
                "rule": {"mode": s.rule.mode, "value": s.rule.value, "base": s.rule.base, "level": s.rule.level},
            }
            for s in t.specs
        ],
    }


def template_from_dict(d: dict) -> StrategyTemplate:
    sides = {name: value for value, name in SIDE_NAMES.items()}
    specs = tuple(
        LegSpec(
            kind=Kind.parse(s["kind"]),
            side=sides[s["side"]] if isinstance(s["side"], str) else int(s["side"]),
            rule=StrikeRule(**s["rule"]),
            ratio=int(s.get("ratio", 1)),
        )
        for s in d["specs"]
    )
    rule = d.get("expiry_rule")
    return StrategyTemplate(
        d["key"], d["title"], specs, ExitRules(**d["exit"]), bool(d["defined_risk"]),
        d.get("family", "selling"), ExpiryRule(**rule) if rule else None,
    )


U, L = Kind.UPPER, Kind.LOWER
OPEN_RISK_EXIT = ExitRules(sl_multiple=0.5, target_fraction=0.5, time_exit_minutes=30)
DEFINED_RISK_EXIT = ExitRules(sl_multiple=1.0, target_fraction=0.5, time_exit_minutes=30)
SINGLE_EXIT = ExitRules(sl_multiple=1.0, target_fraction=0.6, time_exit_minutes=30)


def _template(key: str, title: str, specs: list[LegSpec], exit: ExitRules, defined: bool,
              family: str = "selling", expiry_rule: ExpiryRule | None = None) -> StrategyTemplate:
    return StrategyTemplate(key, title, tuple(specs), exit, defined, family, expiry_rule)


def make_single_leg(kind: Kind = L, delta: float = 0.15) -> StrategyTemplate:
    """Single-leg sell on either kind; `delta` is given as a magnitude."""
    signed = abs(delta) if kind is U else -abs(delta)
    key = "single_leg_sell" if kind is L else "single_leg_sell_upper"
    return _template(key, "Short put" if kind is L else "Short call", [LegSpec(kind, INVERSE, StrikeRule.by_delta(signed))],
                     SINGLE_EXIT, False)


LIBRARY: dict[str, StrategyTemplate] = {
    t.key: t
    for t in (
        _template(
            "short_straddle", "Short straddle",
            [LegSpec(U, INVERSE, StrikeRule.central()), LegSpec(L, INVERSE, StrikeRule.central())],
            OPEN_RISK_EXIT, False,
        ),
        _template(
            "short_strangle", "Short strangle",
            [LegSpec(U, INVERSE, StrikeRule.by_delta(0.20)), LegSpec(L, INVERSE, StrikeRule.by_delta(-0.20))],
            OPEN_RISK_EXIT, False,
        ),
        _template(
            "iron_condor", "Iron condor",
            [
                LegSpec(U, INVERSE, StrikeRule.by_delta(0.20)),
                LegSpec(U, DIRECT, StrikeRule.steps_from(0, 4)),
                LegSpec(L, INVERSE, StrikeRule.by_delta(-0.20)),
                LegSpec(L, DIRECT, StrikeRule.steps_from(2, -4)),
            ],
            DEFINED_RISK_EXIT, True,
        ),
        _template(
            "iron_butterfly", "Iron butterfly",
            [
                LegSpec(U, INVERSE, StrikeRule.central()),
                LegSpec(L, INVERSE, StrikeRule.central()),
                LegSpec(U, DIRECT, StrikeRule.steps_from(0, 6)),
                LegSpec(L, DIRECT, StrikeRule.steps_from(1, -6)),
            ],
            DEFINED_RISK_EXIT, True,
        ),
        _template(
            "bull_put_spread", "Bull put spread",
            [LegSpec(L, INVERSE, StrikeRule.by_delta(-0.30)), LegSpec(L, DIRECT, StrikeRule.steps_from(0, -4))],
            DEFINED_RISK_EXIT, True,
        ),
        _template(
            "bear_call_spread", "Bear call spread",
            [LegSpec(U, INVERSE, StrikeRule.by_delta(0.30)), LegSpec(U, DIRECT, StrikeRule.steps_from(0, 4))],
            DEFINED_RISK_EXIT, True,
        ),
        make_single_leg(L, 0.15),
    )
}


# Buying templates (step 19). Basic exit rules here mirror the buyer defaults of step 20:
# SL at 35 percent of the premium paid, target at 1R (R = the planned loss at SL).
BUYING_EXIT = ExitRules(sl_multiple=0.35, target_fraction=0.35, time_exit_minutes=30)
CARRY_RULE = ExpiryRule(holding="btst", hold_sessions=1, avoid_last_days=2)
ATM = STRIKE_STYLES["atm"]

BUYING_LIBRARY: dict[str, StrategyTemplate] = {
    t.key: t
    for t in (
        _template("long_call", "Long call",
                  [LegSpec(U, DIRECT, StrikeRule.by_delta(ATM))],
                  BUYING_EXIT, True, "buying", ExpiryRule("intraday")),
        _template("long_put", "Long put",
                  [LegSpec(L, DIRECT, StrikeRule.by_delta(-ATM))],
                  BUYING_EXIT, True, "buying", ExpiryRule("intraday")),
        _template("long_straddle", "Long straddle",
                  [LegSpec(U, DIRECT, StrikeRule.central()), LegSpec(L, DIRECT, StrikeRule.central())],
                  BUYING_EXIT, True, "buying", ExpiryRule("intraday")),
        _template("long_strangle", "Long strangle",
                  [LegSpec(U, DIRECT, StrikeRule.by_delta(0.30)), LegSpec(L, DIRECT, StrikeRule.by_delta(-0.30))],
                  BUYING_EXIT, True, "buying", ExpiryRule("intraday")),
    )
}

# The automatic trade generator and the backtests keep to these (the desk's original set); the strategies added
# below are for building, simulating and paper trading by hand.
CORE_KEYS: tuple[str, ...] = tuple(LIBRARY) + tuple(BUYING_LIBRARY)


def _more(key: str, title: str, specs: list[LegSpec], defined: bool, family: str) -> StrategyTemplate:
    if family == "buying":
        return _template(key, title, specs, BUYING_EXIT, defined, "buying", ExpiryRule("intraday"))
    return _template(key, title, specs, DEFINED_RISK_EXIT if defined else OPEN_RISK_EXIT, defined)


# More strategies from the Options Industry Council's list (optionseducation.org, "All strategies"): those that are
# index options on one expiry. Not here: calendar spreads (two expiries), and the stock strategies (covered call,
# protective put, collar, covered strangle, stock repair, cash-secured put and call, synthetic long put).
MORE_LIBRARY: dict[str, StrategyTemplate] = {
    t.key: t
    for t in (
        # selling: premium taken in
        _more("short_call", "Short call", [LegSpec(U, INVERSE, StrikeRule.by_delta(0.15))], False, "selling"),
        _more("short_call_butterfly", "Short call butterfly", [
            LegSpec(U, DIRECT, StrikeRule.central(), ratio=2),
            LegSpec(U, INVERSE, StrikeRule.steps_from(0, -4)),
            LegSpec(U, INVERSE, StrikeRule.steps_from(0, 4))], True, "selling"),
        _more("short_put_butterfly", "Short put butterfly", [
            LegSpec(L, DIRECT, StrikeRule.central(), ratio=2),
            LegSpec(L, INVERSE, StrikeRule.steps_from(0, 4)),
            LegSpec(L, INVERSE, StrikeRule.steps_from(0, -4))], True, "selling"),
        _more("short_ratio_call_spread", "Short ratio call spread", [
            LegSpec(U, DIRECT, StrikeRule.central()),
            LegSpec(U, INVERSE, StrikeRule.steps_from(0, 2), ratio=2)], False, "selling"),
        _more("short_ratio_put_spread", "Short ratio put spread", [
            LegSpec(L, DIRECT, StrikeRule.central()),
            LegSpec(L, INVERSE, StrikeRule.steps_from(0, -2), ratio=2)], False, "selling"),
        _more("synthetic_short", "Synthetic short futures", [
            LegSpec(U, INVERSE, StrikeRule.central()), LegSpec(L, DIRECT, StrikeRule.central())], False, "selling"),
        # buying: premium paid
        _more("bull_call_spread", "Bull call spread", [
            LegSpec(U, DIRECT, StrikeRule.central()), LegSpec(U, INVERSE, StrikeRule.steps_from(0, 4))], True, "buying"),
        _more("bear_put_spread", "Bear put spread", [
            LegSpec(L, DIRECT, StrikeRule.central()), LegSpec(L, INVERSE, StrikeRule.steps_from(0, -4))], True, "buying"),
        _more("double_bull_spread", "Double bull spread", [
            LegSpec(U, DIRECT, StrikeRule.central()), LegSpec(U, INVERSE, StrikeRule.steps_from(0, 4)),
            LegSpec(L, INVERSE, StrikeRule.central()), LegSpec(L, DIRECT, StrikeRule.steps_from(2, -4))], True, "buying"),
        _more("double_bear_spread", "Double bear spread", [
            LegSpec(L, DIRECT, StrikeRule.central()), LegSpec(L, INVERSE, StrikeRule.steps_from(0, -4)),
            LegSpec(U, INVERSE, StrikeRule.central()), LegSpec(U, DIRECT, StrikeRule.steps_from(2, 4))], True, "buying"),
        _more("call_ratio_backspread", "Long ratio call spread", [
            LegSpec(U, INVERSE, StrikeRule.central()),
            LegSpec(U, DIRECT, StrikeRule.steps_from(0, 2), ratio=2)], True, "buying"),
        _more("put_ratio_backspread", "Long ratio put spread", [
            LegSpec(L, INVERSE, StrikeRule.central()),
            LegSpec(L, DIRECT, StrikeRule.steps_from(0, -2), ratio=2)], True, "buying"),
        _more("synthetic_long", "Synthetic long futures", [
            LegSpec(U, DIRECT, StrikeRule.central()), LegSpec(L, INVERSE, StrikeRule.central())], False, "buying"),
        _more("long_call_butterfly", "Long call butterfly", [
            LegSpec(U, INVERSE, StrikeRule.central(), ratio=2),
            LegSpec(U, DIRECT, StrikeRule.steps_from(0, -4)),
            LegSpec(U, DIRECT, StrikeRule.steps_from(0, 4))], True, "buying"),
        _more("long_put_butterfly", "Long put butterfly", [
            LegSpec(L, INVERSE, StrikeRule.central(), ratio=2),
            LegSpec(L, DIRECT, StrikeRule.steps_from(0, 4)),
            LegSpec(L, DIRECT, StrikeRule.steps_from(0, -4))], True, "buying"),
        _more("long_call_condor", "Long call condor", [
            LegSpec(U, INVERSE, StrikeRule.by_steps(2)), LegSpec(U, INVERSE, StrikeRule.steps_from(0, -4)),
            LegSpec(U, DIRECT, StrikeRule.steps_from(1, -4)), LegSpec(U, DIRECT, StrikeRule.steps_from(0, 4))],
            True, "buying"),
        _more("long_put_condor", "Long put condor", [
            LegSpec(L, INVERSE, StrikeRule.by_steps(2)), LegSpec(L, INVERSE, StrikeRule.steps_from(0, 4)),
            LegSpec(L, DIRECT, StrikeRule.steps_from(1, 4)), LegSpec(L, DIRECT, StrikeRule.steps_from(0, -4))],
            True, "buying"),
        _more("long_iron_butterfly", "Long iron butterfly", [
            LegSpec(U, DIRECT, StrikeRule.central()), LegSpec(L, DIRECT, StrikeRule.central()),
            LegSpec(U, INVERSE, StrikeRule.steps_from(0, 6)), LegSpec(L, INVERSE, StrikeRule.steps_from(1, -6))],
            True, "buying"),
        _more("long_iron_condor", "Long iron condor", [
            LegSpec(U, DIRECT, StrikeRule.by_delta(0.20)), LegSpec(U, INVERSE, StrikeRule.steps_from(0, 4)),
            LegSpec(L, DIRECT, StrikeRule.by_delta(-0.20)), LegSpec(L, INVERSE, StrikeRule.steps_from(2, -4))],
            True, "buying"),
    )
}

# Still more, from Macroption's index of option strategies and Sensibull's ready-made strategies (Nifty options on
# one expiry). Strikes: Nifty steps of 50; "steps(n)" counts away from the central strike, out of the money for each
# kind (above for calls, below for puts); "steps_from(i, n)" counts from leg i, signed (+ up, - down).
_c, _st, _fr = StrikeRule.central, StrikeRule.by_steps, StrikeRule.steps_from


def _flip(specs: list[LegSpec]) -> list[LegSpec]:
    return [LegSpec(x.kind, -x.side, x.rule, x.ratio) for x in specs]


_BULL_CONDOR = [LegSpec(U, DIRECT, _st(5)), LegSpec(U, INVERSE, _fr(0, 4)), LegSpec(U, INVERSE, _fr(0, 8)),
                LegSpec(U, DIRECT, _fr(0, 12))]
_BEAR_CONDOR = [LegSpec(L, DIRECT, _st(5)), LegSpec(L, INVERSE, _fr(0, -4)), LegSpec(L, INVERSE, _fr(0, -8)),
                LegSpec(L, DIRECT, _fr(0, -12))]
_LONG_CALL_CONDOR = list(MORE_LIBRARY["long_call_condor"].specs)
_LONG_PUT_CONDOR = list(MORE_LIBRARY["long_put_condor"].specs)
_LONG_BOX = [LegSpec(U, DIRECT, _st(-2)), LegSpec(U, INVERSE, _fr(0, 4)), LegSpec(L, DIRECT, _fr(1, 0)),
             LegSpec(L, INVERSE, _fr(0, 0))]
_LONG_GUTS = [LegSpec(U, DIRECT, _st(-4)), LegSpec(L, DIRECT, _st(-4))]

EXTRA_LIBRARY: dict[str, StrategyTemplate] = {
    t.key: t
    for t in (
        # ladders (Macroption): one bought, two sold further out, or the reverse
        _more("bull_call_ladder", "Bull call ladder", [
            LegSpec(U, DIRECT, _c()), LegSpec(U, INVERSE, _fr(0, 4)), LegSpec(U, INVERSE, _fr(0, 8))], False, "buying"),
        _more("bear_call_ladder", "Bear call ladder", [
            LegSpec(U, INVERSE, _c()), LegSpec(U, DIRECT, _fr(0, 4)), LegSpec(U, DIRECT, _fr(0, 8))], True, "selling"),
        _more("bear_put_ladder", "Bear put ladder", [
            LegSpec(L, DIRECT, _c()), LegSpec(L, INVERSE, _fr(0, -4)), LegSpec(L, INVERSE, _fr(0, -8))], False, "buying"),
        _more("bull_put_ladder", "Bull put ladder", [
            LegSpec(L, INVERSE, _c()), LegSpec(L, DIRECT, _fr(0, -4)), LegSpec(L, DIRECT, _fr(0, -8))], True, "selling"),
        # boxes: a bull call spread and a bear put spread on the same two strikes; worth the strike gap at expiry
        _more("long_box", "Long box spread", _LONG_BOX, True, "buying"),
        _more("short_box", "Short box spread", _flip(_LONG_BOX), True, "selling"),
        # condors sold: paid for a move out of the range
        _more("short_call_condor", "Short call condor", _flip(_LONG_CALL_CONDOR), True, "selling"),
        _more("short_put_condor", "Short put condor", _flip(_LONG_PUT_CONDOR), True, "selling"),
        # guts: an in-the-money call and put
        _more("long_guts", "Long guts", _LONG_GUTS, True, "buying"),
        _more("short_guts", "Short guts", _flip(_LONG_GUTS), False, "selling"),
        # combos (Sensibull: range forward, risk reversal)
        _more("range_forward", "Range forward (long combo)", [
            LegSpec(U, DIRECT, _st(5)), LegSpec(L, INVERSE, _st(5))], False, "buying"),
        _more("risk_reversal", "Risk reversal (short combo)", [
            LegSpec(U, INVERSE, _st(5)), LegSpec(L, DIRECT, _st(5))], False, "selling"),
        # strap and strip: a straddle leaning one way
        _more("strap", "Strap", [LegSpec(U, DIRECT, _c(), ratio=2), LegSpec(L, DIRECT, _c())], True, "buying"),
        _more("strip", "Strip", [LegSpec(L, DIRECT, _c(), ratio=2), LegSpec(U, DIRECT, _c())], True, "buying"),
        # Sensibull's directional condors and butterflies, set about 1% out of the money
        _more("bull_condor", "Bull condor", _BULL_CONDOR, True, "buying"),
        _more("bear_condor", "Bear condor", _BEAR_CONDOR, True, "buying"),
        _more("bull_butterfly", "Bull butterfly", [
            LegSpec(U, DIRECT, _st(5)), LegSpec(U, INVERSE, _fr(0, 4), ratio=2), LegSpec(U, DIRECT, _fr(0, 8))],
            True, "buying"),
        _more("bear_butterfly", "Bear butterfly", [
            LegSpec(L, DIRECT, _st(5)), LegSpec(L, INVERSE, _fr(0, -4), ratio=2), LegSpec(L, DIRECT, _fr(0, -8))],
            True, "buying"),
        _more("double_plateau", "Double plateau", _BULL_CONDOR + [
            LegSpec(L, DIRECT, _st(5)), LegSpec(L, INVERSE, _fr(4, -4)), LegSpec(L, INVERSE, _fr(4, -8)),
            LegSpec(L, DIRECT, _fr(4, -12))], True, "buying"),
        _more("batman", "Batman", [
            LegSpec(U, DIRECT, _st(5)), LegSpec(U, INVERSE, _fr(0, 1), ratio=2),
            LegSpec(L, DIRECT, _st(5)), LegSpec(L, INVERSE, _fr(2, -1), ratio=2)], False, "selling"),
        # lizards: no risk on one side when the premium taken covers the call (or put) spread
        _more("jade_lizard", "Jade lizard", [
            LegSpec(L, INVERSE, _st(5)), LegSpec(U, INVERSE, _st(10)), LegSpec(U, DIRECT, _fr(1, 4))], False, "selling"),
        _more("reverse_jade_lizard", "Reverse jade lizard", [
            LegSpec(U, INVERSE, _st(5)), LegSpec(L, INVERSE, _st(10)), LegSpec(L, DIRECT, _fr(1, -4))], False, "selling"),
        _more("big_lizard", "Big lizard", [
            LegSpec(U, INVERSE, _c()), LegSpec(L, INVERSE, _c()), LegSpec(U, DIRECT, _fr(0, 8))], False, "selling"),
        # broken-wing butterflies: one wing twice as wide
        _more("call_broken_wing_butterfly", "Broken-wing call butterfly", [
            LegSpec(U, DIRECT, _c()), LegSpec(U, INVERSE, _fr(0, 4), ratio=2), LegSpec(U, DIRECT, _fr(0, 12))],
            True, "buying"),
        _more("put_broken_wing_butterfly", "Broken-wing put butterfly", [
            LegSpec(L, DIRECT, _c()), LegSpec(L, INVERSE, _fr(0, -4), ratio=2), LegSpec(L, DIRECT, _fr(0, -12))],
            True, "buying"),
        # Christmas trees: buy 1, skip a strike, sell 3, buy 2
        _more("call_christmas_tree", "Call Christmas tree", [
            LegSpec(U, DIRECT, _c()), LegSpec(U, INVERSE, _fr(0, 4), ratio=3), LegSpec(U, DIRECT, _fr(0, 6), ratio=2)],
            True, "buying"),
        _more("put_christmas_tree", "Put Christmas tree", [
            LegSpec(L, DIRECT, _c()), LegSpec(L, INVERSE, _fr(0, -4), ratio=3), LegSpec(L, DIRECT, _fr(0, -6), ratio=2)],
            True, "buying"),
        # seagulls: a debit spread paid for by selling the other side
        _more("bull_seagull", "Seagull (bullish)", [
            LegSpec(U, DIRECT, _c()), LegSpec(U, INVERSE, _fr(0, 4)), LegSpec(L, INVERSE, _st(4))], False, "buying"),
        _more("bear_seagull", "Seagull (bearish)", [
            LegSpec(L, DIRECT, _c()), LegSpec(L, INVERSE, _fr(0, -4)), LegSpec(U, INVERSE, _st(4))], False, "buying"),
        # ZEBRA: two in-the-money options bought, one at the money sold: moves like the index, little time value
        _more("call_zebra", "Call ZEBRA", [LegSpec(U, DIRECT, _st(-5), ratio=2), LegSpec(U, INVERSE, _c())],
              True, "buying"),
        _more("put_zebra", "Put ZEBRA", [LegSpec(L, DIRECT, _st(-5), ratio=2), LegSpec(L, INVERSE, _c())],
              True, "buying"),
    )
}

FULL_LIBRARY: dict[str, StrategyTemplate] = {**LIBRARY, **BUYING_LIBRARY, **MORE_LIBRARY, **EXTRA_LIBRARY}

# What each strategy is for, for the strategy picker on the page: the outlook it suits and one line on it.
OUTLOOKS = ("neutral", "bullish", "bearish", "volatile")
STRATEGY_INFO: dict[str, tuple[str, str]] = {
    "short_straddle": ("neutral", "Sell the at-the-money call and put: the most premium, profits if Nifty stays put."),
    "short_strangle": ("neutral", "Sell an out-of-the-money call and put: a wider range than the straddle."),
    "iron_condor": ("neutral", "A short strangle with bought wings: the range trade with the risk capped."),
    "iron_butterfly": ("neutral", "A short straddle with bought wings: the most premium with the risk capped."),
    "bull_put_spread": ("bullish", "Sell a put and buy a lower one: paid if Nifty holds above the short put."),
    "bear_call_spread": ("bearish", "Sell a call and buy a higher one: paid if Nifty stays below the short call."),
    "single_leg_sell": ("bullish", "Sell one out-of-the-money put (a naked put): paid if Nifty does not fall far."),
    "short_call": ("bearish", "Sell one out-of-the-money call (a naked call): paid if Nifty does not rise far."),
    "short_call_butterfly": ("volatile", "Sell the outer calls, buy two at the money: paid for a move out of the wings."),
    "short_put_butterfly": ("volatile", "Sell the outer puts, buy two at the money: paid for a move out of the wings."),
    "short_ratio_call_spread": ("neutral", "Buy one call, sell two higher: paid if Nifty stays steady or IV falls; "
                                          "a sharp rise is the risk."),
    "short_ratio_put_spread": ("neutral", "Buy one put, sell two lower: paid if Nifty stays steady or IV falls; "
                                         "a sharp fall is the risk."),
    "synthetic_short": ("bearish", "Sell the call, buy the put at one strike: moves like a short future."),
    "long_call": ("bullish", "Buy a call: gains as Nifty rises, the most you lose is what you paid."),
    "long_put": ("bearish", "Buy a put: gains as Nifty falls, the most you lose is what you paid."),
    "long_straddle": ("volatile", "Buy the at-the-money call and put: gains from a big move either way."),
    "long_strangle": ("volatile", "Buy an out-of-the-money call and put: cheaper, needs a bigger move."),
    "bull_call_spread": ("bullish", "Buy a call, sell a higher one: a cheaper bet on a rise, gain capped."),
    "bear_put_spread": ("bearish", "Buy a put, sell a lower one: a cheaper bet on a fall, gain capped."),
    "double_bull_spread": ("bullish", "A bull call spread and a bull put spread together: a stronger bet on a rise."),
    "double_bear_spread": ("bearish", "A bear put spread and a bear call spread together: a stronger bet on a fall."),
    "call_ratio_backspread": ("bullish", "Sell one call, buy two higher: low cost, unlimited gain on a sharp rise."),
    "put_ratio_backspread": ("bearish", "Sell one put, buy two lower: low cost, large gain on a sharp fall."),
    "synthetic_long": ("bullish", "Buy the call, sell the put at one strike: moves like a long future."),
    "long_call_butterfly": ("neutral", "Buy the outer calls, sell two at the money: a cheap bet that Nifty ends "
                                       "near the middle."),
    "long_put_butterfly": ("neutral", "Buy the outer puts, sell two at the money: a cheap bet that Nifty ends "
                                      "near the middle."),
    "long_call_condor": ("neutral", "Calls bought outside, sold inside: paid if Nifty ends between the short strikes."),
    "long_put_condor": ("neutral", "Puts bought outside, sold inside: paid if Nifty ends between the short strikes."),
    "long_iron_butterfly": ("volatile", "Buy the at-the-money call and put, sell wings: a move either way, risk "
                                        "and gain capped."),
    "long_iron_condor": ("volatile", "Buy an out-of-the-money strangle, sell wings: a move out of the range, capped."),
    "bull_call_ladder": ("bullish", "A bull call spread with one more call sold above: cheaper, but a big rally "
                                    "loses without limit."),
    "bear_call_ladder": ("volatile", "Sell the at-the-money call, buy two above: a credit that also pays on a big "
                                     "rally."),
    "bear_put_ladder": ("bearish", "A bear put spread with one more put sold below: cheaper, but a crash loses "
                                   "heavily."),
    "bull_put_ladder": ("volatile", "Sell the at-the-money put, buy two below: a credit that also pays on a big fall."),
    "long_box": ("neutral", "A bull call spread plus a bear put spread on the same strikes: worth the strike gap at "
                            "expiry, whatever Nifty does."),
    "short_box": ("neutral", "The box sold: cash now, the strike gap paid back at expiry. A rate trade, not a view."),
    "short_call_condor": ("volatile", "Calls sold outside, bought inside: paid if Nifty leaves the range either way."),
    "short_put_condor": ("volatile", "Puts sold outside, bought inside: paid if Nifty leaves the range either way."),
    "long_guts": ("volatile", "Buy an in-the-money call and put: a straddle's shape, bought with in-the-money "
                              "options."),
    "short_guts": ("neutral", "Sell an in-the-money call and put: a big credit that keeps a little if Nifty stays "
                              "between the strikes."),
    "range_forward": ("bullish", "Buy an out-of-the-money call, sell an out-of-the-money put: like long futures "
                                 "outside the range, almost free."),
    "risk_reversal": ("bearish", "Buy an out-of-the-money put, sell an out-of-the-money call: like short futures "
                                 "outside the range, almost free."),
    "strap": ("volatile", "Two calls and a put at the money: a big move either way, a rally pays double."),
    "strip": ("volatile", "Two puts and a call at the money: a big move either way, a fall pays double."),
    "bull_condor": ("bullish", "A call condor set above the market: a cheap bet that Nifty rises into a range."),
    "bear_condor": ("bearish", "A put condor set below the market: a cheap bet that Nifty falls into a range."),
    "bull_butterfly": ("bullish", "A call butterfly set above the market: a cheap bet that Nifty rises to the "
                                  "middle strike."),
    "bear_butterfly": ("bearish", "A put butterfly set below the market: a cheap bet that Nifty falls to the "
                                  "middle strike."),
    "double_plateau": ("volatile", "A bull condor and a bear condor together: paid if Nifty moves into either "
                                   "range."),
    "batman": ("neutral", "Two call ratio spreads and two put ratio spreads: two peaks either side of the "
                          "market; open risk far out."),
    "jade_lizard": ("bullish", "A short put plus a short call spread: no risk above when the credit covers the "
                               "call spread."),
    "reverse_jade_lizard": ("bearish", "A short call plus a short put spread: no risk below when the credit covers "
                                       "the put spread."),
    "big_lizard": ("neutral", "A short straddle with a call bought above: a big credit with the rally risk capped."),
    "call_broken_wing_butterfly": ("bullish", "A call butterfly with the upper wing twice as wide: little or no cost, "
                                              "risk only above."),
    "put_broken_wing_butterfly": ("bearish", "A put butterfly with the lower wing twice as wide: little or no cost, "
                                             "risk only below."),
    "call_christmas_tree": ("bullish", "Buy one call, sell three higher, buy two higher still: a cheap bet on a "
                                       "moderate rise."),
    "put_christmas_tree": ("bearish", "Buy one put, sell three lower, buy two lower still: a cheap bet on a "
                                      "moderate fall."),
    "bull_seagull": ("bullish", "A bull call spread paid for by selling a put: little cost, risk if Nifty falls."),
    "bear_seagull": ("bearish", "A bear put spread paid for by selling a call: little cost, risk if Nifty rises."),
    "call_zebra": ("bullish", "Buy two in-the-money calls, sell one at the money: moves like long futures above, "
                              "the loss capped below."),
    "put_zebra": ("bearish", "Buy two in-the-money puts, sell one at the money: moves like short futures below, "
                             "the loss capped above."),
}


def with_strike_style(template: StrategyTemplate, style: str) -> StrategyTemplate:
    """Same template with every delta rule set to the ATM, ITM or OTM magnitude."""
    if style not in STRIKE_STYLES:
        raise ValueError(f"style must be one of {tuple(STRIKE_STYLES)}")
    aim = STRIKE_STYLES[style]
    specs = tuple(
        LegSpec(s.kind, s.side, StrikeRule("delta", aim if s.rule.value >= 0 else -aim), s.ratio)
        if s.rule.mode == "delta" else s
        for s in template.specs
    )
    return StrategyTemplate(template.key, template.title, specs, template.exit, template.defined_risk,
                            template.family, template.expiry_rule)


def with_holding(template: StrategyTemplate, holding: str, hold_sessions: int | None = None) -> StrategyTemplate:
    """Same template with a expiry rule for intraday, BTST or swing holding."""
    sessions = hold_sessions if hold_sessions is not None else {"intraday": 0, "btst": 1, "swing": 3}[holding]
    rule = ExpiryRule(holding, sessions, 2)
    return StrategyTemplate(template.key, template.title, template.specs, template.exit, template.defined_risk,
                            template.family, rule)


def pick_expiry(priced, rule: ExpiryRule | None) -> date | None:
    """Expiry for a holding type: nearest live for intraday; for carry trades the nearest that leaves
    `avoid_last_days` after the planned hold (falls back to the furthest available)."""
    live = [h for h in priced.expiries() if priced.taus[h] > 0]
    if not live:
        return None
    if rule is None or rule.holding == "intraday":
        return live[0]
    need_days = rule.hold_sessions + rule.avoid_last_days
    for h in live:
        if priced.taus[h] * 365.0 >= need_days:
            return h
    return live[-1]


# --------------------------------------------------------------------------------------------
# Built strategies
# --------------------------------------------------------------------------------------------


@dataclass
class Leg:
    kind: Kind
    strike: float
    expiry: date
    side: int
    units: int
    entry: float          # value per option at entry
    entry_iv: float = math.nan

    def to_dict(self) -> dict:
        return {
            "kind": self.kind.value,
            "strike": self.strike,
            "expiry": self.expiry.isoformat(),
            "side": SIDE_NAMES[self.side],
            "units": self.units,
            "entry": self.entry,
            "entry_iv": self.entry_iv,
        }


@dataclass
class StrategyBuild:
    key: str
    title: str
    legs: list[Leg]
    multiple: int
    exit: ExitRules
    defined_risk: bool
    spot_at_build: float
    futures_at_build: float
    built_at: datetime | None = None

    @property
    def expiry(self) -> date:
        expiries = {c.expiry for c in self.legs}
        if len(expiries) != 1:
            raise ValueError("this needs all legs on one expiry")
        return expiries.pop()

    def net_premium(self) -> float:
        """Premium taken in (positive) or paid (negative) at entry, in currency."""
        return sum(-c.side * c.units * self.multiple * c.entry for c in self.legs)

    def to_dict(self) -> dict:
        return {
            "key": self.key,
            "title": self.title,
            "multiple": self.multiple,
            "defined_risk": self.defined_risk,
            "spot_at_build": self.spot_at_build,
            "futures_at_build": self.futures_at_build,
            "built_at": self.built_at.isoformat() if self.built_at else None,
            "exit": asdict(self.exit),
            "legs": [c.to_dict() for c in self.legs],
        }


def _snap(strikes: list[float], value: float) -> float:
    if not strikes:
        raise ValueError("no quoted strikes for this kind and expiry")
    return min(strikes, key=lambda n: (abs(n - value), n))


def resolve_strike(spec: LegSpec, priced: PricedChain, expiry: date, resolved: list[float],
                 cfg: Settings = DEFAULT, levels: dict[str, float] | None = None) -> float:
    rule, kind = spec.rule, spec.kind
    strikes = [p.strike for p in priced.rows_of(expiry, kind) if finite(p.market_value) and p.market_value > 0]
    fwd = priced.futures[expiry]
    step = priced.frame.strike_step(expiry, cfg.strike_step)
    direction = 1.0 if kind is Kind.UPPER else -1.0
    if rule.mode == "central":
        return _snap(strikes, fwd)
    if rule.mode == "delta":
        row = priced.nearest_delta(expiry, kind, rule.value)
        if row is None:
            raise ValueError("no Greeks available to place a strike by delta")
        return row.strike
    if rule.mode == "distance_points":
        return _snap(strikes, fwd + direction * rule.value)
    if rule.mode == "distance_pct":
        return _snap(strikes, fwd * (1.0 + direction * rule.value))
    if rule.mode == "steps":
        return _snap(strikes, _snap(strikes, fwd) + direction * rule.value * step)
    if rule.mode == "steps_from":
        if rule.base is None or not 0 <= rule.base < len(resolved):
            raise ValueError("steps_from must point at an earlier leg")
        return _snap(strikes, resolved[rule.base] + rule.value * step)
    levels = levels or density_levels(priced.frame, expiry)
    level_strike = levels.get(rule.level, math.nan)
    if not finite(level_strike):
        raise ValueError(f"chain level {rule.level} not available")
    return _snap(strikes, level_strike + rule.value * step)


def _fill_price(row: ChainRow, side: int, fill: str) -> float:
    if fill == "mid":
        value = row.mid()
    elif fill == "ltp":
        value = row.ltp
    elif fill == "touch":
        value = row.bid if side == INVERSE else row.ask
        if not (finite(value) and value > 0):
            value = row.mid()
    else:
        raise ValueError(f"fill must be one of {FILLS}")
    if not (finite(value) and value > 0):
        raise ValueError(f"no usable price at strike {row.strike:g}")
    return float(value)


def _check_distinct(legs: list[Leg]) -> None:
    seen: dict[tuple[Kind, float], int] = {}
    for c in legs:
        key = (c.kind, c.strike)
        if key in seen and seen[key] != c.side:
            raise ValueError(f"legs collapse onto strike {c.strike:g}; widen the steps")
        seen[key] = c.side


def build(template: StrategyTemplate, priced: PricedChain, expiry: date | None = None, units: int = 1,
          multiple: int | None = None, fill: str = "mid", cfg: Settings = DEFAULT) -> StrategyBuild:
    """Place a template on a priced chain: resolve strikes, take entry prices and LUs."""
    if units < 1:
        raise ValueError("units must be at least 1")
    expiry = expiry or priced.nearest_expiry()
    if expiry is None or expiry not in priced.rows:
        raise ValueError("no live expiry in the priced chain")
    levels = density_levels(priced.frame, expiry) if any(s.rule.mode == "chain_level" for s in template.specs) else None
    resolved: list[float] = []
    legs: list[Leg] = []
    for spec in template.specs:
        strike = resolve_strike(spec, priced, expiry, resolved, cfg, levels)
        p = priced.row(expiry, strike, spec.kind)
        price = _fill_price(p.row, spec.side, fill)
        iv = p.iv if finite(p.iv) else p.curve_iv
        legs.append(Leg(spec.kind, strike, expiry, spec.side, units * spec.ratio, price, iv))
        resolved.append(strike)
    _check_distinct(legs)
    return StrategyBuild(
        key=template.key,
        title=template.title,
        legs=legs,
        multiple=multiple or cfg.unit_multiple,
        exit=template.exit,
        defined_risk=template.defined_risk,
        spot_at_build=priced.frame.spot,
        futures_at_build=priced.futures[expiry],
        built_at=priced.now,
    )


# --------------------------------------------------------------------------------------------
# Payoffs
# --------------------------------------------------------------------------------------------


def payoff_at_expiry(b: StrategyBuild, prices) -> np.ndarray:
    """P and L at expiry for each spot price in `prices`."""
    s = np.asarray(prices, dtype=float)
    total = np.zeros_like(s)
    for c in b.legs:
        value = np.maximum(s - c.strike, 0.0) if c.kind is Kind.UPPER else np.maximum(c.strike - s, 0.0)
        total += c.side * c.units * b.multiple * (value - c.entry)
    return total


def _leg_iv(c: Leg, iv_for, iv_shift: float, floor: float) -> float:
    base = iv_for(c) if iv_for is not None else c.entry_iv
    if not finite(base):
        base = c.entry_iv
    return max(base + iv_shift, floor)


def payoff_today(b: StrategyBuild, prices, tau: float, rate: float, iv_for=None, iv_shift: float = 0.0,
                  futures_ratio: float | None = None, iv_floor: float = 1e-4, days_ahead: float = 0.0,
                  year_days: float = 365.0) -> np.ndarray:
    """P and L as the spot moves, revalued with the Black-76 model, now or `days_ahead` later.

    iv_for: optional function(leg) -> IV (defaults to each leg's entry IV).
    futures_ratio: futures / spot; defaults to the ratio at build time.
    """
    ratio = futures_ratio or (b.futures_at_build / b.spot_at_build)
    tau = max(tau - days_ahead / year_days, 0.0)
    s = np.asarray(prices, dtype=float)
    total = np.zeros_like(s)
    for c in b.legs:
        iv = _leg_iv(c, iv_for, iv_shift, iv_floor)
        qty = c.side * c.units * b.multiple
        if s.size <= 4:
            values = np.array([black_76_value(x * ratio, c.strike, tau, iv, rate, c.kind) for x in s])
        else:
            values = black_76_value_array(s * ratio, c.strike, tau, iv, rate, c.kind)
        total += qty * (values - c.entry)
    return total


def payoff_after(b: StrategyBuild, prices, days: float, tau: float, rate: float, iv_for=None,
                  futures_ratio: float | None = None, year_days: float = 365.0) -> np.ndarray:
    """Payoff curve after holding `days` calendar days (spot moves, IV unchanged)."""
    return payoff_today(b, prices, tau, rate, iv_for, futures_ratio=futures_ratio, days_ahead=days,
                         year_days=year_days)


def side_of(b: StrategyBuild) -> str:
    """"selling" when the structure takes in premium, "buying" when it pays premium."""
    return "selling" if b.net_premium() > 0 else "buying"


def is_plain_buy(b: StrategyBuild) -> bool:
    return all(c.side == DIRECT for c in b.legs)


def cost_estimate(b: StrategyBuild, costs: CostModel | None = None) -> dict:
    """Premium paid plus round-trip brokerage, taxes and slippage."""
    costs = costs or CostModel()
    paid = max(-b.net_premium(), 0.0)
    trip = costs.round_trip(b.legs, b.multiple)
    return {"premium_paid": paid, "round_trip_costs": trip, "total": paid + trip}


def _right_slope(b: StrategyBuild) -> float:
    return float(sum(c.side * c.units * b.multiple for c in b.legs if c.kind is Kind.UPPER))


def extremes(b: StrategyBuild) -> tuple[float, float]:
    """(maximum profit, maximum loss) at expiry; +inf / -inf when unbounded."""
    _ = b.expiry
    points = [0.0] + sorted({c.strike for c in b.legs})
    values = payoff_at_expiry(b, points)
    slope = _right_slope(b)
    max_profit = math.inf if slope > 0 else float(values.max())
    max_loss = -math.inf if slope < 0 else float(values.min())
    return max_profit, max_loss


def breakevens(b: StrategyBuild) -> list[float]:
    """Spot prices where the payoff at expiry crosses zero."""
    _ = b.expiry
    points = [0.0] + sorted({c.strike for c in b.legs})
    values = payoff_at_expiry(b, points)
    roots: list[float] = []
    for (x0, v0), (x1, v1) in zip(zip(points, values), zip(points[1:], values[1:])):
        if v0 == 0.0 and x0 > 0.0:
            roots.append(x0)
        elif v0 * v1 < 0.0:
            roots.append(x0 + (x1 - x0) * (-v0) / (v1 - v0))
    last_x, last_v = points[-1], float(values[-1])
    slope = _right_slope(b)
    if last_v == 0.0:
        roots.append(last_x)
    elif slope != 0.0 and last_v * slope < 0.0:
        roots.append(last_x - last_v / slope)
    out: list[float] = []
    for r in roots:
        if not out or abs(r - out[-1]) > 1e-9:
            out.append(round(r, 6))
    return out


def net_greeks(b: StrategyBuild, futures: float, tau: float, rate: float, iv_for=None,
                      year_days: float = 365.0) -> Greeks:
    """Position Greeks in currency (delta against the futures)."""
    total = Greeks()
    for c in b.legs:
        iv = _leg_iv(c, iv_for, 0.0, 1e-4)
        one = black_76_greeks(futures, c.strike, tau, iv, rate, c.kind, year_days)
        total = total + one.scaled(c.side * c.units * b.multiple)
    return total


@dataclass
class ExitLevels:
    sl_gd: float       # exit when P and L falls to this level
    target_gd: float        # exit when P and L rises to this level
    time_exit: datetime


def exit_levels(b: StrategyBuild, cfg: Settings = DEFAULT) -> ExitLevels:
    premium = abs(b.net_premium())
    max_profit, max_loss = extremes(b)
    sl = -b.exit.sl_multiple * premium
    if finite(max_loss):
        sl = max(sl, max_loss)  # never beyond the structure's own maximum loss
    target = b.exit.target_fraction * (max_profit if finite(max_profit) else premium)
    when = session_bounds(b.expiry, cfg)[1] - timedelta(minutes=b.exit.time_exit_minutes)
    return ExitLevels(sl, target, when)


@dataclass
class MarginEstimate:
    scan_loss: float
    exposure: float
    total: float
    worst_move_pct: float
    worst_iv_shift: float
    gross_exposure: float = 0.0
    buy_premium: float = 0.0
    broker_total: float = 0.0


def margin_estimate(b: StrategyBuild, spot: float, tau: float, rate: float, cfg: Settings = DEFAULT,
                      iv_for=None) -> MarginEstimate:
    """Scenario-scan estimate of the margin a strategy ties up.

    Revalues the position one day ahead over spot moves of 0, 1/3, 2/3 and 3/3 of
    cfg.scan_move_pct (both directions, each with IV up and down by cfg.scan_iv_shift), plus two
    extreme moves at a reduced weight.

    * `total` = scan_loss + net-issued exposure (internal risk scan).
    * `broker_total` = scan_loss + gross short exposure (NSE 2% ELM on all short legs, not
      netted by OTM long hedges) + long option premium outlay, matching Groww/NSE peak margin.
    """
    if is_plain_buy(b):  # plain buying ties up no margin: the cost is the premium paid
        return MarginEstimate(0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0)
    base = float(payoff_today(b, [spot], tau, rate, iv_for, iv_floor=cfg.iv_floor)[0])
    later = max(tau - 1.0 / cfg.year_days, 0.0)
    scenarios: list[tuple[float, float, float]] = []
    for frac in (0.0, 1 / 3, -1 / 3, 2 / 3, -2 / 3, 1.0, -1.0):
        for shift in (cfg.scan_iv_shift, -cfg.scan_iv_shift):
            scenarios.append((frac * cfg.scan_move_pct, shift, 1.0))
    for frac in (cfg.extreme_move_multiple, -cfg.extreme_move_multiple):
        scenarios.append((frac * cfg.scan_move_pct, 0.0, cfg.extreme_weight))
    worst, worst_move, worst_shift = 0.0, 0.0, 0.0
    moves = np.array([m for m, _, _ in scenarios]); shifts = np.array([sh for _, sh, _ in scenarios])
    weights = np.array([w for _, _, w in scenarios])
    ratio = b.futures_at_build / b.spot_at_build
    values = np.zeros(len(scenarios))
    for c in b.legs:
        base_iv = iv_for(c) if iv_for is not None else c.entry_iv
        if not finite(base_iv):
            base_iv = c.entry_iv
        ivs = np.maximum(base_iv + shifts, cfg.iv_floor)
        v = black_76_value_array(spot * (1.0 + moves) * ratio, c.strike, later, ivs, rate, c.kind)
        values += c.side * c.units * b.multiple * (v - c.entry)
    losses = (base - values) * weights
    for (move, shift, _), loss in zip(scenarios, losses):
        if loss > worst:
            worst, worst_move, worst_shift = float(loss), move, shift
    net_issued = 0
    total_issued = 0
    for kind in (Kind.UPPER, Kind.LOWER):
        issued = sum(c.units for c in b.legs if c.kind is kind and c.side == INVERSE)
        held = sum(c.units for c in b.legs if c.kind is kind and c.side == DIRECT)
        net_issued += max(issued - held, 0)
        total_issued += issued
    exposure = cfg.exposure_pct * spot * b.multiple * net_issued
    gross_exposure = cfg.exposure_pct * spot * b.multiple * total_issued
    buy_premium = sum(c.units * b.multiple * c.entry for c in b.legs if c.side == DIRECT)
    broker_total = worst + gross_exposure + buy_premium
    return MarginEstimate(
        worst, exposure, worst + exposure, worst_move * 100.0, worst_shift,
        gross_exposure=gross_exposure, buy_premium=buy_premium, broker_total=broker_total,
    )


def describe(b: StrategyBuild, priced: PricedChain, cfg: Settings = DEFAULT) -> dict:
    """Everything the simulator and evaluator need about one built strategy, at current market state."""
    expiry = b.expiry
    tau = priced.taus[expiry]
    fwd = priced.futures[expiry]
    spot = priced.frame.spot

    def iv_now(c: Leg) -> float:
        current = priced.current_iv(c.expiry, c.strike, c.kind)
        return current if finite(current) else c.entry_iv

    max_profit, max_loss = extremes(b)
    levels = exit_levels(b, cfg)
    margin = margin_estimate(b, spot, tau, priced.rate, cfg, iv_now)
    costs = CostModel.from_settings(cfg)
    estimate = cost_estimate(b, costs)
    gd_now = float(payoff_today(b, [spot], tau, priced.rate, iv_now, futures_ratio=fwd / spot)[0])
    return {
        "key": b.key,
        "title": b.title,
        "expiry": expiry.isoformat(),
        "defined_risk": b.defined_risk,
        "legs": [c.to_dict() for c in b.legs],
        "net_premium": b.net_premium(),
        "max_profit": max_profit,
        "max_loss": max_loss,
        "breakevens": breakevens(b),
        "margin": asdict(margin),
        "exit": {
            "sl_gd": levels.sl_gd,
            "target_gd": levels.target_gd,
            "time_exit": levels.time_exit.isoformat(),
        },
        "net_greeks": asdict(net_greeks(b, fwd, tau, priced.rate, iv_now, cfg.year_days)),
        "gd_now": gd_now,
        "side": side_of(b),
        "cost_estimate": estimate,
        "max_loss_with_costs": max_loss - estimate["round_trip_costs"] if finite(max_loss) else max_loss,
    }
