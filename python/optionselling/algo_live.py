"""Live paper simulators for the saved profiles (Algo page). Nothing is ever sent to a broker.

Once a minute in the session (called from the algo loop with the bars and the live chain it already fetched):

1. the three trained models (optionselling/trained/algo_models, numpy only: `live_models`) look for trades, as
   their backtests did:
   * intraday trade model (LightGBM): the six intraday rules' signals 09:30-14:30 (one per rule and side in 30
     minutes), and at 15:20 the four daily rules (each a BTST and a multi-day trade) and an iron condor / iron
     butterfly to the expiry; every instrument and exit is priced on the live chain and scored, the best kept;
   * BTST model (network): at 15:20 both directions in every instrument and exit, the best kept;
   * multi-day model (network): at 09:20, 11:00, 13:00 and 15:28 the 61 registered strategies are built on the
     live chain for the weekly expiry and scored, the best kept;
2. each profile takes from those what its saved rules allow (`algo_profiles.PROFILES[n]["live"]`): which models,
   which instruments, the bar in R, trades a day, multi-day positions open, margin within capital; Profile 1 uses
   the user's risk limits (algo_risk); Profile 5 runs each model on its own capital with no count limits;
3. every open position is managed with its backtest's exits: Nifty stop / target / trailing stop and the premium
   stop (directional trades), the credit share target and stop (condor / butterfly), stop during the day and
   target, move to cost and expiry at the close (multi-day strategies); filled at the live mid with the
   backtests' slippage and charges.

Differences from the backtests, by necessity: entries fill at the live chain's mid (the backtests used recorded
candles or the estimator; the multi-day entries inside the day used yesterday's surface), the daily rules at
15:20 read earlier days' full bars (the backtest cut every day at 15:20), and exits fill at the mid of the minute
the level was crossed.
"""
from __future__ import annotations

import json
import logging
import math
import threading
from datetime import date, datetime, time, timedelta

import numpy as np

from .algo_risk import AlgoRiskBook, ClosedTrade, RiskLimits, TradePlan, choose
from .charges import DEFAULT_CHARGES, DEFAULT_SLIPPAGE
from .clock import is_operating_day, localize
from .config import DEFAULT, Settings
from .npcore import Bars, Resampled, indicator_set, model_inputs
from .nprules import SIGNALS, _rolling_quantile

log = logging.getLogger(__name__)

from .underlyings import ACTIVE as _U  # noqa: E402

LOT = _U.lot
CAPITAL = 250_000.0
IST = 19_800
OPEN_MIN = 9 * 60 + 15
EOD_BAR = time(15, 20)                 # the 15:20 bar: daily rules, BTST, condor / butterfly
CLOSE_STEP = time(15, 28)              # the multi-day "close" entry and its closing checks
MD_SLOTS = {"0920": time(9, 20), "1100": time(11, 0), "1300": time(13, 0)}
WIDTH = _U.points(100.0)
TARGETS = (2.0, 3.0, 4.0)
TRAIL_AFTER, TRAIL_ATR = 1.5, 1.0
INSTRUMENTS = ("buy", "sell", "debit_spread", "credit_spread")
NEUTRALS = {"iron_condor": _U.points(150.0), "iron_butterfly": _U.points(200.0)}
NEUTRAL_EXITS = ((0.5, 2.0), (0.5, 3.0), (0.8, 2.0), (0.8, 3.0))
EOD_STOPS = {"btst": 0.5, "swing": 1.0}
SELL_MARGIN_SHARE, EXPOSURE_MARGIN = 0.08, 0.02
DEDUPE_MIN = 30
INTRADAY_RULES = ("rsi_reversal_5m", "ema_cross_5m", "vwap_pullback", "supertrend_15m", "orb_15m", "bb_squeeze_15m")
RULE_WINDOW = {r: (time(9, 30), time(11, 30) if r == "orb_15m" else time(14, 30)) for r in INTRADAY_RULES}
RULE_ATR = {"rsi_reversal_5m": "atr14_5m", "ema_cross_5m": "atr14_5m", "vwap_pullback": "atr14_5m",
            "supertrend_15m": "atr14_15m", "orb_15m": "atr14_5m", "bb_squeeze_15m": "atr14_15m"}
DAILY_RULES = ("rsi_reversal_d", "ema_cross_d", "supertrend_d", "bb_squeeze_d")
CAT_RULES = list(INTRADAY_RULES) + list(DAILY_RULES) + ["neutral"]
STYLES = ("intraday", "btst", "swing", "neutral")
ALL_INST = INSTRUMENTS + tuple(NEUTRALS)
MIN_DAYS = {"intraday": 1.0, "btst": 2.0, "swing": 3.0, "neutral": 2.0}
MD_BE = 1.5                            # multi-day: stop to cost after a close at +1.5R
NAMES = {"buy": "Buy option", "sell": "Sell option", "debit_spread": "Debit spread", "credit_spread": "Credit spread",
         "iron_condor": "Iron condor", "iron_butterfly": "Iron butterfly"}
PIECE_NAMES = {"intraday": "Intraday model", "btst": "BTST model", "multiday": "Multi-day model",
               "btst2": "BTST v2 model"}
V2_STYLE = "btst_am"                    # BTST v2: entry 15:00-15:30, out by 09:30 the next session
NAKED_BOOKS = {"naked_sell": ("s", "Naked selling"), "naked_buy": ("n", "Naked buying")}

REPORT_COLUMNS = {"mfe": "REAL", "mae": "REAL", "why_in": "TEXT", "why_out": "TEXT", "choices": "INTEGER",
                  "vix_in": "REAL", "gross_at_best": "REAL"}

SCHEMA = """
CREATE TABLE IF NOT EXISTS live_trades (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    sim TEXT NOT NULL, piece TEXT NOT NULL, style TEXT, kind TEXT, side INTEGER, name TEXT, signal TEXT,
    legs TEXT NOT NULL, lots INTEGER, entry_ts INTEGER, spot_in REAL, risk REAL, margin REAL, pred REAL,
    target_r REAL, trail INTEGER, tshare REAL, stop REAL, target REAL, best REAL, moved INTEGER DEFAULT 0, atr REAL,
    stop_dist REAL, prem_stop REAL, pnl_stop REAL, pnl_target REAL, armed INTEGER DEFAULT 0, costs_in REAL,
    last_ts INTEGER, checked_ts INTEGER, mark REAL, expiry TEXT,
    exit_ts INTEGER, spot_out REAL, reason TEXT, gross REAL, costs REAL, net REAL, r REAL,
    status TEXT NOT NULL DEFAULT 'open'
);
CREATE INDEX IF NOT EXISTS live_trades_sim ON live_trades (sim, status);
CREATE TABLE IF NOT EXISTS live_days (day TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS live_decisions (ts INTEGER NOT NULL, sim TEXT, piece TEXT, text TEXT);
CREATE TABLE IF NOT EXISTS live_state (key TEXT PRIMARY KEY, value TEXT);
"""


# ---- the profiles' live rules ------------------------------------------------------------------------------

def sims() -> list[dict]:
    """Every live simulator: one per profile, Profile 5 split into one per model (each on its own capital)."""
    from .algo_profiles import PROFILES
    out = []
    for n, prof in sorted(PROFILES.items()):
        live = prof.get("live")
        if not live:
            continue
        if live.get("independent"):
            for piece in ("intraday", "btst", "multiday"):
                if piece in live:
                    out.append({"id": f"p{n}{piece[0]}", "profile": n, "name": f"{prof['name']} · {PIECE_NAMES[piece]}",
                                "pieces": {piece: live[piece]}, "per_day": None, "md_open": None, "user_limits": False})
            if "btst" in live:
                out.append({"id": f"p{n}v", "profile": n, "name": f"{prof['name']} · {PIECE_NAMES['btst2']}",
                            "pieces": {"btst2": live["btst"]}, "per_day": None, "md_open": None, "user_limits": False})
            for mode in live.get("naked", ()):          # every model's single-option trades of one kind, own capital
                tag, label = NAKED_BOOKS[mode]
                out.append({"id": f"p{n}{tag}", "profile": n, "name": f"{prof['name']} · {label}",
                            "pieces": {"intraday": {"mode": mode, "bar": 0.0, "styles": list(STYLES)},
                                       "btst": {"mode": mode, "bar": 0.0}, "multiday": {"mode": mode, "bar": 0.0}},
                            "per_day": None, "md_open": None, "user_limits": False})
        else:
            out.append({"id": f"p{n}", "profile": n, "name": prof["name"],
                        "pieces": {k: live[k] for k in ("intraday", "btst", "multiday") if k in live},
                        "per_day": live.get("per_day"), "md_open": live.get("md_open"),
                        "user_limits": bool(live.get("user_limits"))})
    for n, prof in sorted(PROFILES.items()):         # BTST v2 beside each profile's own book (Profile 5's is above)
        live = prof.get("live") or {}
        if live.get("independent") or "btst" not in live:
            continue
        pieces = {("btst2" if k == "btst" else k): live[k] for k in ("intraday", "btst", "multiday") if k in live}
        out.append({"id": f"p{n}v2", "profile": n, "name": f"{prof['name']} · BTST v2", "pieces": pieces,
                    "per_day": live.get("per_day"), "md_open": live.get("md_open"),
                    "user_limits": bool(live.get("user_limits"))})
    return out


def rules_text(s: dict) -> str:
    parts = []
    for piece, c in s["pieces"].items():
        what = {"all": "every instrument", "hedged": "hedged only", "buying": "buying only",
                "naked_sell": "single sold options only", "naked_buy": "single bought options only"}.get(c.get("mode", "all"))
        extra = "" if piece != "intraday" else (" · intraday signals only" if c.get("styles") == ["intraday"] else
                                                 " · every signal")
        parts.append(f"{PIECE_NAMES[piece]} above {c.get('bar', 0):g}R · {what}{extra}")
    if s["user_limits"]:
        parts.append("your risk limits (3 trades a day, 1 BTST, 1 multi-day and 1 intraday open, loss limits)")
    elif s["per_day"] is None:
        parts.append("no trade-count limits: only the risk per trade and margin within its own Rs 2.5 lakh")
    else:
        parts.append(f"at most {s['per_day']} new trade{'s' if s['per_day'] > 1 else ''} a day · "
                     f"{s['md_open']} multi-day open · 1 intraday open · 1 BTST a day · margin within capital")
    return "; ".join(parts)


MODES = {"all": None, "hedged": {"buy", "debit_spread", "credit_spread", "iron_condor", "iron_butterfly"},
         "buying": {"buy", "debit_spread"}, "naked_sell": {"sell"}, "naked_buy": {"buy"}}


# ---- numpy versions of the labs' daily inputs ---------------------------------------------------------------

def _ewm(x: np.ndarray, alpha: float) -> np.ndarray:
    """pandas ewm(alpha, adjust=False).mean(), starting at the first finite value."""
    out = np.full(len(x), np.nan)
    prev = math.nan
    for k, v in enumerate(x):
        if not math.isfinite(v):
            out[k] = prev
            continue
        prev = v if not math.isfinite(prev) else (1 - alpha) * prev + alpha * v
        out[k] = prev
    return out


def _roll(x: np.ndarray, n: int, fn) -> np.ndarray:
    out = np.full(len(x), np.nan)
    for k in range(n - 1, len(x)):
        w = x[k - n + 1:k + 1]
        if np.isfinite(w).all():
            out[k] = fn(w)
    return out


def daily_signals_np(bars: list[dict]) -> dict:
    """multiday_lab.daily_signals' last row, in numpy."""
    c = np.array([float(b["close"]) for b in bars])
    h = np.array([float(b["high"]) for b in bars])
    lo = np.array([float(b["low"]) for b in bars])
    d = np.r_[np.nan, np.diff(c)]
    up, dn = _ewm(np.where(np.isfinite(d), np.clip(d, 0, None), np.nan), 1 / 14), \
        _ewm(np.where(np.isfinite(d), np.clip(-d, 0, None), np.nan), 1 / 14)
    with np.errstate(divide="ignore", invalid="ignore"):
        rsi = 100 - 100 / (1 + up / np.where(dn == 0, np.nan, dn))
    pc = np.r_[np.nan, c[:-1]]
    tr = np.nanmax(np.vstack([h - lo, np.abs(h - pc), np.abs(lo - pc)]), axis=0)
    atr = _ewm(tr, 1 / 14)
    e9, e21, e50 = (_ewm(c, 2 / (n + 1)) for n in (9, 21, 50))
    sd = _roll(c, 20, lambda w: np.std(w, ddof=1))
    width = 4 * sd / c

    def pct_rank(w):
        v = w[-1]
        return ((w < v).sum() + ((w == v).sum() + 1) / 2) / len(w)
    rank = _roll(width, 120, pct_rank)
    hi20, lo20 = _roll(h, 20, np.max), _roll(lo, 20, np.min)
    side = np.sign(e9 - e21)
    age = np.ones(len(c))
    for k in range(1, len(c)):
        age[k] = age[k - 1] + 1 if side[k] == side[k - 1] else 1
    k = len(c) - 1
    rng = hi20[k] - lo20[k]
    return {"d_rsi14": rsi[k], "d_ema_gap": (e9[k] - e21[k]) / atr[k], "d_ma50_gap": c[k] / e50[k] - 1,
            "d_bb_width": width[k], "d_bb_rank": rank[k], "d_donchian": (c[k] - lo20[k]) / rng if rng else math.nan,
            "d_cross_age": side[k] * min(age[k], 30), "d_atr": atr[k] / c[k]}


def eod_daily_rules(daily: Resampled) -> tuple[dict[str, int], float]:
    """The four daily rules on the last bar of `daily` (today up to 15:20): {rule: +1 / -1} and the daily ATR."""
    ind = indicator_set(daily, "d")
    t = len(daily.c) - 1
    if t < 2:
        return {}, math.nan

    def x(k, j=t):
        return float(ind[k][j])

    def cross_up(a, b):
        return x(a) > (x(b) if isinstance(b, str) else b) and x(a, t - 1) <= (x(b, t - 1) if isinstance(b, str) else b)

    def cross_down(a, b):
        return x(a) < (x(b) if isinstance(b, str) else b) and x(a, t - 1) >= (x(b, t - 1) if isinstance(b, str) else b)
    w = ind["bb_width_d"]
    q = _rolling_quantile(w, 100, 50, 0.2)
    q_prev = q[t - 1] if t >= 1 else math.nan                # rolling(...).quantile(...).shift(1)
    squeeze = math.isfinite(q_prev) and w[t] <= q_prev * 1.15
    sig = {
        "rsi_reversal_d": (cross_up("rsi14_d", 40) and x("ema21_d") > x("ema50_d"),
                           cross_down("rsi14_d", 60) and x("ema21_d") < x("ema50_d")),
        "ema_cross_d": (cross_up("ema9_d", "ema21_d"), cross_down("ema9_d", "ema21_d")),
        "supertrend_d": (x("st_dir_d") > 0 and x("st_dir_d", t - 1) < 0 and x("adx_d") > 20,
                         x("st_dir_d") < 0 and x("st_dir_d", t - 1) > 0 and x("adx_d") > 20),
        "bb_squeeze_d": (cross_up("close_d", "bb_up_d") and squeeze, cross_down("close_d", "bb_lo_d") and squeeze),
    }
    out = {r: (1 if lw else -1) for r, (lw, sw) in sig.items() if lw != sw}
    return out, x("atr14_d")


# ---- the market at one minute --------------------------------------------------------------------------------

class Ctx:
    """What a step knows: bars and panel up to the bar that just closed, the live chain, the estimator."""

    def __init__(self, now: datetime, m1: Bars, p: dict, i: int, spot: float, quote, expiries, frame, est, clock,
                 daily: Resampled | None, daily_rows: list[dict], events, holidays, cfg: Settings, cal_events=()):
        self.now, self.m1, self.p, self.i, self.spot = now, m1, p, i, spot
        self.quote, self.expiries, self.frame, self.est, self.clock = quote, expiries or [], frame, est, clock
        self.daily, self.daily_rows, self.events, self.holidays, self.cfg = daily, daily_rows, events, holidays, cfg
        self.cal_events = list(cal_events)
        self.today = now.date()
        self.naive = now.replace(tzinfo=None)
        v = p.get("vix")
        self.vix = float(v[i]) if v is not None and math.isfinite(v[i]) else 15.0
        self._inputs = None

    def inputs(self) -> dict:
        if self._inputs is None:
            x = model_inputs(self.p, self.m1)
            self._inputs = {k: float(v[self.i]) for k, v in x.items()}
        return self._inputs

    def expiry(self, min_days: float):
        for e in sorted(e for e in self.expiries if e >= self.today)[:6]:
            tau = float(self.clock.tau(self.naive, e))
            if tau * 252.0 >= min_days:
                return e, tau
        return None

    def session_after(self, day: date, n: int) -> date:
        d, k = day, 0
        while k < n:
            d += timedelta(days=1)
            k += is_operating_day(d, self.holidays)
        return d

    def at(self, day: date, t: time) -> int:
        return int(localize(datetime.combine(day, t), self.cfg).timestamp())


# ---- candidates and their scores -------------------------------------------------------------------------------

def _leg(ctx: Ctx, sign: int, strike: float, call: bool, expiry: date, tau: float):
    q = ctx.quote(expiry, float(strike), bool(call))
    if q is None or not math.isfinite(q.mid) or q.mid < 0.5:
        return None
    delta = float(ctx.est.delta(ctx.spot, strike, tau, ctx.vix, call)) if ctx.est is not None else (0.5 if call else -0.5)
    return {"q": sign, "k": "CE" if call else "PE", "x": float(strike), "e": expiry.isoformat(), "mid0": float(q.mid),
            "in": DEFAULT_SLIPPAGE.fill(float(q.mid), buying=sign > 0), "delta": delta}


def _strike(ctx: Ctx, tau: float, call: bool, target: float) -> float:
    if ctx.est is None:
        return round(ctx.spot / _U.strike_step) * _U.strike_step
    return float(ctx.est.strike_for_delta(ctx.spot, tau, ctx.vix, call, target))


def directional_variants(ctx: Ctx, side: int, dist: float, expiry: date, tau: float) -> list[dict]:
    """trade_lab.sim_directional's choices (instrument x target x trailing) priced on the live chain."""
    u = ctx.spot
    kc, kp = _strike(ctx, tau, True, 0.5), _strike(ctx, tau, False, 0.5)
    out = []
    for inst in INSTRUMENTS:
        up = side > 0
        spec = {"buy": [(1, kc, True)] if up else [(1, kp, False)],
                "sell": [(-1, kp, False)] if up else [(-1, kc, True)],
                "debit_spread": [(1, kc, True), (-1, kc + WIDTH, True)] if up else [(1, kp, False), (-1, kp - WIDTH, False)],
                "credit_spread": [(-1, kp, False), (1, kp - WIDTH, False)] if up else [(-1, kc, True), (1, kc + WIDTH, True)]}[inst]
        legs = [_leg(ctx, s, k, c, expiry, tau) for s, k, c in spec]
        if any(g is None for g in legs):
            continue
        net_delta = abs(sum(g["q"] * g["delta"] for g in legs))
        risk = net_delta * dist * LOT
        prem = sum(g["q"] * g["in"] for g in legs)
        if inst == "buy":
            max_profit, margin = math.inf, prem * LOT
        elif inst == "sell":
            max_profit, margin = -prem * LOT, SELL_MARGIN_SHARE * u * LOT
        elif inst == "debit_spread":
            max_profit, margin = (WIDTH - prem) * LOT, prem * LOT
            risk = min(risk, prem * LOT)
        else:
            max_loss = (WIDTH + prem) * LOT
            max_profit, margin = -prem * LOT, max_loss + EXPOSURE_MARGIN * u * LOT
            risk = min(risk, max_loss)
        if risk <= 0 or max_profit <= 0:
            continue
        for R in TARGETS:
            rr = min(R * net_delta * dist * LOT, max_profit) / risk
            for trail in (False, True):
                out.append({"inst": inst, "legs": legs, "target_r": R, "trail": trail, "tshare": 0.0, "risk": risk,
                            "rr": rr, "margin": margin, "max_profit": max_profit, "days_left": tau * 252.0,
                            "prem_pct": 100 * legs[0]["in"] / u, "expiry": expiry})
    return out


def neutral_variants(ctx: Ctx, expiry: date, tau: float) -> list[dict]:
    u, out = ctx.spot, []
    for name, wing in NEUTRALS.items():
        if name == "iron_butterfly":
            kc = kp = round(u / _U.strike_step) * _U.strike_step
        else:
            kc, kp = _strike(ctx, tau, True, 0.2), _strike(ctx, tau, False, 0.2)
        spec = [(-1, kc, True), (-1, kp, False), (1, kc + wing, True), (1, kp - wing, False)]
        legs = [_leg(ctx, s, k, c, expiry, tau) for s, k, c in spec]
        if any(g is None for g in legs):
            continue
        credit = -sum(g["q"] * g["in"] for g in legs)
        if credit <= 0.5:
            continue
        max_profit, max_loss = credit * LOT, (wing - credit) * LOT
        margin = max_loss + EXPOSURE_MARGIN * u * LOT
        for share, R in NEUTRAL_EXITS:
            tgt = share * max_profit
            out.append({"inst": name, "legs": legs, "target_r": R, "trail": False, "tshare": share, "risk": tgt / R,
                        "rr": R, "margin": margin, "max_profit": max_profit, "days_left": tau * 252.0,
                        "prem_pct": 100 * legs[0]["in"] / u, "expiry": expiry, "pnl_target": tgt})
    return out


def design_rows(ctx: Ctx, cand: dict, variants: list[dict], features: list[str], extra: dict | None = None) -> np.ndarray:
    """trade_lab.design's columns for each variant, in the model's order."""
    base = dict(ctx.inputs())
    base.update(extra or {})
    base["side"] = float(cand["side"])
    for r in CAT_RULES:
        base[f"rule_{r}"] = float(cand["rule"] == r)
    for s in STYLES:
        base[f"style_{s}"] = float(cand["style"] == s)
    base["stop_atr"] = float(cand["stop_atr"])
    rows = []
    for v in variants:
        row = dict(base)
        for k in ALL_INST:
            row[f"inst_{k}"] = float(v["inst"] == k)
        row.update({"target_r": v["target_r"], "trail": float(v["trail"]), "tshare": v["tshare"],
                    "days_left": v["days_left"], "risk_pct": 100 * v["risk"] / CAPITAL, "planned_rr": v["rr"],
                    "prem_pct": v["prem_pct"]})
        rows.append([row.get(f, math.nan) for f in features])
    return np.array(rows, dtype=float)


V2_SLOTS = ("15:00", "15:15", "15:25")


def v2_bars(ctx: Ctx):
    """BTST v2's bars (btst_v2.Bars) from the live 1-minute bars, and the position of the bar that just closed."""
    from . import btst_v2 as v2
    m1 = ctx.m1
    upto = ctx.i + 1
    day = m1.day[:upto]
    uniq, day_id = np.unique(day, return_inverse=True)
    n = len(uniq)
    starts = np.searchsorted(day_id, np.arange(n), side="left")
    ends = np.searchsorted(day_id, np.arange(n), side="right")
    days = [d.astype(object) for d in uniq]
    b = v2.Bars(m1.o[:upto], m1.h[:upto], m1.l[:upto], m1.c[:upto], np.asarray(m1.minute[:upto]), day_id, days,
                starts, ends)
    return b, upto - 1


def daily_atr(ctx: Ctx) -> float:
    """Yesterday's daily ATR (Wilder, 14) from the long daily history, as BTST v2's lab reads it."""
    d = ctx.daily
    if d is None:
        return math.nan
    keep = d.label.astype("datetime64[D]") < np.datetime64(ctx.today, "D")
    h, lo, c = d.h[keep], d.l[keep], d.c[keep]
    if len(c) < 15:
        return math.nan
    pc = np.r_[np.nan, c[:-1]]
    tr = np.fmax(h - lo, np.fmax(np.abs(h - pc), np.abs(lo - pc)))
    a = tr[0]
    for x in tr[1:]:
        a += (x - a) / 14.0
    return float(a)


def _last_ts(ctx: Ctx, style: str, expiry: date) -> int:
    if style == "intraday":
        return ctx.at(ctx.today, time(15, 15))
    if style == "btst":
        return ctx.at(ctx.session_after(ctx.today, 1), time(15, 15))
    last = expiry if style == "neutral" else min(expiry, ctx.session_after(ctx.today, 5))
    return ctx.at(last, time(15, 15))


class _Averaged:
    """Two exported models' predictions averaged (each reads its own columns by name)."""

    def __init__(self, a, b):
        self.parts = [m for m in (a, b) if m is not None]
        self.meta = a.meta
        self.features = list(dict.fromkeys(f for m in self.parts for f in m.features))

    def predict(self, X):
        idx = {f: j for j, f in enumerate(self.features)}
        return np.mean([m.predict(X[:, [idx[f] for f in m.features]]) for m in self.parts], axis=0)


class Models:
    """The three models and their candidates at one minute."""

    def __init__(self):
        from . import live_models
        self.intraday = live_models.load("intraday")
        self.btst = live_models.load("btst")
        self.multiday = live_models.load("multiday")
        self.btst2 = live_models.load("btst_v2")
        if self.btst2 is not None and self.btst2.meta.get("average_with"):     # the test chose the two averaged
            self.btst2 = _Averaged(self.btst2, live_models.load(self.btst2.meta["average_with"]))
        self._world = None
        self.stops = (self.intraday.meta.get("stops") or {}) if self.intraday else {}
        self.last_signal: dict[tuple[str, int], np.datetime64] = {}

    def intraday_cands(self, ctx: Ctx, eod: dict | None) -> list[dict]:
        if self.intraday is None:
            return []
        m1, p, i = ctx.m1, ctx.p, ctx.i
        minute = int(m1.minute[i])
        cands = []
        for rule in INTRADAY_RULES:
            lo, hi = RULE_WINDOW[rule]
            if not (lo.hour * 60 + lo.minute - OPEN_MIN - 1 <= minute <= hi.hour * 60 + hi.minute - OPEN_MIN - 1):
                continue
            long_, short_ = SIGNALS[rule](p, m1)
            if bool(long_[i]) == bool(short_[i]):
                continue
            side = 1 if long_[i] else -1
            last = self.last_signal.get((rule, side))
            if last is not None and (m1.ts[i] - last) <= np.timedelta64(DEDUPE_MIN, "m") and \
                    str(last)[:10] == str(m1.ts[i])[:10]:
                continue
            self.last_signal[(rule, side)] = m1.ts[i]
            atr = float(p[RULE_ATR[rule]][i])
            if math.isfinite(atr) and atr > 0:
                cands.append({"rule": rule, "side": side, "style": "intraday", "stop_atr": float(self.stops.get(rule, 1.0)),
                              "atr": atr})
        if eod:
            for rule, side in eod["rules"].items():
                for style, st in EOD_STOPS.items():
                    cands.append({"rule": rule, "side": side, "style": style, "stop_atr": st, "atr": eod["atr"]})
            cands.append({"rule": "neutral", "side": 0, "style": "neutral", "stop_atr": 0.0, "atr": eod["atr"]})
        out = []
        for c in cands:
            got = ctx.expiry(MIN_DAYS[c["style"]])
            if got is None:
                continue
            expiry, tau = got
            vs = neutral_variants(ctx, expiry, tau) if c["style"] == "neutral" else \
                directional_variants(ctx, c["side"], c["stop_atr"] * c["atr"], expiry, tau)
            if not vs:
                continue
            pred = self.intraday.predict(design_rows(ctx, c, vs, self.intraday.features))
            for v, pv in zip(vs, pred):
                v["pred"] = float(pv)
            out.append(dict(c, piece="intraday", variants=vs, last_ts=_last_ts(ctx, c["style"], vs[0]["expiry"])))
        return out

    def btst_cands(self, ctx: Ctx, eod: dict) -> list[dict]:
        if self.btst is None or not math.isfinite(eod["atr"]) or eod["atr"] <= 0:
            return []
        got = ctx.expiry(MIN_DAYS["btst"])
        if got is None:
            return []
        expiry, tau = got
        every = []
        for side in (1, -1):
            c = {"rule": "btst_daily", "side": side, "style": "btst", "stop_atr": EOD_STOPS["btst"], "atr": eod["atr"]}
            vs = directional_variants(ctx, side, c["stop_atr"] * c["atr"], expiry, tau)
            if not vs:
                continue
            pred = self.btst.predict(design_rows(ctx, c, vs, self.btst.features, {"day_move": eod["day_move"]}))
            for v, pv in zip(vs, pred):
                v["pred"], v["side"] = float(pv), side
            every += vs
        if not every:
            return []
        return [{"rule": "btst", "side": 0, "style": "btst", "stop_atr": EOD_STOPS["btst"], "atr": eod["atr"],
                 "piece": "btst", "variants": every, "last_ts": _last_ts(ctx, "btst", expiry)}]

    def btst2_cands(self, ctx: Ctx) -> list[dict]:
        """BTST v2 at 15:00, 15:15 and 15:25: both directions, every instrument and exit, out by 09:30 next session."""
        from . import btst_v2 as v2
        if self.btst2 is None:
            return []
        b, i = v2_bars(ctx)
        k = int(b.day_id[i])
        atr = daily_atr(ctx)
        if not (math.isfinite(atr) and atr > 0):
            return []
        b.atr_prev[k] = atr                       # yesterday's ATR from the long daily history
        if self._world is None or self._world[0] != ctx.today:
            from .trained import global_daily, history_events
            self._world = (ctx.today, v2.World(global_daily(), history_events() +
                                                  [e for e in ctx.cal_events if getattr(e, "importance", 0) >= 3]))
        nd = ctx.session_after(ctx.today, 1)
        f = v2.features_at(b, i, nd, self._world[1], ctx.vix)
        got = ctx.expiry(MIN_DAYS["btst"])
        if got is None:
            return []
        expiry, tau = got
        hm = str(ctx.m1.ts[ctx.i])[11:16]
        extra = {"day_move": float(b.c[i] / b.o[b.starts[k]] - 1)}
        extra.update({f"v2_{x}": float(np.nan_to_num(f[x])) for x in v2.FEATURES})
        extra.update({f"slot_{s:%H%M}": float(s.strftime("%H:%M") == hm) for s in v2.SLOTS})
        every = []
        for side in (1, -1):
            c = {"rule": "btst_v2", "side": side, "style": V2_STYLE, "stop_atr": v2.STOP_ATR, "atr": atr}
            vs = directional_variants(ctx, side, c["stop_atr"] * atr, expiry, tau)
            if not vs:
                continue
            sd = {f"v2_{x}": float(np.nan_to_num(y)) for x, y in v2.sided(f, side).items()}
            pred = self.btst2.predict(design_rows(ctx, c, vs, self.btst2.features, {**extra, **sd}))
            for v, pv in zip(vs, pred):
                v["pred"], v["side"] = float(pv), side
            every += vs
        if not every:
            return []
        return [{"rule": f"btst_v2 {hm}", "side": 0, "style": V2_STYLE, "stop_atr": v2.STOP_ATR, "atr": atr,
                 "piece": "btst2", "variants": every, "last_ts": ctx.at(nd, v2.EXIT_BY)}]

    def multiday_cands(self, ctx: Ctx, slot: str) -> list[dict]:
        """The 61 strategies for the weekly expiry, scored. One candidate (side 0) holding them all as variants."""
        if self.multiday is None or ctx.frame is None:
            return []
        from .costs import CostModel
        from .pricing import price_chain
        from .ranker import _features_at, _major_days, _series, capital_of, expiry_index, live_features, strategy_features
        from .strategies import FULL_LIBRARY, build, extremes
        from .suggest import holding_view, profile
        from .volatility import rule_regime
        keys = list(self.multiday.meta.get("keys") or FULL_LIBRARY)
        features = self.multiday.features
        before = [b for b in ctx.daily_rows if str(b["day"])[:10] < ctx.today.isoformat()]
        if len(before) < 262:
            return []
        future = [ctx.today + timedelta(days=k) for k in range(0, 30)]
        days = [date.fromisoformat(str(b["day"])[:10]) for b in before] + \
            [d for d in future if is_operating_day(d, ctx.holidays)]
        t = len(before)
        e = expiry_index(days, t)
        if e is None:
            return []
        expiry, sessions = days[e], e - t
        m1, i = ctx.m1, ctx.i
        day_lo = int(np.flatnonzero(m1.day == m1.day[i])[0])
        op = float(m1.o[day_lo])
        today = {"open": op, "high": float(np.max(m1.h[day_lo:i + 1])), "low": float(np.min(m1.l[day_lo:i + 1]))}
        now_feats = live_features(ctx.daily_rows, ctx.spot, ctx.vix, ctx.naive, expiry, sessions, ctx.cal_events, today)
        if now_feats is None:
            return []
        prev = before[-1]
        pc, pv = float(prev["close"]), float(prev.get("vix_close") or math.nan)
        if slot == "close":
            feats = now_feats
            today_bar = {"day": ctx.today.isoformat(), "open": op, "high": today["high"], "low": today["low"],
                         "close": ctx.spot}
            sig = daily_signals_np(before[-300:] + [today_bar])
            slot_min = 375.0
        else:                                  # yesterday's close, as the lab's entries inside the day
            rows_y = before[-301:]
            ey = expiry_index(days, t - 1)
            if ey is None:
                return []
            ahead = any(days[t - 1] < x <= days[ey] for x in _major_days(ctx.cal_events))
            fy = _features_at(rows_y, _series(rows_y), len(rows_y) - 1, ey - (t - 1),
                              rule_regime(rows_y).get(rows_y[-1]["day"], "calm"), ahead)
            if fy is None:
                return []
            feats = dict(fy, sessions_left=now_feats["sessions_left"], weekday=now_feats["weekday"],
                         event_ahead=now_feats["event_ahead"])
            sig = daily_signals_np(before[-300:])
            slot_min = float(m1.minute[i])
        sf = {"slot_min": slot_min, "gap_now": op / pc - 1, "move_now": ctx.spot / op - 1,
              "range_now": (today["high"] - today["low"]) / pc, "vix_now_chg": ctx.vix / pv - 1 if pv > 0 else 0.0}
        priced = price_chain(ctx.frame, ctx.cfg, ctx.frame.ts)
        if expiry not in priced.expiries():
            return []
        costs = CostModel.from_settings(ctx.cfg)
        tau0 = max((expiry - ctx.today).days, 0) / 365.0
        rows, variants = [], []
        for k, key in enumerate(keys):
            tpl = FULL_LIBRARY.get(key)
            if tpl is None:
                continue
            try:
                b = build(tpl, priced, expiry, multiple=LOT, cfg=ctx.cfg)   # Nifty lot 65 since 30 Dec 2025
            except (ValueError, KeyError):
                continue
            lv = rr_exit(b)
            if lv is None:
                continue
            loss, tgt = lv
            p = profile(b, priced, *holding_view("selling", sessions, feats["rv20"]))
            cap = capital_of(b, ctx.spot, tau0, priced.rate, ctx.cfg)
            _, ml_ = extremes(b)
            row = {f: feats.get(f) for f in feats}
            row.update(strategy_features(b, p, cap, tpl.family, ctx.spot))
            row.update(sig)
            row.update(sf)
            row.update({"key_code": k, "risk_share": loss / max(cap, 1.0), "prem_risk": b.net_premium() / loss})
            rows.append([float(row.get(f) if row.get(f) is not None else math.nan) for f in features])
            legs = [{"q": int(c.side * c.units), "k": _leg_kind(c), "x": float(c.strike), "e": c.expiry.isoformat(),
                     "in": float(c.entry), "mid0": float(c.entry), "mult": int(b.multiple)} for c in b.legs]
            variants.append({"inst": key, "family": tpl.family, "legs": legs, "risk": loss, "pnl_target": tgt,
                             "margin": cap, "costs": float(costs.round_trip(b.legs, b.multiple)),
                             "hedged": math.isfinite(ml_), "expiry": expiry, "target_r": 2.0, "rr": tgt / loss})
        if not variants:
            return []
        pred = self.multiday.predict(np.array(rows, dtype=float))
        for v, pv in zip(variants, pred):
            v["pred"] = float(pv)
        return [{"piece": "multiday", "rule": f"multi-day {slot}", "side": 0, "style": "multiday", "stop_atr": 0.0,
                 "atr": 0.0, "variants": variants, "slot": slot, "last_ts": ctx.at(expiry, CLOSE_STEP)}]


MIN_RISK_POINTS = 25.0


def rr_exit(b, reward_risk: float = 2.0):
    """multiday_lab.rr_exit (that module needs pandas): (risk, target) in rupees, or None."""
    from .strategies import extremes
    prem = b.net_premium()
    mp, _ = extremes(b)
    if abs(prem) < 1.0 * b.multiple:
        return None
    if prem < 0:
        loss = 0.5 * -prem
        tgt = reward_risk * loss
    else:
        tgt = 0.5 * (mp if math.isfinite(mp) and mp > 0 else prem)
        loss = tgt / reward_risk
    floor = MIN_RISK_POINTS * b.multiple
    if loss < floor:
        loss, tgt = floor, reward_risk * floor
    if math.isfinite(mp) and mp < tgt:
        return None
    return loss, tgt


def _leg_kind(c) -> str:
    from .model import Kind
    return "CE" if c.kind is Kind.UPPER else "PE"


# ---- the simulators ------------------------------------------------------------------------------------------

class LiveSims:
    """All profiles' paper books in the desk database (tables live_trades, live_decisions, live_state)."""

    def __init__(self, conn, lock=None, cfg: Settings = DEFAULT, holidays=frozenset()):
        self.conn, self.lock, self.cfg = conn, lock if lock is not None else threading.RLock(), cfg
        self.holidays = frozenset(holidays)
        self.models: Models | None = None
        self.sims = sims()
        self.status: dict = {}
        with self.lock, self.conn:
            self.conn.executescript(SCHEMA)
            have = {r[1] for r in self.conn.execute("PRAGMA table_info(live_trades)").fetchall()}
            for col, kind in REPORT_COLUMNS.items():
                if col not in have:
                    self.conn.execute(f"ALTER TABLE live_trades ADD COLUMN {col} {kind}")

    # -- storage
    def rows(self, where: str = "1=1", args=()) -> list[dict]:
        with self.lock:
            cur = self.conn.execute(f"SELECT * FROM live_trades WHERE {where} ORDER BY id", args)
            names = [c[0] for c in cur.description]
            return [dict(zip(names, r)) for r in cur.fetchall()]

    def state(self, key: str, value: str | None = None) -> str | None:
        with self.lock, self.conn:
            if value is not None:
                self.conn.execute("INSERT OR REPLACE INTO live_state (key, value) VALUES (?, ?)", (key, value))
                return value
            r = self.conn.execute("SELECT value FROM live_state WHERE key = ?", (key,)).fetchone()
            return r[0] if r else None

    def decide(self, ctx: Ctx, sim: str, piece: str, text: str) -> None:
        with self.lock, self.conn:
            self.conn.execute("INSERT INTO live_decisions (ts, sim, piece, text) VALUES (?, ?, ?, ?)",
                              (int(ctx.now.timestamp()), sim, piece, text))

    # -- one step
    def step(self, ctx: Ctx) -> dict:
        if self.models is None:
            self.models = Models()
        out = {"opened": [], "closed": []}
        for pos in self.rows("status = 'open'"):
            got = self._manage(pos, ctx)
            if got:
                out["closed"].append(got)
        bar = str(ctx.m1.ts[ctx.i])
        if self.state("last_bar") is not None and bar <= self.state("last_bar"):
            return out
        self.state("last_bar", bar)
        if str(ctx.m1.day[ctx.i]) != ctx.today.isoformat():
            return out
        with self.lock, self.conn:
            self.conn.execute("INSERT OR IGNORE INTO live_days (day) VALUES (?)", (ctx.today.isoformat(),))
        hm = str(ctx.m1.ts[ctx.i])[11:16]
        cands: list[dict] = []
        eod = None
        if hm == EOD_BAR.strftime("%H:%M") and ctx.daily is not None:
            day_lo = int(np.flatnonzero(ctx.m1.day == ctx.m1.day[ctx.i])[0])
            d = ctx.daily
            today = np.datetime64(ctx.today, "D")
            keep = d.label.astype("datetime64[D]") < today
            op, hi, lo, cl = float(ctx.m1.o[day_lo]), float(np.max(ctx.m1.h[day_lo:ctx.i + 1])), \
                float(np.min(ctx.m1.l[day_lo:ctx.i + 1])), float(ctx.m1.c[ctx.i])
            lab = np.r_[d.label[keep], np.datetime64(ctx.today, "m")]
            dd = Resampled(np.r_[d.o[keep], op], np.r_[d.h[keep], hi], np.r_[d.l[keep], lo], np.r_[d.c[keep], cl], lab, lab)
            rules, atr = eod_daily_rules(dd)
            eod = {"rules": rules, "atr": atr, "day_move": cl / op - 1}
        try:
            cands += self.models.intraday_cands(ctx, eod)
        except Exception:
            log.exception("live sims: intraday model failed")
        if eod:
            try:
                cands += self.models.btst_cands(ctx, eod)
            except Exception:
                log.exception("live sims: BTST model failed")
        if hm in V2_SLOTS:
            try:
                cands += self.models.btst2_cands(ctx)
            except Exception:
                log.exception("live sims: BTST v2 model failed")
        slot = next((s for s, t in MD_SLOTS.items() if hm == t.strftime("%H:%M")), None)
        if slot is None and hm == (datetime.combine(ctx.today, CLOSE_STEP) - timedelta(minutes=1)).strftime("%H:%M"):
            slot = "close"
        if slot and self.state(f"md_{ctx.today}_{slot}") is None:
            self.state(f"md_{ctx.today}_{slot}", "done")
            try:
                cands += self.models.multiday_cands(ctx, slot)
            except Exception:
                log.exception("live sims: multi-day model failed")
        if cands:
            for s in self.sims:
                out["opened"] += self._take(s, cands, ctx)
        return out

    # -- entries
    def _book(self, s: dict, ctx: Ctx, limits: RiskLimits) -> AlgoRiskBook:
        b = AlgoRiskBook(limits)
        for r in self.rows("sim = ?", (s["id"],)):
            style = "swing" if r["style"] in ("neutral", "multiday") else "btst" if r["style"] == V2_STYLE else r["style"]
            if r["status"] == "closed":
                b.closed.append(ClosedTrade(_ist(r["exit_ts"]).date() if r["exit_ts"] else
                                            ctx.today, float(r["net"] or 0), style))
            else:
                b.open_styles.append(style)
                b.open_margins.append(float(r["margin"] or 0))
        b.today = ctx.today
        lo = ctx.at(ctx.today, time(0, 0))
        for r in self.rows("sim = ? AND entry_ts >= ?", (s["id"], lo)):
            key = "overnight" if r["style"] in ("btst", V2_STYLE) else "intraday"
            b.opened_today[key] = b.opened_today.get(key, 0) + 1
        b.peak = max([limits.capital] + list(np.cumsum([t.net for t in b.closed]) + limits.capital))
        return b

    def _take(self, s: dict, cands: list[dict], ctx: Ctx) -> list[dict]:
        opened = []
        order = {"btst": 0, "btst2": 0, "intraday": 1, "multiday": 2}
        for c in sorted(cands, key=lambda c: order[c["piece"]]):
            conf = s["pieces"].get(c["piece"])
            if conf is None:
                continue
            if c["piece"] == "intraday" and c["style"] not in conf.get("styles", list(STYLES)):
                continue
            allowed = MODES[conf.get("mode", "all")]
            vs = [v for v in c["variants"] if math.isfinite(v["pred"])]
            if c["piece"] == "multiday":
                mode = conf.get("mode", "all")
                if mode in ("naked_sell", "naked_buy"):
                    vs = [v for v in vs if len(v["legs"]) == 1 and (v["legs"][0]["q"] < 0) == (mode == "naked_sell")]
                else:
                    vs = [v for v in vs if mode == "all" or (v["hedged"] and (mode == "hedged" or v["family"] == "buying"))]
            elif allowed is not None:
                vs = [v for v in vs if v["inst"] in allowed]
            if not vs:
                if conf.get("mode") in ("naked_sell", "naked_buy") and c["piece"] == "multiday":
                    self.decide(ctx, s["id"], c["piece"], f"{c['rule']}: no single "
                                f"{'sold' if conf['mode'] == 'naked_sell' else 'bought'} option qualifies (its premium "
                                f"is too small for the stop and a 2R target)")
                continue
            v = max(vs, key=lambda v: v["pred"])
            c = dict(c, side=v.get("side", c["side"]))
            label = f"{c['rule']} {'up' if c['side'] > 0 else 'down' if c['side'] < 0 else ''}".strip()
            if c["piece"] == "intraday" and c["style"] in ("btst", "swing"):
                label += f" ({'next-day' if c['style'] == 'btst' else 'multi-day'} hold)"
            what = f"{NAMES.get(v['inst'], v['inst'].replace('_', ' '))}" + (
                f" {v['target_r']:g}R{' trailing' if v['trail'] else ''}" if c["piece"] != "multiday" else "")
            bar = float(conf.get("bar", 0.0))
            if v["pred"] <= bar if c["piece"] == "multiday" else v["pred"] < bar:
                self.decide(ctx, s["id"], c["piece"], f"{label}: best {what} expects {v['pred']:+.2f}R, under the "
                                                      f"{bar:g}R bar")
                continue
            lots, why = self._size(s, c, v, ctx)
            if lots < 1:
                self.decide(ctx, s["id"], c["piece"], f"{label}: {what} expects {v['pred']:+.2f}R, not taken: {why}")
                continue
            model = {"intraday": "intraday trade model", "btst": "BTST model", "multiday": "multi-day model",
                     "btst2": "BTST v2 model"}[c["piece"]]
            why = (f"{label} at {ctx.m1.ts[ctx.i].astype(object):%H:%M}: the {model} compared {len(vs)} choice"
                   f"{'s' if len(vs) != 1 else ''} this book may take and expected {v['pred']:+.2f}R from {what} "
                   f"(bar {bar:g}R); {lots} lot{'s' if lots > 1 else ''} so the loss at the stop, Rs "
                   f"{v['risk'] * lots:,.0f}, stays within the risk per trade and the margin, Rs "
                   f"{v['margin'] * lots:,.0f}, within the capital left. Nifty {ctx.spot:,.1f}, VIX {ctx.vix:.1f}.")
            row = self._open(s, c, v, lots, ctx, why=why, choices=len(vs))
            opened.append(row)
            self.decide(ctx, s["id"], c["piece"], f"{label}: opened {what}, {lots} lot{'s' if lots > 1 else ''}, "
                                                  f"expects {v['pred']:+.2f}R")
        return opened

    def _size(self, s: dict, c: dict, v: dict, ctx: Ctx) -> tuple[int, str]:
        mine = self.rows("sim = ? AND status = 'open'", (s["id"],))
        used = sum(float(r["margin"] or 0) for r in mine)
        if s["user_limits"] or (c["piece"] == "intraday"):
            limits = RiskLimits() if s["user_limits"] else RiskLimits(
                max_intraday_trades=10**6, max_btst_trades=10**6, max_multiday_open=10**6, max_intraday_open=10**6,
                max_btst_open=10**6, max_daily_loss=10.0, max_weekly_loss=10.0, pause_drawdown=10.0,
                event_min_importance=99)
            plan = self._plan(c, v, ctx)
            book = self._book(s, ctx, limits)
            if not s["user_limits"]:              # the intraday model's own book counts only its own positions
                book.open_margins = [float(r["margin"] or 0) for r in mine]
            chosen, reasons = choose([plan], book, ctx.naive, ctx.events if s["user_limits"] else ())
            if chosen is None:
                return 0, reasons[0][1] if reasons else "refused by the risk book"
            lots = book.lots(plan)
        elif c["piece"] in ("btst", "btst2"):
            lots = int(0.02 * CAPITAL // v["risk"]) if v["risk"] > 0 else 0
            lots = min(lots, int(CAPITAL // max(v["margin"], 1.0)))
        else:
            lots = int(0.02 * CAPITAL // v["risk"]) if v["risk"] > 0 else 0
            if lots * v["margin"] + used > CAPITAL:
                lots = int((CAPITAL - used) // v["margin"]) if v["margin"] > 0 else lots
        if lots < 1:
            return 0, "one lot would risk more than the risk per trade or the margin is not there"
        if s["user_limits"]:
            return lots, ""
        if s["per_day"] is None:                   # no count limits: only margin within the book's own capital
            if c["piece"] != "intraday" and used + lots * v["margin"] > CAPITAL:
                lots = int((CAPITAL - used) // v["margin"]) if v["margin"] > 0 else 0
            return (lots, "") if lots >= 1 else (0, "not enough margin left with the open positions")
        lo = ctx.at(ctx.today, time(0, 0))
        today = self.rows("sim = ? AND entry_ts >= ?", (s["id"], lo))
        if len(today) >= s["per_day"]:
            return 0, f"already {s['per_day']} trade{'s' if s['per_day'] > 1 else ''} today"
        if c["piece"] == "intraday" and any(r["piece"] == "intraday" for r in mine):
            return 0, "an intraday-model position is already open"
        if c["piece"] == "multiday" and sum(r["piece"] == "multiday" for r in mine) >= s["md_open"]:
            return 0, f"{s['md_open']} multi-day position{'s' if s['md_open'] > 1 else ''} already open"
        if c["piece"] in ("btst", "btst2") and any(r["piece"] == c["piece"] for r in today):
            return 0, "today's BTST is already taken"
        if used + lots * v["margin"] > CAPITAL:
            return 0, "not enough margin left with the open positions"
        return lots, ""

    def _plan(self, c: dict, v: dict, ctx: Ctx) -> TradePlan:
        legs = v["legs"]
        inst = v["inst"]
        prem = legs[0]["in"] if inst == "buy" else (legs[0]["in"] - legs[1]["in"] if inst == "debit_spread" else 0.0)
        style = "swing" if c["style"] == "neutral" else "btst" if c["style"] == V2_STYLE else c["style"]
        return TradePlan(source=c["rule"], style=style, side=int(c["side"]),
                         buying=inst in ("buy", "debit_spread"), premium=float(prem), loss_per_unit=v["risk"] / LOT,
                         gain_per_unit=v["rr"] * v["risk"] / LOT, lot_size=LOT, margin_per_lot=float(v["margin"]),
                         expected_r=float(v["pred"]),
                         until=_ist(c["last_ts"]))

    def _open(self, s: dict, c: dict, v: dict, lots: int, ctx: Ctx, why: str = "", choices: int = 0) -> dict:
        u = ctx.spot
        side = int(c["side"])
        kind = "strategy" if c["piece"] == "multiday" else "neutral" if c["style"] == "neutral" else "directional"
        legs = [dict(g, q=g["q"] * lots * (g.get("mult") or LOT)) for g in v["legs"]]
        row = {"sim": s["id"], "piece": c["piece"], "style": c["style"], "kind": kind, "side": side, "name": v["inst"],
               "signal": c["rule"], "legs": json.dumps(legs), "lots": lots, "entry_ts": int(ctx.now.timestamp()),
               "spot_in": u, "risk": v["risk"] * lots, "margin": v["margin"] * lots, "pred": v["pred"],
               "target_r": v.get("target_r"), "trail": int(bool(v.get("trail"))), "tshare": v.get("tshare"),
               "expiry": v["expiry"].isoformat(), "last_ts": c["last_ts"], "checked_ts": int(ctx.now.timestamp()) - 60,
               "mark": 0.0, "status": "open", "best": u, "atr": c["atr"], "mfe": 0.0, "mae": 0.0, "why_in": why,
               "choices": choices, "vix_in": ctx.vix}
        if kind == "directional":
            dist = c["stop_atr"] * c["atr"]
            row.update(stop=u - side * dist, target=u + side * v["target_r"] * dist, stop_dist=dist)
            if len(v["legs"]) == 1:
                mid0 = v["legs"][0]["mid0"]
                row["prem_stop"] = mid0 * 0.5 if v["legs"][0]["q"] > 0 else mid0 * 2.0
        elif kind == "neutral":
            row.update(pnl_target=v["pnl_target"] * lots, pnl_stop=-v["risk"] * lots)
        else:
            row.update(pnl_target=v["pnl_target"] * lots, pnl_stop=-v["risk"] * lots, costs_in=v["costs"] * lots)
        cols = ", ".join(row)
        with self.lock, self.conn:
            cur = self.conn.execute(f"INSERT INTO live_trades ({cols}) VALUES ({', '.join('?' * len(row))})",
                                    tuple(row.values()))
            row["id"] = cur.lastrowid
        return row

    # -- exits
    def _value(self, legs: list[dict], ctx: Ctx, at_expiry: bool = False) -> float | None:
        total = 0.0
        for g in legs:
            e = date.fromisoformat(g["e"])
            if ctx.today > e or (at_expiry and ctx.today == e):
                px = max(ctx.spot - g["x"], 0.0) if g["k"] == "CE" else max(g["x"] - ctx.spot, 0.0)
            else:
                q = ctx.quote(e, float(g["x"]), g["k"] == "CE")
                if q is None or not math.isfinite(q.mid):
                    return None
                px = float(q.mid)
            g["now"] = px
            total += g["q"] * (px - g["in"])
        return total

    def _manage(self, pos: dict, ctx: Ctx) -> dict | None:
        legs = json.loads(pos["legs"])
        kind = pos["kind"]
        now_ts = int(ctx.now.timestamp())
        v = self._value(legs, ctx)
        reason, why = None, ""
        upd = {"mark": v if v is not None else pos["mark"]}
        if v is not None:
            upd["mfe"] = max(float(pos.get("mfe") or 0.0), v)
            upd["mae"] = min(float(pos.get("mae") or 0.0), v)
        if kind == "directional":
            side, stop, target = int(pos["side"]), float(pos["stop"]), float(pos["target"])
            best, moved = float(pos["best"]), bool(pos["moved"])
            m1 = ctx.m1
            utc = m1.ts.astype("datetime64[s]").astype(np.int64) - IST
            for k in np.flatnonzero((utc > int(pos["checked_ts"] or 0)) & (utc >= int(pos["entry_ts"]) // 60 * 60)):
                hm = m1.ts[k].astype(object).strftime("%d %b %H:%M")
                if utc[k] >= int(pos["last_ts"]):
                    reason, why = "time", f"Time exit at {hm}: the planned holding time ended."
                    break
                if (m1.l[k] <= stop) if side > 0 else (m1.h[k] >= stop):
                    reason = "trail" if moved else "stop"
                    lvl = m1.l[k] if side > 0 else m1.h[k]
                    why = (f"Nifty's {'low' if side > 0 else 'high'} {lvl:,.1f} in the {hm} minute crossed the "
                           f"{'trailing ' if moved else ''}stop {stop:,.1f}.")
                    break
                if (m1.h[k] >= target) if side > 0 else (m1.l[k] <= target):
                    reason = "target"
                    lvl = m1.h[k] if side > 0 else m1.l[k]
                    why = f"Nifty's {'high' if side > 0 else 'low'} {lvl:,.1f} in the {hm} minute reached the target {target:,.1f}."
                    break
                if pos["trail"]:                   # trail from the next bar on, as the backtest's previous-bar stop
                    best = max(best, m1.h[k]) if side > 0 else min(best, m1.l[k])
                    if side * (best - float(pos["spot_in"])) >= TRAIL_AFTER * float(pos["stop_dist"]):
                        cand = best - side * TRAIL_ATR * float(pos["atr"])
                        if (side > 0 and cand > stop) or (side < 0 and cand < stop):
                            stop, moved = cand, True
            upd.update(stop=stop, best=best, moved=int(moved),
                       checked_ts=int(utc[-1]) if len(utc) else pos["checked_ts"])
            if reason is None and pos["prem_stop"] is not None and len(legs) == 1 and "now" in legs[0]:
                px = legs[0]["now"]
                if (legs[0]["q"] > 0 and px <= pos["prem_stop"]) or (legs[0]["q"] < 0 and px >= pos["prem_stop"]):
                    reason = "premium_stop"
                    why = (f"The option's mid {px:.2f} reached the premium stop {pos['prem_stop']:.2f} "
                           f"({'half' if legs[0]['q'] > 0 else 'twice'} its entry mid).")
        elif kind == "neutral" and v is not None:
            reason = "stop" if v <= pos["pnl_stop"] else "target" if v >= pos["pnl_target"] else None
            if reason:
                lvl = pos["pnl_stop"] if reason == "stop" else pos["pnl_target"]
                why = f"The position's P and L at the mid, Rs {v:,.0f}, reached its {reason} of Rs {lvl:,.0f}."
        elif kind == "strategy" and v is not None:
            floor = 0.0 if pos["armed"] else pos["pnl_stop"]
            if v <= floor:
                reason = "breakeven" if pos["armed"] else "stop"
                why = (f"The position's P and L at the mid, Rs {v:,.0f}, fell to its "
                       f"{'stop at cost (moved there after a close at +1.5R)' if pos['armed'] else f'stop of Rs {floor:,.0f}'}.")
            elif ctx.now.time() >= CLOSE_STEP and int(pos["entry_ts"]) < ctx.at(ctx.today, CLOSE_STEP):
                if ctx.today >= date.fromisoformat(pos["expiry"]):
                    reason, why = "expiry", "Expiry day: closed at the close."
                elif v >= pos["pnl_target"]:
                    reason = "target"
                    why = f"At the close the P and L, Rs {v:,.0f}, was at or above the target of Rs {pos['pnl_target']:,.0f}."
                elif v >= MD_BE * pos["risk"]:
                    upd["armed"] = 1
        if reason is None and now_ts >= int(pos["last_ts"]):
            reason = "expiry" if kind == "strategy" else "time"
            why = "The planned holding time ended." if kind != "strategy" else "Expiry: closed at the close."
        if reason is not None and v is None:
            upd = {"mark": pos["mark"]}            # no price for a leg: try the same bars again next minute
        if reason is None or v is None:
            sets = ", ".join(f"{k} = ?" for k in upd)
            with self.lock, self.conn:
                self.conn.execute(f"UPDATE live_trades SET {sets} WHERE id = ?", (*upd.values(), pos["id"]))
            return None
        return self._close(pos, legs, v, reason, why, ctx)

    def _close(self, pos: dict, legs: list[dict], v: float, reason: str, why: str, ctx: Ctx) -> dict:
        kind = pos["kind"]
        now_ts = int(ctx.now.timestamp())
        stop_fill = reason in ("stop", "trail", "premium_stop", "breakeven")
        if kind == "strategy":
            v_exit = self._value(legs, ctx, at_expiry=reason == "expiry") or v
            gross, costs = v_exit, float(pos["costs_in"] or 0)
            for g in legs:
                g["out"] = g.get("now")
        else:
            gross, costs = 0.0, 0.0
            for g in legs:
                out = DEFAULT_SLIPPAGE.fill(max(g["now"], 0.05), buying=g["q"] < 0, stop=stop_fill)
                g["out"] = out
                gross += g["q"] * (out - g["in"])
                costs += DEFAULT_CHARGES.round_trip(g["in"], out, abs(g["q"]), long=g["q"] > 0)
        net = gross - costs
        r = net / pos["risk"] if pos["risk"] else None
        with self.lock, self.conn:
            why += f" Filled at the {ctx.now:%H:%M:%S} mid{' with stop slippage' if stop_fill else ''}; Nifty {ctx.spot:,.1f}."
            self.conn.execute("UPDATE live_trades SET status = 'closed', exit_ts = ?, spot_out = ?, reason = ?, gross = ?, "
                              "costs = ?, net = ?, r = ?, mark = ?, legs = ?, why_out = ?, mfe = ?, mae = ? WHERE id = ?",
                              (now_ts, ctx.spot, reason, gross, costs, net, r, gross, json.dumps(legs), why.strip(),
                               max(float(pos.get("mfe") or 0.0), gross), min(float(pos.get("mae") or 0.0), gross),
                               pos["id"]))
        return dict(pos, status="closed", reason=reason, net=net, r=r)

    # -- the exit check halfway through each minute (live Nifty price and live chain; no new candle, no entries)
    def check_exits(self, ctx: Ctx) -> list[dict]:
        closed = []
        for pos in self.rows("status = 'open'"):
            try:
                got = self._quick(pos, ctx)
            except Exception:
                log.exception("live sims: half-minute exit check failed for trade %s", pos["id"])
                continue
            if got:
                closed.append(got)
        return closed

    def _quick(self, pos: dict, ctx: Ctx) -> dict | None:
        legs = json.loads(pos["legs"])
        kind = pos["kind"]
        v = self._value(legs, ctx)
        if v is None:
            return None
        hms = f"{ctx.now:%H:%M:%S}"
        reason, why = None, ""
        if kind == "directional":
            side, stop, target, u = int(pos["side"]), float(pos["stop"]), float(pos["target"]), ctx.spot
            if (u <= stop) if side > 0 else (u >= stop):
                reason = "trail" if pos["moved"] else "stop"
                why = f"Nifty {u:,.1f} at {hms} crossed the {'trailing ' if pos['moved'] else ''}stop {stop:,.1f}."
            elif (u >= target) if side > 0 else (u <= target):
                reason, why = "target", f"Nifty {u:,.1f} at {hms} reached the target {target:,.1f}."
            elif pos["prem_stop"] is not None and len(legs) == 1:
                px = legs[0]["now"]
                if (legs[0]["q"] > 0 and px <= pos["prem_stop"]) or (legs[0]["q"] < 0 and px >= pos["prem_stop"]):
                    reason = "premium_stop"
                    why = f"The option's mid {px:.2f} at {hms} reached the premium stop {pos['prem_stop']:.2f}."
        elif kind == "neutral":
            if v <= pos["pnl_stop"] or v >= pos["pnl_target"]:
                reason = "stop" if v <= pos["pnl_stop"] else "target"
                lvl = pos["pnl_stop"] if reason == "stop" else pos["pnl_target"]
                why = f"The position's P and L at the mid, Rs {v:,.0f}, at {hms} reached its {reason} of Rs {lvl:,.0f}."
        elif kind == "strategy":                    # stops during the day; the target and expiry wait for the close
            floor = 0.0 if pos["armed"] else pos["pnl_stop"]
            if v <= floor:
                reason = "breakeven" if pos["armed"] else "stop"
                why = f"The position's P and L at the mid, Rs {v:,.0f}, at {hms} fell to its stop of Rs {floor:,.0f}."
        if reason is None:
            with self.lock, self.conn:
                self.conn.execute("UPDATE live_trades SET mark = ?, mfe = ?, mae = ? WHERE id = ?",
                                  (v, max(float(pos.get("mfe") or 0.0), v), min(float(pos.get("mae") or 0.0), v), pos["id"]))
            return None
        pos = dict(pos, mfe=max(float(pos.get("mfe") or 0.0), v), mae=min(float(pos.get("mae") or 0.0), v))
        return self._close(pos, legs, v, reason, why + " (half-minute check)", ctx)

    # -- the book's full report (the Algo page's report view)
    def report(self, sim_id: str, events: dict[str, list[str]] | None = None, today: date | None = None) -> dict:
        from .algo_profiles import PROFILES
        s = next((x for x in self.sims if x["id"] == sim_id), None)
        if s is None:
            raise ValueError(f"no simulator {sim_id!r}")
        today = today or _ist(datetime.now().timestamp()).date()
        trades = [_report_trade(r) for r in self.rows("sim = ?", (sim_id,))]
        with self.lock:
            days = [r[0] for r in self.conn.execute("SELECT day FROM live_days ORDER BY day").fetchall()]
            dec = self.conn.execute("SELECT ts, piece, text FROM live_decisions WHERE sim = ? ORDER BY ts DESC LIMIT 4000",
                                    (sim_id,)).fetchall()
        sessions = sorted(set(days) | {t["day"] for t in trades})
        by_day: dict[str, list[dict]] = {}
        for ts, piece, text in reversed(dec):
            by_day.setdefault(_ist(ts).date().isoformat(), []).append(
                {"time": _ist(ts).strftime("%H:%M"), "piece": piece, "text": text})
        prof = PROFILES.get(s["profile"], {})
        return {"id": s["id"], "name": s["name"], "profile": s["profile"], "summary": prof.get("summary", ""),
                "rules": rules_text(s), "pieces": list(s["pieces"]), "capital": CAPITAL, "today": today.isoformat(),
                "sessions": sessions, "events": {d: v for d, v in (events or {}).items() if d in set(sessions)},
                "trades": trades, "decisions": by_day,
                "books": [{"id": x["id"], "name": x["name"]} for x in self.sims]}

    # -- page
    def view(self, today: date | None = None) -> dict:
        all_rows = self.rows()
        with self.lock:
            dec = self.conn.execute("SELECT ts, sim, piece, text FROM live_decisions ORDER BY ts DESC LIMIT 400").fetchall()
        out = []
        today = today or _ist(datetime.now().timestamp()).date()
        for s in self.sims:
            mine = [r for r in all_rows if r["sim"] == s["id"]]
            closed = [r for r in mine if r["status"] == "closed"]
            open_ = [r for r in mine if r["status"] == "open"]
            nets = [float(r["net"] or 0) for r in closed]
            eq = np.cumsum(nets) if nets else np.array([0.0])
            dd = float(np.min(eq - np.maximum.accumulate(np.r_[0.0, eq])[1:])) if nets else 0.0
            day_net = sum(float(r["net"] or 0) for r in closed if r["exit_ts"] and
                          _ist(r["exit_ts"]).date() == today)
            out.append({"id": s["id"], "profile": s["profile"], "name": s["name"], "rules": rules_text(s),
                        "capital": CAPITAL, "net": round(sum(nets)), "open_pnl": round(sum(float(r["mark"] or 0) for r in open_)),
                        "today": round(day_net), "trades": len(closed), "open": len(open_),
                        "won": round(100 * sum(n > 0 for n in nets) / len(nets), 1) if nets else None, "dd": round(dd),
                        "positions": [_card(r) for r in open_], "closed": [_card(r) for r in closed[-60:]][::-1],
                        "decisions": [{"ts": d[0], "piece": d[2], "text": d[3]} for d in dec if d[1] == s["id"]][:40]})
        return {"sims": out, "status": self.status,
                "models": {k: bool(getattr(self.models, k, None)) for k in ("intraday", "btst", "multiday", "btst2")}
                if self.models else None}


def _report_trade(r: dict) -> dict:
    legs = json.loads(r["legs"])
    buying = all(g["q"] > 0 for g in legs)
    out_legs = [{"side": 1 if g["q"] > 0 else -1, "qty": abs(int(g["q"])), "strike": g["x"], "kind": g["k"],
                 "expiry": g["e"], "in": round(g["in"], 2), "out": None if g.get("out") is None else round(g["out"], 2),
                 "now": None if g.get("now") is None else round(g["now"], 2)} for g in legs]
    closed = r["status"] == "closed"
    rnd = lambda v, d=0: None if v is None else round(float(v), d)       # noqa: E731
    return {"id": r["id"], "piece": r["piece"], "style": r["style"], "kind": r["kind"], "inst": r["name"],
            "name": NAMES.get(r["name"], str(r["name"]).replace("_", " ")), "signal": r["signal"], "side": r["side"],
            "buying": buying, "status": r["status"], "day": _ist(r["entry_ts"]).date().isoformat(),
            "entry": _ist(r["entry_ts"]).strftime("%Y-%m-%d %H:%M"),
            "exit": _ist(r["exit_ts"]).strftime("%Y-%m-%d %H:%M") if r["exit_ts"] else None,
            "out_by": _ist(r["last_ts"]).strftime("%Y-%m-%d %H:%M") if r["last_ts"] else None,
            "expiry": r["expiry"], "lots": r["lots"], "legs": out_legs, "spot_in": rnd(r["spot_in"], 1),
            "spot_out": rnd(r["spot_out"], 1), "stop": rnd(r["stop"], 1), "target": rnd(r["target"], 1),
            "moved": bool(r["moved"]), "pnl_stop": rnd(r["pnl_stop"]), "pnl_target": rnd(r["pnl_target"]),
            "armed": bool(r["armed"]), "target_r": r["target_r"], "trail": bool(r["trail"]), "tshare": r["tshare"],
            "risk": rnd(r["risk"]), "margin": rnd(r["margin"]), "pred": rnd(r["pred"], 3), "choices": r.get("choices"),
            "vix": rnd(r.get("vix_in"), 1), "reason": r["reason"], "why_in": r.get("why_in") or "",
            "why_out": r.get("why_out") or "", "gross": rnd(r["gross"]), "costs": rnd(r["costs"]),
            "net": rnd(r["net"]) if closed else rnd(r["mark"]), "r": rnd(r["r"], 2), "mark": rnd(r["mark"]),
            "mfe": rnd(r.get("mfe")), "mae": rnd(r.get("mae"))}


def _ist(epoch: float) -> datetime:
    """Naive India time of an epoch, whatever the computer's own time zone."""
    return datetime(1970, 1, 1) + timedelta(seconds=float(epoch) + IST)


def _card(r: dict) -> dict:
    legs = json.loads(r["legs"])
    return {"id": r["id"], "piece": r["piece"], "style": r["style"], "name": NAMES.get(r["name"], str(r["name"]).replace("_", " ")),
            "signal": r["signal"], "side": r["side"], "lots": r["lots"], "entry_ts": r["entry_ts"], "spot_in": r["spot_in"],
            "legs": [{"leg": f"{'+' if g['q'] > 0 else '-'}{abs(g['q'])} {int(g['x'])}{g['k']} {g['e'][5:]}",
                      "in": round(g["in"], 2), "now": round(g["now"], 2) if g.get("now") is not None else None} for g in legs],
            "risk": round(r["risk"] or 0), "margin": round(r["margin"] or 0), "pred": r["pred"],
            "stop": r["stop"], "target": r["target"], "pnl_stop": r["pnl_stop"], "pnl_target": r["pnl_target"],
            "target_r": r["target_r"], "trail": r["trail"], "expiry": r["expiry"], "last_ts": r["last_ts"],
            "mark": round(r["mark"] or 0), "status": r["status"], "exit_ts": r["exit_ts"], "spot_out": r["spot_out"],
            "reason": r["reason"], "net": round(r["net"]) if r["net"] is not None else None,
            "r": round(r["r"], 2) if r["r"] is not None else None}


def live_step(sims_: LiveSims, now: datetime, m1: Bars, vix: Bars | None, daily: Resampled | None, frame, quote,
              expiries, est, clock, daily_rows, risk_events, cal_events, holidays, cfg: Settings = DEFAULT) -> dict:
    """One minute: bars cut to the last complete one (as AlgoEngine.step), the panel, then the simulators."""
    from .npcore import shared_feature_panel
    now = localize(now, cfg)
    minute_now = np.datetime64(now.replace(tzinfo=None, second=0, microsecond=0), "m")
    done = np.flatnonzero(m1.ts < minute_now)
    if not len(done):
        return {"skipped": "no complete bar yet"}
    cut = int(done[-1]) + 1
    spot = float(m1.c[cut - 1])
    if cut < len(m1) and m1.ts[cut] == minute_now and math.isfinite(m1.o[cut]):
        spot = float(m1.o[cut])               # entries fill at the open of the minute in progress
    m1 = Bars(m1.ts[:cut], m1.o[:cut], m1.h[:cut], m1.l[:cut], m1.c[:cut])
    if vix is not None:
        keep = vix.ts + np.timedelta64(4, "m") < minute_now
        vix = Bars(vix.ts[keep], vix.o[keep], vix.h[keep], vix.l[keep], vix.c[keep]) if keep.any() else None
    p = shared_feature_panel(m1, vix, daily=daily)
    ctx = Ctx(now, m1, p, len(m1) - 1, spot, quote, expiries, frame, est, clock, daily, daily_rows, risk_events,
              holidays, cfg, cal_events)
    out = sims_.step(ctx)
    sims_.status = {"at": now.isoformat(timespec="seconds"), "bar": str(m1.ts[-1]), "opened": len(out["opened"]),
                    "closed": len(out["closed"])}
    return out


def exit_check(sims_: LiveSims, now: datetime, spot: float, frame, quote, est, clock, holidays,
               cfg: Settings = DEFAULT) -> list[dict]:
    """The half-minute exit check: open trades against the live Nifty price and the live chain."""
    now = localize(now, cfg)
    if not sims_.rows("status = 'open'") or not (spot and math.isfinite(spot)):
        return []
    ctx = Ctx(now, None, {}, 0, float(spot), quote, [], frame, est, clock, None, [], [], holidays, cfg)
    return sims_.check_exits(ctx)
