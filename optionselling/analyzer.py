"""Step 4: chain analyzer.

Reads the option chain and finds where activity and likely support and resistance sit:
call wall and put wall, OI change per strike read with the price move, volume per strike,
PCR by OI and by volume, max pain, IV skew, market depth imbalance at near
strikes, and distance from the spot to each wall.

Every number here is a feature to be tested, not a fact: OI does not show which side holds the
options, walls shift quickly during the day, and depth is shallow with orders that can be pulled.
"""
from __future__ import annotations

import math
from collections import Counter
from dataclasses import dataclass, field
from datetime import date, datetime, timedelta

from .clock import tau_years
from .config import DEFAULT, Settings
from .model import Kind, ChainFrame, ChainRow, finite

LONG_BUILD_UP = "long build-up"     # price up, OI up
SHORT_BUILD_UP = "short build-up"     # price down, OI up
SHORT_COVERING = "short covering"     # price up, OI down
LONG_UNWINDING = "long unwinding"   # price down, OI down
FLAT = "flat"
BUILDUP_LABELS = (LONG_BUILD_UP, SHORT_BUILD_UP, SHORT_COVERING, LONG_UNWINDING, FLAT)

CAUTION = (
    "Cautions: OI does not show which side holds the options; walls shift quickly during the day; "
    "depth is shallow and orders can be pulled. Treat these as features to test."
)


def classify_buildup(price_change: float, oi_change: float, price_eps: float = 0.0, oi_eps: float = 0.0) -> str:
    """Label one strike's move from the change in price and the change in OI."""
    if not (finite(price_change) and finite(oi_change)):
        return FLAT
    if abs(price_change) <= price_eps or abs(oi_change) <= oi_eps:
        return FLAT
    if oi_change > 0:
        return LONG_BUILD_UP if price_change > 0 else SHORT_BUILD_UP
    return SHORT_COVERING if price_change > 0 else LONG_UNWINDING


@dataclass
class WallInfo:
    strike: float
    oi: float
    distance_points: float  # strike minus spot
    distance_pct: float


@dataclass
class StrikeActivity:
    strike: float
    upper_oi: float = 0.0
    lower_oi: float = 0.0
    upper_volume: float = 0.0
    lower_volume: float = 0.0
    upper_oi_change: float = math.nan
    lower_oi_change: float = math.nan
    upper_price_change: float = math.nan
    lower_price_change: float = math.nan
    upper_label: str | None = None
    lower_label: str | None = None


@dataclass
class ChainFeatures:
    ts: datetime
    expiry: date
    days_to_expiry: float
    spot: float
    vix: float
    strike_step: float
    call_wall: WallInfo | None
    put_wall: WallInfo | None
    top_walls: list[WallInfo]
    top_troughs: list[WallInfo]
    pcr_oi: float
    pcr_volume: float
    max_pain: float
    max_pain_distance: float
    asymmetry: float          # IV of lower minus IV of upper at matching delta
    curve_asymmetry: float    # same from the IV smile at a fixed percent distance
    queue_imbalance: float    # (bid qty - ask qty) / total at near strikes
    queue_imbalance_by_option: dict[str, float]
    buildup_counts: dict[str, int]
    volume_leader_upper: float
    volume_leader_lower: float
    activity: list[StrikeActivity] = field(default_factory=list)

    def as_dict(self) -> dict[str, float]:
        """Flat scalar features for storage or later models."""
        out: dict[str, float] = {
            "spot": self.spot,
            "vix": self.vix,
            "days_to_expiry": self.days_to_expiry,
            "pcr_oi": self.pcr_oi,
            "pcr_volume": self.pcr_volume,
            "max_pain": self.max_pain,
            "max_pain_distance": self.max_pain_distance,
            "asymmetry": self.asymmetry,
            "curve_asymmetry": self.curve_asymmetry,
            "queue_imbalance": self.queue_imbalance,
            "volume_leader_upper": self.volume_leader_upper,
            "volume_leader_lower": self.volume_leader_lower,
        }
        for name, info in (("call_wall", self.call_wall), ("put_wall", self.put_wall)):
            out[name] = info.strike if info else math.nan
            out[f"{name}_oi"] = info.oi if info else math.nan
            out[f"{name}_distance"] = info.distance_points if info else math.nan
            out[f"{name}_distance_pct"] = info.distance_pct if info else math.nan
        for label in BUILDUP_LABELS:
            out["count_" + label.replace(" ", "_").replace("-", "_")] = float(self.buildup_counts.get(label, 0))
        return out


# --------------------------------------------------------------------------------------------
# Building blocks
# --------------------------------------------------------------------------------------------


def _wall_info(strike: float, oi: float, spot: float) -> WallInfo:
    distance = strike - spot
    pct = distance / spot * 100.0 if finite(spot) and spot else math.nan
    return WallInfo(strike, oi, distance, pct)


def top_levels(rows: list[ChainRow], kind: Kind, spot: float, count: int = 3) -> list[WallInfo]:
    """Strikes with the highest OI for one kind, largest first."""
    totals: dict[float, float] = {}
    for r in rows:
        if r.kind is kind:
            totals[r.strike] = totals.get(r.strike, 0.0) + r.oi
    ranked = sorted(((strike, oi) for strike, oi in totals.items() if oi > 0), key=lambda t: (-t[1], t[0]))
    return [_wall_info(strike, oi, spot) for strike, oi in ranked[:count]]


def density_levels(frame: ChainFrame, expiry: date | None = None) -> dict[str, float]:
    """{"call_wall": strike, "put_wall": strike} for a expiry (nearest by default)."""
    expiry = expiry or frame.nearest_expiry()
    rows = frame.rows_for(expiry) if expiry else []
    walls = top_levels(rows, Kind.UPPER, frame.spot, 1)
    troughs = top_levels(rows, Kind.LOWER, frame.spot, 1)
    return {
        "call_wall": walls[0].strike if walls else math.nan,
        "put_wall": troughs[0].strike if troughs else math.nan,
    }


def max_pain(rows: list[ChainRow]) -> float:
    """Strike where the total intrinsic value owed to holders across all strikes is smallest."""
    upper: dict[float, float] = {}
    lower: dict[float, float] = {}
    for r in rows:
        book = upper if r.kind is Kind.UPPER else lower
        book[r.strike] = book.get(r.strike, 0.0) + r.oi
    strikes = sorted(set(upper) | set(lower))
    if not strikes:
        return math.nan

    def owed(level: float) -> float:
        return (sum(oi * max(level - k, 0.0) for k, oi in upper.items())
                + sum(oi * max(k - level, 0.0) for k, oi in lower.items()))

    return min(strikes, key=lambda n: (owed(n), n))


def put_call_ratio(rows: list[ChainRow], attr: str = "oi") -> float:
    """PCR: lower total over upper total for `attr` ("oi" or "volume")."""
    upper = sum(getattr(r, attr) for r in rows if r.kind is Kind.UPPER)
    lower = sum(getattr(r, attr) for r in rows if r.kind is Kind.LOWER)
    return lower / upper if upper > 0 else math.nan


def queue_imbalance(rows: list[ChainRow], center: float, step: float, near_steps: int = 3) -> tuple[float, dict[str, float]]:
    """Bid versus ask quantity at the strikes within `near_steps` of `center`."""
    near = [r for r in rows if abs(r.strike - center) <= near_steps * step + 1e-9]
    by_option: dict[str, float] = {}
    total_in = total_out = 0.0
    for r in near:
        size = r.bid_qty + r.ask_qty
        by_option[f"{r.strike:g}{r.kind.value}"] = (r.bid_qty - r.ask_qty) / size if size > 0 else math.nan
        total_in += r.bid_qty
        total_out += r.ask_qty
    total = total_in + total_out
    return ((total_in - total_out) / total if total > 0 else math.nan), by_option


def _activity(rows: list[ChainRow], prev: ChainFrame | None, spot: float, price_basis: str,
              price_eps: float, oi_eps_frac: float) -> list[StrikeActivity]:
    prev_index = prev.index() if prev is not None else {}
    spot_move = spot - prev.spot if prev is not None else math.nan
    by_strike: dict[float, StrikeActivity] = {}
    for r in rows:
        item = by_strike.setdefault(r.strike, StrikeActivity(strike=r.strike))
        old = prev_index.get(r.key())
        oi_change = r.oi - old.oi if old is not None else math.nan
        if price_basis == "spot":
            price_change = spot_move
        elif old is not None and finite(r.ltp) and finite(old.ltp):
            price_change = r.ltp - old.ltp
        else:
            price_change = math.nan
        label = None
        if old is not None:
            label = classify_buildup(price_change, oi_change, price_eps, oi_eps_frac * old.oi)
        prefix = "upper" if r.kind is Kind.UPPER else "lower"
        setattr(item, f"{prefix}_oi", item.__dict__[f"{prefix}_oi"] + r.oi)
        setattr(item, f"{prefix}_volume", item.__dict__[f"{prefix}_volume"] + r.volume)
        setattr(item, f"{prefix}_oi_change", oi_change)
        setattr(item, f"{prefix}_price_change", price_change)
        setattr(item, f"{prefix}_label", label)
    return [by_strike[n] for n in sorted(by_strike)]


def _leader(rows: list[ChainRow], kind: Kind) -> float:
    picked = [r for r in rows if r.kind is kind and r.volume > 0]
    if not picked:
        return math.nan
    return min(picked, key=lambda r: (-r.volume, r.strike)).strike


# --------------------------------------------------------------------------------------------
# Analysis
# --------------------------------------------------------------------------------------------


def analyze(frame: ChainFrame, expiry: date | None = None, prev: ChainFrame | None = None, priced=None,
            near_steps: int = 3, asymmetry_delta: float = 0.25, curve_asymmetry_pct: float = 0.02,
            price_basis: str = "option", price_eps: float = 0.0, oi_eps_frac: float = 0.0, top: int = 3,
            cfg: Settings = DEFAULT) -> ChainFeatures:
    """Features for one snapshot.

    prev: the previous snapshot, for OI change and build-up labels.
    priced: a PricedChain for the same frame, for IV skew.
    price_basis: "option" reads each option's own LTP change; "spot" reads the spot move.
    """
    if price_basis not in ("option", "spot"):
        raise ValueError("price_basis must be 'option' or 'spot'")
    expiry = expiry or frame.nearest_expiry()
    if expiry is None:
        raise ValueError("frame has no expiry on or after its own date")
    rows = frame.rows_for(expiry)
    if not rows:
        raise ValueError(f"no rows for expiry {expiry}")
    spot = frame.spot
    step = frame.strike_step(expiry, cfg.strike_step)
    center = min(frame.strikes(expiry), key=lambda n: (abs(n - spot), n))

    walls = top_levels(rows, Kind.UPPER, spot, top)
    troughs = top_levels(rows, Kind.LOWER, spot, top)
    activity = _activity(rows, prev, spot, price_basis, price_eps, oi_eps_frac)
    counts = Counter()
    for item in activity:
        for label in (item.upper_label, item.lower_label):
            if label is not None:
                counts[label] += 1

    asymmetry = curve_asymmetry = math.nan
    if priced is not None and expiry in priced.rows:
        low_row = priced.nearest_delta(expiry, Kind.LOWER, -asymmetry_delta)
        up_row = priced.nearest_delta(expiry, Kind.UPPER, asymmetry_delta)
        if low_row is not None and up_row is not None and finite(low_row.iv) and finite(up_row.iv):
            asymmetry = low_row.iv - up_row.iv
        curve = priced.curves.get(expiry)
        if curve is not None:
            curve_asymmetry = curve.asymmetry_pct(curve_asymmetry_pct)

    extremum = max_pain(rows)
    imbalance, imbalance_by_option = queue_imbalance(rows, center, step, near_steps)
    if priced is not None and expiry in priced.taus:
        days = priced.taus[expiry] * cfg.year_days
    else:
        days = tau_years(frame.ts, expiry, cfg) * cfg.year_days

    return ChainFeatures(
        ts=frame.ts,
        expiry=expiry,
        days_to_expiry=days,
        spot=spot,
        vix=frame.vix,
        strike_step=step,
        call_wall=walls[0] if walls else None,
        put_wall=troughs[0] if troughs else None,
        top_walls=walls,
        top_troughs=troughs,
        pcr_oi=put_call_ratio(rows, "oi"),
        pcr_volume=put_call_ratio(rows, "volume"),
        max_pain=extremum,
        max_pain_distance=extremum - spot if finite(extremum) else math.nan,
        asymmetry=asymmetry,
        curve_asymmetry=curve_asymmetry,
        queue_imbalance=imbalance,
        queue_imbalance_by_option=imbalance_by_option,
        buildup_counts={label: counts.get(label, 0) for label in BUILDUP_LABELS},
        volume_leader_upper=_leader(rows, Kind.UPPER),
        volume_leader_lower=_leader(rows, Kind.LOWER),
        activity=activity,
    )


def _fmt(value: float, spec: str = ",.2f", missing: str = "n/a") -> str:
    return format(value, spec) if finite(value) else missing


def summary_text(f: ChainFeatures) -> str:
    """Readable summary of one snapshot's features."""
    lines = [
        f"Chain summary {f.ts:%Y-%m-%d %H:%M}  expiry {f.expiry} ({f.days_to_expiry:.2f} days)",
        f"Spot {_fmt(f.spot)}   VIX {_fmt(f.vix)}",
    ]
    for label, info in (("Call wall  ", f.call_wall), ("Put wall", f.put_wall)):
        if info:
            lines.append(
                f"{label} {info.strike:,.0f}  OI {info.oi:,.0f}  "
                f"{info.distance_points:+,.1f} pts ({info.distance_pct:+.2f}%)"
            )
    if len(f.top_walls) > 1:
        lines.append("Next walls     " + ", ".join(f"{p.strike:,.0f} ({p.distance_points:+,.0f})" for p in f.top_walls[1:]))
    if len(f.top_troughs) > 1:
        lines.append("Next troughs   " + ", ".join(f"{p.strike:,.0f} ({p.distance_points:+,.0f})" for p in f.top_troughs[1:]))
    lines.append(f"PCR by OI {_fmt(f.pcr_oi)} | by volume {_fmt(f.pcr_volume)}")
    lines.append(
        f"Max pain {_fmt(f.max_pain, ',.0f')} ({_fmt(f.max_pain_distance, '+,.0f')} pts)"
    )
    if finite(f.asymmetry):
        side = "lower richer" if f.asymmetry > 0 else "upper richer"
        lines.append(f"IV skew {f.asymmetry * 100:+.2f} IV pts ({side})")
    if finite(f.curve_asymmetry):
        lines.append(f"IV smile asymmetry {f.curve_asymmetry * 100:+.2f} IV pts")
    if finite(f.queue_imbalance):
        side = "bid heavier" if f.queue_imbalance > 0 else "ask heavier"
        lines.append(f"Market depth imbalance near strikes {f.queue_imbalance:+.2f} ({side})")
    lines.append(
        f"Volume leaders: upper {_fmt(f.volume_leader_upper, ',.0f')}, lower {_fmt(f.volume_leader_lower, ',.0f')}"
    )
    if any(f.buildup_counts.get(label, 0) for label in BUILDUP_LABELS):
        lines.append("OI change: " + ", ".join(f"{label} {f.buildup_counts[label]}" for label in BUILDUP_LABELS))
    lines.append(CAUTION)
    return "\n".join(lines)


# --------------------------------------------------------------------------------------------
# First test: does wall distance carry information?
# --------------------------------------------------------------------------------------------


def wall_band_study(pairs) -> dict[str, float]:
    """How often the later spot stays inside [put wall, call wall].

    pairs: iterable of (ChainFeatures, later_spot). The baseline is a band of the same width
    centred on the spot at the time of the features; a useful wall signal should beat it.
    """
    samples = hits = baseline_hits = 0
    for feats, later in pairs:
        if not (feats.call_wall and feats.put_wall and finite(later)):
            continue
        low, high = sorted((feats.put_wall.strike, feats.call_wall.strike))
        width = high - low
        if width <= 0:
            continue
        samples += 1
        hits += low <= later <= high
        baseline_hits += feats.spot - width / 2 <= later <= feats.spot + width / 2
    if not samples:
        return {"samples": 0, "band_hit_rate": math.nan, "baseline_hit_rate": math.nan, "lift": math.nan}
    return {
        "samples": samples,
        "band_hit_rate": hits / samples,
        "baseline_hit_rate": baseline_hits / samples,
        "lift": (hits - baseline_hits) / samples,
    }


def pairs_from_store(store, start: datetime, end: datetime, lookahead_minutes: float = 60.0,
                     cfg: Settings = DEFAULT) -> list[tuple[ChainFeatures, float]]:
    """(features, spot `lookahead_minutes` later) for each intraday snapshot, same day only."""
    out = []
    for cap in store.captures_between(start, end, kinds=("intraday",)):
        frame = store.load_frame(cap["capture_id"])
        later = store.replay_chain(frame.ts + timedelta(minutes=lookahead_minutes), kinds=("intraday",))
        if later is None or later.capture_id == cap["capture_id"] or later.frame.ts.date() != frame.ts.date():
            continue
        try:
            out.append((analyze(frame, cfg=cfg), later.frame.spot))
        except ValueError:
            continue
    return out
