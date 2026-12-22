"""The strategy reviewer: one gate every trained or tuned result passes before it is trusted.

It reads a result (its trades and what is known about how it was chosen) and runs two sets of checks:

Overfitting (did the result come from fitting the past?)
  1. choices against trades   fewer than 100 test trades, or fewer than about 20 trades per tuned setting
  2. nearby settings          a neighbouring setting flips the sign or loses more than half the result
  3. chosen period vs later   the later, unseen period keeps less than half the result per trade (or month)
  4. many tries vs luck       the chosen one does not beat what the same search finds on shuffled labels,
                              or its lead over the old one vanishes with fresh networks
  5. seeds                    the median seed loses, or the spread between seeds is wider than the result
  6. concentration            without the best 5 trades, the best month or the best year it loses
  7. bootstrap (10,000)       the 5-95% range of the deepest fall includes one deeper than acceptable
  8. look-ahead               shifting the inputs one bar later improves the result

Fills (would the trades have filled at the prices booked?)
  1. estimated vs measured    measured slippage (the desk's fill records) turns it negative, or costs more than
                              Rs 22 a trade over the model
  2. slippage on every leg    negative at double the model slippage
  3. thin or stale candles    more than 5% of trades priced from thin or stale candles
  4. gaps through stops       an overnight stop booked better than the next open allowed
  5. costs                    negative at 1.5x costs (2x is shown too)
  6. fill timing              filled at the signal bar's own price, or anything filled after 15:27
  7. size vs liquidity        an order above 5% of the minute's volume, or margin above capital
  8. impossible marks         a loss deeper than the structure's maximum loss

Every check answers pass, warn, fail or missing (the data it needs is not in the result; it says what is
needed). The verdict: fail if any check fails; otherwise "incomplete" while any check is missing; otherwise warn
or pass. A fail blocks the result; a warn lets it pass with the flag shown.

Usage from research code:

    from optionselling import reviewer
    review = reviewer.review(result)          # result: see `review` for the fields
    reviewer.write(review, "data/lab/x_review")   # x_review.json and x_review.md

or `python tools/review_result.py result.json`.
"""
from __future__ import annotations

import json
import math
import statistics
from collections import defaultdict
from datetime import date, datetime
from pathlib import Path
from typing import Any, Callable

import numpy as np

from .charges import DEFAULT_SLIPPAGE

PASS, WARN, FAIL, MISSING = "pass", "warn", "fail", "missing"
ORDER = {PASS: 0, WARN: 1, MISSING: 2, FAIL: 3}

# thresholds (the plan's numbers)
MIN_TEST_TRADES = 100
MIN_TRADES_PER_SETTING = 20
NEARBY_KEEP = 0.5
LATER_KEEP = 0.5
BOOTSTRAP_RUNS = 10_000
MEASURED_SLIP_LIMIT = 22.0  # Rs a trade over the model
STALE_SHARE = 0.05
COST_FAIL = 1.5
COST_SHOWN = 2.0
LAST_FILL = "15:27"
VOLUME_SHARE = 0.05
GAP_TOLERANCE = 5.0  # index points: a stop exit booked this much better than the open counts


def check(cid: str, group: str, name: str, status: str, detail: str, **numbers: Any) -> dict:
    return {"id": cid, "group": group, "name": name, "status": status, "detail": detail,
            "numbers": {k: v for k, v in numbers.items() if v is not None}}


def missing(cid: str, group: str, name: str, needs: str) -> dict:
    return check(cid, group, name, MISSING, f"Not checked: needs {needs}.")


def rs(x: float) -> str:
    """Rupees the way the reports write them (Indian grouping)."""
    if x is None or not math.isfinite(x):
        return "n/a"
    neg = x < 0
    n = str(int(round(abs(x))))
    if len(n) > 3:
        head, tail = n[:-3], n[-3:]
        parts = []
        while len(head) > 2:
            parts.insert(0, head[-2:])
            head = head[:-2]
        if head:
            parts.insert(0, head)
        n = ",".join(parts + [tail])
    return ("-Rs " if neg else "Rs ") + n


def _day(x: Any) -> date:
    if isinstance(x, date):
        return x
    return date.fromisoformat(str(x)[:10])


def _nets(trades: list[dict]) -> np.ndarray:
    return np.array([float(t["net"]) for t in trades], dtype=float)


def deepest_fall(nets: np.ndarray) -> float:
    """The deepest fall of the running total from its high (0 or negative)."""
    if len(nets) == 0:
        return 0.0
    eq = np.concatenate([[0.0], np.cumsum(nets)])
    return float((eq - np.maximum.accumulate(eq)).min())


def in_period(trades: list[dict], period: list | tuple | None) -> list[dict]:
    if not period:
        return []
    a, b = _day(period[0]), _day(period[1])
    return [t for t in trades if a <= _day(t["day"]) <= b]


# ---- overfitting --------------------------------------------------------------------------------------------------

def check_choices(result: dict, test: list[dict]) -> dict:
    cid, g, name = "choices_vs_trades", "overfitting", "Choices against trades"
    ev = result.get("evidence", {})
    settings = ev.get("settings_tuned")
    n_test = len(test) if test else ev.get("test_trades")
    if n_test is None and settings is None:
        return missing(cid, g, name, "the test period's trades and the number of tuned settings")
    n_all = len(result.get("trades", [])) or ev.get("trades")
    per = (n_all / settings) if (n_all and settings) else None
    bits, status = [], PASS
    if n_test is not None:
        bits.append(f"{n_test} test trades (at least {MIN_TEST_TRADES} needed)")
        if n_test < MIN_TEST_TRADES:
            status = FAIL
    if per is not None:
        bits.append(f"{per:.0f} trades per tuned setting ({n_all} trades, {settings} settings; at least "
                    f"{MIN_TRADES_PER_SETTING})")
        if per < MIN_TRADES_PER_SETTING:
            status = FAIL
        elif per < 2 * MIN_TRADES_PER_SETTING and status == PASS:
            status = WARN
    if n_test is None or settings is None:
        bits.append("the number of " + ("test trades" if n_test is None else "tuned settings") + " is not known")
        if status == PASS:
            status = MISSING
    return check(cid, g, name, status, "; ".join(bits) + ".", test_trades=n_test, settings=settings, per_setting=per)


def check_nearby(result: dict) -> dict:
    cid, g, name = "nearby_settings", "overfitting", "Nearby settings"
    nb = result.get("evidence", {}).get("nearby")
    if not nb or not nb.get("results"):
        return missing(cid, g, name, "the results of the settings next to the chosen one (evidence.nearby)")
    base, res = float(nb["base"]), [float(x) for x in nb["results"]]
    flips = [x for x in res if (x > 0) != (base > 0)]
    drops = [x for x in res if base > 0 and x < base * NEARBY_KEEP]
    status = FAIL if flips or drops else PASS
    detail = (f"chosen {rs(base)}; {len(res)} neighbours from {rs(min(res))} to {rs(max(res))}"
              + (f"; {len(flips)} change sign" if flips else "") + (f"; {len(drops)} lose more than half" if drops else ""))
    return check(cid, g, name, status, detail + ".", base=base, worst=min(res))


def check_later(result: dict, choose: list[dict], test: list[dict]) -> dict:
    """Per trade (or per month when trade counts are unknown): the later, unseen period against the chosen one."""
    cid, g, name = "chosen_vs_later", "overfitting", "Chosen period against the later one"
    ev = result.get("evidence", {})
    rows = []
    if choose and test:
        p = result.get("periods", {})
        label = lambda k: f"{p[k][0]} to {p[k][1]}"  # noqa: E731
        rows.append(("trade", label("choose"), float(_nets(choose).mean()), label("test"), float(_nets(test).mean())))
    for pair in ev.get("later", []):
        a, b = pair["chosen"], pair["later"]
        unit = "trade" if a.get("n") and b.get("n") else "month"
        rate = (lambda p: p["net"] / p["n"]) if unit == "trade" else (lambda p: p["net"] / p["months"])
        rows.append((unit, a["name"], rate(a), b["name"], rate(b)))
    if not rows:
        return missing(cid, g, name, "the chosen period's and a later unseen period's results")
    status, bits = PASS, []
    for unit, an, av, bn, bv in rows:
        keep = bv / av if av > 0 else float("nan")
        kept = (f" ({keep:.0%} kept)" if keep > 0 else " (it loses)") if math.isfinite(keep) else " (the chosen period lost)"
        bits.append(f"{an} {rs(av)} a {unit}, {bn} {rs(bv)}{kept}")
        if av <= 0 or bv <= 0 or keep < LATER_KEEP:
            status = FAIL
        elif keep < 0.75 and status == PASS:
            status = WARN
    return check(cid, g, name, status, "; ".join(bits) + ".")


def check_luck(result: dict) -> dict:
    cid, g, name = "tries_vs_luck", "overfitting", "Many tries against luck"
    ev = result.get("evidence", {})
    sh = ev.get("shuffled")
    if sh and sh.get("results"):
        base, res = float(sh["base"]), np.array(sh["results"], dtype=float)
        p95 = float(np.percentile(res, 95))
        status = FAIL if base <= p95 else (WARN if base <= float(np.percentile(res, 99)) else PASS)
        return check(cid, g, name, status,
                     f"chosen {rs(base)} against the best of the same search on shuffled labels: 95th percentile "
                     f"{rs(p95)} over {len(res)} runs.", base=base, shuffled_p95=p95)
    lead = ev.get("lead")
    if lead:
        status = PASS if lead.get("kept") else FAIL
        tries = ev.get("tries")
        return check(cid, g, name, status, (f"{tries} tries. " if tries else "") + lead["note"], tries=tries)
    return missing(cid, g, name, "the search rerun on shuffled labels, or a fresh-seed rerun of the chosen one against "
                                 "the one it replaced (evidence.shuffled or evidence.lead)")


def check_seeds(result: dict) -> dict:
    cid, g, name = "seeds", "overfitting", "Seeds"
    sd = result.get("evidence", {}).get("seeds")
    if not sd:
        return missing(cid, g, name, "the result of each of 5-10 seeds (evidence.seeds)")
    vals = [float(x) for x in sd.get("results", [])]
    lo = min(vals) if vals else float(sd["min"])
    hi = max(vals) if vals else float(sd["max"])
    med = statistics.median(vals) if vals else sd.get("median")
    base = float(sd.get("base", med if med is not None else (lo + hi) / 2))
    spread = hi - lo
    status = PASS
    if (med is not None and med <= 0) or spread > abs(base):
        status = FAIL
    elif spread > abs(base) / 2:
        status = WARN
    n = len(vals) or sd.get("n")
    detail = (f"{n} seeds from {rs(lo)} to {rs(hi)} (spread {rs(spread)})" + (f", median {rs(med)}" if med is not None else "")
              + f", against a result of {rs(base)}" + (f" ({sd['note']})" if sd.get("note") else ""))
    return check(cid, g, name, status, detail + ".", spread=spread, base=base, median=med)


def check_concentration(trades: list[dict]) -> dict:
    cid, g, name = "concentration", "overfitting", "Concentration"
    if len(trades) < 10:
        return missing(cid, g, name, "the trade list")
    nets = _nets(trades)
    total = float(nets.sum())
    months, years = defaultdict(float), defaultdict(float)
    for t in trades:
        d = _day(t["day"])
        months[d.strftime("%Y-%m")] += float(t["net"])
        years[d.year] += float(t["net"])
    best5 = float(np.sort(nets)[-5:].sum())
    bm, by = max(months, key=months.get), max(years, key=years.get)
    rows = {"best 5 trades": total - best5, f"best month ({bm})": total - months[bm], f"best year ({by})": total - years[by]}
    status = PASS
    for v in rows.values():
        if v <= 0:
            status = FAIL
        elif v < total / 2 and status == PASS:
            status = WARN
    detail = f"total {rs(total)}; without the " + ", ".join(f"{k}: {rs(v)}" for k, v in rows.items())
    return check(cid, g, name, status, detail + ".", total=total, **{k.split(" (")[0].replace(" ", "_"): v for k, v in rows.items()})


def check_bootstrap(trades: list[dict], acceptable: float | None, runs: int = BOOTSTRAP_RUNS, seed: int = 7) -> dict:
    """Resample a year's worth of trades `runs` times: the range of the deepest fall and of the year's total."""
    cid, g, name = "bootstrap", "overfitting", "Bootstrap"
    if len(trades) < 20:
        return missing(cid, g, name, "the trade list")
    nets = _nets(trades)
    days = sorted(_day(t["day"]) for t in trades)
    years = max((days[-1] - days[0]).days / 365.25, 1 / 12)
    per_year = max(int(round(len(trades) / years)), 1)
    rng = np.random.default_rng(seed)
    idx = rng.integers(0, len(nets), size=(runs, per_year))
    sample = nets[idx]
    eq = np.concatenate([np.zeros((runs, 1)), np.cumsum(sample, axis=1)], axis=1)
    falls = (eq - np.maximum.accumulate(eq, axis=1)).min(axis=1)
    totals = sample.sum(axis=1)
    f5, f50 = float(np.percentile(falls, 5)), float(np.percentile(falls, 50))
    t5, t95 = float(np.percentile(totals, 5)), float(np.percentile(totals, 95))
    lose = float((totals < 0).mean())
    detail = (f"{runs:,} resampled years of {per_year} trades: deepest fall {rs(f5)} at the 5% end (median {rs(f50)}); "
              f"the year's total {rs(t5)} to {rs(t95)}, below zero {lose:.0%} of the time")
    if acceptable is None:
        return check(cid, g, name, MISSING, detail + "; not judged: the acceptable fall is not set.",
                     fall_5=f5, fall_median=f50, total_5=t5, total_95=t95, lose_share=lose)
    status = FAIL if -f5 > acceptable else (WARN if -f50 > acceptable / 2 or lose > 0.2 else PASS)
    return check(cid, g, name, status, detail + f"; acceptable fall {rs(acceptable)}.",
                 fall_5=f5, fall_median=f50, total_5=t5, total_95=t95, lose_share=lose, acceptable=acceptable)


def check_lookahead(result: dict) -> dict:
    cid, g, name = "lookahead", "overfitting", "Look-ahead"
    la = result.get("evidence", {}).get("shifted")
    if not la:
        return missing(cid, g, name, "the result rerun with the inputs shifted one bar later (evidence.shifted)")
    base, shifted = float(la["base"]), float(la["shifted"])
    status = FAIL if shifted > base else PASS
    return check(cid, g, name, status, f"as built {rs(base)}, inputs one bar later {rs(shifted)}.", base=base, shifted=shifted)


# ---- fills --------------------------------------------------------------------------------------------------------

def leg_slippage(leg: dict, qty: float, stop_exit: bool) -> float:
    """Rupees the slippage model charges a leg over both its fills."""
    q = abs(float(leg.get("q", qty)))
    s = DEFAULT_SLIPPAGE.points(float(leg["in"]), False)
    if leg.get("out") is not None:
        s += DEFAULT_SLIPPAGE.points(float(leg["out"]), stop_exit)
    return s * q


def trade_slippage(t: dict) -> float | None:
    if t.get("slippage") is not None:
        return float(t["slippage"])
    legs = t.get("legs")
    if not legs:
        return None
    stop = t.get("reason") in ("stop", "trail", "premium_stop", "breakeven")
    return sum(leg_slippage(leg, t.get("qty", 0), stop) for leg in legs)


def check_measured(result: dict, trades: list[dict]) -> dict:
    cid, g, name = "measured_slippage", "fills", "Estimated against measured prices"
    fs = result.get("fills")
    if not fs or not fs.get("all", {}).get("with_quote"):
        return missing(cid, g, name, "fill records with bid and ask (the desk's fills table, --fills desk.db)")
    a = fs["all"]
    fills_per_trade = fs.get("fills_per_trade") or 2.0 * (fs.get("legs_per_trade") or 1.0)
    extra = a["shortfall_rs"] / max(a["with_quote"], 1) * fills_per_trade
    per_trade = float(_nets(trades).mean()) if trades else None
    detail = (f"{a['with_quote']} fills with a quote; a market order would have paid {a['touch_slip']:.2f} points over the "
              f"mid against {a['model_slip']:.2f} booked, {rs(extra)} a trade worse than the model")
    status = FAIL if extra > MEASURED_SLIP_LIMIT else PASS
    if per_trade is not None:
        detail += f"; {rs(per_trade)} a trade becomes {rs(per_trade - extra)}"
        if per_trade - extra <= 0:
            status = FAIL
    if a["with_quote"] < 100 and status == PASS:
        status = WARN
        detail += f" (only {a['with_quote']} fills so far)"
    return check(cid, g, name, status, detail + ".", extra_per_trade=extra, fills=a["with_quote"])


def check_double_slippage(trades: list[dict]) -> dict:
    cid, g, name = "double_slippage", "fills", "Slippage on every leg"
    slips = [trade_slippage(t) for t in trades]
    known = [(t, s) for t, s in zip(trades, slips) if s is not None]
    if not known:
        return missing(cid, g, name, "each trade's legs with entry and exit prices, or its slippage in rupees")
    net = sum(float(t["net"]) for t, _ in known)
    slip = sum(s for _, s in known)
    at2 = net - slip
    status = FAIL if at2 <= 0 else (WARN if at2 < net / 2 else PASS)
    detail = (f"{len(known)} trades: {rs(net)} with the model's slippage ({rs(slip)} of it), {rs(at2)} at double")
    if len(known) < len(trades):
        detail += f" ({len(trades) - len(known)} trades without legs left out)"
    return check(cid, g, name, status, detail + ".", net=net, slippage=slip, net_double=at2, trades=len(known))


def check_stale(trades: list[dict]) -> dict:
    cid, g, name = "thin_candles", "fills", "Thin or stale candles"
    flagged = [t for t in trades if "stale" in t or "thin" in t]
    if not flagged:
        return missing(cid, g, name, "a flag on each trade for prices taken from thin or stale candles (stale / thin)")
    bad = sum(1 for t in flagged if t.get("stale") or t.get("thin"))
    share = bad / len(flagged)
    status = FAIL if share > STALE_SHARE else PASS
    return check(cid, g, name, status, f"{bad} of {len(flagged)} trades ({share:.1%}) priced from thin or stale candles.",
                 share=share)


def check_gaps(trades: list[dict], opens: dict[str, float] | None) -> dict:
    """An overnight trade stopped out on the next day: if that day opened beyond the stop, the exit can be no better
    than the open."""
    cid, g, name = "gaps_through_stops", "fills", "Gaps through stops"
    cand = [t for t in trades if t.get("overnight") and t.get("reason") == "stop" and t.get("stop") is not None
            and t.get("spot_out") is not None and t.get("side")]
    if not cand:
        if trades and all(t.get("reason") and t.get("overnight") is not None and not (t["overnight"] and t["reason"] == "stop") for t in trades):
            nights = sum(1 for t in trades if t["overnight"])
            return check(cid, g, name, PASS, f"{nights} of {len(trades)} trades were held overnight and none of them left at a stop.", checked=0)
        return missing(cid, g, name, "overnight trades with their stop, side, exit reason and exit spot")
    opens = opens or {}
    if not opens and not any(t.get("open") is not None for t in cand):
        return missing(cid, g, name, "the underlying's daily opens")
    gapped, better, checked = [], [], 0
    for t in cand:
        ex = str(t.get("exit_day") or str(t.get("exit_ts", ""))[:10])
        own = t.get("open")
        if ex == str(t["day"])[:10] or (own is None and ex not in opens):
            continue
        checked += 1
        side, stop, o, out = int(t["side"]), float(t["stop"]), float(opens[ex] if own is None else own), float(t["spot_out"])
        if (side > 0 and o <= stop) or (side < 0 and o >= stop):
            gapped.append(t)
            # booked better than the open: above it for a long, below it for a short
            if side * (out - o) > float(t.get("gap_tolerance", GAP_TOLERANCE)):
                better.append({"day": t["day"], "stop": stop, "open": o, "booked": out})
    if not checked:
        return missing(cid, g, name, "the opens of the days the stops were hit")
    status = FAIL if better else PASS
    detail = f"{checked} overnight stops checked; {len(gapped)} opened through the stop"
    detail += (f"; {len(better)} booked better than that open (first: {better[0]['day']}, stop {better[0]['stop']:,.1f}, "
               f"open {better[0]['open']:,.1f}, booked {better[0]['booked']:,.1f})" if better
               else ", and every one was booked at or beyond the open")
    return check(cid, g, name, status, detail + ".", checked=checked, gapped=len(gapped), booked_better=len(better))


def check_costs(trades: list[dict]) -> dict:
    cid, g, name = "costs", "fills", "Costs"
    known = [t for t in trades if t.get("costs") is not None]
    if not known:
        return missing(cid, g, name, "each trade's costs")
    net = sum(float(t["net"]) for t in known)
    costs = sum(float(t["costs"]) for t in known)
    at15 = net - (COST_FAIL - 1) * costs
    at2 = net - (COST_SHOWN - 1) * costs
    status = FAIL if at15 <= 0 else (WARN if at2 <= 0 else PASS)
    return check(cid, g, name, status,
                 f"{len(known)} trades: {rs(net)} after {rs(costs)} of costs; {rs(at15)} at 1.5x costs, {rs(at2)} at 2x.",
                 net=net, costs=costs, net_15x=at15, net_2x=at2)


def _hhmm(ts: Any) -> str | None:
    s = str(ts or "")
    return s[11:16] if len(s) >= 16 else None


def check_timing(trades: list[dict]) -> dict:
    cid, g, name = "fill_timing", "fills", "Fill timing"
    timed = [t for t in trades if _hhmm(t.get("entry_ts"))]
    if not timed:
        return missing(cid, g, name, "entry and exit times")
    late, same_bar = [], []
    for t in timed:
        for k in ("entry_ts", "exit_ts"):
            hm = _hhmm(t.get(k))
            if hm and hm > LAST_FILL and not (k == "exit_ts" and t.get("reason") == "expiry"):
                late.append((t["day"], k, hm))
        if t.get("signal_ts") and str(t["signal_ts"])[:16] == str(t["entry_ts"])[:16]:
            same_bar.append(t["day"])
    status = FAIL if late or same_bar else PASS
    has_signal = any(t.get("signal_ts") for t in timed)
    detail = f"{len(timed)} trades: {len(late)} fills after {LAST_FILL}"
    if late:
        detail += f" (first: {late[0][0]} {late[0][1].split('_')[0]} at {late[0][2]})"
    if has_signal:
        detail += f"; {len(same_bar)} filled on the signal bar itself"
    else:
        detail += "; signal times not given, so a fill at the signal bar's own price is not checked"
        if status == PASS:
            status = WARN
    return check(cid, g, name, status, detail + ".", late=len(late), same_bar=len(same_bar))


def check_size(trades: list[dict], capital: float | None) -> dict:
    cid, g, name = "size_vs_liquidity", "fills", "Size against liquidity"
    vol = [t for t in trades if t.get("minute_volume")]
    marg = [t for t in trades if t.get("margin") is not None]
    if not vol and not (marg and capital):
        return missing(cid, g, name, "each order's minute volume and margin")
    status, bits = PASS, []
    if marg and capital:
        over = [t for t in marg if float(t["margin"]) > capital]
        top = max(float(t["margin"]) for t in marg)
        bits.append(f"{len(over)} of {len(marg)} trades need more margin than the {rs(capital)} capital (largest {rs(top)})")
        if over:
            status = FAIL
    if vol:
        big = [t for t in vol if float(t["qty"]) > VOLUME_SHARE * float(t["minute_volume"])]
        bits.append(f"{len(big)} of {len(vol)} orders above {VOLUME_SHARE:.0%} of the minute's volume")
        if big:
            status = FAIL
    else:
        bits.append("minute volumes not given, so order size against volume is not checked")
        if status == PASS:
            status = WARN
    return check(cid, g, name, status, "; ".join(bits) + ".")


def max_loss_of(t: dict) -> float | None:
    """The trade's maximum loss before costs: given, or for bought options only, the premium paid."""
    if t.get("max_loss") is not None and math.isfinite(float(t["max_loss"])):
        return float(t["max_loss"])
    legs = t.get("legs") or []
    if legs and all(float(leg.get("q", 0)) > 0 for leg in legs):
        return sum(float(leg["in"]) * float(leg["q"]) for leg in legs)
    return None


def check_marks(trades: list[dict]) -> dict:
    cid, g, name = "impossible_marks", "fills", "Impossible marks"
    known = [dict(t, max_loss=max_loss_of(t)) for t in trades if max_loss_of(t) is not None]
    if not known:
        if trades and all(t.get("legs") or "max_loss" in t for t in trades):      # known to have none
            return check(cid, g, name, PASS, f"{len(trades)} trades, all with a sold option and no maximum loss: "
                                             "nothing to mark against.", checked=0)
        return missing(cid, g, name, "each trade's maximum loss (a defined-risk structure), with its worst mark")
    bad = []
    for t in known:
        floor = -float(t["max_loss"]) - float(t.get("costs") or 0) - 1.0
        worst = min(float(t["net"]), float(t.get("mae", 0) or 0) - float(t.get("costs") or 0))
        if worst < floor:
            bad.append(t["day"])
    status = FAIL if bad else PASS
    detail = f"{len(known)} trades with a maximum loss; {len(bad)} marked or closed beyond it"
    if len(known) < len(trades):
        detail += f" ({len(trades) - len(known)} without a maximum loss, such as sold options, not checked)"
    return check(cid, g, name, status, detail + ".", checked=len(known), beyond=len(bad))


# ---- the review ---------------------------------------------------------------------------------------------------

def verdict(checks: list[dict]) -> str:
    statuses = {c["status"] for c in checks}
    if FAIL in statuses:
        return FAIL
    if MISSING in statuses:
        return "incomplete"
    return WARN if WARN in statuses else PASS


def review(result: dict, bootstrap_runs: int = BOOTSTRAP_RUNS) -> dict:
    """Run every check on a result.

    result:
      name, capital (Rs), acceptable_fall (Rs, positive; with acceptable_fall_note for where it came from)
      periods: {"choose": [from, to], "test": [from, to]}
      trades: [{day, net, and when known: exit_day, costs, slippage (Rs), legs [{q, in, out}], qty, reason,
                entry_ts, exit_ts, signal_ts, overnight, side (+1 up, -1 down), stop, spot_out, margin,
                minute_volume, max_loss, mae, stale, thin,
                open, gap_tolerance (the exit day's open in the stop's own units, for trades on many underlyings or with a
                stop on their result)}]
      evidence: what is known about the choosing (each optional):
        settings_tuned, tries, trades, test_trades
        nearby {base, results}, later [{chosen {name, net, n | months}, later {...}}],
        shuffled {base, results}, lead {kept, note}, seeds {results | min, max, median, base, n, note},
        shifted {base, shifted}
      opens: {"YYYY-MM-DD": the underlying's open}       (for gaps through stops)
      fills: dcore::fills summary JSON (plus fills_per_trade) (for measured slippage)
      notes: [text]
    """
    trades = sorted(result.get("trades", []), key=lambda t: str(t["day"]))
    periods = result.get("periods", {})
    choose, test = in_period(trades, periods.get("choose")), in_period(trades, periods.get("test"))
    fill_trades = [t for t in trades if t.get("legs") or t.get("costs") is not None] or trades
    capital = result.get("capital")
    checks = [
        check_choices(result, test),
        check_nearby(result),
        check_later(result, choose, test),
        check_luck(result),
        check_seeds(result),
        check_concentration(trades),
        check_bootstrap(trades, result.get("acceptable_fall"), runs=bootstrap_runs),
        check_lookahead(result),
        check_measured(result, fill_trades),
        check_double_slippage(fill_trades),
        check_stale(fill_trades),
        check_gaps(fill_trades, result.get("opens")),
        check_costs(fill_trades),
        check_timing(fill_trades),
        check_size(fill_trades, capital),
        check_marks(fill_trades),
    ]
    v = verdict(checks)
    return {
        "name": result.get("name", "result"),
        "reviewed": datetime.now().strftime("%Y-%m-%d %H:%M"),
        "verdict": v,
        "counts": {s: sum(1 for c in checks if c["status"] == s) for s in (PASS, WARN, FAIL, MISSING)},
        "trades": len(trades),
        "fill_trades": len(fill_trades) if fill_trades is not trades else len(trades),
        "capital": capital,
        "acceptable_fall": result.get("acceptable_fall"),
        "acceptable_fall_note": result.get("acceptable_fall_note"),
        "periods": periods,
        "notes": result.get("notes", []),
        "checks": checks,
    }


VERDICT_TEXT = {
    FAIL: "Fail: at least one check failed, so the result is blocked.",
    "incomplete": "Incomplete: nothing failed, but some checks could not run; the result is not cleared yet.",
    WARN: "Warn: it passes, with the flags below.",
    PASS: "Pass.",
}


def markdown(rv: dict) -> str:
    out = [f"# Strategy review: {rv['name']}", "",
           f"Reviewed {rv['reviewed']}. **{VERDICT_TEXT[rv['verdict']]}**", "",
           "Checks: " + ", ".join(f"{n} {s}" for s, n in rv["counts"].items() if n), ""]
    if rv.get("acceptable_fall") is not None:
        out += [f"Acceptable fall: {rs(rv['acceptable_fall'])}" + (f" ({rv['acceptable_fall_note']})" if rv.get('acceptable_fall_note') else "") + ".", ""]
    for note in rv.get("notes", []):
        out.append(f"* {note}")
    if rv.get("notes"):
        out.append("")
    for group, title in (("overfitting", "Overfitting"), ("fills", "Fills")):
        out += [f"## {title}", "", "| check | result | detail |", "|---|---|---|"]
        for c in rv["checks"]:
            if c["group"] == group:
                out.append(f"| {c['name']} | {c['status']} | {c['detail']} |")
        out.append("")
    return "\n".join(out)


def write(rv: dict, stem: str | Path) -> tuple[Path, Path]:
    """Write `stem`.json and `stem`.md; returns both paths."""
    stem = Path(stem)
    stem.parent.mkdir(parents=True, exist_ok=True)
    j, m = stem.with_suffix(".json"), stem.with_suffix(".md")
    j.write_text(json.dumps(rv, indent=1, default=float) + "\n", encoding="utf-8")
    m.write_text(markdown(rv) + "\n", encoding="utf-8")
    return j, m


def gate(result: dict, stem: str | Path | None = None, say: Callable[[str], None] = print) -> bool:
    """For training and research scripts: review, write the report next to the result, print the verdict and
    return True only when nothing failed (warn and incomplete pass with their flags shown)."""
    rv = review(result)
    if stem is not None:
        write(rv, stem)
    say(f"review of {rv['name']}: {rv['verdict']} " + ", ".join(f"{n} {s}" for s, n in rv["counts"].items() if n))
    for c in rv["checks"]:
        if c["status"] in (FAIL, WARN):
            say(f"  {c['status']}: {c['name']}: {c['detail']}")
    return rv["verdict"] != FAIL
