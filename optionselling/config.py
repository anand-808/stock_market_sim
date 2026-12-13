"""Settings shared by every module.

Override single fields with dataclasses.replace(DEFAULT, ...) or load a JSON file with
Settings.from_json(path). Clock fields accept "HH:MM" strings in JSON.
"""
from __future__ import annotations

import json
from dataclasses import dataclass, fields, replace
from datetime import time
from pathlib import Path
from .underlyings import ACTIVE as _U


def _parse_clock(text: str) -> time:
    hh, mm = text.strip().split(":")
    return time(int(hh), int(mm))


@dataclass(frozen=True)
class Settings:
    # Market session, in the market's local clock.
    market_open: time = time(9, 15)
    market_close: time = time(15, 30)
    utc_shift_minutes: int = 330

    # Data logger.
    capture_interval_minutes: int = 3
    eod_capture_delay_minutes: int = 5
    gap_tolerance_factor: float = 2.0
    capture_retries: int = 3
    capture_retry_pause_seconds: float = 5.0
    min_strikes_per_frame: int = 10
    sqlite_path: str = "data/telemetry.db"
    # Carry-trade snapshots: one near the close and one in the first minutes after the open.
    pre_close_time: time = time(15, 25)
    post_open_minutes: int = 2
    parquet_dir: str = "data/parquet"

    # History tab: live days recorded by the desk and real past days fetched on demand.
    record_interval_minutes: int = 5     # how often the live view saves a snapshot for History
    history_interval_minutes: int = 5    # candle size when fetching a past day
    history_recent_days: int = 5         # the last N trading days stay on the desk; any other day goes the next day
    history_strikes_each_side: int = 20  # strikes fetched on each side of the opening price
    history_autofetch_at: time = time(18, 45)  # evening fetch of the day just ended (NSE posts its file ~18:00)

    # Pricing engine.
    carry_rate: float = 0.065
    carry_yield: float = 0.0
    year_days: float = 365.0
    iv_floor: float = 1e-4
    iv_ceiling: float = 5.0
    curve_degree: int = 2
    curve_min_points: int = 5
    curve_min_value: float = 1.0  # options priced below this are left out of the IV smile fit

    # Units. Confirm unit_multiple against the broker's current value.
    unit_multiple: int = 75 if _U.is_nifty else _U.lot   # Nifty desk default 75; other indices today's lot
    strike_step: float = _U.strike_step  # fallback when the chain itself cannot tell (Nifty 50)

    # Margin estimate (scenario scan).
    scan_move_pct: float = 0.06
    scan_iv_shift: float = 0.04
    extreme_move_multiple: float = 2.0
    extreme_weight: float = 0.35
    exposure_pct: float = 0.02

    # Simulated order costs (always included): brokerage per leg order, taxes on premium
    # turnover, and fill slippage in price points against the order.
    fee_per_order: float = 20.0
    levy_pct: float = 0.001
    slippage_points: float = 0.05

    @classmethod
    def from_json(cls, path: str | Path) -> "Settings":
        data = json.loads(Path(path).read_text())
        known = {f.name for f in fields(cls)}
        unknown = set(data) - known
        if unknown:
            raise ValueError(f"unknown settings: {sorted(unknown)}")
        for key in ("market_open", "market_close", "pre_close_time"):
            if isinstance(data.get(key), str):
                data[key] = _parse_clock(data[key])
        return replace(cls(), **data)


DEFAULT = Settings()
