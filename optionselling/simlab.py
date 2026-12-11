"""Interactive what-if simulation lab for basket execution, spot/IV scenario testing, exits, and undo.

Unlike the step-5 telemetry Simulator (which writes permanent paper trades to SQLite on a
clock grid), SimulationSession is an interactive sandbox seeded from the live or synthetic
option chain where the trader can:
  * Execute multi-leg baskets from Strategies or the Option chain.
  * Move the simulated underlying spot price, VIX, or days forward and watch every leg's
    option premium, P and L, and Greeks update via Black-76.
  * Exit individual legs, full positions, or all positions at current simulated premiums.
  * Undo the last exit, reopen any exited leg/position, or undo all exits.
"""
from __future__ import annotations

import itertools
import math
from dataclasses import dataclass, field
from datetime import date, datetime

import numpy as np

from .clock import localize, now_local, tau_years
from .config import DEFAULT, Settings
from .model import ChainFrame, Kind, as_day, finite
from .pricing import Greeks, PricedChain, black_76_greeks, black_76_value, intrinsic, price_chain
from .strategies import DIRECT, INVERSE, ExitRules, Leg, StrategyBuild, extremes, is_plain_buy, margin_estimate


@dataclass
class SimLeg:
    leg_id: str
    kind: Kind
    side: int  # +1 DIRECT (buy), -1 INVERSE (sell)
    strike: float
    expiry: date
    units: int
    entry: float
    entry_iv: float
    base_mark: float
    live_mark: float | None = None
    status: str = "open"  # "open" | "exited"
    exit_price: float | None = None
    exit_spot: float | None = None
    exit_ts: datetime | None = None

    def snapshot(self) -> dict:
        return {
            "status": self.status,
            "exit_price": self.exit_price,
            "exit_spot": self.exit_spot,
            "exit_ts": self.exit_ts,
        }

    def restore(self, snap: dict) -> None:
        self.status = snap["status"]
        self.exit_price = snap["exit_price"]
        self.exit_spot = snap["exit_spot"]
        self.exit_ts = snap["exit_ts"]


@dataclass
class SimPosition:
    trade_id: str
    title: str
    source_mode: str
    opened_at: datetime
    spot_at_entry: float
    multiple: int
    legs: list[SimLeg] = field(default_factory=list)
    sl_gd: float = 0.0
    original_sl_gd: float = 0.0
    target_gd: float = 0.0
    peak_gd: float = 0.0
    trailing_sl: bool = True
    sl_note: str = "initial"
    level_status: str = "ok"  # "ok" | "sl_hit" | "target_hit"
    max_profit: float | None = None
    max_loss: float | None = None
    margin_required: float = 0.0
    auto_exit_armed: bool = True
    levels_version: int = 0   # bumped by every change the trader makes (levels, exits, reopen): the exit guard's
                              # decisions apply only to the version they were made on (optionselling/exit_guard.py)

    @property
    def status(self) -> str:
        if any(leg.status == "open" for leg in self.legs):
            return "open"
        return "exited"


def trail_levels(pnl: float, peak: float, sl: float, original_sl: float, target: float,
                 trailing: bool) -> tuple[float, float, str | None]:
    """The trailing SL rule, shared by SimLab and the exit guard: returns (peak, sl, note of the change or None).
    The SL only tightens: to half its distance at a quarter of the target, to cost at half, to half the target
    at three quarters."""
    peak = max(peak, pnl)
    note = None
    if trailing and target > 0:
        if peak >= 0.75 * target:
            lock = round(0.50 * target, 0)
            if lock > sl:
                sl, note = lock, "locked 50% of target"
        elif peak >= 0.50 * target:
            if 0.0 > sl:
                sl, note = 0.0, "trailed SL to cost"
        elif peak >= 0.25 * target and original_sl < 0:
            half = round(0.5 * original_sl, 0)
            if half > sl:
                sl, note = half, "tightened SL 50%"
    return peak, sl, note


def level_hit(pnl: float, sl: float, target: float) -> str | None:
    """"sl_hit", "target_hit" or None for a position's P and L against its levels."""
    if pnl <= sl:
        return "sl_hit"
    if target > 0 and pnl >= target:
        return "target_hit"
    return None


def hit_note(hit: str, sl: float, target: float) -> str:
    return f"SL hit ({sl:,.0f})" if hit == "sl_hit" else f"Target hit ({target:,.0f})"


GTT_TRIGGERS = ("spot_above", "spot_below", "ltp_above", "ltp_below")


@dataclass
class GttOrder:
    gtt_id: str
    title: str
    trigger_type: str
    trigger_value: float
    legs: list[dict]
    sl_gd: float | None = None
    target_gd: float | None = None
    sl_multiple: float | None = None
    target_fraction: float | None = None
    trailing_sl: bool = True
    unit_multiple: int = 75
    status: str = "pending"  # "pending" | "triggered" | "cancelled"
    created_at: datetime | None = None
    triggered_at: datetime | None = None
    triggered_spot: float | None = None
    trade_id: str | None = None


class SimulationSession:
    """In-memory interactive scenario simulator with leg-level exit and full undo support."""

    def __init__(self, cfg: Settings = DEFAULT):
        self.cfg = cfg
        self._trade_seq = itertools.count(1)
        self._leg_seq = itertools.count(1)
        self._gtt_seq = itertools.count(1)
        self.base_frame: ChainFrame | None = None
        self.last_live_frame: ChainFrame | None = None
        self.priced_base: PricedChain | None = None
        self.source_mode: str = "synthetic"
        self.base_spot: float = 24000.0
        self.sim_spot: float = 24000.0
        self.base_vix: float = 13.0
        self.sim_vix: float = 13.0
        self.days_forward: float = 0.0
        self.unit_multiple: int = cfg.unit_multiple
        self.positions: list[SimPosition] = []
        self.gtts: list[GttOrder] = []
        self._undo_stack: list[list[tuple[SimLeg, dict]]] = []
        self.live_mode: bool = False
        self.auto_exit_on_levels: bool = True
        self.last_live_ts: datetime | None = None
        # {trade_id: levels_version} the exit guard process is watching right now: their SL and target exits
        # come from it (apply_guard_exit), not from evaluate_levels. Set by the desk on every beat.
        self.guarded: dict[str, int] = {}

    def seed(
        self,
        frame: ChainFrame,
        source_mode: str = "synthetic",
        cfg: Settings | None = None,
        reset_scenario: bool = True,
    ) -> None:
        cfg = cfg or self.cfg
        self.cfg = cfg
        self.base_frame = frame
        self.priced_base = price_chain(frame, cfg, frame.ts)
        self.source_mode = source_mode
        self.base_spot = float(frame.spot)
        self.base_vix = float(frame.vix) if finite(frame.vix) and frame.vix > 0 else 15.0
        self.unit_multiple = cfg.unit_multiple
        if reset_scenario:
            self.sim_spot = self.base_spot
            self.sim_vix = self.base_vix
            self.days_forward = 0.0

    def ensure_seeded(self, frame: ChainFrame, source_mode: str = "synthetic", cfg: Settings | None = None) -> None:
        if self.base_frame is None:
            self.seed(frame, source_mode=source_mode, cfg=cfg, reset_scenario=True)

    def _resolve_iv_and_mark(self, expiry: date, strike: float, kind: Kind) -> tuple[float, float]:
        if self.priced_base is not None:
            iv = self.priced_base.current_iv(expiry, strike, kind)
            row = self.priced_base.row(expiry, strike, kind)
            if not finite(iv):
                curve = self.priced_base.curves.get(expiry)
                if curve is not None:
                    iv = curve.iv_at(strike)
            if not finite(iv) or iv <= 0:
                iv = self.base_vix / 100.0
            if row is not None and finite(row.market_value) and row.market_value > 0:
                return float(iv), float(row.market_value)
            tau = self.priced_base.taus.get(expiry)
            if tau is None:
                tau = tau_years(self.base_frame.ts, expiry, self.cfg)
            fwd = self.priced_base.futures.get(expiry, self.base_spot * math.exp(self.cfg.carry_rate * tau))
            fair = black_76_value(fwd, strike, tau, iv, self.cfg.carry_rate, kind)
            return float(iv), float(fair)
        iv = self.base_vix / 100.0
        return iv, 0.0

    def _structure_risk_and_levels(
        self,
        legs: list[SimLeg],
        multiple: int,
        sl_multiple: float | None = None,
        target_fraction: float | None = None,
    ) -> tuple[float | None, float | None, float, float, float]:
        """Compute exact (max_profit, max_loss, net_premium, default_sl, default_target) using extremes()."""
        by_exp: dict[date, list[Leg]] = {}
        for l in legs:
            by_exp.setdefault(l.expiry, []).append(
                Leg(l.kind, l.strike, l.expiry, l.side, l.units, l.entry, l.entry_iv)
            )
        total_mp = 0.0
        total_ml = 0.0
        total_margin = 0.0
        base_ts = self.base_frame.ts if self.base_frame is not None else now_local(self.cfg)
        for exp, exp_legs in by_exp.items():
            b = StrategyBuild(
                key="basket",
                title="Basket",
                legs=exp_legs,
                multiple=multiple,
                exit=ExitRules(0.5, 0.5),
                defined_risk=False,
                spot_at_build=self.base_spot,
                futures_at_build=self.base_spot,
            )
            mp, ml = extremes(b)
            total_mp += mp
            total_ml += ml
            tau = tau_years(base_ts, exp, self.cfg)
            if is_plain_buy(b):
                total_margin += max(-b.net_premium(), 0.0)
            else:
                m = margin_estimate(b, self.base_spot, tau, self.cfg.carry_rate, self.cfg)
                total_margin += m.broker_total

        net_prem = sum(-l.side * l.units * multiple * l.entry for l in legs)
        premium = abs(net_prem)
        sl_mult = float(sl_multiple) if sl_multiple is not None else (1.0 if finite(total_ml) else 0.5)
        tgt_frac = float(target_fraction) if target_fraction is not None else 0.5

        if premium > 0:
            default_sl = -sl_mult * premium
        else:
            default_sl = -1000.0
        if finite(total_ml):
            default_sl = max(default_sl, total_ml)
        target_base = total_mp if finite(total_mp) else max(premium, 100.0)
        default_target = tgt_frac * target_base
        return (
            round(total_mp, 2) if finite(total_mp) else None,
            round(total_ml, 2) if finite(total_ml) else None,
            round(net_prem, 2),
            round(default_sl, 2),
            round(default_target, 2),
            round(total_margin, 2),
        )

    def _build_sim_legs(self, raw_legs: list[dict], use_current_mark: bool = False) -> list[SimLeg]:
        legs: list[SimLeg] = []
        for raw in raw_legs:
            kind = Kind.parse(raw.get("kind", "U"))
            side_raw = str(raw.get("side", "inverse")).strip().lower()
            side = INVERSE if side_raw in ("inverse", "sell", "-1") else DIRECT
            strike = float(raw["strike"])
            expiry = as_day(raw["expiry"])
            units = max(1, int(raw.get("units", 1)))
            iv, base_mark = self._resolve_iv_and_mark(expiry, strike, kind)
            raw_iv = raw.get("entry_iv")
            if raw_iv not in (None, "") and finite(float(raw_iv)) and float(raw_iv) > 0:
                iv = float(raw_iv)
            leg = SimLeg(
                leg_id=f"L{next(self._leg_seq):04d}",
                kind=kind,
                side=side,
                strike=strike,
                expiry=expiry,
                units=units,
                entry=base_mark,
                entry_iv=iv,
                base_mark=base_mark,
            )
            if use_current_mark:
                px, _, _ = self._leg_price_and_greeks(leg)
                leg.entry = round(px, 2)
                leg.base_mark = leg.entry
            else:
                raw_entry = raw.get("entry")
                if raw_entry not in (None, "") and finite(float(raw_entry)) and float(raw_entry) > 0:
                    leg.entry = float(raw_entry)
                if leg.base_mark <= 0:
                    leg.base_mark = leg.entry
            legs.append(leg)
        return legs

    def preview_basket(
        self,
        raw_legs: list[dict],
        unit_multiple: int | None = None,
        sl_multiple: float | None = None,
        target_fraction: float | None = None,
    ) -> dict:
        if not raw_legs:
            return {"max_profit": None, "max_loss": None, "net_premium": 0.0, "sl_gd": 0.0, "target_gd": 0.0}
        mult = int(unit_multiple or self.unit_multiple or self.cfg.unit_multiple)
        legs: list[SimLeg] = []
        for i, raw in enumerate(raw_legs):
            kind = Kind.parse(raw.get("kind", "U"))
            side_raw = str(raw.get("side", "inverse")).strip().lower()
            side = INVERSE if side_raw in ("inverse", "sell", "-1") else DIRECT
            strike = float(raw["strike"])
            expiry = as_day(raw["expiry"])
            units = max(1, int(raw.get("units", 1)))
            iv, base_mark = self._resolve_iv_and_mark(expiry, strike, kind)
            raw_entry = raw.get("entry")
            entry = float(raw_entry) if raw_entry not in (None, "") and finite(float(raw_entry)) else base_mark
            legs.append(SimLeg(f"P{i}", kind, side, strike, expiry, units, entry, iv, base_mark))
        mp, ml, net_prem, sl_gd, target_gd, margin_req = self._structure_risk_and_levels(legs, mult, sl_multiple, target_fraction)
        return {
            "max_profit": mp,
            "max_loss": ml,
            "net_premium": net_prem,
            "sl_gd": sl_gd,
            "target_gd": target_gd,
            "margin_required": margin_req,
            "unit_multiple": mult,
        }

    def execute_basket(
        self,
        title: str,
        raw_legs: list[dict],
        frame: ChainFrame | None = None,
        source_mode: str = "synthetic",
        unit_multiple: int | None = None,
        cfg: Settings | None = None,
        sl_gd: float | None = None,
        target_gd: float | None = None,
        sl_multiple: float | None = None,
        target_fraction: float | None = None,
        trailing_sl: bool = True,
        use_current_mark: bool = False,
    ) -> SimPosition:
        if not raw_legs:
            raise ValueError("Basket is empty — add at least one leg first.")
        if cfg is not None:
            self.cfg = cfg
        if frame is not None and self.base_frame is None:
            self.seed(frame, source_mode=source_mode, cfg=self.cfg, reset_scenario=True)
        mult = int(unit_multiple or self.unit_multiple or self.cfg.unit_multiple)
        self.unit_multiple = mult
        now = self.base_frame.ts if self.base_frame is not None else now_local(self.cfg)
        legs = self._build_sim_legs(raw_legs, use_current_mark=use_current_mark)
        mp, ml, _, def_sl, def_tgt, margin_req = self._structure_risk_and_levels(legs, mult, sl_multiple, target_fraction)
        chosen_sl = float(sl_gd) if sl_gd is not None and finite(float(sl_gd)) else def_sl
        chosen_tgt = float(target_gd) if target_gd is not None and finite(float(target_gd)) else def_tgt
        note = "custom GTT SL/Target" if (sl_gd is not None or target_gd is not None) else "from max profit / max loss"
        pos = SimPosition(
            trade_id=f"S{next(self._trade_seq):04d}",
            title=str(title or "Basket trade"),
            source_mode=source_mode,
            opened_at=now,
            spot_at_entry=self.sim_spot if use_current_mark else self.base_spot,
            multiple=mult,
            legs=legs,
            sl_gd=chosen_sl,
            original_sl_gd=chosen_sl,
            target_gd=chosen_tgt,
            peak_gd=0.0,
            trailing_sl=bool(trailing_sl),
            sl_note=note,
            max_profit=mp,
            max_loss=ml,
            margin_required=margin_req,
        )
        self.positions.append(pos)
        self.evaluate_levels()
        return pos

    def place_gtt(
        self,
        title: str,
        trigger_type: str,
        trigger_value: float,
        raw_legs: list[dict],
        sl_gd: float | None = None,
        target_gd: float | None = None,
        sl_multiple: float | None = None,
        target_fraction: float | None = None,
        trailing_sl: bool = True,
        unit_multiple: int | None = None,
    ) -> GttOrder:
        if trigger_type not in GTT_TRIGGERS:
            raise ValueError(f"trigger_type must be one of {GTT_TRIGGERS}")
        tval = float(trigger_value)
        if not math.isfinite(tval) or tval <= 0:
            raise ValueError("GTT trigger price must be positive")
        if not raw_legs:
            raise ValueError("GTT order needs at least one option leg")
        mult = int(unit_multiple or self.unit_multiple or self.cfg.unit_multiple)
        gtt = GttOrder(
            gtt_id=f"G{next(self._gtt_seq):04d}",
            title=str(title or "GTT Order"),
            trigger_type=trigger_type,
            trigger_value=tval,
            legs=[dict(r) for r in raw_legs],
            sl_gd=float(sl_gd) if sl_gd not in (None, "") and finite(float(sl_gd)) else None,
            target_gd=float(target_gd) if target_gd not in (None, "") and finite(float(target_gd)) else None,
            sl_multiple=float(sl_multiple) if sl_multiple not in (None, "") else None,
            target_fraction=float(target_fraction) if target_fraction not in (None, "") else None,
            trailing_sl=bool(trailing_sl),
            unit_multiple=mult,
            created_at=localize(now_local(self.cfg), self.cfg),
        )
        self.gtts.append(gtt)
        return gtt

    def cancel_gtt(self, gtt_id: str) -> GttOrder:
        for g in self.gtts:
            if g.gtt_id == gtt_id:
                if g.status == "pending":
                    g.status = "cancelled"
                return g
        raise KeyError(f"unknown GTT {gtt_id!r}")

    def rearm_gtt(self, gtt_id: str) -> GttOrder:
        for g in self.gtts:
            if g.gtt_id == gtt_id:
                if g.status == "cancelled":
                    g.status = "pending"
                return g
        raise KeyError(f"unknown GTT {gtt_id!r}")

    def _gtt_leg_ltp(self, raw_leg: dict) -> float:
        kind = Kind.parse(raw_leg.get("kind", "U"))
        strike = float(raw_leg["strike"])
        expiry = as_day(raw_leg["expiry"])
        iv, base_mark = self._resolve_iv_and_mark(expiry, strike, kind)
        tmp = SimLeg("G", kind, DIRECT, strike, expiry, 1, base_mark, iv, base_mark)
        if self.live_mode:
            src_frame = self.last_live_frame or self.base_frame
            if src_frame is not None:
                row = src_frame.lookup(expiry, strike, kind)
                if row is not None and finite(row.mid()) and row.mid() > 0:
                    tmp.live_mark = float(row.mid())
        px, _, _ = self._leg_price_and_greeks(tmp)
        return px

    def _evaluate_gtts(self) -> None:
        now = localize(now_local(self.cfg), self.cfg)
        for g in list(self.gtts):
            if g.status != "pending":
                continue
            hit = False
            if g.trigger_type == "spot_above":
                hit = self.sim_spot >= g.trigger_value
            elif g.trigger_type == "spot_below":
                hit = self.sim_spot <= g.trigger_value
            elif g.trigger_type == "ltp_above":
                hit = self._gtt_leg_ltp(g.legs[0]) >= g.trigger_value
            elif g.trigger_type == "ltp_below":
                hit = self._gtt_leg_ltp(g.legs[0]) <= g.trigger_value
            if hit:
                pos = self.execute_basket(
                    title=f"GTT: {g.title}",
                    raw_legs=g.legs,
                    source_mode="live" if self.live_mode else self.source_mode,
                    unit_multiple=g.unit_multiple,
                    sl_gd=g.sl_gd,
                    target_gd=g.target_gd,
                    sl_multiple=g.sl_multiple,
                    target_fraction=g.target_fraction,
                    trailing_sl=g.trailing_sl,
                    use_current_mark=True,
                )
                g.status = "triggered"
                g.triggered_at = now
                g.triggered_spot = self.sim_spot
                g.trade_id = pos.trade_id

    def set_live_mode(self, enabled: bool) -> None:
        self.live_mode = bool(enabled)
        if self.live_mode:
            for pos in self.positions:
                if pos.status == "open":
                    pos.auto_exit_armed = True
        else:
            for pos in self.positions:
                for leg in pos.legs:
                    leg.live_mark = None

    def set_position_levels(
        self,
        trade_id: str,
        sl_gd: float | None = None,
        target_gd: float | None = None,
        trailing_sl: bool | None = None,
    ) -> SimPosition:
        pos = self._find_pos(trade_id)
        if sl_gd is not None:
            val = float(sl_gd)
            if not math.isfinite(val):
                raise ValueError("SL must be a finite number")
            pos.sl_gd = val
            pos.original_sl_gd = min(pos.original_sl_gd, val)
            pos.sl_note = "manual SL"
        if target_gd is not None:
            val = float(target_gd)
            if not math.isfinite(val) or val <= 0:
                raise ValueError("Target must be positive")
            pos.target_gd = val
        if trailing_sl is not None:
            pos.trailing_sl = bool(trailing_sl)
        pos.auto_exit_armed = True
        pos.levels_version += 1
        if pos.sl_note.startswith("auto-exit paused"):
            pos.sl_note = "re-armed SL/Target"
        self.evaluate_levels()
        return pos

    def sync_live_frame(self, frame: ChainFrame, cfg: Settings | None = None) -> None:
        if cfg is not None:
            self.cfg = cfg
        if self.base_frame is None:
            self.seed(frame, source_mode="live", cfg=self.cfg, reset_scenario=True)
        if finite(frame.spot) and frame.spot > 0:
            self.sim_spot = float(frame.spot)
        if finite(frame.vix) and frame.vix > 0:
            self.sim_vix = float(frame.vix)
        self.days_forward = 0.0
        self.last_live_ts = frame.ts
        for pos in self.positions:
            for leg in pos.legs:
                if leg.status != "open":
                    continue
                row = frame.lookup(leg.expiry, leg.strike, leg.kind)
                if row is not None:
                    mid = row.mid()
                    if finite(mid) and mid > 0:
                        leg.live_mark = float(mid)
                    if finite(row.iv) and row.iv > 0:
                        leg.entry_iv = float(row.iv)
        self.last_live_frame = frame
        self._evaluate_gtts()
        self.evaluate_levels()

    def _position_pnl(self, pos: SimPosition) -> float:
        total = 0.0
        for leg in pos.legs:
            qty = leg.side * leg.units * pos.multiple
            if leg.status == "open":
                px, _, _ = self._leg_price_and_greeks(leg)
                total += qty * (px - leg.entry)
            else:
                exit_px = leg.exit_price if leg.exit_price is not None else leg.entry
                total += qty * (exit_px - leg.entry)
        return total

    def evaluate_levels(self) -> None:
        for pos in self.positions:
            if pos.status != "open":
                continue
            pnl = self._position_pnl(pos)
            pos.peak_gd, pos.sl_gd, note = trail_levels(pnl, pos.peak_gd, pos.sl_gd, pos.original_sl_gd,
                                                        pos.target_gd, pos.trailing_sl)
            if note:
                pos.sl_note = note
            # A live position the exit guard watches (at this version) is exited by the guard, not here.
            guarded = self.live_mode and self.guarded.get(pos.trade_id) == pos.levels_version
            hit = level_hit(pnl, pos.sl_gd, pos.target_gd)
            if hit:
                pos.level_status = hit
                if self.auto_exit_on_levels and pos.auto_exit_armed and not guarded:
                    pos.sl_note = hit_note(hit, pos.sl_gd, pos.target_gd)
                    self._exit_legs(pos.legs, by_trader=False)
            else:
                pos.level_status = "ok"
                if not pos.auto_exit_armed:
                    pos.auto_exit_armed = True
                    if pos.sl_note.startswith("auto-exit paused"):
                        pos.sl_note = "re-armed SL/Target"

    def set_market(self, spot: float | None = None, vix: float | None = None, days_forward: float | None = None) -> None:
        if self.live_mode:
            raise ValueError("Live market monitoring is checked — uncheck Live market to edit Nifty price manually.")
        if spot is not None:
            val = float(spot)
            if not math.isfinite(val) or val <= 0:
                raise ValueError("Nifty spot price must be positive")
            self.sim_spot = val
        if vix is not None:
            val = float(vix)
            if not math.isfinite(val) or not (1.0 <= val <= 150.0):
                raise ValueError("VIX must be between 1 and 150")
            self.sim_vix = val
        if days_forward is not None:
            val = float(days_forward)
            if not math.isfinite(val) or not (0.0 <= val <= 180.0):
                raise ValueError("Days forward must be between 0 and 180")
            self.days_forward = val
        self._evaluate_gtts()
        self.evaluate_levels()

    def reset_market(self) -> None:
        self.sim_spot = self.base_spot
        self.sim_vix = self.base_vix
        self.days_forward = 0.0
        self.evaluate_levels()

    def _leg_price_and_greeks(
        self,
        leg: SimLeg,
        spot: float | None = None,
        vix: float | None = None,
        days_forward: float | None = None,
    ) -> tuple[float, Greeks, float]:
        use_live = (
            self.live_mode
            and spot is None
            and vix is None
            and days_forward is None
            and leg.live_mark is not None
            and finite(leg.live_mark)
        )
        spot = self.sim_spot if spot is None else spot
        vix = self.sim_vix if vix is None else vix
        days_forward = self.days_forward if days_forward is None else days_forward
        base_ts = self.base_frame.ts if self.base_frame is not None else now_local(self.cfg)
        base_tau = tau_years(base_ts, leg.expiry, self.cfg)
        tau = max(base_tau - days_forward / self.cfg.year_days, 0.0)
        iv_shift = (vix - self.base_vix) / 100.0
        iv = max(leg.entry_iv + iv_shift, self.cfg.iv_floor)

        if tau <= 0.0:
            px = intrinsic(leg.kind, spot, leg.strike)
            return float(px), Greeks(), iv

        unchanged = (
            abs(spot - self.base_spot) < 1e-9
            and abs(vix - self.base_vix) < 1e-9
            and abs(days_forward) < 1e-9
        )
        fwd = spot * math.exp(self.cfg.carry_rate * tau)
        greeks = black_76_greeks(fwd, leg.strike, tau, iv, self.cfg.carry_rate, leg.kind, self.cfg.year_days)
        if use_live:
            return float(leg.live_mark), greeks, iv
        if unchanged and finite(leg.base_mark) and leg.base_mark > 0:
            return float(leg.base_mark), greeks, iv
        px = black_76_value(fwd, leg.strike, tau, iv, self.cfg.carry_rate, leg.kind)
        return float(px), greeks, iv

    def _find_pos(self, trade_id: str) -> SimPosition:
        for p in self.positions:
            if p.trade_id == trade_id:
                return p
        raise KeyError(f"unknown simulation position {trade_id!r}")

    def _find_leg(self, trade_id: str, leg_id: str) -> tuple[SimPosition, SimLeg]:
        pos = self._find_pos(trade_id)
        for leg in pos.legs:
            if leg.leg_id == leg_id:
                return pos, leg
        raise KeyError(f"unknown leg {leg_id!r} in {trade_id!r}")

    def _exit_legs(self, targets: list[SimLeg], by_trader: bool = True, prices: dict | None = None,
                   spot: float | None = None, at: datetime | None = None) -> int:
        """Exit the open legs among `targets` at their current price (or `prices` by leg id, from the exit
        guard). A trader's exit bumps the position's levels_version, so a guard decision made before it lapses."""
        batch: list[tuple[SimLeg, dict]] = []
        now = at or localize(now_local(self.cfg), self.cfg)
        for leg in targets:
            if leg.status != "open":
                continue
            batch.append((leg, leg.snapshot()))
            px = (prices or {}).get(leg.leg_id)
            if px is None:
                px, _, _ = self._leg_price_and_greeks(leg)
            leg.status = "exited"
            leg.exit_price = round(float(px), 2)
            leg.exit_spot = self.sim_spot if spot is None else spot
            leg.exit_ts = now
        if batch:
            self._undo_stack.append(batch)
            if by_trader:
                for pos in self.positions:
                    if any(any(leg is b for b, _ in batch) for leg in pos.legs):
                        pos.levels_version += 1
        return len(batch)

    # ---- the exit guard process (optionselling/exit_guard.py) ---------------------------------

    def guard_book(self) -> list[dict]:
        """What the exit guard needs for each open live position: legs, levels, and the version they belong to.
        Empty unless the lab is in live mode (synthetic what-ifs have no market to watch)."""
        if not self.live_mode:
            return []
        out = []
        for pos in self.positions:
            if pos.status != "open":
                continue
            realized = sum(leg.side * leg.units * pos.multiple * ((leg.exit_price or leg.entry) - leg.entry)
                           for leg in pos.legs if leg.status != "open")
            out.append({
                "trade_id": pos.trade_id, "title": pos.title, "version": pos.levels_version,
                "multiple": pos.multiple, "realized_gd": round(realized, 2),
                "sl_gd": pos.sl_gd, "original_sl_gd": pos.original_sl_gd, "target_gd": pos.target_gd,
                "peak_gd": pos.peak_gd, "trailing_sl": pos.trailing_sl,
                "armed": bool(self.auto_exit_on_levels and pos.auto_exit_armed),
                "legs": [{"leg_id": leg.leg_id, "kind": leg.kind.value, "strike": leg.strike,
                          "expiry": leg.expiry.isoformat(), "side": leg.side, "units": leg.units, "entry": leg.entry}
                         for leg in pos.legs if leg.status == "open"],
            })
        return out

    def apply_guard_exit(self, event: dict) -> str:
        """Apply an exit the guard recorded. Returns "applied" or why not: a position the trader changed since
        (a newer levels_version), closed already, or paused, keeps the trader's decision."""
        try:
            pos = self._find_pos(str(event["trade_id"]))
        except KeyError:
            return "skipped: no such position"
        if pos.status != "open":
            return "skipped: already closed"
        if int(event["version"]) < pos.levels_version:
            return "skipped: SL/target or legs changed after the guard's check"
        if not (self.auto_exit_on_levels and pos.auto_exit_armed):
            return "skipped: auto-exit is paused for this position"
        prices = {str(k): float(v) for k, v in (event.get("prices") or {}).items()}
        legs = [leg for leg in pos.legs if leg.status == "open" and leg.leg_id in prices]
        if not legs:
            return "skipped: no open leg the guard priced"
        at = event.get("at")
        at = datetime.fromisoformat(at) if isinstance(at, str) else at
        pos.sl_gd = max(pos.sl_gd, float(event.get("sl_gd", pos.sl_gd)))
        pos.peak_gd = max(pos.peak_gd, float(event.get("peak_gd", pos.peak_gd)))
        self._exit_legs(legs, by_trader=False, prices=prices, spot=event.get("spot"), at=at)
        pos.level_status = str(event.get("hit") or "sl_hit")
        pos.sl_note = f"{event.get('note') or hit_note(pos.level_status, pos.sl_gd, pos.target_gd)} (exit guard)"
        return "applied"

    def exit_leg(self, trade_id: str, leg_id: str) -> int:
        _, leg = self._find_leg(trade_id, leg_id)
        return self._exit_legs([leg])

    def exit_position(self, trade_id: str) -> int:
        pos = self._find_pos(trade_id)
        return self._exit_legs(pos.legs)

    def exit_all(self) -> int:
        return self._exit_legs([leg for pos in self.positions for leg in pos.legs])

    def _after_reopen(self, pos: SimPosition) -> None:
        """Pause auto-exit if reopened while SL/Target is breached so ticks or nudges don't re-exit immediately."""
        pnl = self._position_pnl(pos)
        breached = (
            pos.level_status in ("sl_hit", "target_hit")
            or pnl <= pos.sl_gd
            or (pos.target_gd > 0 and pnl >= pos.target_gd)
        )
        pos.levels_version += 1
        if breached:
            pos.auto_exit_armed = False
            pos.sl_note = "auto-exit paused after reopen (Update SL/Target to re-arm)"
        else:
            pos.level_status = "ok"

    def reopen_leg(self, trade_id: str, leg_id: str) -> int:
        pos, leg = self._find_leg(trade_id, leg_id)
        if leg.status != "exited":
            return 0
        leg.status = "open"
        leg.exit_price = None
        leg.exit_spot = None
        leg.exit_ts = None
        self._after_reopen(pos)
        return 1

    def reopen_position(self, trade_id: str) -> int:
        pos = self._find_pos(trade_id)
        count = 0
        for leg in pos.legs:
            if leg.status == "exited":
                leg.status = "open"
                leg.exit_price = None
                leg.exit_spot = None
                leg.exit_ts = None
                count += 1
        if count:
            self._after_reopen(pos)
        return count

    def undo_exit(self) -> int:
        while self._undo_stack:
            batch = self._undo_stack.pop()
            restored = 0
            affected: list[SimPosition] = []
            for leg, snap in batch:
                if leg.status == "exited":
                    leg.restore(snap)
                    restored += 1
                    for pos in self.positions:
                        if any(l is leg for l in pos.legs) and pos not in affected:
                            affected.append(pos)
            if restored:
                for pos in affected:
                    self._after_reopen(pos)
                return restored
        # Fallback if _undo_stack was empty while exited legs still remain:
        # reopen the latest exit timestamp batch (single leg or multi-leg exit).
        exited = [
            (pos, leg)
            for pos in self.positions
            for leg in pos.legs
            if leg.status == "exited"
        ]
        if exited:
            latest_ts = max(item[1].exit_ts.timestamp() if item[1].exit_ts else 0.0 for item in exited)
            restored = 0
            affected: list[SimPosition] = []
            for pos, leg in exited:
                ts_val = leg.exit_ts.timestamp() if leg.exit_ts else 0.0
                if abs(latest_ts - ts_val) <= 0.1:
                    leg.status = "open"
                    leg.exit_price = None
                    leg.exit_spot = None
                    leg.exit_ts = None
                    restored += 1
                    if pos not in affected:
                        affected.append(pos)
            for pos in affected:
                self._after_reopen(pos)
            return restored
        return 0

    def undo_all_exits(self) -> int:
        count = 0
        affected: list[SimPosition] = []
        for pos in self.positions:
            pos_restored = 0
            for leg in pos.legs:
                if leg.status == "exited":
                    leg.status = "open"
                    leg.exit_price = None
                    leg.exit_spot = None
                    leg.exit_ts = None
                    count += 1
                    pos_restored += 1
            if pos_restored:
                affected.append(pos)
        self._undo_stack.clear()
        for pos in affected:
            self._after_reopen(pos)
        return count

    def remove_position(self, trade_id: str) -> SimPosition:
        """Delete one position from the lab, open or not, without an exit (its P and L is not kept). Its legs leave
        the undo history too, so Undo cannot bring them back."""
        pos = self._find_pos(trade_id)
        self.positions.remove(pos)
        legs = {id(leg) for leg in pos.legs}
        self._undo_stack = [kept for kept in ([(leg, snap) for leg, snap in batch if id(leg) not in legs]
                                              for batch in self._undo_stack) if kept]
        self.guarded.pop(trade_id, None)
        return pos

    def clear(self) -> None:
        self.positions.clear()
        self.gtts.clear()
        self._undo_stack.clear()

    def state(self) -> dict:
        open_gd = 0.0
        realized_gd = 0.0
        net_delta = net_gamma = net_theta = net_vega = 0.0
        open_legs: list[tuple[SimPosition, SimLeg]] = []
        pos_views: list[dict] = []

        for pos in self.positions:
            p_open_gd = p_real_gd = 0.0
            p_delta = p_gamma = p_theta = p_vega = 0.0
            leg_views: list[dict] = []
            for leg in pos.legs:
                sim_px, greeks, iv_eff = self._leg_price_and_greeks(leg)
                qty = leg.units * pos.multiple
                signed_qty = leg.side * qty
                if leg.status == "open":
                    pnl = signed_qty * (sim_px - leg.entry)
                    p_open_gd += pnl
                    p_delta += greeks.delta * signed_qty
                    p_gamma += greeks.gamma * signed_qty
                    p_theta += greeks.theta * signed_qty
                    p_vega += greeks.vega * signed_qty
                    open_legs.append((pos, leg))
                else:
                    exit_px = leg.exit_price if leg.exit_price is not None else sim_px
                    pnl = signed_qty * (exit_px - leg.entry)
                    p_real_gd += pnl

                leg_views.append({
                    "leg_id": leg.leg_id,
                    "action": "BUY" if leg.side == DIRECT else "SELL",
                    "side": "direct" if leg.side == DIRECT else "inverse",
                    "kind": leg.kind.value,
                    "option_type": "CE" if leg.kind is Kind.UPPER else "PE",
                    "expiry": leg.expiry.isoformat(),
                    "strike": leg.strike,
                    "units": leg.units,
                    "qty": qty,
                    "entry": leg.entry,
                    "mark": sim_px,
                    "iv": iv_eff,
                    "pnl": pnl,
                    "status": leg.status,
                    "exit_price": leg.exit_price,
                    "exit_spot": leg.exit_spot,
                    "exit_ts": leg.exit_ts.isoformat() if leg.exit_ts else None,
                })

            open_gd += p_open_gd
            realized_gd += p_real_gd
            net_delta += p_delta
            net_gamma += p_gamma
            net_theta += p_theta
            net_vega += p_vega
            pos_views.append({
                "trade_id": pos.trade_id,
                "title": pos.title,
                "source_mode": pos.source_mode,
                "opened_at": pos.opened_at.isoformat(),
                "spot_at_entry": pos.spot_at_entry,
                "multiple": pos.multiple,
                "status": pos.status,
                "open_pnl": p_open_gd,
                "realized_pnl": p_real_gd,
                "total_pnl": p_open_gd + p_real_gd,
                "sl_gd": pos.sl_gd,
                "original_sl_gd": pos.original_sl_gd,
                "target_gd": pos.target_gd,
                "peak_gd": pos.peak_gd,
                "trailing_sl": pos.trailing_sl,
                "sl_note": pos.sl_note,
                "level_status": pos.level_status,
                "auto_exit_armed": pos.auto_exit_armed,
                "max_profit": pos.max_profit,
                "max_loss": pos.max_loss,
                "margin_required": pos.margin_required,
                "net_greeks": {
                    "delta": p_delta,
                    "gamma": p_gamma,
                    "theta": p_theta,
                    "vega": p_vega,
                },
                "legs": leg_views,
            })

        # Payoff curve across +/- 5% around current simulated spot (or base spot).
        center = self.base_spot or self.sim_spot or 24000.0
        lo = min(center, self.sim_spot) * 0.96
        hi = max(center, self.sim_spot) * 1.04
        grid = np.linspace(lo, hi, 81)
        curve_now = np.full_like(grid, realized_gd)
        curve_exp = np.full_like(grid, realized_gd)
        for pos, leg in open_legs:
            qty = leg.side * leg.units * pos.multiple
            for idx, sp in enumerate(grid):
                px_now, _, _ = self._leg_price_and_greeks(leg, spot=float(sp))
                px_exp = intrinsic(leg.kind, float(sp), leg.strike)
                curve_now[idx] += qty * (px_now - leg.entry)
                curve_exp[idx] += qty * (px_exp - leg.entry)

        has_exited = any(leg.status == "exited" for p in self.positions for leg in p.legs)
        max_days = 10.0
        if self.positions and self.base_frame is not None:
            taus = [tau_years(self.base_frame.ts, leg.expiry, self.cfg) * self.cfg.year_days for p in self.positions for leg in p.legs]
            if taus:
                max_days = max(0.5, round(max(taus), 2))

        return {
            "seeded": self.base_frame is not None,
            "live_mode": self.live_mode,
            "auto_exit_on_levels": self.auto_exit_on_levels,
            "last_live_ts": self.last_live_ts.isoformat() if self.last_live_ts else None,
            "source_mode": self.source_mode,
            "base_ts": self.base_frame.ts.isoformat() if self.base_frame is not None else None,
            "base_spot": self.base_spot,
            "sim_spot": self.sim_spot,
            "spot_change": self.sim_spot - self.base_spot,
            "spot_change_pct": ((self.sim_spot - self.base_spot) / self.base_spot * 100.0) if self.base_spot else 0.0,
            "base_vix": self.base_vix,
            "sim_vix": self.sim_vix,
            "days_forward": self.days_forward,
            "max_days_forward": max_days,
            "unit_multiple": self.unit_multiple,
            "open_pnl": open_gd,
            "realized_pnl": realized_gd,
            "total_pnl": open_gd + realized_gd,
            "margin_required": round(sum(p.margin_required for p in self.positions if p.status == "open"), 2),
            "net_greeks": {
                "delta": net_delta,
                "gamma": net_gamma,
                "theta": net_theta,
                "vega": net_vega,
            },
            "positions": pos_views,
            "gtts": [
                {
                    "gtt_id": g.gtt_id,
                    "title": g.title,
                    "trigger_type": g.trigger_type,
                    "trigger_value": g.trigger_value,
                    "legs": g.legs,
                    "sl_gd": g.sl_gd,
                    "target_gd": g.target_gd,
                    "trailing_sl": g.trailing_sl,
                    "unit_multiple": g.unit_multiple,
                    "status": g.status,
                    "created_at": g.created_at.isoformat() if g.created_at else None,
                    "triggered_at": g.triggered_at.isoformat() if g.triggered_at else None,
                    "triggered_spot": g.triggered_spot,
                    "trade_id": g.trade_id,
                }
                for g in self.gtts
            ],
            "can_undo": bool(self._undo_stack) or has_exited,
            "has_open": bool(open_legs),
            "has_exited": has_exited,
            "curve": {
                "prices": grid.tolist(),
                "now": curve_now.tolist(),
                "at_expiry": curve_exp.tolist(),
            },
        }
