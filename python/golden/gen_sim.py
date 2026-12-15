"""Golden data for the sim crate (simulator, simlab, harness, exit_guard).

Run from the repository root:  python3 -I python/golden/gen_sim.py [out.json]
Writes rust/golden/data/sim.json by default. Frames come from SyntheticFeed (the feeds crate reproduces them),
so the inputs stored here are only the small things the Rust side cannot rebuild (raw leg dicts, the times).
The clock of the simulator, the lab and the exit guard is pinned; the guard's wall clock too."""
import dataclasses
import json
import math
import sys
import tempfile
from datetime import date, datetime, time, timedelta
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "python"))

import numpy as np  # noqa: E402

import optionselling.exit_guard as eg  # noqa: E402
import optionselling.simlab as labmod  # noqa: E402
import optionselling.simulator as simmod  # noqa: E402
from optionselling import harness as hs  # noqa: E402
from optionselling.buyer import BuyerExitRules, RiskBook, RiskLimits  # noqa: E402
from optionselling.carry import every_close_builder  # noqa: E402
from optionselling.clock import market_zone  # noqa: E402
from optionselling.config import DEFAULT  # noqa: E402
from optionselling.exits import ExitManager  # noqa: E402
from optionselling.feeds import SyntheticFeed  # noqa: E402
from optionselling.model import Event, Kind  # noqa: E402
from optionselling.pricing import price_chain  # noqa: E402
from optionselling.strategies import BUYING_LIBRARY, LIBRARY, build  # noqa: E402
from optionselling.trained import history_bars  # noqa: E402
from optionselling.volatility import rule_regime  # noqa: E402

cfg = DEFAULT
Z = market_zone(cfg)


def clean(o):
    """JSON-ready copy: NaN and infinities become None, dataclasses dicts, dates ISO text."""
    if isinstance(o, bool) or o is None or isinstance(o, str):
        return o
    if isinstance(o, (int, np.integer)):
        return int(o)
    if isinstance(o, (float, np.floating)):
        x = float(o)
        return x if math.isfinite(x) else None
    if isinstance(o, Kind):
        return o.value
    if isinstance(o, (datetime, date, time)):
        return o.isoformat()
    if dataclasses.is_dataclass(o) and not isinstance(o, type):
        return {f.name: clean(getattr(o, f.name)) for f in dataclasses.fields(o)}
    if isinstance(o, dict):
        return {(k.isoformat() if isinstance(k, date) else str(k)): clean(v) for k, v in o.items()}
    if isinstance(o, (list, tuple, set, frozenset)):
        return [clean(x) for x in o]
    return str(o)


def at(y, m, d, hh, mm):
    return datetime(y, m, d, hh, mm, tzinfo=Z)


CLOCK = [at(2026, 11, 30, 9, 30)]


def pinned(cfg=DEFAULT):
    return CLOCK[0]


simmod.now_local = pinned
labmod.now_local = pinned
eg.now_local = pinned

WALL = 1_000_000.0


class FakeTime:
    @staticmethod
    def time():
        return WALL

    @staticmethod
    def monotonic():
        return 0.0

    @staticmethod
    def sleep(s):
        pass


eg.time = FakeTime

SIM_EXPIRIES = [date(2026, 12, 2), date(2026, 12, 9)]
I: dict = {}
G: dict = {}


def err(fn):
    try:
        return {"ok": clean(fn())}
    except Exception as e:  # noqa: BLE001
        return {"error": str(e)}


def mark_json(m):
    return clean(m)


# ---------------------------------------------------------------------------------------------------------------
# 1. A simulator session over SyntheticFeed frames
# ---------------------------------------------------------------------------------------------------------------

def simulator_session():
    t0 = at(2026, 11, 30, 9, 30)
    feed = SyntheticFeed(spot=24000, vix=13, expiries=SIM_EXPIRIES, move_spot=True, seed=11, cfg=cfg)
    limits = RiskLimits(risk_per_trade_pct=0.05, max_open_risk_pct=1.0, max_premium_per_day=40_000, max_premium_per_trade=25_000,
                        max_premium_per_week=1e9)
    sim = simmod.Simulator(cfg, risk=RiskBook(limits, cfg), exit_manager=ExitManager(cfg=cfg))
    events = [Event(day=date(2026, 11, 30), category="rbi", title="Policy", importance=3, at="14:00")]
    steps = []
    ids = {}
    for k in range(36):
        now = t0 + timedelta(minutes=10 * k)
        CLOCK[0] = now
        frame = feed.fetch_frame(now)
        priced = price_chain(frame, cfg, now)
        acts = {}
        if k == 0:
            ids["strangle"] = sim.place(build(LIBRARY["short_strangle"], priced), priced, now).trade_id
            ids["condor"] = sim.place(build(LIBRARY["iron_condor"], priced), priced, now, holding="btst").trade_id
            ids["call"] = sim.place(build(BUYING_LIBRARY["long_call"], priced, units=2), priced, now,
                                    buyer_rules=BuyerExitRules(premium_sl_pct=0.5, book_at_r=0.5)).trade_id
        if k == 3:
            acts["put"] = err(lambda: sim.place(build(BUYING_LIBRARY["long_put"], priced, units=3), priced, now).trade_id)
            acts["too_big"] = err(lambda: sim.place(build(BUYING_LIBRARY["long_straddle"], priced, units=40), priced,
                                                    now).trade_id)
        if k == 6:
            acts["set_sl"] = err(lambda: sim.set_sl(ids["condor"], sim.positions[ids["condor"]].sl_gd * 0.8, "tighter",
                                                    now))
            acts["widen"] = err(lambda: sim.set_sl(ids["condor"], sim.positions[ids["condor"]].sl_gd * 3, "wider", now))
            acts["target"] = err(lambda: sim.set_target(ids["condor"], 3000.0, "target", now))
            acts["usl"] = err(lambda: sim.set_underlying_sl(ids["strangle"], 23000.0, "underlying", now))
        if k == 9:
            acts["book"] = err(lambda: sim.book(ids["call"], 0.5, "book half", priced, now))
        if k == 12:
            acts["straddle"] = err(lambda: sim.place(build(LIBRARY["short_straddle"], priced), priced, now).trade_id)
        if k == 20:
            acts["exit"] = err(lambda: sim.exit(ids["strangle"], "manual", priced, now).trade_id)
            acts["exit_again"] = err(lambda: sim.exit(ids["strangle"], "manual", priced, now).trade_id)
        marks = sim.mark(priced, now, events=events)
        steps.append({"ts": now.isoformat(), "spot": frame.spot, "acts": acts, "marks": [mark_json(m) for m in marks]})
    CLOCK[0] = t0 + timedelta(minutes=10 * 36)
    abandoned = sim.abandon_all("end of test", CLOCK[0])
    G["simulator"] = {"steps": steps, "abandoned": abandoned,
                      "state": clean(sim.state(CLOCK[0], journal_tail=10_000)),
                      "open": [p.trade_id for p in sim.open_positions()],
                      "closed": [p.trade_id for p in sim.closed_positions()]}

    # live feed mode: marks come from the feed
    t1 = at(2026, 12, 1, 10, 0)
    CLOCK[0] = t1
    live = simmod.Simulator(cfg, feed=SyntheticFeed(spot=24100, vix=14, expiries=SIM_EXPIRIES, move_spot=True, seed=13,
                                                     cfg=cfg), mode="live")
    p = live.snapshot(t1)
    live.place(build(LIBRARY["iron_condor"], p), p, t1)
    live.place(build(BUYING_LIBRARY["long_put"], p), p, t1)
    lsteps = []
    for k in range(1, 13):
        now = t1 + timedelta(minutes=15 * k)
        CLOCK[0] = now
        lsteps.append([mark_json(m) for m in live.mark(None, now)])
    G["simulator_live"] = {"steps": lsteps, "state": clean(live.state(CLOCK[0], journal_tail=10_000))}


# ---------------------------------------------------------------------------------------------------------------
# 2. SimLab scenarios
# ---------------------------------------------------------------------------------------------------------------

def raw_legs(b, units=1):
    return [{"kind": c.kind.value, "strike": c.strike, "expiry": c.expiry.isoformat(),
             "side": "buy" if c.side == 1 else "sell", "units": units} for c in b.legs]


def simlab_scenarios():
    t0 = at(2026, 11, 30, 10, 0)
    CLOCK[0] = t0
    frame0 = SyntheticFeed(spot=24000, vix=13, expiries=SIM_EXPIRIES, move_spot=False, seed=5, cfg=cfg).fetch_frame(t0)
    priced0 = price_chain(frame0, cfg, t0)
    legs = {
        "condor": raw_legs(build(LIBRARY["iron_condor"], priced0)),
        "straddle": raw_legs(build(LIBRARY["short_straddle"], priced0)),
        "call": raw_legs(build(BUYING_LIBRARY["long_call"], priced0), units=2),
    }
    I["simlab_legs"] = legs
    lab = labmod.SimulationSession(cfg)
    out = []

    def snap(label, result=None):
        out.append({"label": label, "result": clean(result), "state": clean(lab.state())})

    snap("preview_empty", lab.preview_basket([]))
    lab.seed(frame0, "synthetic", cfg)
    snap("preview_condor", lab.preview_basket(legs["condor"], sl_multiple=1.5, target_fraction=0.5))
    snap("condor", lab.execute_basket("Iron condor", legs["condor"]).trade_id)
    snap("straddle", lab.execute_basket("Short straddle", legs["straddle"], sl_gd=-8000.0, target_gd=6000.0,
                                        trailing_sl=True).trade_id)
    snap("call", lab.execute_basket("Long call", legs["call"], unit_multiple=65).trade_id)
    snap("empty_basket", err(lambda: lab.execute_basket("x", [])))
    for label, kw in [("up", {"spot": 24150.0}), ("vix_days", {"vix": 16.0, "days_forward": 1.0}),
                      ("down", {"spot": 23700.0}), ("bad_spot", {"spot": -1.0}), ("bad_vix", {"vix": 200.0})]:
        CLOCK[0] = CLOCK[0] + timedelta(minutes=5)
        snap(label, err(lambda: lab.set_market(**kw)))
    snap("gtt_bad", err(lambda: lab.place_gtt("bad", "spot_sideways", 23650.0, legs["straddle"])))
    snap("gtt_bad_value", err(lambda: lab.place_gtt("bad", "spot_below", -5.0, legs["straddle"])))
    snap("gtt", err(lambda: lab.place_gtt("GTT put side", "spot_below", 23650.0, legs["condor"], sl_multiple=1.5,
                                          target_fraction=0.5).gtt_id))
    snap("gtt2", err(lambda: lab.place_gtt("GTT call", "ltp_above", 5000.0, legs["call"]).gtt_id))
    snap("cancel_gtt2", err(lambda: lab.cancel_gtt("G0002").status))
    snap("rearm_gtt2", err(lambda: lab.rearm_gtt("G0002").status))
    snap("cancel_gtt2_again", err(lambda: lab.cancel_gtt("G0002").status))
    CLOCK[0] = CLOCK[0] + timedelta(minutes=5)
    snap("trigger", err(lambda: lab.set_market(spot=23600.0)))
    ids = [p.trade_id for p in lab.positions]
    first_leg = lab.positions[0].legs[0].leg_id
    CLOCK[0] = CLOCK[0] + timedelta(minutes=5)
    snap("exit_leg", err(lambda: lab.exit_leg(ids[0], first_leg)))
    snap("undo", err(lambda: lab.undo_exit()))
    snap("exit_position", err(lambda: lab.exit_position(ids[2])))
    snap("reopen_position", err(lambda: lab.reopen_position(ids[2])))
    snap("exit_leg_again", err(lambda: lab.exit_leg(ids[0], first_leg)))
    snap("reopen_leg", err(lambda: lab.reopen_leg(ids[0], first_leg)))
    snap("exit_all", err(lambda: lab.exit_all()))
    snap("undo_all", err(lambda: lab.undo_all_exits()))
    snap("levels", err(lambda: lab.set_position_levels(ids[1], sl_gd=-1000.0, target_gd=500.0,
                                                       trailing_sl=False).trade_id))
    snap("bad_target", err(lambda: lab.set_position_levels(ids[0], target_gd=-5.0)))
    snap("reset", err(lambda: lab.reset_market()))
    snap("levels_condor", err(lambda: lab.set_position_levels(ids[0], sl_gd=-3000.0, target_gd=1500.0,
                                                              trailing_sl=True).trade_id))
    # live mode: frames from a moving feed
    lab.set_live_mode(True)
    snap("live_on", None)
    snap("live_set_market", err(lambda: lab.set_market(spot=24000.0)))
    feed = SyntheticFeed(spot=23600, vix=13, expiries=SIM_EXPIRIES, move_spot=True, seed=9, cfg=cfg)
    live = []
    for k in range(1, 16):
        now = t0 + timedelta(minutes=30 + 15 * k)
        CLOCK[0] = now
        lab.sync_live_frame(feed.fetch_frame(now))
        live.append({"state": clean(lab.state()), "book": clean(lab.guard_book())})
    G["simlab_live"] = live
    snap("remove", err(lambda: lab.remove_position(ids[2]).trade_id))
    lab.set_live_mode(False)
    snap("live_off", None)
    lab.clear()
    snap("clear", None)
    G["simlab"] = out

    grid = []
    for pnl in (-6000.0, -2500.0, -999.5, 0.0, 400.0, 1800.0, 5200.0):
        for peak in (0.0, 1500.0, 4000.0):
            for trailing in (False, True):
                p, s, note = labmod.trail_levels(pnl, peak, -3000.0, -3000.0, 5000.0, trailing)
                hit = labmod.level_hit(pnl, s, 5000.0)
                grid.append([pnl, peak, trailing, p, s, note, hit, labmod.hit_note(hit, s, 5000.0) if hit else None])
    G["simlab_levels"] = clean(grid)


# ---------------------------------------------------------------------------------------------------------------
# 3. Harness backtests over the shipped daily history
# ---------------------------------------------------------------------------------------------------------------

def result_json(res):
    return {"result": clean(res), "metrics": clean(res.metrics()), "risk_adjusted": clean(res.risk_adjusted()),
            "reasons": clean(res.reasons()), "overnight": clean(res.overnight_metrics()),
            "by_holding": clean(res.by("holding")), "by_regime": clean(res.by("regime"))}


def harness_backtests():
    real = history_bars()
    bars = real[-60:]
    I["harness_bars"] = {"first": bars[0]["day"], "count": len(bars)}
    raw = hs.bar_history(bars, cfg, interval_minutes=60, seed=3, strikes_each_side=10)
    history = hs.price_history(raw, cfg)
    regimes = rule_regime(bars)
    G["harness_bars_back"] = clean(hs.bars_from_history(history))
    plans = {
        "strangle": (hs.Plan("strangle", LIBRARY["short_strangle"]), {}),
        "strangle managed": (hs.Plan("strangle managed", LIBRARY["short_strangle"]), {"exit_manager": ExitManager(cfg=cfg)}),
        "condor two entries": (hs.Plan("condor two entries", LIBRARY["iron_condor"], entry_times=(time(10, 0), time(13, 0)),
                                       max_open=2, fill="mid"), {}),
        "condor btst": (hs.Plan("condor btst", LIBRARY["iron_condor"], holding="btst"), {}),
        "long straddle": (hs.Plan("long straddle", BUYING_LIBRARY["long_straddle"], units=2),
                          {"risk_limits": RiskLimits(risk_per_trade_pct=0.02)}),
        "every close": (hs.Plan("every close", BUYING_LIBRARY["long_call"], entry_times=(time(15, 10),), holding="btst",
                                builder=every_close_builder(cfg, warmup=10)), {}),
    }
    out = {}
    for name, (plan, kw) in plans.items():
        out[name] = result_json(hs.backtest(plan, history, cfg, regimes=regimes, **kw))
    G["harness"] = out
    days = sorted({ts.date() for ts, _ in history})
    splits = hs.walk_forward_splits(days, folds=3, final_fraction=0.2)
    simple = [hs.Plan("strangle", LIBRARY["short_strangle"]), hs.Plan("condor", LIBRARY["iron_condor"]),
              hs.Plan("straddle", LIBRARY["short_straddle"])]
    G["harness_walk"] = {"splits": clean(splits),
                         "choice": clean(hs.walk_forward_choice(simple, history, splits, cfg=cfg)),
                         "table": clean(hs.summary_table(hs.compare_plans(simple, history, cfg=cfg)))}


# ---------------------------------------------------------------------------------------------------------------
# 4. Exit guard steps over a prepared SQLite file
# ---------------------------------------------------------------------------------------------------------------

class Recorder:
    def __init__(self):
        self.sent = []

    def notify(self, category, text, *a, **k):
        self.sent.append([category, text])
        return True

    def close(self, *a, **k):
        pass


class GuardFeed:
    def __init__(self, feed):
        self.feed = feed

    def fetch_frame(self, now):
        return self.feed.fetch_frame(now)

    def close(self):
        pass


def db_rows(conn):
    return {
        "exit_book": [[r["trade_id"], r["version"], json.loads(r["payload"]), r["updated_ts"]]
                      for r in conn.execute("SELECT * FROM exit_book ORDER BY trade_id")],
        "exit_events": [[r["id"], r["trade_id"], r["version"], json.loads(r["payload"]), r["created_ts"], r["applied_ts"],
                         r["outcome"]] for r in conn.execute("SELECT * FROM exit_events ORDER BY id")],
        "heartbeats": [[r["name"], r["ts"], r["wall"], r["status"], json.loads(r["detail"])]
                       for r in conn.execute("SELECT * FROM process_heartbeats ORDER BY name")],
    }


def exit_guard_steps():
    day0 = at(2026, 12, 9, 9, 45)
    CLOCK[0] = day0
    tmp = Path(tempfile.mkdtemp(prefix="gen_sim_guard_"))
    db = tmp / "desk.db"
    exp = [date(2026, 12, 16), date(2026, 12, 23)]
    frame0 = SyntheticFeed(spot=24000, vix=13, expiries=exp, move_spot=False, seed=21, cfg=cfg).fetch_frame(day0)
    priced0 = price_chain(frame0, cfg, day0)
    legs = {"condor": raw_legs(build(LIBRARY["iron_condor"], priced0)),
            "straddle": raw_legs(build(LIBRARY["short_straddle"], priced0)),
            "strangle": raw_legs(build(LIBRARY["short_strangle"], priced0))}
    I["guard_legs"] = legs
    lab = labmod.SimulationSession(cfg)
    lab.seed(frame0, "live", cfg)
    a = lab.execute_basket("Iron condor", legs["condor"], sl_gd=-150.0, target_gd=120.0, trailing_sl=True).trade_id
    b = lab.execute_basket("Short straddle", legs["straddle"], sl_gd=-250.0, target_gd=200.0).trade_id
    c = lab.execute_basket("Short strangle", legs["strangle"], sl_gd=-60000.0, target_gd=60000.0).trade_id
    lab.set_live_mode(True)
    conn = eg.connect(db)
    steps = []
    G["guard_idle"] = None
    rec = Recorder()
    broker = tmp / "desk.broker.json"
    broker.write_text(json.dumps({"broker": "kite", "credentials": {"token": "t"}}), encoding="utf-8")
    moving = SyntheticFeed(spot=24000, vix=13, expiries=exp, move_spot=True, seed=21, cfg=cfg)
    guard = eg.ExitGuard(db, cfg, feed_factory=lambda *x, **k: GuardFeed(moving), broker_path=broker, notifier=rec)
    G["guard_idle"] = clean(guard.run_once(day0))          # no book yet
    first_book = lab.guard_book()
    eg.publish_book(conn, first_book, day0)
    G["guard_closed"] = clean(guard.run_once(at(2026, 12, 9, 18, 0)))
    G["guard_holiday"] = clean(guard.run_once(at(2026, 12, 12, 11, 0)))
    for k in range(1, 25):
        now = day0 + timedelta(minutes=15 * k)
        CLOCK[0] = now
        out = guard.run_once(now)
        step = {"out": clean(out), "pending": clean(eg.pending_exits(conn)), "sent": len(rec.sent)}
        if k == 14:
            eg.beat(conn, eg.DESK, "running", None, now)       # the desk comes up: no more alerts from the guard
        if k == 8:
            lab.set_position_levels(c, sl_gd=-500.0)            # a trader change: a new version for the guard
        if k % 4 == 0:                                         # the desk applies what the guard recorded
            applied = []
            for e in eg.pending_exits(conn):
                outcome = lab.apply_guard_exit(e)
                eg.mark_applied(conn, e["event_id"], outcome, now)
                applied.append([e["trade_id"], outcome])
            step["applied"] = applied
            eg.publish_book(conn, lab.guard_book(), now)
            step["lab"] = clean(lab.state())
        steps.append(step)
    G["guard_steps"] = steps
    G["guard_sent"] = rec.sent
    G["guard_rows"] = db_rows(conn)
    G["guard_watching"] = clean(eg.guard_watching(conn))
    G["guard_ids"] = [a, b, c]
    # no broker file: the desk keeps the exits
    other = tmp / "other.db"
    oconn = eg.connect(other)
    eg.publish_book(oconn, first_book, day0)
    g2 = eg.ExitGuard(other, cfg, feed_factory=lambda *x, **k: None, broker_path=tmp / "missing.json")
    G["guard_no_feed"] = clean(g2.run_once(at(2026, 12, 9, 11, 0)))
    G["guard_no_feed_rows"] = db_rows(oconn)
    guard.close()
    g2.close()


simulator_session()
simlab_scenarios()
harness_backtests()
exit_guard_steps()

out = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "rust" / "golden" / "data" / "sim.json"
out.write_text(json.dumps({"inputs": I, "golden": G}, allow_nan=False), encoding="utf-8")
print(f"wrote {out} ({out.stat().st_size // 1024} KiB)")
