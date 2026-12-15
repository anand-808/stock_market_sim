"""Range calibration from the track record, kept in the desk's memory.

The track record shows how often each model's range held. When the gap model's 90% range held on fewer than
90% of past nights, every gap distribution the desk draws (Models page, overnight planner, carry decision) is
widened around its median by `scale("gap")` so that it would have held 90% of the time; the same for the fall
model's 10-90% range (display only: decisions use its median). Scales are worked out from the forecasts already
scored, so they only ever use the past. 1.0 (no change) until the desk sets them; training and the track
record's own forecasts always use the raw ranges.
"""
from __future__ import annotations

import threading

import numpy as np

_LOCK = threading.Lock()
_SCALES: dict[str, float] = {}
_INFO: dict[str, dict] = {}


def scale(name: str) -> float:
    with _LOCK:
        return _SCALES.get(name, 1.0)


def info() -> dict:
    with _LOCK:
        return {k: dict(v) for k, v in _INFO.items()}


def set_scale(name: str, value: float | None, **details) -> None:
    with _LOCK:
        if value is None:
            _SCALES.pop(name, None)
            _INFO.pop(name, None)
        else:
            _SCALES[name] = float(value)
            _INFO[name] = {"scale": float(value), **details}


def reset() -> None:
    with _LOCK:
        _SCALES.clear()
        _INFO.clear()


def widen(values, s: float):
    """Spread `values` around their median by `s` (1.0 returns them unchanged)."""
    arr = np.asarray(values, dtype=float)
    if s == 1.0 or not len(arr):
        return arr
    mid = float(np.median(arr))
    return mid + s * (arr - mid)
