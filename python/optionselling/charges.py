"""What an NSE index-option order really costs: brokerage, taxes and fees, and slippage.

Rates (checked 12 Dec 2026; change them here when they change):

* Brokerage: Rs 20 per executed order (Groww's F&O page), plus 18% GST.
* STT: 0.15% of the premium on the sell side, from 1 April 2026 (Budget 2026; it was 0.10% from October 2024).
  An option that expires in the money pays STT on its intrinsic value instead; the algo exits before the close
  of expiry day, so that case is only flagged.
* Exchange transaction charge: Rs 3,553 per crore of premium on both sides (NSE circular of 27 Feb 2026,
  effective 1 Mar 2026, IPFT included), plus 18% GST.
* SEBI turnover fee: Rs 10 per crore on both sides, plus 18% GST.
* Stamp duty: 0.003% of the premium on the buy side.

Slippage is the price given up against the estimated or quoted mid: half the bid-ask spread plus the move while
the order fills. A limit order at entry or at the target gives up little; a stop-loss sent as a market order
in a fast market gives up more. The defaults are deliberately on the safe side, to be checked against the
desk's recorded bid and ask once enough live chains are stored.
"""
from __future__ import annotations

from dataclasses import dataclass


@dataclass(frozen=True)
class Charges:
    brokerage_per_order: float = 20.0
    gst: float = 0.18
    stt_sell: float = 0.0015
    exchange: float = 3553.0 / 1e7
    sebi: float = 10.0 / 1e7
    stamp_buy: float = 0.00003

    def order(self, premium: float, quantity: float, buying: bool) -> float:
        """Charges for one executed order of `quantity` options (lots x lot size) at `premium`."""
        turnover = abs(premium) * abs(quantity)
        if turnover <= 0:
            return 0.0
        fees = self.brokerage_per_order + self.exchange * turnover + self.sebi * turnover
        tax = self.gst * fees
        stt = 0.0 if buying else self.stt_sell * turnover
        stamp = self.stamp_buy * turnover if buying else 0.0
        return fees + tax + stt + stamp

    def round_trip(self, entry: float, exit_: float, quantity: float, long: bool) -> float:
        """Both orders of a trade: a long buys at entry and sells at exit, a short the other way round."""
        return self.order(entry, quantity, buying=long) + self.order(exit_, quantity, buying=not long)


@dataclass(frozen=True)
class Slippage:
    """Price given up per option on each fill, in points: max(floor, share x premium), by kind of order."""
    floor: float = 0.25          # Nifty options tick in 0.05; near the money the spread is a few ticks
    limit_share: float = 0.003   # entries and targets, sent as limit orders at or near the mid
    stop_share: float = 0.012    # stop-loss exits, sent as market orders when the stop is hit
    cheap_floor: float = 0.5     # under Rs 10 premium the spread is wide relative to the price

    def points(self, premium: float, stop: bool = False) -> float:
        share = self.stop_share if stop else self.limit_share
        floor = self.cheap_floor if premium < 10 else self.floor
        return max(floor, share * abs(premium))

    def fill(self, premium: float, buying: bool, stop: bool = False) -> float:
        """The price actually paid (buying) or received (selling); a sale never goes below 0.05."""
        give = self.points(premium, stop)
        return premium + give if buying else max(premium - give, 0.05)


DEFAULT_CHARGES = Charges()
DEFAULT_SLIPPAGE = Slippage()
