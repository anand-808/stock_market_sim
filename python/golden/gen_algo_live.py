"""Golden data for the profiles' live simulators (optionselling/algo_live.py, btst_v2.py, algo_profiles.py).

Run from the repository root:  python3 -I python/golden/gen_algo_live.py [out.json]
Writes rust/golden/data/algo_live.json by default. Real LiveSims (the exported models, the trained estimator) run
through several seeded synthetic sessions: entries at every slot, exits at the minute and half-minute checks,
multi-day holds across nights, BTST v2 entries 15:00-15:25 out by 09:30, a holiday and a day with no chain.
"inputs" holds the bars, the daily rows and every chain (Rust rebuilds the same frames from them); "golden"
holds what each step did, view() and report() after each day and the final tables."""
import json
import math
import sqlite3
import sys
from datetime import date, datetime, time, timedelta
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "python"))

import numpy as np  # noqa: E402

from optionselling import algo_live as al  # noqa: E402
from optionselling import option_estimator as oe  # noqa: E402
from optionselling.algo_auto import _join_today  # noqa: E402
from optionselling.clock import localize  # noqa: E402
from optionselling.config import DEFAULT  # noqa: E402
from optionselling.model import ChainFrame, ChainRow, Kind  # noqa: E402
from optionselling.npcore import Bars, daily_bars  # noqa: E402

DAYS = [date(2026, 12, 14), date(2026, 12, 15), date(2026, 12, 17), date(2026, 12, 18)]
HOLIDAY = date(2026, 12, 16)
NO_CHAIN = date(2026, 12, 17)
STEPS = ["09:16", "09:21", "09:26", "09:31", "09:31:30", "09:40", "09:50", "10:00", "10:15", "10:15:30", "10:30",
         "10:45", "11:01", "11:15", "11:30", "12:00", "12:00:30", "12:30", "13:01", "13:30", "14:00", "14:30",
         "14:45", "14:45:30", "15:00", "15:01", "15:10", "15:16", "15:21", "15:21:30", "15:26", "15:28", "15:29"]
REPORTS = ["p1", "p2", "p3", "p5i", "p5b", "p5m", "p5s", "p5n", "p5v", "p2v2"]


def clean(o):
    if isinstance(o, bool) or o is None or isinstance(o, str):
        return o
    if isinstance(o, (int, np.integer)):
        return int(o)
    if isinstance(o, (float, np.floating)):
        x = float(o)
        return x if math.isfinite(x) else None
    if isinstance(o, np.bool_):
        return bool(o)
    if isinstance(o, (datetime, date, time)):
        return o.isoformat()
    if isinstance(o, dict):
        return {str(k): clean(v) for k, v in o.items()}
    if isinstance(o, (list, tuple)):
        return [clean(v) for v in o]
    if isinstance(o, np.ndarray):
        return [clean(v) for v in o.tolist()]
    return str(o)


def sessions(n, end, skip=()):
    out, d = [], end
    while len(out) < n:
        if d.weekday() < 5 and d not in skip:
            out.append(d)
        d -= timedelta(days=1)
    return out[::-1]


class Fake:
    """A stand-in model (the "fake" run): a plain linear score of named columns, so that the run takes trades in
    every piece and the columns' values (the model inputs, BTST v2's readings) show in the predictions."""

    def __init__(self, base, terms, extra):
        self.base, self.terms, self.extra = base, terms, extra
        self.features = [f for f, _ in terms] + [f for f in extra if f not in dict(terms)]
        self.meta = {}

    def predict(self, X):
        assert X.shape[1] == len(self.features)
        acc = np.full(X.shape[0], self.base)
        for j, (_, w) in enumerate(self.terms):
            acc = acc + w * X[:, j]
        for j in range(len(self.terms), len(self.features)):
            acc = acc + 1e-5 * np.nan_to_num(X[:, j])
        return acc


def fakes():
    from optionselling import btst_v2 as v2
    from optionselling import live_models as lm
    real = lm.load("intraday").features
    inputs = [f for f in real[:60] if not f.startswith(("rule_", "style_", "inst_"))]
    terms = [["target_r", 0.05], ["trail", 0.03], ["risk_pct", -0.02], ["side", 0.01], ["stop_atr", 0.02]]
    v2cols = ["day_move"] + [f"v2_{x}" for x in list(v2.FEATURES) + [y for y in v2.SIDED_OUT if y not in v2.FEATURES]] + \
        [f"slot_{t:%H%M}" for t in v2.SLOTS]
    return {"intraday": {"base": 0.25, "terms": terms, "extra": inputs},
            "btst": {"base": 0.2, "terms": terms + [["day_move", 2.0]], "extra": inputs[:20]},
            "btst2": {"base": 0.3, "terms": terms, "extra": v2cols}}


def main(out_path):
    rng = np.random.default_rng(11)
    first = DAYS[0]
    base_days = sessions(330, first - timedelta(days=1))
    c = 24000 * np.exp(np.cumsum(rng.normal(0, 0.005, len(base_days))))
    o = c * np.exp(rng.normal(0, 0.002, len(base_days)))
    h, lo = np.maximum(o, c) * 1.003, np.minimum(o, c) * 0.997
    vix = 13 + np.abs(np.cumsum(rng.normal(0, 0.3, len(base_days)))) % 6
    rows = [{"day": d.isoformat(), "open": float(a), "high": float(b), "low": float(x), "close": float(y),
             "vix_close": float(v), "source": "test"} for d, a, b, x, y, v in zip(base_days, o, h, lo, c, vix)]
    minute_days = sessions(30, DAYS[-1], skip={HOLIDAY})
    ts, px = [], []
    level = float(c[-26])
    for d in minute_days:
        start = datetime.combine(d, time(9, 15))
        for k in range(375):
            level *= math.exp(rng.normal(0, 0.0005))
            ts.append(np.datetime64(start + timedelta(minutes=k), "m"))
            px.append(level)
    px = np.array(px)
    m1_all = Bars(np.array(ts), px, px * 1.0002, px * 0.9998, px)
    n5 = len(m1_all.ts[::5])
    v5 = Bars(m1_all.ts[::5], np.full(n5, 14.0), np.full(n5, 14.2), np.full(n5, 13.8), np.full(n5, 14.0))
    est = oe.OptionEstimator.load()
    clock_days = sorted(set(base_days) | set(minute_days))
    clock = oe.TradingClock(clock_days, holidays=[HOLIDAY])
    holidays = frozenset([HOLIDAY])
    base_rows = list(rows)
    fk = fakes()
    golden = {}
    for scenario in ("real", "fake"):
        rows = list(base_rows)
        sims = al.LiveSims(sqlite3.connect(":memory:", check_same_thread=False), cfg=DEFAULT, holidays=holidays)
        if scenario == "fake":
            sims.models = al.Models()
            for k, f in fk.items():
                setattr(sims.models, k, Fake(f["base"], [tuple(t) for t in f["terms"]], f["extra"]))
        golden[scenario] = run(sims, rows, m1_all, v5, est, clock, holidays)
    data = {
        "inputs": {"days": [d.isoformat() for d in DAYS], "holiday": HOLIDAY.isoformat(),
                   "no_chain": NO_CHAIN.isoformat(), "rows": rows, "clock_days": [d.isoformat() for d in clock_days],
                   "m1_ts": [int(x) for x in m1_all.ts.astype(np.int64)], "m1_c": px.tolist(), "reports": REPORTS,
                   "fakes": fk},
        "golden": golden,
    }
    Path(out_path).write_text(json.dumps(clean(data), separators=(",", ":")))
    for k, g in golden.items():
        n_open = sum(t["status"] == "open" for t in g["trades"])
        print(f"{k}: {len(g['trades'])} trades ({n_open} open), {len(g['decisions'])} decisions")
    print(f"wrote {out_path}")


def run(sims, rows, m1_all, v5, est, clock, holidays):
    def chain(now, spot, day):
        if day == NO_CHAIN:
            return None, (lambda e, k, cl: None), None, None
        expiries = [date(2026, 12, 15) + timedelta(days=7 * k) for k in range(5)]
        expiries = [e for e in expiries if e >= day][:4]
        lo_k = round(spot / 50) * 50 - 2000
        strikes = np.arange(lo_k, round(spot / 50) * 50 + 2050, 50.0)
        rows_, stored = [], []
        for e in expiries:
            tau = float(clock.tau(now, e))
            ps = {}
            for call in (True, False):
                got = []
                for strike in strikes:
                    p = float(est.price(np.array([spot]), np.array([strike]), tau, 14.0, call)[0])
                    if p >= 0.5:
                        rows_.append(ChainRow(e, float(strike), Kind.UPPER if call else Kind.LOWER, ltp=p,
                                              bid=p * 0.995, ask=p * 1.005, volume=1000))
                        got.append(p)
                    else:
                        got.append(None)
                ps["ce" if call else "pe"] = got
            stored.append({"expiry": e.isoformat(), **ps})
        frame = ChainFrame(localize(now, DEFAULT), spot, rows_, vix=14.0)
        book = {(r.expiry, float(r.strike), r.kind is Kind.UPPER): r for r in rows_}

        class Q:
            def __init__(self, r):
                self.mid = (r.bid + r.ask) / 2
        quote = (lambda e, k, cl: Q(book[(e, float(k), bool(cl))]) if (e, float(k), bool(cl)) in book else None)
        return frame, quote, expiries, {"lo": float(lo_k), "n": len(strikes), "expiries": stored}

    steps_out, after_day = [], {}
    for day in DAYS:
        before = [r for r in rows if r["day"] < day.isoformat()]
        for hm in STEPS:
            now = datetime.combine(day, time.fromisoformat(hm))
            keep = m1_all.ts <= np.datetime64(now, "m")
            m1 = Bars(m1_all.ts[keep], m1_all.o[keep], m1_all.h[keep], m1_all.l[keep], m1_all.c[keep])
            rec = {"now": now.isoformat()}
            if now.second:                         # the half-minute check: the live price is the minute's close
                spot = float(m1.c[-1])
                frame, quote, _, stored = chain(now, spot, day)
                rec.update(kind="half", spot=spot, chain=stored)
                if frame is None:
                    rec["closed"] = "no frame"
                else:
                    got = al.exit_check(sims, now, spot, frame, quote, est, clock, holidays, DEFAULT)
                    rec["closed"] = [[r["id"], r["reason"], r["net"]] for r in got]
            else:
                daily = _join_today(daily_bars([r["day"] for r in before], [r["open"] for r in before],
                                               [r["high"] for r in before], [r["low"] for r in before],
                                               [r["close"] for r in before]), m1)
                cut = m1.ts < np.datetime64(now, "m")
                spot_c = float(m1.c[cut][-1])
                frame, quote, expiries, stored = chain(now, spot_c, day)
                out = al.live_step(sims, localize(now, DEFAULT), m1, v5, daily, frame, quote, expiries, est, clock,
                                   before, [], [], holidays, DEFAULT)
                rec.update(kind="step", spot=spot_c, chain=stored, skipped=out.get("skipped"),
                           opened=[[r["id"], r["sim"], r["name"], r["lots"]] for r in out.get("opened", [])],
                           closed=[[r["id"], r["reason"], r["net"]] for r in out.get("closed", [])],
                           status=sims.status)
            steps_out.append(rec)
        events = {day.isoformat(): ["Golden event"], "2026-12-01": ["Not a session"]}
        after_day[day.isoformat()] = {"view": sims.view(day),
                                      "reports": {s: sims.report(s, events, day) for s in REPORTS}}
        # the day's own daily bar from its minutes (the desk stores it after the close)
        on = m1_all.ts.astype("datetime64[D]") == np.datetime64(day)
        rows.append({"day": day.isoformat(), "open": float(m1_all.o[on][0]), "high": float(m1_all.h[on].max()),
                     "low": float(m1_all.l[on].min()), "close": float(m1_all.c[on][-1]), "vix_close": 14.0,
                     "source": "test"})
    with sims.lock:
        dec = sims.conn.execute("SELECT ts, sim, piece, text FROM live_decisions ORDER BY rowid").fetchall()
        state = sims.conn.execute("SELECT key, value FROM live_state ORDER BY key").fetchall()
    return {"steps": steps_out, "after_day": after_day, "trades": sims.rows(),
            "decisions": [list(d) for d in dec], "state": [list(x) for x in state],
            "sims": al.sims(), "rules": [al.rules_text(x) for x in al.sims()]}


if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else str(ROOT / "rust" / "golden" / "data" / "algo_live.json"))
