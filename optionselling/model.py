"""Core records: option chain rows and frames, and calendar events."""
from __future__ import annotations

import math
from collections import Counter
from dataclasses import asdict, dataclass, field, fields
from datetime import date, datetime, time
from enum import Enum


class Kind(str, Enum):
    """Call or put option."""

    UPPER = "U"
    LOWER = "L"

    @classmethod
    def parse(cls, value: "Kind | str") -> "Kind":
        if isinstance(value, Kind):
            return value
        text = str(value).strip().casefold()
        if text in ("u", "upper"):
            return cls.UPPER
        if text in ("l", "lower"):
            return cls.LOWER
        raise ValueError(f"unknown kind: {value!r}")


def as_float(value) -> float:
    """Float conversion that maps None, blanks and junk to NaN."""
    if value is None:
        return math.nan
    if isinstance(value, str) and not value.strip():
        return math.nan
    try:
        return float(value)
    except (TypeError, ValueError):
        return math.nan


def as_day(value) -> date:
    if isinstance(value, datetime):
        return value.date()
    if isinstance(value, date):
        return value
    return date.fromisoformat(str(value).strip()[:10])


def finite(value) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(value)


@dataclass
class ChainRow:
    """One option in a option chain snapshot."""

    expiry: date
    strike: float
    kind: Kind
    ltp: float = math.nan
    bid: float = math.nan
    ask: float = math.nan
    bid_qty: float = 0.0
    ask_qty: float = 0.0
    volume: float = 0.0
    oi: float = 0.0
    iv: float = math.nan  # IV as shown by the broker, if any

    def __post_init__(self) -> None:
        self.expiry = as_day(self.expiry)
        self.strike = float(self.strike)
        self.kind = Kind.parse(self.kind)
        for name in ("ltp", "bid", "ask", "iv"):
            setattr(self, name, as_float(getattr(self, name)))
        for name in ("bid_qty", "ask_qty", "volume", "oi"):
            value = as_float(getattr(self, name))
            setattr(self, name, 0.0 if math.isnan(value) else value)

    def mid(self) -> float:
        """Midpoint of bid and ask when both are valid, else LTP."""
        if self.bid > 0 and self.ask > 0 and self.ask >= self.bid:
            return 0.5 * (self.bid + self.ask)
        return self.ltp

    def key(self) -> tuple[date, float, Kind]:
        return (self.expiry, self.strike, self.kind)

    def to_record(self) -> dict:
        rec = asdict(self)
        rec["expiry"] = self.expiry.isoformat()
        rec["kind"] = self.kind.value
        return rec

    @classmethod
    def from_record(cls, rec: dict) -> "ChainRow":
        names = {f.name for f in fields(cls)}
        return cls(**{k: v for k, v in rec.items() if k in names})


@dataclass
class ChainFrame:
    """A full option chain snapshot with the market state at that moment."""

    ts: datetime
    spot: float
    rows: list[ChainRow] = field(default_factory=list)
    futures: float = math.nan
    vix: float = math.nan
    source: str = "feed"

    def __post_init__(self) -> None:
        self.spot = as_float(self.spot)
        self.futures = as_float(self.futures)
        self.vix = as_float(self.vix)

    def expiries(self) -> list[date]:
        return sorted({r.expiry for r in self.rows})

    def nearest_expiry(self, on_or_after: date | None = None) -> date | None:
        day = on_or_after or self.ts.date()
        later = [h for h in self.expiries() if h >= day]
        return later[0] if later else None

    def rows_for(self, expiry: date, kind: Kind | str | None = None) -> list[ChainRow]:
        want = Kind.parse(kind) if kind is not None else None
        picked = [r for r in self.rows if r.expiry == expiry and (want is None or r.kind is want)]
        return sorted(picked, key=lambda r: (r.strike, r.kind.value))

    def strikes(self, expiry: date) -> list[float]:
        return sorted({r.strike for r in self.rows if r.expiry == expiry})

    def index(self) -> dict[tuple[date, float, Kind], ChainRow]:
        return {r.key(): r for r in self.rows}

    def lookup(self, expiry: date, strike: float, kind: Kind | str) -> ChainRow | None:
        want = Kind.parse(kind)
        for r in self.rows:
            if r.expiry == expiry and r.strike == strike and r.kind is want:
                return r
        return None

    def strike_step(self, expiry: date, fallback: float = 50.0) -> float:
        """Most common distance between neighbouring strikes."""
        strikes = self.strikes(expiry)
        diffs = [round(b - a, 6) for a, b in zip(strikes, strikes[1:]) if b - a > 0]
        if not diffs:
            return fallback
        return Counter(diffs).most_common(1)[0][0]

    def to_record(self) -> dict:
        return {
            "ts": self.ts.isoformat(),
            "spot": self.spot,
            "futures": self.futures,
            "vix": self.vix,
            "source": self.source,
            "rows": [r.to_record() for r in self.rows],
        }

    @classmethod
    def from_record(cls, rec: dict) -> "ChainFrame":
        return cls(
            ts=datetime.fromisoformat(rec["ts"]),
            spot=rec.get("spot"),
            rows=[ChainRow.from_record(r) for r in rec.get("rows", [])],
            futures=rec.get("futures"),
            vix=rec.get("vix"),
            source=rec.get("source", "feed"),
        )


EVENT_CATEGORIES = (
    "expiry",
    "rbi",
    "fed",
    "budget",
    "results",
    "global",
    "holiday",
    "other",
)


@dataclass
class Event:
    """A scheduled event on the event calendar."""

    day: date
    category: str
    title: str
    importance: int = 1  # 1 low, 2 medium, 3 high
    at: time | None = None
    source: str = "manual"

    def __post_init__(self) -> None:
        self.day = as_day(self.day)
        if self.category not in EVENT_CATEGORIES:
            raise ValueError(f"category must be one of {EVENT_CATEGORIES}")
        if self.importance not in (1, 2, 3):
            raise ValueError("importance must be 1, 2 or 3")
        if isinstance(self.at, str):
            self.at = time.fromisoformat(self.at)
