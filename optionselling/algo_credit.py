"""Phase 3.1: the desk's ranked credit trades join the algo as a shadow challenger, on real NSE closes.

Each operating day, once NSE's closing chain is stored (the desk's "eod" snapshot, about 15:35):
1. every open shadow trade is valued at that close (each leg at its closing price; at intrinsic value on and
   after its expiry) and closed at its stop, target or expiry, as the ranker's training managed trades
   (ranker.manage: stop and target checked at closes, costs the desk's round trip);
2. the six core credit trades (ranker.CORE) are built on that closing chain for the next weekly expiry, the
   trained ranker gives each its expected result (share of the capital it ties up), all six are recorded, and the
   ranker's pick is marked: the best one, or none when none is expected to make money.

The trained ranker is small (11 trees, mostly on day inputs), so on many days it gives the six trades the same
expected result; ties go to the first in ranker.CORE (the short straddle), as in its validation. In practice it
decides whether to trade more than which trade.

Nothing is placed. On real prices the ranker beat a plain short straddle in 1 of 3 years (ranker.json), so it
fails the algo's rule that a model must beat the simple baseline; it runs as a challenger until it does. The
scoreboard compares the ranker's pick, the plain short straddle, every core trade and no trade, at 1 lot each.
"""
from __future__ import annotations

import json
import logging
import math
import threading
from datetime import date, datetime, time, timedelta

from .clock import is_operating_day, localize, now_local
from .config import DEFAULT, Settings

log = logging.getLogger(__name__)

RUN_AFTER = time(15, 45)
CATCH_UP_DAYS = 10
BASELINE = "short_straddle"

SCHEMA = """
CREATE TABLE IF NOT EXISTS algo_credit (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    day TEXT NOT NULL,
    key TEXT NOT NULL,
    pick INTEGER NOT NULL DEFAULT 0,
    expected REAL,
    min_edge REAL,
    expiry TEXT NOT NULL,
    legs TEXT NOT NULL,
    multiple INTEGER NOT NULL,
    capital REAL NOT NULL,
    costs REAL NOT NULL,
    sl_gd REAL NOT NULL,
    target_gd REAL NOT NULL,
    status TEXT NOT NULL DEFAULT 'open',
    last_day TEXT,
    last_gd REAL,
    exit_day TEXT,
    pnl REAL,
    reason TEXT,
    UNIQUE (day, key)
);
CREATE TABLE IF NOT EXISTS algo_credit_days (
    day TEXT PRIMARY KEY,
    pick TEXT,
    note TEXT
);
"""


def ensure_tables(conn) -> None:
    conn.executescript(SCHEMA)


def _kind(value):
    from .model import Kind
    return value if isinstance(value, Kind) else Kind(str(value))


def legs_value(legs: list[dict], multiple: int, frame, day: date) -> float | None:
    """P and L before costs of the legs at the close in `frame`; None when a leg has no price that day."""
    from .model import Kind
    total = 0.0
    spot = float(frame.spot)
    for leg in legs:
        kind = _kind(leg["kind"])
        if day >= date.fromisoformat(leg["expiry"]):
            if not math.isfinite(spot):
                return None
            px = max(spot - leg["strike"], 0.0) if kind is Kind.UPPER else max(leg["strike"] - spot, 0.0)
        else:
            row = frame.lookup(date.fromisoformat(leg["expiry"]), float(leg["strike"]), kind)
            px = row.ltp if row is not None and math.isfinite(row.ltp) and row.ltp > 0 else (
                row.mid() if row is not None else math.nan)
            if not math.isfinite(px) or px <= 0:
                return None
        total += leg["side"] * leg["units"] * multiple * (px - leg["entry"])
    return total


def score_open(conn, day: date, frame) -> int:
    """Value the open shadow trades at this close; close those at their stop, target or expiry. Returns how
    many closed."""
    closed = 0
    rows = conn.execute("SELECT * FROM algo_credit WHERE status = 'open' AND day < ?", (day.isoformat(),)).fetchall()
    for r in rows:
        if r["last_day"] and r["last_day"] >= day.isoformat():
            continue
        v = legs_value(json.loads(r["legs"]), r["multiple"], frame, day)
        if v is None:
            continue
        gd = v - r["costs"]
        reason = ("expiry" if day >= date.fromisoformat(r["expiry"]) else
                  "stop" if gd <= r["sl_gd"] else "target" if gd >= r["target_gd"] else None)
        if reason:
            conn.execute("UPDATE algo_credit SET status = 'closed', last_day = ?, last_gd = ?, exit_day = ?, pnl = ?, "
                         "reason = ? WHERE id = ?", (day.isoformat(), gd, day.isoformat(), gd, reason, r["id"]))
            closed += 1
        else:
            conn.execute("UPDATE algo_credit SET last_day = ?, last_gd = ? WHERE id = ?", (day.isoformat(), gd, r["id"]))
    return closed


def sessions_until(day: date, expiry: date, holidays) -> int:
    n, d = 0, day
    while d < expiry:
        d += timedelta(days=1)
        n += is_operating_day(d, holidays)
    return max(n, 1)


def decide(conn, day: date, frame, bars, events, holidays, ranker, cfg: Settings = DEFAULT) -> dict:
    """Build the core credit trades on the closing chain, rank them and record them. Returns {"pick", "note"}."""
    from .costs import CostModel
    from .pricing import price_chain
    from .ranker import CORE, capital_of, live_features, strategy_features
    from .strategies import FULL_LIBRARY, build, exit_levels
    from .suggest import holding_view, profile

    def done(pick, note):
        conn.execute("INSERT OR REPLACE INTO algo_credit_days (day, pick, note) VALUES (?, ?, ?)",
                     (day.isoformat(), pick, note))
        return {"pick": pick, "note": note}

    if ranker is None:
        return done(None, "no trained ranker")
    priced = price_chain(frame, cfg, frame.ts)
    ahead = [e for e in sorted(priced.expiries()) if e > day]
    if not ahead:
        return done(None, "expiry day: the stored closing chain holds only today's expiry")
    expiry = ahead[0]
    sessions = sessions_until(day, expiry, holidays)
    today = next((b for b in bars if str(b["day"])[:10] == day.isoformat()), None)
    feats = live_features(bars, float(frame.spot), float(frame.vix), datetime.combine(day, cfg.market_close),
                          expiry, sessions, events, today)
    if feats is None:
        return done(None, "features could not be formed (history, spot or VIX missing)")
    costs = CostModel.from_settings(cfg)
    built, rows = [], []
    for key in CORE:
        template = FULL_LIBRARY[key]
        try:
            b = build(template, priced, expiry, cfg=cfg)
        except (ValueError, KeyError):
            continue
        p = profile(b, priced, *holding_view(template.family, sessions, feats["rv20"]))
        capital = capital_of(b, priced.frame.spot, priced.taus[expiry], priced.rate, cfg)
        row = {"key": key, **{k: v for k, v in feats.items() if not k.startswith("_")}}
        row.update(strategy_features(b, p, capital, template.family, priced.frame.spot))
        built.append((key, b, capital))
        rows.append(row)
    if not built:
        return done(None, "no core trade could be built on the chain")
    pred = [float(x) for x in ranker.predict(rows)]
    best = max(range(len(pred)), key=lambda i: pred[i])
    pick = built[best][0] if pred[best] > ranker.min_edge else None
    for (key, b, capital), exp in zip(built, pred):
        lv = exit_levels(b, cfg)
        legs = [{"kind": c.kind.value, "strike": float(c.strike), "expiry": c.expiry.isoformat(), "side": int(c.side),
                 "units": int(c.units), "entry": float(c.entry)} for c in b.legs]
        conn.execute(
            "INSERT OR IGNORE INTO algo_credit (day, key, pick, expected, min_edge, expiry, legs, multiple, capital, "
            "costs, sl_gd, target_gd) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            (day.isoformat(), key, int(key == pick), exp, ranker.min_edge, expiry.isoformat(), json.dumps(legs),
             int(b.multiple), float(capital), float(costs.round_trip(b.legs, b.multiple)), float(lv.sl_gd),
             float(lv.target_gd)))
    note = (f"{pick} expected {pred[best] * 100:+.2f}% of capital" if pick else
            f"no trade: best {built[best][0]} expected {pred[best] * 100:+.2f}%")
    return done(pick, note)


def scoreboard(conn) -> dict:
    """Closed shadow trades: the ranker's pick, the plain short straddle, each core trade, and no trade."""
    rows = [dict(r) for r in conn.execute("SELECT * FROM algo_credit ORDER BY day, key").fetchall()]
    days = [dict(r) for r in conn.execute("SELECT * FROM algo_credit_days ORDER BY day").fetchall()]

    def stats(sel, label):
        done = [r for r in sel if r["status"] == "closed"]
        net = sum(r["pnl"] for r in done)
        return {"name": label, "closed": len(done), "open": sum(r["status"] == "open" for r in sel),
                "net": round(net, 2), "wins": sum(r["pnl"] > 0 for r in done),
                "avg_return_pct": round(100 * sum(r["pnl"] / r["capital"] for r in done) / len(done), 3) if done else None,
                "open_gd": round(sum(r["last_gd"] or 0.0 for r in sel if r["status"] == "open"), 2)}

    keys = sorted({r["key"] for r in rows})
    table = [stats([r for r in rows if r["pick"]], "ranker pick"), stats([r for r in rows if r["key"] == BASELINE],
                                                                         "short straddle (baseline)")]
    table += [stats([r for r in rows if r["key"] == k], k) for k in keys if k != BASELINE]
    decided_none = sum(1 for d in days if not d["pick"] and str(d["note"] or "").startswith("no trade"))
    table.append({"name": "no trade", "closed": decided_none, "open": 0, "net": 0.0,
                  "wins": 0, "avg_return_pct": 0.0, "open_gd": 0.0})
    recent = [{k: r[k] for k in ("day", "key", "pick", "expected", "expiry", "status", "last_gd", "pnl", "reason",
                                 "capital")} for r in rows[-36:]]
    return {"table": table, "days": days[-15:], "recent": recent}


class CreditShadow:
    """After the close, in the desk server's background beat: score and add the credit-trade shadows."""

    def __init__(self, cfg: Settings = DEFAULT, clock=None):
        self.cfg = cfg
        self.clock = clock or (lambda: now_local(cfg))
        self.status: dict = {}
        self._done: date | None = None
        self._busy = threading.Lock()
        self._ranker = None

    def ranker(self):
        if self._ranker is None:
            from .ranker import Ranker, trained_ranker
            from .trained import load_model_json
            r = trained_ranker()
            if r is None:                         # the desk does not use it; the shadow still scores it
                raw = load_model_json("ranker")
                r = Ranker.from_dict(raw["model"]) if raw and raw.get("model") else None
            self._ranker = r
        return self._ranker

    def tick(self, state) -> None:
        if state.sim is None or not getattr(state, "background", False) or self._busy.locked():
            return
        now = localize(self.clock(), self.cfg)
        if now.time() < RUN_AFTER or self._done == now.date():
            return
        threading.Thread(target=self.run, args=(state, now), name="algo-credit", daemon=True).start()

    def run(self, state, now: datetime) -> dict:
        with self._busy:
            try:
                store = state.sim.store
                with state.lock:
                    out = self.catch_up(store, now)
                if out.get("complete"):
                    self._done = now.date()
                self.status = dict(out, at=now.isoformat(timespec="seconds"))
            except Exception as err:
                self.status = {"error": str(err)[:200], "at": now.isoformat(timespec="seconds")}
                log.exception("credit shadow failed")
            return self.status

    def catch_up(self, store, now: datetime) -> dict:
        """Every day with a closing chain since the last one done (at most CATCH_UP_DAYS back), in order."""
        conn = store.conn
        ensure_tables(conn)
        holidays = frozenset(store.holidays())
        last = conn.execute("SELECT MAX(day) AS d FROM algo_credit_days").fetchone()["d"]
        first = now.date() - timedelta(days=CATCH_UP_DAYS)
        start = max(date.fromisoformat(last) + timedelta(days=1), first) if last else first
        bars = store.daily_bars()
        events = store.events_between(now.date() - timedelta(days=CATCH_UP_DAYS + 1), now.date() + timedelta(days=12))
        done, closed, picks = [], 0, []
        d = start
        while d <= now.date():
            if is_operating_day(d, holidays):
                cap = self._eod_capture(store, d)
                if cap is None:
                    if d == now.date():
                        return {"complete": False, "days": done, "closed": closed, "picks": picks,
                                "waiting": "today's closing chain"}
                else:
                    frame = store.load_frame(cap)
                    closed += score_open(conn, d, frame)
                    res = decide(conn, d, frame, [b for b in bars if str(b["day"])[:10] <= d.isoformat()], events,
                                 holidays, self.ranker(), self.cfg)
                    done.append(d.isoformat())
                    picks.append(res["pick"])
                    log.info("credit shadow %s: %s", d, res["note"])
            d += timedelta(days=1)
        conn.commit()
        return {"complete": True, "days": done, "closed": closed, "picks": picks}

    @staticmethod
    def _eod_capture(store, day: date) -> int | None:
        r = store.conn.execute("SELECT MAX(capture_id) AS c FROM snapshots WHERE kind = 'eod' AND substr(ts_local, 1, 10) = ?",
                               (day.isoformat(),)).fetchone()
        return r["c"] if r and r["c"] is not None else None

    def view(self, store, lock) -> dict:
        with lock:
            ensure_tables(store.conn)
            board = scoreboard(store.conn)
        return dict(board, status=self.status)
