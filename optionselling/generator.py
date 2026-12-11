"""Step 16: trade generator.

Generates candidate trades (strategy, strikes, size) from the selling and the buying library, scores each
with the entry evaluator (step 11), filters them by the hard rules and the capital, ranks them and
proposes the best with its reasons.

Candidates: every template of the chosen sides with its delta strikes set ATM, ITM or OTM,
and buyers both intraday and carried (BTST). Builds that land on the same strikes are kept once.

Size:
* selling, "volatility": units so the planned loss (the SL or the evaluator's tail loss, whichever is
  larger, so it follows recent volatility) stays within `risk_fraction` of the capital;
* selling, "fixed_fraction": units so the margin stays within `capital_fraction` of the capital;
* buying: by the premium at risk through the step 24 risk book (per-trade risk cap, cut after a losing streak).

Ranking: trades the evaluator would take, by tanh of its edge (expected value per unit of tail loss) plus
the picker's (step 12) fit for the strategy against its score for no trade. When nothing clears
`min_score` the proposal is no trade.

Stages:
* A, "proposals": the generator proposes and you decide (place one from the desk).
* B, "paper": the PaperTrader places the top proposal in the simulator on its own.
* C (small live size with your approval for each order) is not built here.

Safety in the paper: kill switch (exits every open trade and starts none until resumed), daily
loss limit (realized plus open P and L; open trades are exited and no new trade starts that day), maximum
open trades, and every decision in the simulator journal (and the SQLite when one is attached).

Done when: months of paper trading show results consistent with the backtests. `consistency`
compares a paper record with a backtest of the same rules over the same snapshots;
`paper_report` reads the paper trades from the SQLite for that, and `desk_paper_study` drives the
desk's own paper over a synthetic market to check the whole path.
"""
from __future__ import annotations

import math
from dataclasses import asdict, dataclass, field, replace
from datetime import date, datetime, time, timedelta

import numpy as np

from .clock import is_operating_day, localize
from .config import DEFAULT, Settings
from .evaluator import EvaluatorSettings, HardRules, evaluate_entry
from .picker import NO_TRADE, PickerRules, _regime_from, pick, sessions_to_expiry
from .buyer import LimitBreach, BuyerExitRules, RiskBook, RiskLimits, trade_metrics
from .strategies import CORE_KEYS, FULL_LIBRARY, STRIKE_STYLES, build, pick_expiry, with_holding, with_strike_style
from .volatility import GJRGARCHForecaster, BaselineForecaster, rule_regime

SIDES = ("selling", "buying")
STAGES = ("proposals", "paper")
SIZINGS = ("volatility", "fixed_fraction")
AS_BUILT = "as built"
JOURNAL_ACTION = "generator"


@dataclass(frozen=True)
class GeneratorRules:
    sides: tuple = SIDES
    keys: tuple | None = None                 # limit the templates (None: every template of each side)
    strike_styles: tuple = tuple(STRIKE_STYLES)   # ATM, ITM, OTM
    buying_holding_types: tuple = ("intraday", "btst")
    sizing: str = "volatility"               # selling: volatility | fixed_fraction
    risk_fraction: float = 0.01               # selling by volatility: planned loss per trade over the capital
    capital_fraction: float = 0.05            # selling by fixed fraction: margin per trade over the capital
    max_units: int = 10
    fill: str = "touch"                       # entry prices for the builds
    paths: int = 400
    picker_weight: float = 0.5
    use_picker: bool = True
    min_score: float = 0.0
    warmup: int = 20                          # completed sessions needed before proposing
    regime_source: str = "rules"               # rules | model
    model_bars: int = 60
    regime_refit_every: int = 40
    refit_every: int = 20

    def __post_init__(self) -> None:
        if not self.sides or any(s not in SIDES for s in self.sides):
            raise ValueError(f"sides must be taken from {SIDES}")
        if self.sizing not in SIZINGS:
            raise ValueError(f"sizing must be one of {SIZINGS}")
        if any(s not in STRIKE_STYLES for s in self.strike_styles) or not self.strike_styles:
            raise ValueError(f"strike styles must be taken from {tuple(STRIKE_STYLES)}")
        if self.keys is not None and any(k not in FULL_LIBRARY for k in self.keys):
            raise ValueError("unknown strategy in keys")
        if not 0 < self.risk_fraction <= 0.1 or not 0 < self.capital_fraction <= 1:
            raise ValueError("risk_fraction must be in (0, 0.1] and capital_fraction in (0, 1]")
        if self.max_units < 1:
            raise ValueError("max_units must be at least 1")
        if self.regime_source not in ("rules", "model"):
            raise ValueError("regime_source must be rules or model")


@dataclass
class Proposal:
    key: str
    title: str
    side: str
    style: str
    holding: str
    units: int
    legs: list
    score: float
    edge: float
    fit: float
    take: bool
    numbers: dict
    sizing: dict
    reasons: list
    build: object = field(default=None, repr=False, compare=False)
    buyer_rules: object = field(default=None, repr=False, compare=False)

    @property
    def label(self) -> str:
        hold = f", {self.holding}" if self.side == "buying" else ""
        return f"{self.title} ({self.style}{hold}), {self.units} unit(s)"

    def summary(self) -> dict:
        out = {k: v for k, v in asdict(self).items() if k not in ("build", "buyer_rules")}
        out["label"] = self.label
        return _clean(out)


@dataclass
class Generation:
    ts: datetime
    proposals: list                 # passed every filter, best first
    rejected: list                  # with the reasons
    situation: dict
    min_score: float = 0.0
    note: str | None = None

    def best(self) -> Proposal | None:
        top = self.proposals[0] if self.proposals else None
        return top if top is not None and top.score > self.min_score else None

    def no_trade_reasons(self) -> list[str]:
        if self.note:
            return [self.note]
        if self.proposals:
            top = self.proposals[0]
            return [f"best score {top.score:+.2f} ({top.label}) is not above {self.min_score:+.2f}"]
        out = ["no candidate passed the evaluator, the hard rules and the risk limits"]
        for side, s in self.situation.get("picker", {}).items():
            if s.get("top") == NO_TRADE:
                out.append(f"picker for {side}: {s.get('reason')}")
        return out

    def summary(self, show: int = 8) -> dict:
        best = self.best()
        return _clean({
            "ts": self.ts.isoformat(), "situation": self.situation, "min_score": self.min_score,
            "best": best.summary() if best is not None else None,
            "no_trade": None if best is not None else self.no_trade_reasons(),
            "proposals": [p.summary() for p in self.proposals[:show]],
            "rejected": [p.summary() for p in self.rejected[:show]],
            "counts": {"passed": len(self.proposals), "rejected": len(self.rejected)},
        })


# --------------------------------------------------------------------------------------------
# Generator
# --------------------------------------------------------------------------------------------


class TradeGenerator:
    """Candidates, scores, filters, sizes and ranks. `generate` journals nothing; the trader does."""

    def __init__(self, rules: GeneratorRules | None = None, cfg: Settings = DEFAULT, hard: HardRules | None = None,
                 settings: EvaluatorSettings | None = None, risk_limits: RiskLimits | None = None,
                 buyer_rules: BuyerExitRules | None = None, fall_table=None, premium_model=None,
                 picker_rules: PickerRules | None = None):
        self.rules = rules or GeneratorRules()
        self.cfg = cfg
        self.hard = hard or HardRules()
        self.settings = settings or EvaluatorSettings(paths=self.rules.paths)
        self.risk_limits = risk_limits or RiskLimits(capital=self.hard.capital)
        self.buyer_rules = buyer_rules or BuyerExitRules()
        self.fall_table = fall_table
        self.premium_model = premium_model
        self.picker_rules = picker_rules or PickerRules()
        self.reset()

    def reset(self) -> None:
        """Forget the fitted regime model and forecaster (a new market or history)."""
        self._fc, self._fc_at, self._fc_first = None, None, None
        self._model, self._model_at, self._model_first = None, None, None

    # ---- candidates ----------------------------------------------------------------------------

    def variants(self) -> list[tuple[str, str, str, object]]:
        """(key, strike style, holding, template) for every candidate."""
        r = self.rules
        out = []
        for key, template in FULL_LIBRARY.items():
            # by default the desk's original set (CORE_KEYS); the others only when named in keys
            if template.family not in r.sides or (key not in r.keys if r.keys is not None else key not in CORE_KEYS):
                continue
            styled = any(s.rule.mode == "delta" for s in template.specs)
            for style in (r.strike_styles if styled else (AS_BUILT,)):
                t = with_strike_style(template, style) if styled else template
                for holding in (r.buying_holding_types if template.family == "buying" else ("intraday",)):
                    out.append((key, style, holding, with_holding(t, holding) if template.family == "buying" else t))
        return out

    # ---- regime and forecast from completed sessions only -----------------------------------------

    def _stale(self, at, first, bars, every) -> bool:
        return at is None or first != bars[0]["day"] or len(bars) < at or at + every <= len(bars)

    def _inputs(self, bars, priced) -> tuple[str, float, str, float]:
        r = self.rules
        model = None
        if r.regime_source == "model" and len(bars) >= r.model_bars:
            if self._stale(self._model_at, self._model_first, bars, r.regime_refit_every):
                from .regime import regime_model_for, regime_observations

                _, X = regime_observations(bars)
                try:
                    self._model = regime_model_for(bars, X)
                except (ValueError, np.linalg.LinAlgError):
                    self._model = None
                self._model_at, self._model_first = len(bars), bars[0]["day"]
            model = self._model
        given = None if model is not None else rule_regime(bars).get(bars[-1]["day"], "calm")
        regime, probability, source = _regime_from(bars, given, model)
        if model is None:
            source = "rules"
        sessions = sessions_to_expiry(priced)
        forecast = None
        if len(bars) > 60:
            if self._stale(self._fc_at, self._fc_first, bars, r.refit_every):
                try:
                    self._fc = GJRGARCHForecaster().fit(bars)
                except (ValueError, ArithmeticError, np.linalg.LinAlgError):
                    self._fc = None
                self._fc_at, self._fc_first = len(bars), bars[0]["day"]
            if self._fc is not None:
                try:
                    forecast = float(self._fc.refilter(bars).forecast(sessions))
                except (ValueError, ArithmeticError, np.linalg.LinAlgError):
                    forecast = None
        if forecast is None or not math.isfinite(forecast):
            forecast = float(BaselineForecaster().fit(bars).forecast(sessions))
        return regime, probability, source, forecast

    # ---- one generation -----------------------------------------------------------------------

    def generate(self, priced, bars, now: datetime | None = None, events=(), news=(), risk: RiskBook | None = None,
                 open_trades=(), book: dict | None = None, today: dict | None = None) -> Generation:
        r = self.rules
        now = localize(now or priced.now, self.cfg)
        bars = list(bars or ())
        if len(bars) < r.warmup:
            return Generation(now, [], [], {}, r.min_score, f"warming up: {len(bars)} of {r.warmup} sessions")
        if priced.nearest_expiry() is None:
            return Generation(now, [], [], {}, r.min_score, "no live expiry")
        regime, probability, source, forecast = self._inputs(bars, priced)
        situation = {"regime": regime, "regime_probability": probability, "regime_source": source, "forecast": forecast,
                     "spot": priced.frame.spot, "vix": priced.frame.vix, "picker": {}}
        fits: dict = {}
        if r.use_picker:
            for side in r.sides:
                p = pick(priced, bars, side, now, events, today, regime=regime, forecast=forecast,
                         rules=self.picker_rules, cfg=self.cfg, news=news)
                scores = {c.key: c.score for c in p.candidates}
                fits[side] = scores
                top = p.top()
                situation["picker"][side] = {"top": top.key, "score": top.score, "reason": top.reasons[0],
                                             "no_trade": scores.get(NO_TRADE, 0.0), "iv_verdict": p.situation.iv_verdict,
                                             "trend": p.situation.trend}
        risk = risk if risk is not None else RiskBook(self.risk_limits, self.cfg)
        open_trades = list(open_trades)
        seen: set = set()
        passed: list[Proposal] = []
        rejected: list[Proposal] = []
        for key, style, holding, template in self.variants():
            side = template.family
            expiry = pick_expiry(priced, template.expiry_rule) if template.expiry_rule else priced.nearest_expiry()
            try:
                one = build(template, priced, expiry, units=1, fill=r.fill, cfg=self.cfg)
            except ValueError as err:
                rejected.append(self._dropped(key, template, side, style, holding, [str(err)]))
                continue
            signature = (holding, tuple((c.kind, c.strike, c.side, c.expiry) for c in one.legs))
            if signature in seen:
                continue
            seen.add(signature)
            try:
                v1 = self._evaluate(one, priced, bars, now, holding, regime, events, book, news)
            except ValueError as err:
                rejected.append(self._dropped(key, template, side, style, holding, [str(err)], one))
                continue
            units, sizing = self._size(one, v1, side, holding, risk)
            if units < 1:
                why = (f"size: one unit puts {sizing['per_unit']:,.0f} at risk, above the cap of "
                       f"{sizing['cap']:,.0f} ({sizing['method']})")
                rejected.append(self._proposal(key, template, side, style, holding, one, v1, sizing, fits, [why], False))
                continue
            b, v = one, v1
            if units > 1:
                b = build(template, priced, expiry, units=units, fill=r.fill, cfg=self.cfg)
                v = self._evaluate(b, priced, bars, now, holding, regime, events, book, news)
            reasons = list(v.reasons)
            ok = v.take
            if side == "buying":
                verdict = risk.check(b, holding, now, open_trades, self.buyer_rules.premium_sl_pct)
                if not verdict.allowed:
                    reasons = [f"risk limits: {x}" for x in verdict.reasons] + reasons
                    ok = False
            prop = self._proposal(key, template, side, style, holding, b, v, sizing, fits, reasons, ok)
            (passed if ok else rejected).append(prop)
        passed.sort(key=lambda p: -p.score)
        rejected.sort(key=lambda p: -p.score)
        return Generation(now, passed, rejected, situation, r.min_score)

    def _evaluate(self, b, priced, bars, now, holding, regime, events, book, news):
        # The same models as the desk's evaluation view: the trained fall-response table and the premium model
        # (the latter only when it passed its desk check; see premium_model.usable_for_desk).
        from .fall_response import fall_table_cached
        from .premium_model import trained_premium_model

        fall_table = self.fall_table if self.fall_table is not None else fall_table_cached(bars)
        premium_model = self.premium_model if self.premium_model is not None else trained_premium_model(bars)
        return evaluate_entry(b, priced, bars, now, holding, self.cfg, self.settings, self.hard, regime=regime,
                               events=events, book=book, news=news, fall_table=fall_table,
                               premium_model=premium_model)

    def _size(self, one, v1, side: str, holding: str, risk: RiskBook) -> tuple[int, dict]:
        r = self.rules
        if side == "buying":
            sl_pct = self.buyer_rules.premium_sl_pct
            per_unit = risk.risk_per_unit(one, holding, sl_pct)
            cap = risk.limits.risk_per_trade_pct * risk.limits.capital * risk.size_factor()
            units = risk.max_units(one, holding, sl_pct)
            method = "premium at risk"
        elif r.sizing == "volatility":
            per_unit = float(v1.numbers["planned_loss"])
            cap = r.risk_fraction * self.hard.capital
            units = int(cap // per_unit) if per_unit > 0 else r.max_units
            method = "volatility"
        else:
            per_unit = float(v1.numbers["margin_used"])
            cap = r.capital_fraction * self.hard.capital
            units = int(cap // per_unit) if per_unit > 0 else r.max_units
            method = "fixed fraction of capital"
        units = min(units, r.max_units)
        return units, {"method": method, "per_unit": per_unit, "cap": cap, "units": units}

    def _proposal(self, key, template, side, style, holding, b, v, sizing, fits, reasons, ok) -> Proposal:
        n = v.numbers
        edge = float(n["expected_value"]) / max(abs(float(n["tail_loss"])), 1.0)
        scores = fits.get(side, {})
        fit = float(scores.get(key, 0.0))
        aside = float(scores.get(NO_TRADE, 0.0))
        score = math.tanh(edge) + (self.rules.picker_weight * (fit - aside) if scores else 0.0)
        keep = ("expected_value", "prob_profit", "prob_sl", "tail_loss", "planned_loss", "margin_used",
                "sl_gd", "target_gd", "costs", "premium_paid", "premium_at_risk")
        return Proposal(
            key=key, title=template.title, side=side, style=style, holding=holding, units=sizing["units"],
            legs=[c.to_dict() for c in b.legs],
            score=score, edge=edge, fit=fit, take=bool(ok), numbers={k: n[k] for k in keep if k in n},
            sizing=sizing, reasons=reasons, build=b,
            buyer_rules=self.buyer_rules if side == "buying" else None,
        )

    def _dropped(self, key, template, side, style, holding, reasons, b=None) -> Proposal:
        return Proposal(key, template.title, side, style, holding, 0, [], -math.inf, math.nan, 0.0, False, {}, {},
                        reasons, b, None)


# --------------------------------------------------------------------------------------------
# Stage A and B: the paper trader
# --------------------------------------------------------------------------------------------


@dataclass(frozen=True)
class PaperRules:
    stage: str = "proposals"                       # proposals (A) | paper (B)
    entry_times: tuple = (time(10, 0),)
    max_open: int = 2
    daily_loss_limit: float = 10_000.0            # realized plus open P and L for the day
    exit_on_loss_limit: bool = True

    def __post_init__(self) -> None:
        if self.stage not in STAGES:
            raise ValueError("stage must be proposals or paper (the live stage is not built)")
        if self.max_open < 1 or self.daily_loss_limit <= 0:
            raise ValueError("max_open must be at least 1 and daily_loss_limit above zero")


def book_of(sim, now: datetime) -> dict:
    """What the hard rules need: today's realized P and L, loss and margin on open trades."""
    today = now.date()
    realized = sum(p.final_gd for p in sim.closed_positions() if p.exited_at and p.exited_at.date() == today)
    open_loss = open_margin = 0.0
    for p in sim.open_positions():
        m = p.last_mark
        if m is not None:
            open_loss += max(-m.gd, 0.0)
            open_margin += m.margin_used if p.family == "selling" else p.open_premium_paid()
    return {"realized_today": realized, "open_loss": open_loss, "open_margin": open_margin}


class PaperTrader:
    """Stage A proposes, stage B places the top proposal in the paper simulator on its own.
    Every decision is journaled as a "generator" action; placed trades carry their trade id."""

    def __init__(self, sim, generator: TradeGenerator | None = None, rules: PaperRules | None = None):
        self.sim = sim
        self.generator = generator or TradeGenerator(cfg=sim.cfg)
        self.rules = rules or PaperRules()
        self.halted: str | None = None
        self.loss_day: date | None = None
        self.latest: Generation | None = None
        self.decisions: list[dict] = []
        self.placed: list[str] = []
        self._taken: set = set()

    # ---- settings -----------------------------------------------------------------------------

    def set_stage(self, stage: str, now: datetime) -> None:
        if stage != self.rules.stage:
            self.rules = replace(self.rules, stage=stage)
            self._record(now, "stage", stage=stage)

    def set_limits(self, now: datetime, max_open: int | None = None, daily_loss_limit: float | None = None) -> None:
        change = {}
        if max_open is not None and int(max_open) != self.rules.max_open:
            change["max_open"] = int(max_open)
        if daily_loss_limit is not None and float(daily_loss_limit) != self.rules.daily_loss_limit:
            change["daily_loss_limit"] = float(daily_loss_limit)
        if change:
            self.rules = replace(self.rules, **change)
            self._record(now, "limits", **change)

    # ---- safety -------------------------------------------------------------------------------

    def day_gd(self, now: datetime) -> float:
        """Realized P and L of trades exited today plus the open P and L of every open trade."""
        today = now.date()
        realized = sum(p.final_gd for p in self.sim.closed_positions() if p.exited_at and p.exited_at.date() == today)
        return realized + sum(p.last_mark.gd for p in self.sim.open_positions() if p.last_mark is not None)

    def blocked(self, now: datetime) -> str | None:
        if self.halted:
            return f"kill switch: {self.halted}"
        if self.loss_day == now.date():
            return "daily loss limit reached: no new trades today"
        if len(self.sim.open_positions()) >= self.rules.max_open:
            return "maximum open trades"
        return None

    def check_loss(self, priced, now: datetime) -> bool:
        """Daily loss limit: once the day's P and L reaches it, exit every open trade (by default)
        and start no new trade that day."""
        if self.loss_day == now.date():
            return False
        gd = self.day_gd(now)
        if gd > -self.rules.daily_loss_limit:
            return False
        self.loss_day = now.date()
        exited = []
        if self.rules.exit_on_loss_limit:
            for pos in self.sim.open_positions():
                self.sim.exit(pos.trade_id, "daily_loss_limit", priced, now)
                exited.append(pos.trade_id)
        self._record(now, "daily_loss_limit", day_gd=gd, limit=self.rules.daily_loss_limit, exited=exited)
        return True

    def shutdown(self, reason: str, priced, now: datetime) -> int:
        """Kill switch: exit every open trade now and start none until resumed."""
        exited = []
        for pos in self.sim.open_positions():
            self.sim.exit(pos.trade_id, "kill_switch", priced, now)
            exited.append(pos.trade_id)
        self.halted = reason or "by hand"
        self._record(now, "shutdown", reason=self.halted, exited=exited)
        return len(exited)

    def resume(self, now: datetime) -> None:
        if self.halted:
            self._record(now, "resume", after=self.halted)
        self.halted = None

    # ---- decisions ----------------------------------------------------------------------------

    def propose(self, priced, bars, now: datetime, today: dict | None = None, events=(), news=()) -> Generation:
        gen = self.generator.generate(priced, bars, now, events, news, risk=self.sim.risk,
                                      open_trades=self.sim.open_positions(), book=book_of(self.sim, now), today=today)
        self.latest = gen
        return gen

    def on_capture(self, priced, now: datetime, bars, today: dict | None = None, events=(), news=(),
                   pause: str | None = None) -> dict | None:
        """Call after the trades are marked at each snapshot: the loss check, then (stage B) the
        entry decisions at their times."""
        now = localize(now, self.sim.cfg)
        self.check_loss(priced, now)
        if self.rules.stage != "paper":
            return None
        out = None
        for at in self.rules.entry_times:
            key = (now.date(), at)
            if key in self._taken or now < datetime.combine(now.date(), at, now.tzinfo):
                continue
            self._taken.add(key)
            if not is_operating_day(now.date(), self.sim.holidays):
                continue
            out = self.decide(priced, now, bars, today, events, news, pause)
        return out

    def decide(self, priced, now: datetime, bars, today: dict | None = None, events=(), news=(),
               pause: str | None = None) -> dict:
        reason = pause or self.blocked(now)
        if reason:
            return self._record(now, "skip", reason=reason)
        gen = self.propose(priced, bars, now, today, events, news)
        best = gen.best()
        if best is None:
            return self._record(now, "no_trade", gen, reasons=gen.no_trade_reasons()[:3])
        if self.rules.stage != "paper":
            return self._record(now, "proposed", gen)
        return self._place(best, priced, now, gen, "paper")

    def approve(self, priced, now: datetime, bars, key: str, style: str, holding: str = "intraday",
                today: dict | None = None, events=(), news=(), pause: str | None = None) -> dict:
        """Stage A: you chose one proposal; it is generated again at this minute and placed if it still passes."""
        now = localize(now, self.sim.cfg)
        reason = pause or self.blocked(now)
        if reason:
            return self._record(now, "skip", reason=reason)
        gen = self.propose(priced, bars, now, today, events, news)
        for p in gen.proposals:
            if p.key == key and p.style == style and p.holding == holding:
                return self._place(p, priced, now, gen, "approved")
        why = next((p.reasons[:2] for p in gen.rejected if p.key == key and p.style == style and p.holding == holding),
                   ["not among the candidates now"])
        return self._record(now, "not_placed", gen, key=key, style=style, holding=holding, reasons=why)

    def _place(self, prop: Proposal, priced, now: datetime, gen: Generation, how: str) -> dict:
        try:
            pos = self.sim.place(prop.build, priced, now, holding=prop.holding, buyer_rules=prop.buyer_rules)
        except LimitBreach as err:
            return self._record(now, "refused", gen, reasons=err.reasons, proposal=prop.summary())
        self.placed.append(pos.trade_id)
        return self._record(now, "placed", gen, trade_id=pos.trade_id, how=how, proposal=prop.summary())

    def _record(self, now: datetime, payoff: str, gen: Generation | None = None, trade_id: str | None = None,
                **detail) -> dict:
        detail = {"payoff": payoff, "stage": self.rules.stage, **detail}
        if gen is not None:
            detail["candidates"] = {"passed": len(gen.proposals), "rejected": len(gen.rejected)}
            detail["top"] = [{"label": p.label, "score": p.score, "expected_value": p.numbers.get("expected_value")}
                             for p in gen.proposals[:3]]
        detail = _clean(detail)
        self.sim.note(JOURNAL_ACTION, trade_id, now, **detail)
        record = {"ts": now.isoformat(), "trade_id": trade_id, **detail}
        self.decisions.append(record)
        return record

    def status(self, now: datetime) -> dict:
        now = localize(now, self.sim.cfg)
        return _clean({
            "stage": self.rules.stage, "stages": list(STAGES), "halted": self.halted,
            "loss_stopped_today": self.loss_day == now.date(), "day_gd": self.day_gd(now),
            "daily_loss_limit": self.rules.daily_loss_limit, "open_trades": len(self.sim.open_positions()),
            "max_open": self.rules.max_open, "entry_times": [t.isoformat(timespec="minutes") for t in self.rules.entry_times],
            "blocked": self.blocked(now), "placed": list(self.placed[-20:]),
            "decisions": list(reversed(self.decisions[-12:])),
            "sizing": self.generator.rules.sizing,
        })


class PaperCollector:
    """Unattended stage B on a feed. The collector keeps every snapshot in the SQLite and the
    trader marks and decides on that same stored snapshot, so `paper_report` can later replay
    exactly what the paper saw. Credentials for a broker feed come from the environment or the
    settings file outside the project, as for `collect`."""

    def __init__(self, feed, store, cfg: Settings = DEFAULT, generator: TradeGenerator | None = None,
                 rules: PaperRules | None = None, clock=None, pause=None):
        from .news import news_collector
        from .simulator import Simulator

        self.cfg = cfg
        self.store = store
        self.collector = news_collector(feed, store, cfg, clock=clock, pause=pause)
        self.sim = Simulator(cfg, store=store, feed=feed, mode="live", risk=RiskBook(cfg=cfg), holidays=store.holidays())
        self.trader = PaperTrader(self.sim, generator or TradeGenerator(cfg=cfg), replace(rules or PaperRules(), stage="paper"))
        self._today: dict = {}

    def step(self, now: datetime | None = None) -> str:
        from .news import news_between
        from .pricing import price_chain

        now = localize(now or self.collector.clock(), self.cfg)
        status = self.collector.step(now)
        if status != "captured":
            return status
        found = self.store.replay_chain(now)
        if found is None:
            return status
        try:
            priced = price_chain(found.frame, self.cfg, now)
        except ValueError:
            return status
        if priced.nearest_expiry() is None:
            return status
        spot = priced.frame.spot
        if self._today.get("day") != now.date().isoformat():
            self._today = {"day": now.date().isoformat(), "open": spot, "high": spot, "low": spot, "close": spot}
        self._today.update(high=max(self._today["high"], spot), low=min(self._today["low"], spot), close=spot)
        events = self.store.events_between(now.date() - timedelta(days=1), now.date() + timedelta(days=10))
        if self.sim.open_positions():
            self.sim.mark(priced, now, events)
        bars = self.store.daily_bars(end=now.date() - timedelta(days=1))
        news = news_between(self.store, now - timedelta(days=1), now)
        self.trader.on_capture(priced, now, bars, dict(self._today), events, news)
        return status

    def loop(self, poll_seconds: float = 15.0, max_steps: int | None = None) -> None:
        steps = 0
        self.store.log_collector("info", "paper collector started (trade generator, stage B)")
        while max_steps is None or steps < max_steps:
            self.step()
            steps += 1
            self.collector.pause(poll_seconds)


# --------------------------------------------------------------------------------------------
# Backtests with the same rules
# --------------------------------------------------------------------------------------------


def generator_builder(generator: TradeGenerator, rules: PaperRules | None = None, prior_bars=()):
    """Harness builder: the generator's best proposal at each entry, with the paper's safety rules.
    `builder.on_capture` (called by the harness after every mark) applies the daily loss limit."""
    rules = replace(rules or PaperRules(), stage="paper")
    prior = list(prior_bars)

    def trader_for(sim) -> PaperTrader:
        if builder.trader is None or builder.trader.sim is not sim:
            builder.trader = PaperTrader(sim, generator, rules)
            builder.traders.append(builder.trader)
        return builder.trader

    def on_capture(sim, priced, ts) -> None:
        trader_for(sim).check_loss(priced, ts)

    def builder(priced, ctx):
        trader = trader_for(ctx["sim"])
        now = ctx["ts"]
        reason = trader.blocked(now)
        if reason:
            trader._record(now, "skip", reason=reason)
            return reason
        gen = trader.propose(priced, prior + ctx["bars"], now, ctx.get("today"), ctx.get("events", ()))
        best = gen.best()
        if best is None:
            trader._record(now, "no_trade", gen, reasons=gen.no_trade_reasons()[:3])
            return "no trade: " + gen.no_trade_reasons()[0]
        trader._record(now, "proposed", gen)
        return {"build": best.build, "holding": best.holding, "buyer_rules": best.buyer_rules}

    builder.trader = None
    builder.traders = []
    builder.on_capture = on_capture
    return builder


def generator_plan(generator: TradeGenerator, rules: PaperRules | None = None, prior_bars=(),
                   touch_fills: bool = True, name: str = "trade generator"):
    from .harness import Plan

    rules = rules or PaperRules(stage="paper")
    return Plan(name, FULL_LIBRARY["short_strangle"], entry_times=tuple(rules.entry_times),
                fill="touch" if touch_fills else "mid", max_open=rules.max_open,
                builder=generator_builder(generator, rules, prior_bars))


# --------------------------------------------------------------------------------------------
# Done-when: paper against replay
# --------------------------------------------------------------------------------------------


def _side(trades: list[dict]) -> dict:
    gd = np.array([r["gd"] for r in trades], dtype=float)
    m = trade_metrics([{"gd": float(x), "decay_paid": 0.0} for x in gd])
    days = sorted({r["day"] for r in trades})
    cum = np.cumsum(gd) if len(gd) else np.array([0.0])
    drawdown = float(np.max(np.maximum.accumulate(np.concatenate([[0.0], cum]))[1:] - cum)) if len(gd) else 0.0
    return {"trades": len(gd), "days_with_trades": len(days), "gd_total": float(gd.sum()) if len(gd) else 0.0,
            "expectancy": float(gd.mean()) if len(gd) else math.nan,
            "se": float(gd.std(ddof=1) / math.sqrt(len(gd))) if len(gd) > 1 else math.nan,
            "win_rate": float(np.mean(gd > 0)) if len(gd) else math.nan, "max_drawdown": drawdown,
            "by_key": {k: sum(1 for r in trades if r["key"] == k) for k in sorted({r["key"] for r in trades})},
            "metrics": m}


def consistency(paper: list[dict], replay: list[dict], sessions: int, min_sessions: int = 60,
                se_mult: float = 2.0, rate_tol: float = 0.25, drawdown_mult: float = 1.5, min_agreement: float = 0.6) -> dict:
    """Paper trades against replay trades over the same sessions: trade rate, expectancy, win rate,
    drawdown and same-day agreement. Consistent when every check passes and the paper covered at
    least `min_sessions` trading days (about three months by default)."""
    s, r = _side(paper), _side(replay)
    checks = []

    def add(name, ok, detail):
        checks.append({"name": name, "status": "pass" if ok else "fail", "detail": detail})

    rate_s, rate_r = s["trades"] / max(sessions, 1), r["trades"] / max(sessions, 1)
    add("trade rate", abs(rate_s - rate_r) <= rate_tol * max(rate_r, 1.0 / max(sessions, 1)),
        f"{s['trades']} paper trades against {r['trades']} in the replay over {sessions} sessions")
    if not s["trades"] and not r["trades"]:
        add("expectancy", True, "no trades on either side")
        add("win rate", True, "no trades on either side")
    else:
        se = math.sqrt(sum(x ** 2 for x in (s["se"], r["se"]) if math.isfinite(x))) if s["trades"] and r["trades"] else math.nan
        diff = s["expectancy"] - r["expectancy"] if s["trades"] and r["trades"] else math.nan
        add("expectancy", math.isfinite(diff) and abs(diff) <= se_mult * se + 1e-9,
            f"{s['expectancy']:,.0f} against {r['expectancy']:,.0f} per trade (difference {diff:+,.0f}, "
            f"allowed {se_mult * se:,.0f})" if math.isfinite(diff) else "trades on one side only")
        se_w = math.sqrt(max(r["win_rate"] * (1 - r["win_rate"]), 0.05) * (1 / max(s["trades"], 1) + 1 / max(r["trades"], 1))) \
            if s["trades"] and r["trades"] else math.nan
        add("win rate", math.isfinite(se_w) and abs(s["win_rate"] - r["win_rate"]) <= se_mult * se_w + 1e-9,
            f"{s['win_rate']:.0%} against {r['win_rate']:.0%}" if math.isfinite(se_w) else "trades on one side only")
    add("drawdown", s["max_drawdown"] <= drawdown_mult * r["max_drawdown"] + max(abs(r["expectancy"]) if math.isfinite(r["expectancy"]) else 0.0, 1.0),
        f"{s['max_drawdown']:,.0f} against {r['max_drawdown']:,.0f} in the replay")
    days_s = {(x["day"], x["key"]) for x in paper}
    days_r = {(x["day"], x["key"]) for x in replay}
    union = days_s | days_r
    agreement = len(days_s & days_r) / len(union) if union else 1.0
    add("same days and strategies", agreement >= min_agreement,
        f"{agreement:.0%} of the (day, strategy) pairs match")
    enough = sessions >= min_sessions
    ok = all(c["status"] == "pass" for c in checks)
    verdict = ("consistent" if ok and enough else
               "consistent so far, not enough paper history yet" if ok else "not consistent")
    return _clean({"paper": s, "replay": r, "sessions": sessions, "min_sessions": min_sessions,
                   "enough_history": enough, "agreement": agreement, "checks": checks, "consistent": ok and enough,
                   "verdict": verdict})


def paper_trades(store, start: date | None = None, end: date | None = None, still_open: list | None = None) -> list[dict]:
    """Trades the generator placed in the paper, read back from the SQLite journal. Trades exited by
    their own rules only; the ids of trades still open (or closed at the end of a study) go to `still_open`."""
    out = []
    for a in store.sim_actions():
        d = a.get("detail") or {}
        if a["action"] != JOURNAL_ACTION or d.get("payoff") != "placed" or not a.get("trade_id"):
            continue
        day = a["ts_local"][:10]
        if (start and day < start.isoformat()) or (end and day > end.isoformat()):
            continue
        trade = store.sim_trade_journal(a["trade_id"])
        if trade.get("status") != "exited" or trade.get("gd") is None or trade.get("exit_reason") == "end_of_history":
            if still_open is not None:
                still_open.append(a["trade_id"])
            continue
        out.append({"trade_id": a["trade_id"], "day": day, "key": trade["strategy"], "gd": float(trade["gd"]),
                    "reason": trade.get("exit_reason")})
    return out


def paper_report(store, priced_history, generator: TradeGenerator, rules: PaperRules | None = None,
                   prior_bars=(), start: date | None = None, end: date | None = None, cfg: Settings = DEFAULT,
                   risk_limits: RiskLimits | None = None, touch_fills: bool = False, min_sessions: int = 60,
                   events=(), holidays=frozenset()) -> dict:
    """The paper's own trades from the SQLite against a backtest of the same rules over the
    snapshots of the same period."""
    from .harness import backtest

    if not priced_history:
        raise ValueError("no snapshots for that period")
    rules = rules or PaperRules(stage="paper")
    plan = generator_plan(generator, rules, prior_bars, touch_fills=touch_fills)
    result = backtest(plan, priced_history, cfg, risk_limits=risk_limits or RiskLimits(), events=events,
                         holidays=holidays)
    every = trades_of_replay(result, plan)
    replay = [r for r in every if r["reason"] != "end_of_history"]   # compare trades closed by their own rules
    first = start or priced_history[0][0].date()
    last = end or priced_history[-1][0].date()
    still_open: list = []
    paper = paper_trades(store, first, last, still_open)
    sessions = len({ts.date() for ts, _ in priced_history})
    report = consistency(paper, replay, sessions, min_sessions=min_sessions)
    report["period"] = [first.isoformat(), last.isoformat()]
    report["open_at_end"] = {"paper": len(still_open), "replay": len(every) - len(replay)}
    return report


def trades_of_replay(result, plan) -> list[dict]:
    """Replay trades with their strategy key (from the simulator the harness used)."""
    keys = {}
    for trader in plan.builder.traders:
        keys.update({trade_id: pos.build.key for trade_id, pos in trader.sim.positions.items()})
    return [{"trade_id": r.trade_id, "day": r.day.isoformat(), "key": keys.get(r.trade_id, r.plan), "gd": float(r.gd),
             "reason": r.reason} for r in result.trades]


def desk_paper_study(days: int = 60, seed: int = 7, cfg: Settings = DEFAULT, db_path: str | None = None,
                       start: date = date(2026, 1, 5), minutes: int = 15, generator_rules: GeneratorRules | None = None,
                       rules: PaperRules | None = None, min_sessions: int = 60) -> dict:
    """Drive the desk's own paper (stage B) over a synthetic market for `days` trading days, keep its
    snapshots, then replay them through the harness with the same rules and compare."""
    import tempfile
    from pathlib import Path

    from .clock import market_zone, session_bounds
    from .pricing import price_chain
    from .telemetry import TelemetryStore
    from .webui import DeskState

    rules = replace(rules or PaperRules(), stage="paper")
    with tempfile.TemporaryDirectory() as tmp:
        path = db_path or str(Path(tmp) / "paper.db")
        state = DeskState(cfg, path, seed=seed)
        try:
            state.reset(seed, start=datetime.combine(start, time(9, 0), market_zone(cfg)))
            prior = list(state.daily_bars)
            state.generator = PaperTrader(state.sim, TradeGenerator(generator_rules, cfg), rules)
            history = [(state.clock, price_chain(state.frame, cfg, state.clock))]
            seen = {state.clock.date()}
            while True:
                close_dt = session_bounds(state.clock.date(), cfg)[1]
                if len(seen) >= days and state.clock + timedelta(minutes=minutes) > close_dt:
                    break
                state.advance(minutes)
                seen.add(state.clock.date())
                history.append((state.clock, price_chain(state.frame, cfg, state.clock)))
            last_ts, last_priced = history[-1]
            for pos in state.sim.open_positions():
                state.sim.exit(pos.trade_id, "end_of_history", last_priced, last_ts)
            store = TelemetryStore(path, cfg)
            try:
                report = paper_report(store, history, TradeGenerator(generator_rules, cfg), rules, prior, cfg=cfg,
                                        risk_limits=state.sim.risk.limits if state.sim.risk else RiskLimits(),
                                        touch_fills=state.sim.touch_fills, min_sessions=min_sessions)
            finally:
                store.close()
        finally:
            state.close()
    report["days"] = days
    report["seed"] = seed
    return report


def _clean(x):
    if isinstance(x, float):
        return x if math.isfinite(x) else None
    if isinstance(x, dict):
        return {str(k): _clean(v) for k, v in x.items()}
    if isinstance(x, (list, tuple)):
        return [_clean(v) for v in x]
    if isinstance(x, (np.floating, np.integer)):
        return _clean(float(x))
    if isinstance(x, np.bool_):
        return bool(x)
    if isinstance(x, (date, datetime, time)):
        return x.isoformat()
    return x
