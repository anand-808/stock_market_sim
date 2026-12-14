"""History helpers built on the telemetry store: the ATM IV series and its percentile."""
from __future__ import annotations

from datetime import datetime

from .config import DEFAULT, Settings
from .model import finite
from .pricing import PricedChain, atm_iv, percentile_rank, price_chain


def atm_iv_series(store, start: datetime, end: datetime, kinds: tuple[str, ...] = ("eod", "import"),
                       cfg: Settings = DEFAULT) -> list[tuple[datetime, float]]:
    """ATM IV of the nearest expiry for each stored snapshot of the given kinds."""
    out = []
    for cap in store.captures_between(start, end, kinds=kinds):
        frame = store.load_frame(cap["capture_id"])
        try:
            priced = price_chain(frame, cfg)
        except ValueError:
            continue
        expiry = priced.nearest_expiry()
        if expiry is None:
            continue
        iv = atm_iv(priced, expiry)
        if finite(iv):
            out.append((frame.ts, iv))
    return out


def iv_percentile_now(store, priced: PricedChain, start: datetime, end: datetime,
                      kinds: tuple[str, ...] = ("eod", "import"), cfg: Settings = DEFAULT) -> float:
    """Where today's ATM IV sits against its own stored history (0 to 100)."""
    expiry = priced.nearest_expiry()
    if expiry is None:
        return float("nan")
    history = [iv for _, iv in atm_iv_series(store, start, end, kinds, cfg)]
    return percentile_rank(atm_iv(priced, expiry), history)
