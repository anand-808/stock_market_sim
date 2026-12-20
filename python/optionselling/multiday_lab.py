"""Phase 4.6: multi-day trades with the registered strategies, buying and selling alike.

Every registered strategy is built at four times of every session (from March 2019, when weekly options had
started) and held to the weekly expiry with a stop and a target at reward : risk 1:2:
  - at the close, on NSE's real closing chain;
  - at 09:20, 11:00 and 13:00, on the chain at that minute priced by the anchored estimator (yesterday's closing
    surface moved to the minute's Nifty and VIX, so nothing later in the day leaks in). The entry day's profit and
    loss is measured on estimated prices only (the entry and that day's close from the same surface, so the
    estimator's level error cancels), with stops checked at Nifty's minute highs and lows after the entry; from
    that close on, real closing prices as for a close entry. The model sees the previous close's features and the
    day so far (gap, move, range, VIX change, minute).
Each case also records two stress versions:
  - stops inside the day: the stop also fires during the session, judged at Nifty's two extremes of the day (every
    call at its day high and every put at its low, or the other way round), filled 10% of the risk past the stop
    or at the open when the day opened past it; the target still only at a close;
  - no exits: held to expiry with neither stop nor target.
A trade model (LightGBM and an MLP, like the intraday trade lab) learns the result in R from the day, the daily
rule indicators and the strategy, walk-forward by year; the book takes the best strategy at a close when it clears
a bar, one multi-day position at a time (the user's limit), sized at the overnight risk share.
"""

from __future__ import annotations

import json
import math
from dataclasses import replace
from datetime import date, datetime, time

import numpy as np
import pandas as pd

from .config import DEFAULT
from .costs import CostModel
from .model import Kind
from .ranker import DAY_FEATURES, STRATEGY_FEATURES, capital_of, day_feature_table, strategy_features
from .strategies import FULL_LIBRARY, build, extremes
from .underlyings import ACTIVE as _U

START = date(2019, 3, 1)           # weekly Nifty options from February 2019
MIN_RISK_POINTS = _U.points(25.0, grid=False)              # the smallest stop, in Nifty points per lot
GAP_CAP_R = 2.0                     # the main book trades only what cannot lose more than this many R, gap or not
BE_LEVELS = {"05": 0.5, "10": 1.0, "15": 1.5}   # move the stop to cost once a close shows this many R of profit
BOOK_VARIANT = "_be15"              # the book's exit: stops during the day, moved to cost after a close at +1.5R
                                    # (chosen on 2021-25 among 0.5 / 1 / 1.5R and none, with entries at any time of
                                    # day; it was +1R when the model entered only at the close)
STOP_SLIP = 0.10                    # a stop inside the day fills 10% of the risk past its level
NEAR_DAYS = 9 if _U.weekly_until is None else 35                       # calendar days of expiries kept per session
KEYS = list(FULL_LIBRARY)
SIG_FEATURES = ("d_rsi14", "d_ema_gap", "d_ma50_gap", "d_bb_width", "d_bb_rank", "d_donchian", "d_cross_age", "d_atr")
SLOTS = (("0920", 9, 20), ("1100", 11, 0), ("1300", 13, 0))   # entries inside the day; "close" is the real chain
SLOT_TIME = {"0920": "09:20", "1100": "11:00", "1300": "13:00", "close": "15:29"}
SLOT_FEATURES = ("slot_min", "gap_now", "move_now", "range_now", "vix_now_chg")
FEATURES = DAY_FEATURES + STRATEGY_FEATURES + SIG_FEATURES + SLOT_FEATURES + ("key_code", "risk_share", "prem_risk")


def rr_exit(b, reward_risk: float = 2.0):
    """(risk, target) in rupees for all lots, target = reward_risk x risk: a debit position risks half what it paid;
    a credit position targets half its most profit (half the credit when that is open-ended) and stops at
    1/reward_risk of the target. The risk is at least MIN_RISK_POINTS a lot (a near-free structure otherwise gets
    a stop of a few rupees). None when it cannot reach the target or has nothing at stake."""
    prem = b.net_premium()                      # received (+) or paid (-), rupees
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


# ---- data ------------------------------------------------------------------------------------------------

def load_chains(paths, start: date = START) -> pd.DataFrame:
    """Nifty options (expiry within NEAR_DAYS calendar days) and futures from the combined F&O files."""
    keep = []
    cols = ["day", "instrument", "expiry", "strike", "kind", "open", "high", "low", "close", "settle", "contracts"]
    for p in paths:
        for ch in pd.read_csv(p, usecols=cols, chunksize=2_000_000, dtype={"kind": "string"}):
            ch = ch[ch["day"] >= start.isoformat()]
            if ch.empty:
                continue
            d = pd.to_datetime(ch["day"])
            ex = pd.to_datetime(ch["expiry"])
            near = (ex >= d) & (ex <= d + pd.Timedelta(days=NEAR_DAYS))
            fut = ch["instrument"] == "FUT"
            keep.append(ch[(ch["instrument"] == "OPT") & near | fut & (ex >= d) & (ex <= d + pd.Timedelta(days=45))])
    df = pd.concat(keep, ignore_index=True)
    return df.sort_values(["day", "instrument", "expiry", "strike"]).reset_index(drop=True)


def daily_signals(bars) -> list[dict]:
    """The daily rules' indicators at each close (no look-ahead)."""
    df = pd.DataFrame(bars)
    c, h, lo = df["close"].astype(float), df["high"].astype(float), df["low"].astype(float)
    d = c.diff()
    up, dn = d.clip(lower=0).ewm(alpha=1 / 14, adjust=False).mean(), (-d.clip(upper=0)).ewm(alpha=1 / 14, adjust=False).mean()
    rsi = 100 - 100 / (1 + up / dn.replace(0, np.nan))
    tr = pd.concat([h - lo, (h - c.shift()).abs(), (lo - c.shift()).abs()], axis=1).max(axis=1)
    atr = tr.ewm(alpha=1 / 14, adjust=False).mean()
    e9, e21, e50 = (c.ewm(span=n, adjust=False).mean() for n in (9, 21, 50))
    sd = c.rolling(20).std()
    width = 4 * sd / c
    rank = width.rolling(120).rank(pct=True)
    hi20, lo20 = h.rolling(20).max(), lo.rolling(20).min()
    side = np.sign(e9 - e21)
    age = side.groupby((side != side.shift()).cumsum()).cumcount() + 1
    out = pd.DataFrame({"d_rsi14": rsi, "d_ema_gap": (e9 - e21) / atr, "d_ma50_gap": c / e50 - 1, "d_bb_width": width,
                        "d_bb_rank": rank, "d_donchian": (c - lo20) / (hi20 - lo20).replace(0, np.nan),
                        "d_cross_age": side * np.minimum(age, 30), "d_atr": atr / c})
    return out.to_dict("records")


def _frames(df: pd.DataFrame, bars_by_day: dict, cfg=DEFAULT):
    """{day: (ChainFrame for building, {(expiry, strike, kind): (open, high, low, close)})}."""
    from .clock import session_bounds
    from .model import ChainFrame, ChainRow

    out = {}
    for day, g in df.groupby("day", sort=True):
        bar = bars_by_day.get(day)
        if bar is None:
            continue
        o = g[g["instrument"] == "OPT"]
        px = {}
        for r in o.itertuples(index=False):
            cl = float(r.close or 0) or float(r.settle or 0)
            if cl > 0:
                tr = float(r.contracts or 0) > 0
                px[(r.expiry, float(r.strike), r.kind)] = (float(r.open) if tr else math.nan,
                                                           float(r.high) if tr else math.nan,
                                                           float(r.low) if tr else math.nan, cl)
        traded = o[(o["contracts"] >= 1) & (o["close"] > 0)]
        rows = [ChainRow(expiry=r.expiry, strike=float(r.strike), kind=Kind.UPPER if r.kind == "CE" else Kind.LOWER,
                         ltp=float(r.close), volume=float(r.contracts or 0), oi=0.0) for r in traded.itertuples(index=False)]
        fut = g[g["instrument"] == "FUT"].sort_values("expiry")
        d = date.fromisoformat(day)
        ts = session_bounds(d, cfg)[1]
        frame = ChainFrame(ts=ts, spot=float(bar["close"]), rows=rows,
                           futures=float(fut["close"].iloc[0]) if len(fut) else math.nan,
                           vix=float(bar["vix_close"]) if bar.get("vix_close") else math.nan, source="nse_bhavcopy")
        out[day] = (frame, px)
    return out


# ---- simulation ------------------------------------------------------------------------------------------

def _value(b, day: date, spot: float, px: dict, which: int):
    """P and L before costs at `day` (which: 0 open, 3 close, -1 the worse of Nifty's two extremes of the day: calls
    at their high and puts at their low, or the other way round), None if a leg has no price."""
    if which == -1:
        up, down = _value(b, day, spot, px, -2), _value(b, day, spot, px, -3)
        return None if up is None or down is None else min(up, down)
    total = 0.0
    for c in b.legs:
        if day >= c.expiry and which == 3:
            p = max(spot - c.strike, 0.0) if c.kind is Kind.UPPER else max(c.strike - spot, 0.0)
        else:
            q = px.get((c.expiry.isoformat(), float(c.strike), "CE" if c.kind is Kind.UPPER else "PE"))
            if q is None:
                return None
            call = c.kind is Kind.UPPER
            p = q[3] if which == 3 else q[0] if which == 0 else (q[1] if call == (which == -2) else q[2])
            if not math.isfinite(p):
                return None
        total += c.side * c.units * b.multiple * (p - c.entry)
    return total


def _leg_prices(b, day: date, spot: float, px: dict) -> list[float | None]:
    out = []
    for c in b.legs:
        if day >= c.expiry:
            out.append(max(spot - c.strike, 0.0) if c.kind is Kind.UPPER else max(c.strike - spot, 0.0))
        else:
            q = px.get((c.expiry.isoformat(), float(c.strike), "CE" if c.kind is Kind.UPPER else "PE"))
            out.append(q[3] if q else None)
    return out


class IntradayEntries:
    """Entries inside the day from the lab's minute market and the anchored option estimator."""

    def __init__(self, mkt, surfaces, cfg=DEFAULT):
        from .clock import market_zone
        self.mkt, self.surf, self.zone = mkt, surfaces, market_zone(cfg)
        self.at = {d: (int(a), int(b)) for d, a, b in zip(mkt.days, mkt.starts, mkt.ends)}
        self._cache: dict = {}

    def chain(self, day: date, hh: int, mm: int, prev_frame, expiry: date):
        """(minute index, ChainFrame at that minute with yesterday's traded strikes of `expiry`) or None."""
        from .model import ChainFrame, ChainRow
        se = self.at.get(day)
        if se is None:
            return None
        a, b = se
        i = a + int(np.searchsorted(self.mkt.minute[a:b], hh * 60 + mm - (9 * 60 + 15)))
        if i >= b - 2:
            return None
        rows = [r for r in prev_frame.rows if r.expiry == expiry]
        if len(rows) < 10:
            return None
        spot, vix = float(self.mkt.c[i]), float(self.mkt.vix[i])
        if not (math.isfinite(spot) and math.isfinite(vix)):
            return None
        n = len(rows)
        px = self.surf.price_path(day, expiry, np.repeat(self.mkt.ts[i], n), np.full(n, spot), np.full(n, vix),
                                  np.array([r.strike for r in rows], float), np.array([r.kind is Kind.UPPER for r in rows]))
        new = [ChainRow(expiry=expiry, strike=r.strike, kind=r.kind, ltp=float(x), volume=1.0)
               for r, x in zip(rows, px) if math.isfinite(x) and x >= 0.05]
        if len(self._cache) > 5000:
            self._cache = {}
        return i, ChainFrame(ts=datetime.combine(day, time(hh, mm), self.zone), spot=spot, rows=new,
                             futures=math.nan, vix=vix, source="estimated")

    def context(self, i: int, prev_bar: dict) -> dict:
        m = self.mkt
        a = int(m.starts[m.day_id[i]])
        pc, op = float(prev_bar["close"]), float(m.o[a])
        pv = float(prev_bar.get("vix_close") or math.nan)
        return {"slot_min": float(m.minute[i]), "gap_now": op / pc - 1, "move_now": float(m.c[i]) / op - 1,
                "range_now": (float(np.max(m.h[a:i + 1])) - float(np.min(m.l[a:i + 1]))) / pc,
                "vix_now_chg": float(m.vix[i]) / pv - 1 if pv > 0 else 0.0}

    def align(self, b, day: date, i: int, px: dict):
        """(the build with each leg's entry moved by (real close - estimated close) that day, the worst P and L
        after the entry at Nifty's minute highs and lows) or None if a leg has no real close."""
        m = self.mkt
        _, e = self.at[day]
        sl = slice(i + 1, e)
        legs, up, dn = [], 0.0, 0.0
        for c in b.legs:
            call = c.kind is Kind.UPPER
            q = px.get((c.expiry.isoformat(), float(c.strike), "CE" if call else "PE"))
            if q is None or not math.isfinite(q[3]):
                return None
            key = (i, c.expiry, float(c.strike), call)
            if key not in self._cache:
                hi = self.surf.price_path(day, c.expiry, m.ts[sl], m.h[sl], m.vix[sl], c.strike, call)
                lo = self.surf.price_path(day, c.expiry, m.ts[sl], m.l[sl], m.vix[sl], c.strike, call)
                self._cache[key] = (np.asarray(hi, float), np.asarray(lo, float), float(np.asarray(
                    self.surf.price_path(day, c.expiry, m.ts[e - 1:e], m.c[e - 1:e], m.vix[e - 1:e], c.strike, call))[0]))
            hi, lo, cl = self._cache[key]
            k = c.side * c.units * b.multiple
            up = up + k * (hi - c.entry)          # every leg priced with Nifty at the minute's high
            dn = dn + k * (lo - c.entry)          # ... and at its low
            legs.append(replace(c, entry=c.entry + (q[3] - cl)))
        return replace(b, legs=legs), float(min(np.min(up), np.min(dn)))


def simulate(bars, frames: dict, events=(), cfg=DEFAULT, say=print, start: date = START,
             minutes: IntradayEntries | None = None) -> pd.DataFrame:
    """One row per (session, entry time, strategy) from `start`; entries inside the day need `minutes`."""
    from .pricing import price_chain
    from .suggest import holding_view, profile

    days = [date.fromisoformat(b["day"]) for b in bars]
    at = {d: i for i, d in enumerate(days)}
    table = day_feature_table(bars, events)
    sig = daily_signals(bars)
    costs = CostModel.from_settings(cfg)
    rows = []
    for t, bar in enumerate(bars):
        day = bar["day"]
        if days[t] < start or day not in frames or table[t] is None:
            continue
        feats_t = table[t]
        e = feats_t["_expiry"]
        expiry = days[e]
        frame, px_t = frames[day]
        close = float(bar["close"])
        path = [(days[j], float(bars[j]["close"]), frames.get(bars[j]["day"], (None, None))[1]) for j in range(t + 1, e + 1)]
        prev = bars[t - 1] if t > 0 else None
        entries = []                     # (slot, priced chain, spot, day features, signals, slot features, minute)
        try:
            pc = float(prev["close"]) if prev else close
            pv = float(prev.get("vix_close") or math.nan) if prev else math.nan
            entries.append(("close", price_chain(frame, cfg, frame.ts), close, feats_t, sig[t],
                            {"slot_min": 375.0, "gap_now": float(bar["open"]) / pc - 1, "move_now": close / float(bar["open"]) - 1,
                             "range_now": (float(bar["high"]) - float(bar["low"])) / pc,
                             "vix_now_chg": float(bar.get("vix_close") or math.nan) / pv - 1 if pv > 0 else 0.0}, None))
        except (ValueError, KeyError):
            pass
        if minutes is not None and prev is not None and e > t and table[t - 1] is not None and prev["day"] in frames:
            feats_p = dict(table[t - 1], sessions_left=feats_t["sessions_left"], weekday=feats_t["weekday"],
                           event_ahead=feats_t["event_ahead"])
            for slot, hh, mm in SLOTS:
                got = minutes.chain(days[t], hh, mm, frames[prev["day"]][0], expiry)
                if got is None:
                    continue
                i, fr = got
                try:
                    entries.append((slot, price_chain(fr, cfg, fr.ts), fr.spot, feats_p, sig[t - 1],
                                    minutes.context(i, prev), i))
                except (ValueError, KeyError):
                    continue
        tau0 = max((expiry - days[t]).days, 0) / 365.0
        for slot, priced, spot, feats, sg, sf, i_min in entries:
            if expiry not in priced.expiries():
                continue
            for k, key in enumerate(KEYS):
                tpl = FULL_LIBRARY[key]
                try:
                    b = build(tpl, priced, expiry, cfg=cfg)
                except (ValueError, KeyError):
                    continue
                lv = rr_exit(b)
                if lv is None:
                    continue
                loss, tgt = lv
                trip = costs.round_trip(b.legs, b.multiple)
                bv = b                       # the build the profit and loss is measured on
                info = []
                if i_min is not None:
                    al = minutes.align(b, days[t], i_min, px_t)
                    if al is None:
                        continue
                    bv, w0 = al
                    v0 = _value(bv, days[t], close, px_t, 3)
                    info.append((0, days[t], v0, None if v0 is None else min(w0, v0), None, False))
                for j, (dj, sp, px) in enumerate(path, start=1):
                    px = px or {}
                    last = dj >= expiry
                    info.append((j, dj, _value(bv, dj, sp, px, 3), _value(bv, dj, sp, px, -1), _value(bv, dj, sp, px, 0), last))
                    if last:
                        break
                base, gross_exp = None, None
                for j, dj, v, w, o, last in info:
                    if v is None:
                        continue
                    hit = "expiry" if last else "stop" if v <= -loss else "target" if v >= tgt else None
                    if base is None and hit:
                        base = (v, hit, j, dj)
                    if last:
                        gross_exp = v
                        break
                if base is None or gross_exp is None:
                    continue

                def intraday(be=None):
                    """Stops during the day (at the day's extremes; filled STOP_SLIP of the risk past the level, or at
                    the open when it gapped past); target and expiry at a close; with `be`, the stop moves to cost
                    (P and L 0) after a close at least be x risk in profit."""
                    armed = False
                    for j, dj, v, w, o, last in info:
                        floor = 0.0 if armed else -loss
                        if w is not None and w <= floor:
                            fill = o if o is not None and o <= floor else floor - STOP_SLIP * loss
                            return fill, "breakeven" if armed else "stop", j, dj
                        if v is None:
                            continue
                        if last:
                            return v, "expiry", j, dj
                        if v >= tgt:
                            return v, "target", j, dj
                        if be is not None and v >= be * loss:
                            armed = True
                    return base
                pess = intraday()
                bes = {tag: intraday(lv) for tag, lv in BE_LEVELS.items()}
                p = profile(b, priced, *holding_view("selling", e - t, feats["rv20"]))
                cap = capital_of(b, spot, tau0, priced.rate, cfg)

                def legs_at(xday):
                    xspot = float(bars[at[xday]]["close"])
                    return xspot, [{"s": c.side * c.units, "k": "CE" if c.kind is Kind.UPPER else "PE", "x": c.strike,
                                    "in": round(c.entry, 2), "out": None if q is None else round(q, 2)}
                                   for c, q in zip(bv.legs, _leg_prices(bv, xday, xspot,
                                                                        frames.get(xday.isoformat(), (None, {}))[1] or {}))]
                xspot, legs = legs_at(base[3])
                xspot_p, legs_p = legs_at(pess[3])
                _, ml_ = extremes(b)
                row = {"day": day, "slot": slot, "entry_ts": f"{day} {SLOT_TIME[slot]}", "expiry": expiry.isoformat(),
                       "key": key, "key_code": k, "family": tpl.family,
                       "risk": loss, "target": tgt, "costs": trip, "capital": cap,
                       "gross": base[0], "exit": base[1], "held": base[2], "exit_day": base[3].isoformat(),
                       "gross_pess": pess[0], "exit_pess": pess[1], "held_pess": pess[2], "exit_day_pess": pess[3].isoformat(),
                       "gross_exp": gross_exp, "spot": spot, "exit_spot": xspot, "legs_json": json.dumps(legs),
                       "exit_spot_pess": xspot_p, "legs_pess_json": json.dumps(legs_p),
                       "max_loss": float(ml_) if math.isfinite(ml_) else -math.inf,
                       **{f"{c}_be{tag}": x for tag, o_ in bes.items()
                          for c, x in zip(("gross", "exit", "held", "exit_day"), (o_[0], o_[1], o_[2], o_[3].isoformat()))},
                       "risk_share": loss / max(cap, 1.0), "prem_risk": b.net_premium() / loss}
                row.update({f: feats[f] for f in DAY_FEATURES})
                row.update(strategy_features(b, p, cap, tpl.family, spot))
                row.update(sg)
                row.update(sf)
                rows.append(row)
        if t % 100 == 0:
            say(f"  {day}: {len(rows):,} cases", flush=True)
    return clean(pd.DataFrame(rows))


def clean(df: pd.DataFrame) -> pd.DataFrame:
    """No booked loss beyond what the structure can lose at expiry (a same-expiry position is never worth less than
    its worst payoff; worse marks come from bad prices on thinly traded strikes); R columns; the gap cap flag."""
    df = df.copy()
    bes = [f"gross_be{t}" for t in BE_LEVELS if f"gross_be{t}" in df]
    for g in ["gross", "gross_pess", "gross_exp"] + bes:
        df[g] = np.maximum(df[g], df["max_loss"])
    for g in bes:
        df["r" + g[5:]] = (df[g] - df["costs"]) / df["risk"]
    df["gap_ok"] = np.isfinite(df["max_loss"]) & (-df["max_loss"] <= GAP_CAP_R * df["risk"] + 1.0)
    df["r"] = (df["gross"] - df["costs"]) / df["risk"]
    df["r_pess"] = (df["gross_pess"] - df["costs"]) / df["risk"]
    df["r_exp"] = (df["gross_exp"] - df["costs"]) / df["risk"]
    return df


# ---- models ----------------------------------------------------------------------------------------------

def walk_forward(df: pd.DataFrame, years=range(2021, 2027), say=print, target: str = "r_pess",
                 extra: tuple = (), dl_seeds=(7,)) -> pd.DataFrame:
    """Out-of-sample predictions year by year: fit on every case that ended before 1 Jan of the year.
    `extra`: more input columns already in df (e.g. the open interest features)."""
    from .trade_lab import fit_predict

    X = df[list(FEATURES) + list(extra)].astype(float)
    out = pd.Series(np.nan, index=df.index), pd.Series(np.nan, index=df.index)
    imp = {}
    for y in years:
        start = date(y, 1, 1)
        ended = pd.to_datetime(df["expiry"]).dt.date < start
        test = (pd.to_datetime(df["day"]).dt.year == y).to_numpy()
        if not test.any():
            continue
        keep = ended.to_numpy() | test
        sub = df[keep]
        res = fit_predict(X[keep], sub[target].to_numpy(), sub["day"], start, 250, test[keep], say=say, dl_seeds=dl_seeds)
        out[0][df.index[test]] = res["lgbm"]
        out[1][df.index[test]] = res["dl"]
        imp[y] = res["importance"]
    df = df.copy()
    df["p_lgbm"], df["p_dl"] = out
    df["p_mean"] = (df["p_lgbm"] + df["p_dl"]) / 2
    df.attrs["importance"] = imp
    return df


# ---- the book --------------------------------------------------------------------------------------------

def run_book(df: pd.DataFrame, col: str, bar: float = 0.0, one_at_a_time: bool = True, family: str | None = None,
             capital: float = 250_000.0, risk_share: float = 0.02, variant: str = BOOK_VARIANT, cost_mult: float = 1.0,
             fixed_key: str | None = None, check_margin: bool = True) -> list[dict]:
    """At each entry time in order (09:20, 11:00, 13:00, the close) the best strategy by `col` (or always
    `fixed_key`) if its prediction clears `bar`; one position at a time (a new one from the day after the last one
    closed, or at that day's close) or a new one every time; lots so the risk is at most risk_share of capital (at least 1 lot within it),
    margin within capital (check_margin). variant BOOK_VARIANT (the default), "_pess" (stops during the day, no move
    to cost), "_be05"/"_be15" (move to cost at 0.5 / 1.5R), "" (stops only at a close) or "_exp" (no exits)."""
    d = df if family is None else df[df["family"] == family]
    if "slot" not in d:
        d = d.assign(slot="close")
    if fixed_key:
        d = d[d["key"] == fixed_key]
        best = d.drop_duplicates(["day", "slot"])
    else:
        if col == "p_mean" and "p_mean" not in d:   # predicted files keep the two models; the report may pick their average
            d = d.assign(p_mean=(d["p_lgbm"] + d["p_dl"]) / 2)
        d = d[np.isfinite(d[col])]
        best = d.loc[d.groupby(["day", "slot"])[col].idxmax()]
    choices = d.groupby(["day", "slot"]).size()
    trades, free_from = [], ""
    open_until: list[tuple[str, float]] = []
    for _, r in best.sort_values(["day", "slot"]).iterrows():
        day, slot = r["day"], r["slot"]
        if not fixed_key and r[col] <= bar:
            continue
        xd = r["expiry"] if variant == "_exp" else r["exit_day" + variant]
        if one_at_a_time and (day < free_from or day == free_from and slot != "close"):
            continue
        open_until = [(x, m) for x, m in open_until if x > day]
        lots = int(risk_share * capital // r["risk"])
        if lots < 1:
            continue
        margin = lots * r["capital"]
        used = sum(m for _, m in open_until) if check_margin else 0.0
        if margin + used > capital:          # fewer lots, so it fits in what is free (all capital without the check)
            lots = int((capital - used) // r["capital"])
            if lots < 1:
                continue
            margin = lots * r["capital"]
        gross = r["gross" + variant] if variant else r["gross"]
        net = lots * (gross - cost_mult * r["costs"])
        trades.append({"day": day, "slot": slot, "entry_ts": r.get("entry_ts", f"{day} 15:29"), "exit_day": xd, "key": r["key"], "family": r["family"], "lots": lots,
                       "pred": None if fixed_key else float(r[col]), "risk": lots * r["risk"], "target": lots * r["target"],
                       "costs": lots * cost_mult * r["costs"], "net": net, "r": net / (lots * r["risk"]),
                       "exit": "expiry" if variant == "_exp" else r["exit" + variant],
                       "margin": margin, "legs": json.loads(r["legs_json" if variant == "" else "legs_pess_json"]),
                       "expiry": r["expiry"], "spot": r["spot"],
                       "exit_spot": r["exit_spot" if variant == "" else "exit_spot_pess"],
                       "held": int(r["held"] if variant in ("", "_exp") else r["held" + variant]),
                       "max_loss": lots * float(r["max_loss"]) if math.isfinite(r["max_loss"]) else None, "choices": int(choices.get((day, slot), 1)),
                       "ctx": {k: round(float(r[k]), 3) for k in ("vix", "ret5_z", "d_rsi14", "d_ema_gap", "d_bb_rank",
                                                                  "d_donchian", "d_ma50_gap")}})
        free_from = xd
        open_until.append((xd, margin))
    return trades


def summary(trades: list[dict]) -> dict:
    if not trades:
        return {"n": 0, "net": 0.0, "won": 0.0, "avg_r": 0.0, "dd": 0.0, "worst_r": 0.0}
    net = np.array([t["net"] for t in trades])
    eq = np.cumsum(net)
    dd = float(np.min(eq - np.maximum.accumulate(np.concatenate([[0.0], eq]))[1:]))
    return {"n": len(trades), "net": float(net.sum()), "won": float(np.mean(net > 0) * 100),
            "avg_r": float(np.mean([t["r"] for t in trades])), "dd": dd, "worst_r": float(min(t["r"] for t in trades))}


def bootstrap(trades: list[dict], n: int = 2000, seed: int = 1) -> tuple[float, float, float]:
    """(5%, 50%, 95%) of the total net when the same trades are drawn again with replacement."""
    if not trades:
        return 0.0, 0.0, 0.0
    net = np.array([t["net"] for t in trades])
    rng = np.random.default_rng(seed)
    tot = net[rng.integers(0, len(net), size=(n, len(net)))].sum(axis=1)
    return tuple(float(x) for x in np.percentile(tot, [5, 50, 95]))
