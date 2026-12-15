"""Brokerage, taxes and slippage for simulated and backtested orders (both sides)."""
from __future__ import annotations

from dataclasses import dataclass

from .config import DEFAULT, Settings


@dataclass(frozen=True)
class CostModel:
    fee_per_order: float = 20.0       # brokerage per leg order (entry, booking or exit)
    levy_pct: float = 0.001         # taxes as a share of premium turnover
    slippage_points: float = 0.05  # fill slippage per option, in price points, against the order

    @classmethod
    def from_settings(cls, cfg: Settings = DEFAULT) -> "CostModel":
        return cls(cfg.fee_per_order, cfg.levy_pct, cfg.slippage_points)

    def order_cost(self, price: float, options: float) -> float:
        """Brokerage plus taxes for one leg order of `options` (units x unit multiple) at `price`."""
        return self.fee_per_order + self.levy_pct * abs(price) * abs(options)

    def fill(self, price: float, buying: bool) -> float:
        """Price after slippage: a buy pays up, a sell receives less (never below zero)."""
        return price + self.slippage_points if buying else max(price - self.slippage_points, 0.0)

    def round_trip(self, legs, multiple: int) -> float:
        """Costs of opening and closing every leg at its entry price, slippage both ways."""
        total = 0.0
        for c in legs:
            options = c.units * multiple
            total += 2.0 * self.order_cost(c.entry, options) + 2.0 * self.slippage_points * options
        return total
