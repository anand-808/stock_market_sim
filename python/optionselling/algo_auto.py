"""The algo's paper trader on the desk server (Phase 4 of ALGO_PLAN.md). Nothing is ever sent to a broker.

Once a minute during the session (`AlgoAuto.tick`, called from the desk's background beat) it:

1. reads Nifty's 1-minute bars and India VIX's 5-minute bars (INDstocks, kept in `chart_bars`) and the
   stored daily bars;
2. computes the indicator panel in numpy (`npcore`, identical to the backtests' pandas panel);
3. manages open paper trades with the backtests' exits: stop, target and trailing stop on Nifty in ATRs,
   the stop on the premium, and the time exit (flat by 15:15 intraday; on the last day for swing trades);
4. asks every source in the playbook for a signal on the bar that just closed (`nprules`, the backtests'
   signals) and opens
   * a shadow trade for each signal (1 lot, outside the risk limits): what each source does on its own,
     to compare with its backtest;
   * at most one trade in the paper book, only from sources that passed the gate: the best by proven edge,
     then reward to risk, sized and limited by the risk book (`algo_risk`). None is a normal outcome;
5. after the close, sends the day's report.

The option is picked like the backtests: the nearest expiry with enough trading days left, the strike
nearest the source's delta (by the estimator), filled at the live chain's mid with the backtests'
slippage and charges.
"""
from __future__ import annotations

import json
import logging
import math
import threading
from dataclasses import asdict, dataclass, field
from datetime import date, datetime, time, timedelta, timezone
from pathlib import Path
from typing import Callable

import numpy as np

from .algo_risk import AlgoRiskBook, ClosedTrade, EventTime, RiskLimits, TradePlan, choose
from .charges import DEFAULT_CHARGES, DEFAULT_SLIPPAGE, Charges, Slippage
from .clock import is_operating_day, localize, now_local
from .config import DEFAULT, Settings
from .npcore import Bars, Resampled, daily_bars, shared_feature_panel
from .nprules import SIGNALS

log = logging.getLogger(__name__)

from .underlyings import ACTIVE as _U  # noqa: E402

PLAYBOOK = _U.trained_dir / "algo_playbook.json"
LOT_SIZE = _U.lot
STRIKE_STEP = _U.strike_step
IST = 19_800                       # seconds east of UTC
OPEN_MIN = 9 * 60 + 15
HISTORY_SESSIONS = 30              # 1-minute sessions read for the intraday indicators
DAILY_DAYS = 420                   # calendar days of daily bars (the 200-day averages need ~290)
REPORT_AT = time(15, 35)
STEP_AFTER_SECONDS = 4
HALF_MINUTE_AT = 30                 # the live simulators' exit check halfway through each minute
PREOPEN_AT = time(9, 0)            # checks before the first step: token, bars, playbook, disk and memory
STALE_MINUTES = 5                  # no fresh Nifty bar for this long in the session: alert once a day
MIN_FREE_DISK = 1 << 30            # bytes
MIN_FREE_MEMORY_MB = 120             # into each minute, so the minute that just closed is in the candles
SELL_MARGIN_SHARE = 0.08           # a sold Nifty option ties up about 8% of its notional (SPAN + exposure)

SCHEMA = """
CREATE TABLE IF NOT EXISTS algo_trades (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    source TEXT NOT NULL, style TEXT, shadow INTEGER NOT NULL, side INTEGER, trade TEXT,
    expiry TEXT, strike REAL, kind TEXT, lots INTEGER, qty INTEGER, delta REAL,
    signal_ts INTEGER, entry_ts INTEGER, spot_in REAL, prem_in REAL, prem_in_mid REAL, atr REAL,
    stop REAL, target REAL, best REAL, moved INTEGER DEFAULT 0, prem_stop REAL, last_ts INTEGER,
    checked_ts INTEGER, stop_dist REAL, risk REAL,
    exit_ts INTEGER, spot_out REAL, prem_out REAL, reason TEXT, gross REAL, costs REAL, net REAL, r REAL,
    mark REAL, status TEXT NOT NULL DEFAULT 'open'
);
CREATE INDEX IF NOT EXISTS algo_trades_status ON algo_trades (status, shadow);
CREATE TABLE IF NOT EXISTS algo_events (
    ts INTEGER NOT NULL, kind TEXT NOT NULL, source TEXT, text TEXT
);
CREATE TABLE IF NOT EXISTS algo_settings (key TEXT PRIMARY KEY, value TEXT);
"""


def _hm(text: str) -> time:
    h, m = str(text).split(":")[:2]
    return time(int(h), int(m))


@dataclass(frozen=True)
class Source:
    """One playbook entry: a rule with the exits the walk-forward chose for it, and its gate verdict."""
    name: str
    style: str = "intraday"
    trade: str = "buy"
    atr_col: str = "atr14_5m"
    window: tuple[time, time] = (time(9, 30), time(14, 30))
    stop_atr: float = 1.0
    target_r: float | None = 2.0
    trail_after_r: float | None = 1.0
    trail_atr: float = 1.0
    premium_stop: float | None = 0.5
    exit_by: time = time(15, 15)
    hold_days: int = 0
    last_day_exit: time = time(15, 15)
    delta: float = 0.5
    min_days_left: float = 1.0
    max_per_day: int = 2
    passed: bool = False
    expected_r: float = 0.0
    reasons: tuple[str, ...] = ()
    summary: dict = field(default_factory=dict, hash=False, compare=False)
    recorded: dict = field(default_factory=dict, hash=False, compare=False)
    description: str = ""

    @classmethod
    def from_json(cls, d: dict) -> "Source":
        kw = dict(d)
        kw["window"] = tuple(_hm(t) for t in d.get("window", ("09:30", "14:30")))
        for k in ("exit_by", "last_day_exit"):
            if k in d:
                kw[k] = _hm(d[k])
        kw["reasons"] = tuple(d.get("reasons", ()))
        keep = {f for f in cls.__dataclass_fields__}
        return cls(**{k: v for k, v in kw.items() if k in keep})

    def to_json(self) -> dict:
        d = asdict(self)
        d["window"] = [t.strftime("%H:%M") for t in self.window]
        d["exit_by"] = self.exit_by.strftime("%H:%M")
        d["last_day_exit"] = self.last_day_exit.strftime("%H:%M")
        d["reasons"] = list(self.reasons)
        return d


def load_playbook(path: Path = PLAYBOOK) -> list[Source]:
    """The sources the loop runs (only those whose signals the server can compute)."""
    if not Path(path).exists():
        return []
    raw = json.loads(Path(path).read_text(encoding="utf-8"))
    return [Source.from_json(d) for d in raw.get("sources", []) if d.get("name") in SIGNALS]


@dataclass
class Quote:
    mid: float
    bid: float = math.nan
    ask: float = math.nan


QuoteFn = Callable[[date, float, bool], "Quote | None"]
OptionBarsFn = Callable[[date, float, bool], "Bars | None"]     # today's 1-minute candles of one contract


# ---------------------------------------------------------------------------------------------------- engine

def _utc(ts64: np.datetime64) -> int:
    """Epoch seconds (UTC) of a naive IST minute."""
    return int(ts64.astype("datetime64[s]").astype(np.int64)) - IST


def _ist64(epoch: int) -> np.datetime64:
    return np.datetime64(int(epoch) + IST, "s").astype("datetime64[m]")


def _naive(now: datetime) -> datetime:
    return now.replace(tzinfo=None)


class AlgoEngine:
    """Decisions and paper trades, given bars and quotes (no network): see the module note."""

    def __init__(self, conn, cfg: Settings = DEFAULT, sources: list[Source] | None = None,
                 limits: RiskLimits | None = None, est=None, clock=None, holidays=frozenset(),
                 charges: Charges = DEFAULT_CHARGES, slippage: Slippage = DEFAULT_SLIPPAGE, lot_size: int = LOT_SIZE,
                 lock=None):
        self.conn = conn
        self.cfg = cfg
        self.sources = list(sources if sources is not None else load_playbook())
        self.limits = limits or RiskLimits()
        self.est = est
        self.clock = clock
        self.holidays = frozenset(holidays)
        self.charges, self.slippage, self.lot_size = charges, slippage, lot_size
        self.lock = lock if lock is not None else threading.RLock()
        self.last_decision: np.datetime64 | None = None
        self.decisions: list[dict] = []          # today's signals and what was done with each
        with self.lock, self.conn:
            self.conn.executescript(SCHEMA)

    # ---- book state from the table ----------------------------------------------------------------

    def rows(self, where: str = "1=1", args=()) -> list[dict]:
        with self.lock:
            cur = self.conn.execute(f"SELECT * FROM algo_trades WHERE {where} ORDER BY id", args)
            names = [c[0] for c in cur.description]
            return [dict(zip(names, r)) for r in cur.fetchall()]

    def book(self, now: datetime) -> AlgoRiskBook:
        b = AlgoRiskBook(self.limits)
        for r in self.rows("shadow = 0"):
            if r["status"] == "closed":
                b.closed.append(ClosedTrade(_ist64(r["exit_ts"]).astype(object).date(), float(r["net"] or 0), r["style"]))
            else:
                b.open_styles.append(r["style"])
                b.open_margins.append(0.0)
        b.today = now.date()
        day_lo = _utc(np.datetime64(now.date(), "m"))
        for r in self.rows("shadow = 0 AND entry_ts >= ?", (day_lo,)):
            key = "overnight" if r["style"] == "btst" else "intraday"
            b.opened_today[key] = b.opened_today.get(key, 0) + 1
        b.peak = max([self.limits.capital] + list(np.cumsum([t.net for t in b.closed]) + self.limits.capital))
        return b

    def event(self, now: datetime, kind: str, text: str, source: str | None = None) -> None:
        with self.lock, self.conn:
            self.conn.execute("INSERT INTO algo_events (ts, kind, source, text) VALUES (?, ?, ?, ?)",
                              (int(localize(now, self.cfg).timestamp()), kind, source, text))

    # ---- one step -------------------------------------------------------------------------------------

    def step(self, now: datetime, m1: Bars, vix: Bars | None, daily: Resampled | None, quote: QuoteFn,
             expiries: list[date] | None = None, option_bars: OptionBarsFn | None = None,
             events: list[EventTime] | None = None, entries: bool = True) -> dict:
        """Manage open trades, then look for entries on the 1-minute bar that just closed. Returns what happened.
        events: the calendar's events at their market times; the book opens nothing around or through one.
        entries=False (switched off): open trades still run to their exits, nothing new opens."""
        now = localize(now, self.cfg)
        minute_now = np.datetime64(_naive(now).replace(second=0, microsecond=0), "m")
        done = np.flatnonzero(m1.ts < minute_now)
        out = {"opened": [], "closed": [], "decision_bar": None, "skipped": None}
        if not len(done):
            out["skipped"] = "no complete bar yet"
            return out
        cut = int(done[-1]) + 1
        spot_now = None                          # the minute in progress: only its open is known
        if cut < len(m1):
            if m1.ts[cut] == minute_now and math.isfinite(m1.o[cut]):
                spot_now = float(m1.o[cut])
            m1 = Bars(m1.ts[:cut], m1.o[:cut], m1.h[:cut], m1.l[:cut], m1.c[:cut])
        if vix is not None:
            keep = vix.ts + np.timedelta64(4, "m") < minute_now
            vix = Bars(vix.ts[keep], vix.o[keep], vix.h[keep], vix.l[keep], vix.c[keep]) if keep.any() else None
        p = shared_feature_panel(m1, vix, daily=daily)
        i = len(m1) - 1
        out["decision_bar"] = str(m1.ts[i])
        for pos in self.rows("status = 'open'"):
            closed = self._manage(pos, m1, p, now, quote, spot_now, option_bars)
            if closed:
                out["closed"].append(closed)
        if self.last_decision is not None and m1.ts[i] <= self.last_decision:
            return out
        self.last_decision = m1.ts[i]
        if m1.day[i] != np.datetime64(_naive(now).date(), "D") or not entries:
            return out                                          # an earlier session's bar, or switched off
        out["opened"] = self._entries(now, m1, p, i, quote, expiries, spot_now, events or ())
        return out

    # ---- exits ----------------------------------------------------------------------------------------

    def _manage(self, pos: dict, m1: Bars, p: dict, now: datetime, quote: QuoteFn,
                spot_now: float | None = None, option_bars: OptionBarsFn | None = None) -> dict | None:
        side = int(pos["side"])
        buying = pos["trade"] == "buy"
        stop, target, best, moved = float(pos["stop"]), pos["target"], float(pos["best"]), bool(pos["moved"])
        stop_dist = float(pos["stop_dist"])
        src = next((s for s in self.sources if s.name == pos["source"]), None)
        trail_after = src.trail_after_r if src else None
        trail_atr = src.trail_atr if src else 1.0
        atr_col = p.get(src.atr_col) if src else None
        utc = (m1.ts.astype("datetime64[s]").astype(np.int64) - IST)
        new = np.flatnonzero((utc > int(pos["checked_ts"] or 0)) & (utc >= int(pos["entry_ts"]) // 60 * 60))
        reason, spot_out = None, None
        expiry = date.fromisoformat(pos["expiry"])
        is_call = pos["kind"] == "CE"
        prem_stop = pos["prem_stop"]
        ob = option_bars(expiry, float(pos["strike"]), is_call) if (option_bars and prem_stop is not None
                                                                     and len(new)) else None
        ob_at = {} if ob is None else {t: n for n, t in enumerate(ob.ts.tolist())}
        for k in new:
            if utc[k] >= int(pos["last_ts"]):
                reason, spot_out = "time", float(m1.o[k])
                break
            hit_stop = m1.l[k] <= stop if side > 0 else m1.h[k] >= stop
            hit_target = target is not None and (m1.h[k] >= target if side > 0 else m1.l[k] <= target)
            if hit_stop:
                gapped = m1.o[k] <= stop if side > 0 else m1.o[k] >= stop
                reason, spot_out = ("trail" if moved else "stop"), float(m1.o[k] if gapped else stop)
                break
            n = ob_at.get(m1.ts[k].tolist())
            if n is not None and ((buying and ob.l[n] <= prem_stop) or (not buying and ob.h[n] >= prem_stop)):
                reason, spot_out = "premium_stop", float(m1.c[k])
                break
            if hit_target:
                gapped = m1.o[k] >= target if side > 0 else m1.o[k] <= target
                reason, spot_out = "target", float(m1.o[k] if gapped else target)
                break
            best = max(best, m1.h[k]) if side > 0 else min(best, m1.l[k])
            if trail_after is not None and side * (best - float(pos["spot_in"])) >= trail_after * stop_dist:
                a_now = float(atr_col[k]) if atr_col is not None and math.isfinite(atr_col[k]) else float(pos["atr"])
                cand = best - side * trail_atr * a_now
                if (side > 0 and cand > stop) or (side < 0 and cand < stop):
                    stop, moved = cand, True
        now_utc = int(now.timestamp())
        if reason is None and now_utc >= int(pos["last_ts"]):
            reason, spot_out = "time", float(spot_now if spot_now is not None else m1.c[-1])
        q = quote(expiry, float(pos["strike"]), is_call)
        mark = q.mid if q is not None and math.isfinite(q.mid) else None
        if reason is None and ob is None and mark is not None and prem_stop is not None:
            if (buying and mark <= pos["prem_stop"]) or (not buying and mark >= pos["prem_stop"]):
                reason, spot_out = "premium_stop", float(spot_now if spot_now is not None else m1.c[-1])
        checked = int(utc[new[-1]]) if len(new) else int(pos["checked_ts"] or 0)
        if reason is None:
            with self.lock, self.conn:
                self.conn.execute("UPDATE algo_trades SET stop = ?, best = ?, moved = ?, checked_ts = ?, mark = ? "
                                  "WHERE id = ?", (stop, best, int(moved), checked, mark, pos["id"]))
            return None
        if mark is None:
            if _naive(now).date() > expiry:
                mark = max(0.0, (spot_out - pos["strike"]) if pos["kind"] == "CE" else (pos["strike"] - spot_out))
            else:
                self.event(now, "wait", f"{pos['source']}: {reason} but no quote for the option yet", pos["source"])
                return None
        stop_fill = reason in ("stop", "trail", "premium_stop")
        p_in, qty = float(pos["prem_in"]), int(pos["qty"])
        p_out = self.slippage.fill(max(mark, 0.05), buying=not buying, stop=stop_fill)
        gross = (p_out - p_in) * qty if buying else (p_in - p_out) * qty
        costs = self.charges.round_trip(p_in, p_out, qty, long=buying)
        net = gross - costs
        risk = float(pos["risk"] or 0)
        r = net / risk if risk > 0 else None
        with self.lock, self.conn:
            self.conn.execute("UPDATE algo_trades SET status = 'closed', exit_ts = ?, spot_out = ?, prem_out = ?, "
                              "reason = ?, gross = ?, costs = ?, net = ?, r = ?, stop = ?, best = ?, moved = ?, "
                              "checked_ts = ?, mark = ? WHERE id = ?",
                              (now_utc, spot_out, p_out, reason, gross, costs, net, r, stop, best, int(moved), checked,
                               mark, pos["id"]))
        return dict(pos, status="closed", exit_ts=now_utc, spot_out=spot_out, prem_out=p_out, reason=reason,
                    gross=gross, costs=costs, net=net, r=r)

    # ---- entries --------------------------------------------------------------------------------------

    def _expiry(self, now: datetime, src: Source, expiries: list[date] | None) -> tuple[date, float] | None:
        if self.clock is None:
            return None
        cands = sorted(e for e in (expiries or []) if e >= _naive(now).date())
        if not cands:
            from .option_estimator import expiry_calendar
            days = [d for d in (_naive(now).date() + timedelta(days=k) for k in range(70))
                    if is_operating_day(d, self.holidays)]
            cands = [e for e in expiry_calendar(days, _naive(now).date(), days[-1]) if e >= _naive(now).date()]
        for e in cands[:6]:
            tau = float(self.clock.tau(_naive(now), e))
            if tau * 252.0 >= src.min_days_left:
                return e, tau
        return None

    def _last_ts(self, now: datetime, src: Source) -> int:
        day = _naive(now).date()
        if src.hold_days <= 0:
            t = src.exit_by
        else:
            n, d = 0, day
            while n < src.hold_days:
                d += timedelta(days=1)
                if is_operating_day(d, self.holidays):
                    n += 1
            day, t = d, src.last_day_exit
        return int(localize(datetime.combine(day, t), self.cfg).timestamp())

    def _entries(self, now: datetime, m1: Bars, p: dict, i: int, quote: QuoteFn,
                 expiries: list[date] | None, spot_now: float | None = None, events=()) -> list[dict]:
        opened, plans = [], []
        minute = int(m1.minute[i])
        open_rows = self.rows("status = 'open'")
        day_lo = _utc(np.datetime64(_naive(now).date(), "m"))
        today_rows = self.rows("entry_ts >= ?", (day_lo,))
        for src in self.sources:
            long_, short_ = SIGNALS[src.name](p, m1)
            side = 1 if long_[i] and not short_[i] else -1 if short_[i] and not long_[i] else 0
            if side == 0:
                continue
            lo_m = src.window[0].hour * 60 + src.window[0].minute - OPEN_MIN - 1
            hi_m = src.window[1].hour * 60 + src.window[1].minute - OPEN_MIN - 1
            if not lo_m <= minute <= hi_m:
                continue
            note = {"time": str(m1.ts[i])[11:16], "source": src.name, "side": "long" if side > 0 else "short"}
            made = self._plan(now, src, side, m1, p, i, quote, expiries, spot_now)
            if isinstance(made, str):
                self._decided(now, dict(note, outcome=made))
                continue
            plan, info = made
            # shadow: each source on its own, as its backtest runs it
            busy = any(r["source"] == src.name and r["shadow"] == 1 for r in open_rows)
            used = sum(1 for r in today_rows if r["source"] == src.name and r["shadow"] == 1)
            if busy:
                shadow_note = "shadow: already holding one"
            elif used >= src.max_per_day:
                shadow_note = f"shadow: {src.max_per_day} today already"
            else:
                opened.append(self._open(now, src, plan, info, lots=1, shadow=True))
                shadow_note = "shadow trade opened"
            if src.passed:
                plans.append((plan, src, info))
                self._decided(now, dict(note, outcome=shadow_note + "; considered for the book"))
            else:
                self._decided(now, dict(note, outcome=shadow_note + "; not in the book: " +
                                        ("; ".join(src.reasons[:2]) or "has not passed the gate")))
        if plans:
            book = self.book(now)
            best, refused = choose([pl for pl, _, _ in plans], book, _naive(now), events)
            for name, why in refused:
                self._decided(now, {"time": str(m1.ts[i])[11:16], "source": name, "outcome": f"book: {why}"})
            if best is not None:
                plan, src, info = next(x for x in plans if x[0] is best)
                lots = book.lots(plan)
                row = self._open(now, src, plan, info, lots=lots, shadow=False)
                opened.append(row)
                self._decided(now, {"time": str(m1.ts[i])[11:16], "source": src.name,
                                    "outcome": f"book: opened {lots} lot(s)"})
        return opened

    def _plan(self, now, src: Source, side: int, m1: Bars, p: dict, i: int, quote: QuoteFn, expiries,
              spot_now: float | None = None):
        atr_v = float(p[src.atr_col][i]) if src.atr_col in p else math.nan
        if not math.isfinite(atr_v) or atr_v <= 0:
            return "no ATR yet"
        got = self._expiry(now, src, expiries)
        if got is None:
            return "no expiry with enough days left"
        expiry, tau = got
        buying = src.trade == "buy"
        is_call = (side > 0) if buying else (side < 0)
        spot = float(spot_now if spot_now is not None else m1.c[i])        # entry at the next bar's open
        vix = float(p["vix"][i]) if "vix" in p and math.isfinite(p["vix"][i]) else 15.0
        if self.est is not None:
            strike = float(self.est.strike_for_delta(spot, tau, vix, is_call, src.delta, STRIKE_STEP))
            delta = abs(float(self.est.delta(spot, strike, tau, vix, is_call)))
        else:
            strike, delta = round(spot / STRIKE_STEP) * STRIKE_STEP, 0.5
        q = quote(expiry, strike, is_call)
        if q is None or not math.isfinite(q.mid) or q.mid < 0.5:
            return f"no live price for {int(strike)} {'CE' if is_call else 'PE'} {expiry:%d %b}"
        stop_dist = src.stop_atr * atr_v
        loss = delta * stop_dist
        if buying and src.premium_stop:
            loss = min(loss, src.premium_stop * q.mid)
        gain = delta * src.target_r * stop_dist if src.target_r else 0.0
        plan = TradePlan(source=src.name, style=src.style if src.hold_days == 0 else ("btst" if src.hold_days == 1
                                                                                      else "swing"),
                         side=side, buying=buying, premium=q.mid, loss_per_unit=loss, gain_per_unit=gain,
                         lot_size=self.lot_size, margin_per_lot=0.0 if buying else SELL_MARGIN_SHARE * spot * self.lot_size,
                         expected_r=src.expected_r,
                         until=datetime.fromtimestamp(self._last_ts(now, src) + IST, timezone.utc).replace(tzinfo=None))
        info = {"expiry": expiry, "strike": strike, "is_call": is_call, "delta": delta, "atr": atr_v, "spot": spot,
                "stop_dist": stop_dist, "quote": q, "signal_ts": _utc(m1.ts[i])}
        return plan, info

    def _open(self, now: datetime, src: Source, plan: TradePlan, info: dict, lots: int, shadow: bool) -> dict:
        buying = plan.buying
        side = plan.side
        qty = lots * self.lot_size
        mid = float(info["quote"].mid)
        p_in = self.slippage.fill(mid, buying=buying)
        u_in, stop_dist = info["spot"], info["stop_dist"]
        stop = u_in - side * stop_dist
        target = u_in + side * src.target_r * stop_dist if src.target_r else None
        prem_stop = None
        if src.premium_stop:
            prem_stop = mid * (1 - src.premium_stop) if buying else mid * (1 + src.premium_stop)
        risk = info["delta"] * stop_dist * qty
        entry_ts = int(now.timestamp())
        row = {"source": src.name, "style": plan.style, "shadow": int(shadow), "side": side, "trade": src.trade,
               "expiry": info["expiry"].isoformat(), "strike": info["strike"], "kind": "CE" if info["is_call"] else "PE",
               "lots": lots, "qty": qty, "delta": info["delta"], "signal_ts": info["signal_ts"], "entry_ts": entry_ts,
               "spot_in": u_in, "prem_in": p_in, "prem_in_mid": mid, "atr": info["atr"], "stop": stop,
               "target": target, "best": u_in, "moved": 0, "prem_stop": prem_stop,
               "last_ts": self._last_ts(now, src), "checked_ts": info["signal_ts"], "stop_dist": stop_dist,
               "risk": risk, "mark": mid, "status": "open"}
        cols = ", ".join(row)
        with self.lock, self.conn:
            cur = self.conn.execute(f"INSERT INTO algo_trades ({cols}) VALUES ({', '.join('?' * len(row))})",
                                    tuple(row.values()))
            row["id"] = cur.lastrowid
        return row

    def _decided(self, now: datetime, note: dict) -> None:
        if self.decisions and self.decisions[0].get("day") != str(_naive(now).date()):
            self.decisions = []
        self.decisions.append(dict(note, day=str(_naive(now).date())))
        self.decisions = self.decisions[-60:]
        self.event(now, "decision", f"{note.get('side', '')} {note['outcome']}".strip(), note.get("source"))

    # ---- reports --------------------------------------------------------------------------------------

    def day_summary(self, day: date) -> dict:
        lo = _utc(np.datetime64(day, "m"))
        hi = lo + 86400
        out = {}
        for shadow in (0, 1):
            rows = self.rows("status = 'closed' AND shadow = ? AND exit_ts >= ? AND exit_ts < ?", (shadow, lo, hi))
            nets = [float(r["net"] or 0) for r in rows]
            out["shadow" if shadow else "book"] = {"trades": len(rows), "net": round(sum(nets)),
                                                   "wins": sum(1 for n in nets if n > 0),
                                                   "by_source": _by_source(rows)}
        out["open"] = len(self.rows("status = 'open' AND shadow = 0"))
        return out

    def scoreboard(self) -> list[dict]:
        """Each source: its backtest beside its shadow trades so far (and the book's trades from it)."""
        closed = self.rows("status = 'closed'")
        board = []
        for src in self.sources:
            mine = [r for r in closed if r["source"] == src.name]
            sh = [r for r in mine if r["shadow"] == 1]
            bk = [r for r in mine if r["shadow"] == 0]
            board.append({"source": src.name, "style": src.style, "passed": src.passed,
                          "reasons": list(src.reasons), "description": src.description,
                          "variant": f"{src.trade} · stop {src.stop_atr:g} ATR · " +
                                     (f"target {src.target_r:g}R" if src.target_r else "no target"),
                          "backtest": src.summary, "recorded": src.recorded,
                          "shadow": _stats(sh), "book": _stats(bk)})
        return board


def _stats(rows: list[dict]) -> dict:
    if not rows:
        return {"trades": 0}
    nets = np.array([float(r["net"] or 0) for r in rows])
    rs = np.array([float(r["r"]) for r in rows if r["r"] is not None and math.isfinite(float(r["r"]))])
    gains, losses = nets[nets > 0].sum(), -nets[nets < 0].sum()
    return {"trades": len(rows), "net": round(float(nets.sum())), "win_rate": round(float((nets > 0).mean()), 3),
            "avg_r": round(float(rs.mean()), 3) if len(rs) else None,
            "profit_factor": round(float(gains / losses), 2) if losses > 0 else None}


def _by_source(rows: list[dict]) -> dict:
    out: dict[str, float] = {}
    for r in rows:
        out[r["source"]] = round(out.get(r["source"], 0.0) + float(r["net"] or 0))
    return out


# ---------------------------------------------------------------------------------------------------- desk side

class AlgoAuto:
    """The loop on the desk server's beat. Network work (candles, the chain) runs on its own thread."""

    def __init__(self, cfg: Settings = DEFAULT, clock=None):
        self.cfg = cfg
        self.clock = clock or (lambda: now_local(cfg))
        self.status: dict = {"state": "waiting", "message": "runs on trading days from 09:16"}
        self.engine: AlgoEngine | None = None
        self._busy = threading.Lock()
        self._last_minute: datetime | None = None
        self._last_half: datetime | None = None
        self._reported: date | None = None
        self.preopen: dict | None = None
        self._preopen_day: date | None = None
        self._stale_since: datetime | None = None
        self._stale_told: date | None = None
        self._nifty = None
        self._vix = None
        self.live = None                      # the profiles' live simulators (algo_live)
        self.live_status: dict = {"state": "waiting", "message": "runs on trading days from 09:16"}
        self._frame = None
        self._drows: tuple[date, list[dict], list] | None = None

    # settings kept in the desk database
    def settings(self, conn, lock) -> dict:
        with lock:
            conn.executescript(SCHEMA)
            row = conn.execute("SELECT value FROM algo_settings WHERE key = 'settings'").fetchone()
        saved = json.loads(row[0]) if row else {}
        limits = {**RiskLimits().to_dict(), **saved.get("limits", {})}
        return {"enabled": bool(saved.get("enabled", True)), "limits": limits,
                "limits_approved": bool(saved.get("limits_approved", False))}

    def save_settings(self, conn, lock, enabled: bool | None = None, limits: dict | None = None,
                      approve: bool | None = None) -> dict:
        cur = self.settings(conn, lock)
        if enabled is not None:
            cur["enabled"] = bool(enabled)
        if limits:
            allowed = RiskLimits().to_dict()
            for k, v in limits.items():
                if k not in allowed:
                    raise ValueError(f"unknown limit {k}")
                v = type(allowed[k])(v)
                if not math.isfinite(v) or v < 0:
                    raise ValueError(f"{k} must be zero or more")
                if isinstance(v, float) and k not in ("capital", "min_reward_risk") and v > 1:
                    raise ValueError(f"{k} is a share of capital: at most 100%")
                if k == "event_min_importance" and v not in (1, 2, 3):
                    raise ValueError("event_min_importance is 1, 2 or 3")
                cap = USER_MAXIMA.get(k)
                if cap is not None and v > cap:
                    raise ValueError(f"{k} above your stated maximum ({cap:g})")
                cur["limits"][k] = v
            cur["limits_approved"] = False
        if approve is not None:
            cur["limits_approved"] = bool(approve)
        with lock, conn:
            conn.execute("INSERT OR REPLACE INTO algo_settings (key, value) VALUES ('settings', ?)",
                         (json.dumps(cur),))
        if self.engine is not None:
            self.engine.limits = RiskLimits(**cur["limits"])
        return cur

    def _engine(self, state) -> AlgoEngine:
        store = state.sim.store
        conf = self.settings(store.conn, state.lock)
        if self.engine is None:
            from .option_estimator import OptionEstimator, TradingClock
            try:
                est = OptionEstimator.load()
            except Exception as err:          # no trained estimator: ATM strikes
                log.warning("algo: estimator not loaded (%s); ATM strikes", err)
                est = None
            with state.lock:
                days = [date.fromisoformat(r["day"]) for r in store.daily_bars()]
                holidays = frozenset(store.holidays())
            clock = TradingClock(days, holidays=holidays)
            self.engine = AlgoEngine(store.conn, self.cfg, load_playbook(), RiskLimits(**conf["limits"]), est, clock,
                                     holidays, lock=state.lock)
        return self.engine

    def tick(self, state) -> None:
        if state.sim is None or self._busy.locked() or not getattr(state, "background", False):
            return
        now = localize(self.clock(), self.cfg)
        store = state.sim.store
        if not is_operating_day(now.date(), frozenset(store.holidays())):
            return
        t = now.time()
        if PREOPEN_AT <= t < time(9, 16) and self._preopen_day != now.date():
            self._preopen_day = now.date()
            threading.Thread(target=self._preopen, args=(state, now), name="algo-preopen", daemon=True).start()
            return
        if t >= REPORT_AT and self._reported != now.date():
            threading.Thread(target=self._report, args=(state, now), name="algo-report", daemon=True).start()
            return
        if not (time(9, 16) <= t <= time(15, 31)) or now.second < STEP_AFTER_SECONDS:
            return
        minute = now.replace(second=0, microsecond=0)
        if self._last_minute == minute:
            if now.second >= HALF_MINUTE_AT and self._last_half != minute and self.live is not None:
                self._last_half = minute
                threading.Thread(target=self._half_check, args=(state, now), name="algo-half", daemon=True).start()
            return
        self._last_minute = minute
        threading.Thread(target=self._run, args=(state, now), name="algo-step", daemon=True).start()

    def checks(self, state, now: datetime) -> list[str]:
        """What would stop today's paper trading: the INDstocks token, the 30 sessions of minutes, the daily
        bars, the playbook, disk and memory. Empty when all is well. Loading the bars also warms the cache."""
        import shutil

        problems = []
        if state._history_feed() is None:
            problems.append("the INDstocks token is missing or expired: set today's token in Settings "
                            "(without it there are no bars and no trades)")
        else:
            try:
                m1, _, daily, _ = self._bars(state, now)
                sessions = len(np.unique(m1.day)) if m1 is not None and len(m1) else 0
                if sessions < HISTORY_SESSIONS - 2:
                    problems.append(f"only {sessions} of the last {HISTORY_SESSIONS} sessions of Nifty minutes loaded")
                if daily is None or len(daily.c) < 250:
                    problems.append("fewer than 250 daily bars: the daily rules cannot run")
            except Exception as err:
                problems.append(f"Nifty minutes not loaded ({err})")
        try:
            if not self._engine(state).sources:
                problems.append("no playbook (trained/algo_playbook.json): no rules to run")
        except Exception as err:
            problems.append(f"the paper engine did not start ({err})")
        try:
            free = shutil.disk_usage(Path(getattr(state, "db_path", ".")).resolve().parent).free
            if free < MIN_FREE_DISK:
                problems.append(f"only {free / 2**20:.0f} MB of disk left")
        except OSError:
            pass
        avail = _available_memory_mb()
        if avail is not None and avail < MIN_FREE_MEMORY_MB:
            problems.append(f"only {avail:.0f} MB of memory available")
        return problems

    def _preopen(self, state, now: datetime) -> None:
        with self._busy:
            try:
                if not self.settings(state.sim.store.conn, state.lock)["enabled"]:
                    return
                problems = self.checks(state, now)
            except Exception as err:
                problems = [f"the check itself failed ({err})"]
            self.preopen = {"at": now.isoformat(timespec="seconds"), "ok": not problems, "problems": problems}
            text = "pre-open check: all well" if not problems else "pre-open check: " + "; ".join(problems)
            try:
                self._engine(state).event(now, "preopen", text)
            except Exception:
                pass
            if problems:
                self._tell(state, "Algo pre-open check found problems:\n- " + "\n- ".join(problems)
                           + "\nNo new paper entries until they are fixed.", f"algo-preopen-{now.date()}")

    def _watch_stale(self, state, now: datetime, last_bar: str | None) -> None:
        """Alert once a day when the session has no fresh Nifty bar for STALE_MINUTES (no entries meanwhile)."""
        if now.time() < time(9, 16) or now.time() > time(15, 30):
            return
        fresh = False
        if last_bar:
            last = datetime.fromisoformat(last_bar[:16])
            fresh = _naive(now) - last <= timedelta(minutes=3)
        if fresh:
            self._stale_since = None
            return
        self._stale_since = self._stale_since or now
        if now - self._stale_since >= timedelta(minutes=STALE_MINUTES) and self._stale_told != now.date():
            self._stale_told = now.date()
            self._tell(state, f"Algo: no fresh Nifty minute bar for {STALE_MINUTES} minutes (INDstocks token or "
                              "feed). No new paper entries until bars return.", f"algo-stale-{now.date()}")

    def _quote_fn(self, state) -> tuple[QuoteFn, list[date] | None]:
        frame = None
        try:
            frame = state._ensure_live_frame_for_simlab()
        except Exception as err:
            log.info("algo: no live chain (%s)", err)
        self._frame = frame
        if frame is None:
            return (lambda e, k, c: None), None
        from .model import Kind
        book: dict[tuple[date, float, bool], Quote] = {}
        for r in frame.rows:
            mid = r.mid()
            if not math.isfinite(mid) or mid <= 0:
                continue
            book[(r.expiry, float(r.strike), r.kind == Kind.UPPER)] = Quote(mid, r.bid, r.ask)
        return (lambda e, k, c: book.get((e, float(k), bool(c)))), frame.expiries()

    def _option_bars_fn(self, state, now: datetime) -> OptionBarsFn | None:
        """Today's 1-minute candles of a contract from INDstocks (for the premium stop), or None without a token."""
        feed = state._history_feed()
        fno = getattr(feed, "_fno_contracts", None) if feed is not None else None
        if not fno:
            return None
        from .history_days import IndstocksHistory
        from .model import Kind

        def fetch(expiry: date, strike: float, is_call: bool) -> Bars | None:
            inst = fno.get((expiry, float(strike), Kind.UPPER if is_call else Kind.LOWER))
            code = (inst or {}).get("rest_code")
            if not code:
                return None
            try:
                got = IndstocksHistory(feed, self.cfg).candles([code], now.date(), 1).get(code) or []
            except Exception as err:
                log.info("algo: option candles for %s not fetched: %s", code, err)
                return None
            rows = [(int(c["ts"]), c.get("o"), c.get("h"), c.get("l"), c.get("c")) for c in got
                    if c.get("ts") is not None and c.get("c")]
            return _bars_from(rows)
        return fetch

    def _events(self, state, now: datetime) -> list[EventTime]:
        """High- and medium-importance calendar events from yesterday to ten days ahead, at market time."""
        store = state.sim.store
        day = _naive(now).date()
        try:
            with state.lock:
                evs = store.events_between(day - timedelta(days=1), day + timedelta(days=10))
        except Exception as err:
            log.info("algo: events not read (%s)", err)
            return []
        return [EventTime(datetime.combine(e.day, e.at or self.cfg.market_open), e.title, int(e.importance))
                for e in evs if int(e.importance) >= 2]

    def _bars(self, state, now: datetime):
        from .chart_data import VIX_CODE, ChartBars
        store = state.sim.store
        if self._nifty is None:
            holidays = frozenset(store.holidays())
            self._nifty = ChartBars(store.conn, state._history_feed, self.cfg, holidays, lock=state.lock)
            self._vix = ChartBars(store.conn, state._history_feed, self.cfg, holidays, symbol="VIX5", code=VIX_CODE,
                                  interval=5, lock=state.lock)
        rows, sources = self._nifty.series(HISTORY_SESSIONS, now)
        vrows, _ = self._vix.series(HISTORY_SESSIONS, now)
        with state.lock:
            drows = store.daily_bars(start=now.date() - timedelta(days=DAILY_DAYS), end=now.date() - timedelta(days=1))
        m1 = _bars_from(rows)
        vx = _bars_from(vrows) if vrows else None
        daily = None
        if drows:
            daily = daily_bars([r["day"] for r in drows], [r["open"] for r in drows], [r["high"] for r in drows],
                               [r["low"] for r in drows], [r["close"] for r in drows])
            if m1 is not None and len(m1):
                daily = _join_today(daily, m1)
        return m1, vx, daily, sources

    def _run(self, state, now: datetime) -> None:
        with self._busy:
            try:
                conf = self.settings(state.sim.store.conn, state.lock)
                eng = self._engine(state)
                m1, vx, daily, sources = self._bars(state, now)
                if m1 is None or not len(m1):
                    self.status = {"state": "no data", "at": now.isoformat(timespec="seconds"),
                                   "message": "no Nifty minute bars: the INDstocks token is needed (Settings)"}
                    self.live_status = dict(self.status)
                    self._watch_stale(state, now, None)
                    return
                quote, expiries = self._quote_fn(state)
                self._live_step(state, now, m1, vx, daily, quote, expiries)     # every day, whether or not the loop is on
                if not conf["enabled"] and not eng.rows("status = 'open'"):
                    self.status = {"state": "off", "message": "switched off on the Algo page"}
                    return
                out = eng.step(now, m1, vx, daily, quote, expiries, self._option_bars_fn(state, now),
                               self._events(state, now), entries=conf["enabled"])
                self.status = {"state": "running" if conf["enabled"] else "off",
                               "at": now.isoformat(timespec="seconds"),
                               "bars": ", ".join(sorted(sources)) or "stored", "last_bar": out["decision_bar"],
                               "message": out.get("skipped") or ("" if conf["enabled"] else
                                                                 "switched off: open trades run to their exits")}
                self._watch_stale(state, now, out["decision_bar"])
                for row in out["opened"]:
                    if not row["shadow"]:
                        self._tell(state, _entry_text(row), f"algo-open-{row['id']}")
                for row in out["closed"]:
                    if not row["shadow"]:
                        self._tell(state, _exit_text(row), f"algo-close-{row['id']}")
            except Exception as err:
                self.status = {"state": "error", "at": now.isoformat(timespec="seconds"),
                               "message": f"{type(err).__name__}: {err}"}
                log.exception("algo step failed")
                self._tell(state, f"Algo paper loop: a step failed ({type(err).__name__}: {err}). No new entries "
                                  f"until it works again.", f"algo-fail-{now:%Y%m%d%H}")

    # ---- the profiles' live simulators (paper; trades are taken directly, nothing to approve)

    def _live(self, state):
        if self.live is None:
            from .algo_live import LiveSims
            eng = self._engine(state)
            self.live = LiveSims(state.sim.store.conn, state.lock, self.cfg, eng.holidays)
        return self.live

    def _live_step(self, state, now: datetime, m1, vx, daily, quote, expiries) -> None:
        from .algo_live import live_step
        try:
            store = state.sim.store
            if self._drows is None or self._drows[0] != now.date():
                with state.lock:
                    drows = store.daily_bars(start=now.date() - timedelta(days=520), end=now.date() - timedelta(days=1))
                    cal = store.events_between(now.date() - timedelta(days=7), now.date() + timedelta(days=40))
                self._drows = (now.date(), drows, cal)
            eng = self._engine(state)
            out = live_step(self._live(state), now, m1, vx, daily, self._frame, quote, expiries, eng.est, eng.clock,
                            self._drows[1], self._events(state, now), self._drows[2], eng.holidays, self.cfg)
            self.live_status = {"state": "running", "at": now.isoformat(timespec="seconds"),
                                "message": out.get("skipped") or ("" if self._frame is not None else
                                                                  "no live option chain this minute: no entries")}
        except Exception as err:
            self.live_status = {"state": "error", "at": now.isoformat(timespec="seconds"),
                                "message": f"{type(err).__name__}: {err}"}
            log.exception("live simulators step failed")

    def _half_check(self, state, now: datetime) -> None:
        """Open trades of the profile simulators against the live Nifty price and chain, halfway through the minute."""
        if not self._busy.acquire(blocking=False):
            return                                  # the minute's step is still running: it checks them itself
        try:
            from .algo_live import exit_check
            quote, _ = self._quote_fn(state)
            if self._frame is None:
                return
            eng = self._engine(state)
            exit_check(self._live(state), now, float(self._frame.spot), self._frame, quote, eng.est, eng.clock,
                       eng.holidays, self.cfg)
        except Exception:
            log.exception("live simulators half-minute check failed")
        finally:
            self._busy.release()

    def live_view(self, state) -> dict:
        view = self._live(state).view(localize(self.clock(), self.cfg).date())
        view["status"] = self.live_status
        return view

    def _live_report_lines(self, state, now: datetime) -> list[str]:
        try:
            view = self._live(state).view(now.date())
        except Exception:
            log.exception("live simulators report failed")
            return []
        lo = int(localize(datetime.combine(now.date(), time(0, 0)), self.cfg).timestamp())
        lines = ["Profile simulators (paper):"]
        for s in view["sims"]:
            opened = sum(1 for r in s["closed"] + s["positions"] if (r["entry_ts"] or 0) >= lo)
            lines.append(f"{s['name']}: {opened} opened today, today Rs {s['today']:+,}, open {s['open']}"
                         f" (Rs {s['open_pnl']:+,}), total Rs {s['net']:+,}")
        return lines

    def _report(self, state, now: datetime) -> None:
        if self._busy.locked():
            return
        with self._busy:
            if self._reported == now.date():
                return
            self._reported = now.date()
            try:
                eng = self._engine(state)
                s = eng.day_summary(now.date())
                b, sh = s["book"], s["shadow"]
                lines = [f"Algo paper report {now:%d %b}",
                         (f"Book: {b['trades']} trade(s), net Rs {b['net']:,}" if b["trades"] else
                          "Book: no trade today (nothing qualified)"),
                         f"Shadow: {sh['trades']} trade(s), net Rs {sh['net']:,}"]
                if sh["by_source"]:
                    lines.append(", ".join(f"{k} {v:+,}" for k, v in sh["by_source"].items()))
                if s["open"]:
                    lines.append(f"{s['open']} book position(s) held overnight")
                lines += self._live_report_lines(state, now)
                self._tell(state, "\n".join(lines), f"algo-report-{now.date()}")
            except Exception:
                log.exception("algo report failed")

    @staticmethod
    def _tell(state, text: str, key: str) -> None:
        try:
            state._notify("algo", text, key=key)
        except Exception:
            log.exception("algo notification failed")

    def view(self, state) -> dict:
        store = state.sim.store
        conf = self.settings(store.conn, state.lock)
        eng = self._engine(state)
        now = localize(self.clock(), self.cfg)
        open_rows = eng.rows("status = 'open'")
        closed = eng.rows("status = 'closed' AND exit_ts >= ?", (int(now.timestamp()) - 30 * 86400,))
        book = eng.book(now)
        today = eng.day_summary(now.date())
        with state.lock:
            events = store.conn.execute("SELECT ts, kind, source, text FROM algo_events ORDER BY ts DESC LIMIT 40"
                                        ).fetchall()
        lim = eng.limits
        return {"preopen": self.preopen,
                "status": dict(self.status, enabled=conf["enabled"] and bool(getattr(state, "background", False)),
                               switched_on=conf["enabled"], server=bool(getattr(state, "background", False))),
                "settings": conf, "limits_note": LIMITS_NOTE,
                "book": {"equity": round(book.equity()), "today_net": round(book.pnl_since(now.date())),
                         "daily_limit": round(lim.max_daily_loss * lim.capital),
                         "intraday_used": book.opened_today.get("intraday", 0), "intraday_max": lim.max_intraday_trades,
                         "btst_used": book.opened_today.get("overnight", 0), "btst_max": lim.max_btst_trades},
                "today": today, "open": [_row_view(r) for r in open_rows],
                "closed": [_row_view(r) for r in sorted(closed, key=lambda r: -int(r["exit_ts"] or 0))[:60]],
                "decisions": list(reversed(eng.decisions))[:40],
                "events": [{"ts": e[0], "kind": e[1], "source": e[2], "text": e[3]} for e in events],
                "scoreboard": eng.scoreboard(),
                "playbook": {"sources": len(eng.sources), "passed": sum(1 for s in eng.sources if s.passed)}}


USER_MAXIMA = {"capital": 250_000.0, "max_intraday_trades": 3, "max_btst_trades": 1,
               "max_multiday_open": 1}   # your numbers, 12 Dec 2026
LIMITS_NOTE = ("Your limits: 3 trades a day intraday and multi-day together, one multi-day position at a time, one BTST "
               "on top, every trade planned at a reward at least twice its risk. Defaults from published retail "
               "guidance, to be approved or changed by you (not advice): risk at the stop 1% of capital intraday and "
               "2% for BTST and multi-day trades, stop for the day at a 3% loss, 6% for the week, pause for review "
               "after a 10% fall from the peak. No new trade "
               "from 60 minutes before a high-importance event (RBI policy, Fed decision, Budget) to 30 minutes "
               "after it, nor one that would be held through it.")


def _available_memory_mb() -> float | None:
    """MemAvailable from /proc/meminfo (Linux), or None elsewhere."""
    try:
        with open("/proc/meminfo", encoding="ascii") as fh:
            for line in fh:
                if line.startswith("MemAvailable:"):
                    return int(line.split()[1]) / 1024
    except OSError:
        return None
    return None


def _row_view(r: dict) -> dict:
    keep = ("id", "source", "style", "shadow", "side", "trade", "expiry", "strike", "kind", "lots", "qty", "entry_ts",
            "spot_in", "prem_in", "stop", "target", "prem_stop", "last_ts", "exit_ts", "spot_out", "prem_out",
            "reason", "gross", "costs", "net", "r", "mark", "status", "moved")
    out = {k: r.get(k) for k in keep}
    if r.get("status") == "open" and r.get("mark") is not None:
        buying = r["trade"] == "buy"
        out["open_pnl"] = round(((r["mark"] - r["prem_in"]) if buying else (r["prem_in"] - r["mark"])) * r["qty"])
    return out


def _entry_text(r: dict) -> str:
    side = "long" if r["side"] > 0 else "short"
    act = "Bought" if r["trade"] == "buy" else "Sold"
    tgt = f", target Nifty {r['target']:,.0f}" if r.get("target") else ""
    return (f"Algo paper: {act} {r['lots']} lot(s) NIFTY {int(r['strike'])} {r['kind']} {r['expiry']} at "
            f"{r['prem_in']:.2f} ({r['source']}, {side}). Stop Nifty {r['stop']:,.0f}{tgt}.")


def _exit_text(r: dict) -> str:
    return (f"Algo paper: closed NIFTY {int(r['strike'])} {r['kind']} at {r['prem_out']:.2f} ({r['reason']}), "
            f"net Rs {r['net']:,.0f} ({r['source']}).")


def _bars_from(rows: list[tuple]) -> Bars | None:
    if not rows:
        return None
    a = np.asarray(rows, dtype=float)
    ts = (a[:, 0].astype(np.int64) + IST).astype("datetime64[s]").astype("datetime64[m]")
    order = np.argsort(ts, kind="stable")
    return Bars(ts[order], a[order, 1], a[order, 2], a[order, 3], a[order, 4])


def _join_today(daily: Resampled, m1: Bars) -> Resampled:
    """Stored daily bars plus the sessions of the minute bars that are not stored yet (built from the minutes)."""
    from .npcore import day_bars
    own = day_bars(m1)
    have = set(daily.label.astype("datetime64[D]").tolist())
    add = [k for k, lab in enumerate(own.label.astype("datetime64[D]").tolist()) if lab not in have]
    if not add:
        return daily
    cat = lambda a, b: np.r_[a, b[add]]       # noqa: E731
    label = np.r_[daily.label, own.label[add]]
    order = np.argsort(label, kind="stable")
    return Resampled(cat(daily.o, own.o)[order], cat(daily.h, own.h)[order], cat(daily.l, own.l)[order],
                     cat(daily.c, own.c)[order], label[order], label[order])


__all__ = ["AlgoAuto", "AlgoEngine", "Quote", "Source", "load_playbook"]
