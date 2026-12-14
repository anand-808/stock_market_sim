"""Golden data for the app crate: the Python desk (optionselling/webui.py DeskState + handle_request) driven
in-process through a scripted session that mirrors real use, on the seeded synthetic market, a frozen and
script-controlled clock (now_local, time.time, time.monotonic, datetime.now in the desk's modules), a fresh
temporary database seeded with the shipped history, and a fake broker (no network). Every request's method,
path, body and clock offset is recorded with the answer's status and JSON.

The Rust test (crates/app/tests/golden_app.rs) replays the same script against the Rust desk with the same
seed and clock and compares the answers.

Run from the repo root: python3 -I rust/golden/gen_app.py [out.json]
"""
import json
import logging
import math
import os
import sys
import tempfile
import time as _real_time
import types
from datetime import date, datetime, timedelta, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))

TMP = tempfile.mkdtemp(prefix="gen_app_")
os.environ["OPTIONSELLING_SECRETS_DIR"] = str(Path(TMP) / "secrets")   # no broker files of the real user

from optionselling import webui  # noqa: E402
from optionselling import clock as _clock  # noqa: E402
from optionselling.config import DEFAULT  # noqa: E402
from optionselling.model import ChainFrame  # noqa: E402
from optionselling.feeds import BrokerFeed, SyntheticFeed  # noqa: E402

logging.disable(logging.CRITICAL)

# ---------------------------------------------------------------------------------------------- frozen clock
IST = timezone(timedelta(hours=5, minutes=30))
BASE = datetime(2026, 12, 14, 10, 0, 0, tzinfo=IST)      # a Monday, mid-session
WALL0 = BASE.timestamp()
MONO0 = 1000.0
T = {"s": 0.0}          # seconds since BASE; the script moves it


def fake_now_local(cfg=DEFAULT):
    return (BASE + timedelta(seconds=T["s"])).astimezone(_clock.market_zone(cfg))


class FakeTime(types.ModuleType):
    """The time module with time() and monotonic() following the script's clock."""

    def __init__(self):
        super().__init__("time")

    def __getattr__(self, name):
        return getattr(_real_time, name)

    @staticmethod
    def time():
        return WALL0 + T["s"]

    @staticmethod
    def monotonic():
        return MONO0 + T["s"]


class FakeDateTime(datetime):
    @classmethod
    def now(cls, tz=None):
        moment = BASE + timedelta(seconds=T["s"])
        return moment.astimezone(tz) if tz is not None else moment.astimezone(IST).replace(tzinfo=None)


FAKE_TIME = FakeTime()


def freeze():
    import optionselling
    pkg = Path(optionselling.__file__).parent
    for f in sorted(pkg.glob("*.py")):
        __import__(f"optionselling.{f.stem}")
    real_now_local = _clock.now_local
    for name, mod in list(sys.modules.items()):
        if not name.startswith("optionselling"):
            continue
        for attr, value in list(vars(mod).items()):
            if value is _real_time:
                setattr(mod, attr, FAKE_TIME)
            elif value is real_now_local:
                setattr(mod, attr, fake_now_local)
            elif value is _real_time.time:
                setattr(mod, attr, FakeTime.time)
            elif value is _real_time.monotonic:
                setattr(mod, attr, FakeTime.monotonic)
    _clock.now_local = fake_now_local
    # datetime.now() (naive local time) where the desk stamps things with it
    for name in ("desk_merge", "notify", "opening", "opening_auto", "session_store"):
        mod = sys.modules[f"optionselling.{name}"]
        if getattr(mod, "datetime", None) is datetime:
            mod.datetime = FakeDateTime


freeze()


# ---------------------------------------------------------------------------------------------- fake broker
class FakeBroker(BrokerFeed):
    """A broker that serves a seeded synthetic chain and a fixed instrument list; never touches the network."""
    name = "fake"

    def __init__(self, seed=21):
        self.feed = SyntheticFeed(seed=seed, move_spot=True, expiry_base=BASE.date())

    def fetch_frame(self, now):
        return self.feed.fetch_frame(now)

    def supports_live_stream(self):
        return False

    def status(self):
        return {"broker": "fake", "connected": True}

    def token_status(self):
        return "active"

    def search_instruments(self, query, limit=25):
        rows = [{"code": f"NSE_{i}", "symbol": f"STOCK{i}", "name": f"Stock number {i}", "segment": "EQ",
                 "exchange": "NSE"} for i in range(12)]
        q = query.lower()
        return [r for r in rows if q in r["symbol"].lower() or q in r["name"].lower()][:limit]

    def fetch_quote(self, instrument):
        code = instrument if isinstance(instrument, str) else str(instrument.get("ws_code") or instrument.get("code"))
        return {"code": code, "ws_code": code, "ltp": 101.25, "open": 100.0, "high": 102.5, "low": 99.5, "close": 100.5,
                "volume": 12345}

    def close(self):
        pass


def fake_factory(broker, credentials=None, cfg=DEFAULT, **kw):
    if not (credentials or {}).get("token"):
        raise webui.BrokerConfigError("no token")       # nothing restored at startup
    return FakeBroker()


# ---------------------------------------------------------------------------------------------- recording
RECORDS = []


def jsonable_or_flag(payload):
    try:
        return json.loads(json.dumps(payload, allow_nan=False))
    except ValueError:
        return {"__nonfinite__": True}


def trim(v):
    """Long numeric lists become {"__n": len, "__s": every step-th value and the last} (the Rust test trims its
    answer the same way), to keep the file small."""
    if isinstance(v, list):
        if len(v) > 24 and all(isinstance(x, (int, float)) and not isinstance(x, bool) or x is None for x in v):
            step = max(1, len(v) // 12)
            return {"__n": len(v), "__s": v[::step] + [v[-1]]}
        return [trim(x) for x in v]
    if isinstance(v, dict):
        return {k: trim(x) for k, x in v.items()}
    return v


def thin(resp, k):
    """A market view cut down for the file (the Rust test cuts its answer the same way): of the strategy cards
    every 10th, of the templates every 16th and of the chain rows every 3rd, starting at an offset that moves
    with the record number k so that the session covers them all; then trim()."""
    if isinstance(resp, dict):
        resp = dict(resp)
        for key, every in (("strategies", 10), ("templates", 16), ("chain", 3)):
            if isinstance(resp.get(key), list):
                resp[key] = [x for i, x in enumerate(resp[key]) if (i + k) % every == 0]
    return trim(resp)


def call(state, method, path, body=None, *, at=None, note="", full=False, exclude=None, body_override=None,
         loose=None):
    """One request through handle_request. body_override: the body actually sent (the record keeps `body` and is
    marked so the Rust test sends its own equivalent, e.g. its own export to import)."""
    if at is not None:
        T["s"] = float(at)
    sent = body_override() if body_override is not None else body
    raw = b"" if sent is None else json.dumps(sent).encode("utf-8")
    status, payload = webui.handle_request(state, method, path, raw)
    resp = jsonable_or_flag(payload)
    rec = {"note": note, "t": T["s"], "method": method, "path": path, "body": body, "status": int(status),
           "resp": resp if full else thin(resp, len(RECORDS))}
    if not full:
        rec["trim"] = True
    if exclude:
        rec["exclude"] = exclude
    if body_override is not None:
        rec["use_export"] = True
    if loose:
        rec["loose"] = loose
    RECORDS.append(rec)
    return resp


def tick(state, *, at=None, note="background tick"):
    if at is not None:
        T["s"] = float(at)
    stepped = state.background_tick()
    RECORDS.append({"note": note, "t": T["s"], "method": "TICK", "path": "", "body": None, "status": 200,
                    "resp": {"stepped": stepped}})


def snap(state, *, at=None, note="stream snapshot"):
    if at is not None:
        T["s"] = float(at)
    RECORDS.append({"note": note, "t": T["s"], "method": "SNAP", "path": "", "body": None, "status": 200,
                    "resp": jsonable_or_flag(state.stream_snapshot())})


def view_body(action="none", *, settings=None, templates=None, custom=None, after_days=1, risk_limits=None,
              edge_window=1, holding="intraday", strategy="short_straddle", rank=False, suggest=False,
              generator=None, chain_expiry=None, mode="synthetic", seed=7, market=None, extra=None):
    """The body app.js requestBody(action) sends."""
    body = {"settings": settings or {}, "templates": templates or {}, "custom": custom, "after_days": after_days,
            "risk_limits": risk_limits or {}, "edge_window_days": edge_window,
            "carry_sessions": 3 if holding == "swing" else 1,
            "evaluate": {"key": strategy, "holding": holding}, "picker": {"rank": rank, "suggest": suggest},
            "generator": dict(generator or {"show": False}), "chain_expiry": chain_expiry}
    if mode == "synthetic":
        body["source"] = {"mode": "synthetic", "action": action}
        if action == "reset":
            body["source"]["seed"] = seed
            body["source"]["market"] = dict(market or {})
        elif action == "adjust":
            body["source"]["market"] = dict(market or {})
    elif mode == "live":
        body["source"] = {"mode": "live", "action": action}
    else:
        body["source"] = {"mode": "stored", "at": market}
    body.update(extra or {})
    return body


def main(out_path):
    db_path = str(Path(TMP) / "desk.db")
    state = webui.DeskState(DEFAULT, db_path, 7, feed_factory=fake_factory)
    state.set_notifier(None)
    state.background = True            # serve() runs the background runner
    state.history_auto = False         # no automatic downloads in a test
    from optionselling.telemetry import TelemetryStore
    from optionselling.trained import seed_daily_bars, seed_events_and_cues
    store = TelemetryStore(state.db_path, DEFAULT)
    try:
        seed_daily_bars(store)
        seed_events_and_cues(store)
    finally:
        store.close()

    script(state)
    state.close()
    text = json.dumps({"base": BASE.isoformat(), "wall0": WALL0, "mono0": MONO0, "seed": 7, "records": RECORDS},
                      separators=(",", ":"))
    Path(out_path).write_text(text.replace(TMP, "<tmp>"))    # the temporary folder's name is not the Rust one
    sizes = sorted(((len(json.dumps(r["resp"])), i, r["method"], r["path"]) for i, r in enumerate(RECORDS)),
                   reverse=True)[:8]
    print(f"wrote {out_path}: {len(RECORDS)} records, {Path(out_path).stat().st_size / 1e6:.2f} MB; biggest {sizes}")


# A GJR-GARCH fit on a new practice history (Nelder-Mead on a likelihood summed from np.log): numpy's SIMD log
# differs from the C library's in the last bit for a few inputs (and from machine to machine), which moves the
# optimiser's path by about 1e-8 relative. The Rust test compares these parts of such records at rtol 1e-6.
GJR_FIT = [".volatility", ".picks.selling.situation", ".picks.buying.situation", ".evaluation", ".carry"]


def basket_from(view, key, units=1):
    """The basket app.js builds from a strategy card (addLegsToBasket)."""
    s = next(x for x in view["strategies"] if x["key"] == key)
    return [{"kind": c["kind"], "side": c["side"], "strike": float(c["strike"]), "expiry": c["expiry"],
             "units": int(c.get("units") or 1) * units, "entry": c["entry"] if isinstance(c.get("entry"), (int, float)) else 0,
             "entry_iv": c.get("entry_iv")} for c in s["legs"]], s["title"], next(
        t for t in view["templates"] if t["key"] == key)["exit"]


def script(state):
    t = 0.0

    def at(dt):
        nonlocal t
        t += dt
        return t

    # ---- startup and the practice market -----------------------------------------------------------------
    call(state, "GET", "/data/health", note="startup health", full=True)
    call(state, "GET", "/data/autorun", note="autorun status", full=True)
    call(state, "GET", "/data/broker", note="broker status (none)", full=True)
    call(state, "GET", "/data/groww", note="groww status (none)", full=True)
    call(state, "GET", "/data/notify", note="notify status (none)", full=True)
    call(state, "GET", "/data/synthetic", note="synthetic view")
    v0 = call(state, "POST", "/data/view", view_body("none"), at=at(1), note="first view", full=True)
    for i in range(3):
        call(state, "POST", "/data/view", view_body("step"), at=at(4), note=f"step {i}")
    call(state, "POST", "/data/view", view_body("none", settings={"unit_multiple": 65, "fee_per_order": 25,
                                                               "carry_rate": 0.07, "slippage_points": 0.5},
                                               after_days=3, edge_window=2), at=at(2), note="settings changed")
    # an edited template (units and exit rules), the way the strategy editor sends it
    tpl = next(x for x in v0["templates"] if x["key"] == "short_strangle")
    edited = dict(tpl, exit={"sl_multiple": 0.8, "target_fraction": 0.4, "time_exit_minutes": 45}, units=2)
    call(state, "POST", "/data/view", view_body("none", templates={"short_strangle": edited},
                                               strategy="short_strangle"), at=at(2), note="edited template")
    tpl_ic = next(x for x in v0["templates"] if x["key"] == "iron_condor")
    call(state, "POST", "/data/view", view_body("step", templates={"short_strangle": edited, "iron_condor": dict(tpl_ic, units=3)},
                                               strategy="iron_condor"), at=at(4), note="two edited templates, step")
    # a custom build (defaultCustom) on the selling side and on the buying side
    c = v0["central_strike"]
    custom_sell = {"legs": [{"kind": "U", "side": "inverse", "strike": c, "units": 1, "entry": ""},
                            {"kind": "L", "side": "inverse", "strike": c, "units": 1, "entry": ""}],
                   "exit": {"sl_multiple": 0.5, "target_fraction": 0.5, "time_exit_minutes": 30}}
    call(state, "POST", "/data/view", view_body("none", custom=custom_sell, strategy="custom"), at=at(2),
         note="custom selling build")
    custom_buy = {"legs": [{"kind": "U", "side": "direct", "strike": c + 100, "units": 2, "entry": ""},
                           {"kind": "L", "side": "direct", "strike": c - 100, "units": 1, "entry": 55.5}],
                  "exit": {"sl_multiple": 0.4, "target_fraction": 0.6, "time_exit_minutes": 20}}
    call(state, "POST", "/data/view", view_body("none", custom=custom_buy, strategy="custom", holding="swing"),
         at=at(2), note="custom buying build, swing")
    # buyer side strategies
    call(state, "POST", "/data/view", view_body("none", strategy="long_straddle", holding="swing"), at=at(2),
         note="buyer, swing")
    call(state, "POST", "/data/view", view_body("step", strategy="long_call", holding="positional"), at=at(4),
         note="buyer, positional, step")
    # picker, suggestions, generator proposals, second expiry, risk limits
    call(state, "POST", "/data/view", view_body("none", rank=True, suggest=True), at=at(2), note="picker rank and suggest",
         full=True)
    call(state, "POST", "/data/view", view_body("none", generator={"show": True, "sizing": "fixed", "max_open": 3,
                                                                    "daily_loss_limit": 20000}),
         at=at(2), note="generator shown with limits")
    exps = v0.get("chain_expiries") or v0.get("expiries") or []
    if len(exps) > 1:
        call(state, "POST", "/data/view", view_body("none", chain_expiry=exps[1]), at=at(2), note="second expiry chain")
    call(state, "POST", "/data/view", view_body("none", risk_limits={"capital": 500000, "daily_loss_limit": 15000,
                                                                      "risk_per_trade_pct": 0.02}),
         at=at(2), note="risk limits")
    # market inputs: adjust in place, then a reset with a new seed and back
    call(state, "POST", "/data/view", view_body("adjust", market={"vix": 16.5}), at=at(2), note="adjust vix")
    call(state, "POST", "/data/view", view_body("adjust", market={"spot": 24150, "slope": -0.8}), at=at(2),
         note="adjust spot and slope")
    m = dict(v0["market"])
    call(state, "POST", "/data/view", view_body("reset", seed=11, market=dict(m, vix=14.0)), at=at(2),
         note="reset seed 11", loose=GJR_FIT)
    for i in range(2):
        call(state, "POST", "/data/view", view_body("step"), at=at(4), note=f"seed 11 step {i}", loose=GJR_FIT)
    call(state, "POST", "/data/view", view_body("reset", seed=7, market=m), at=at(2), note="reset seed 7")

    # ---- paper trades on the practice market --------------------------------------------------------------
    call(state, "POST", "/data/view", view_body("none", extra={"exit_manager": {"on": True, "wall_break": "exit",
                                                                                  "event_action": "tighten"}}),
         at=at(2), note="exit manager on")
    call(state, "POST", "/data/view", view_body("none", extra={"simulator": {"action": "place", "key": "short_straddle",
                                                                               "units": 1, "holding": "intraday"}}),
         at=at(2), note="place short straddle", full=True)
    call(state, "POST", "/data/view", view_body("none", strategy="long_strangle", holding="swing",
                                               extra={"simulator": {"action": "place", "key": "long_strangle",
                                                                    "units": 1, "holding": "swing"}}),
         at=at(2), note="place long strangle swing")
    call(state, "POST", "/data/view", view_body("none", custom=custom_sell, strategy="custom",
                                               extra={"simulator": {"action": "place", "key": "custom", "units": 1,
                                                                    "holding": "intraday"}}),
         at=at(2), note="place custom")
    call(state, "POST", "/data/view", view_body("none", strategy="iron_condor",
                                               extra={"simulator": {"action": "place", "key": "no_such", "units": 1}}),
         at=at(2), note="place unknown strategy (400)")
    call(state, "POST", "/data/view", view_body("none", holding="swing",
                                               extra={"simulator": {"action": "place_carry", "sessions": 3}}),
         at=at(2), note="place carry")
    call(state, "POST", "/data/view", view_body("none", extra={"news": {"headline": "RBI unexpectedly hikes repo rate by 50 bps",
                                                                          "importance": "auto"}}),
         at=at(2), note="major headline")
    call(state, "POST", "/data/view", view_body("none", extra={"news": {"headline": "Monsoon forecast normal", "importance": 2}}),
         at=at(2), note="minor headline")
    for i in range(6):
        call(state, "POST", "/data/view", view_body("step"), at=at(4), note=f"marking step {i}")
    v = call(state, "POST", "/data/view", view_body("none", generator={"show": True}), at=at(2), note="book after steps")
    open_ids = [p["trade_id"] for p in (v["simulator"] or {}).get("positions", []) if p.get("status") == "open"]
    if open_ids:
        call(state, "POST", "/data/view", view_body("none", extra={"simulator": {"action": "exit", "trade_id": open_ids[0]}}),
             at=at(2), note="exit one trade")
    for action in ("generator_stage", "generator_place", "generator_shutdown", "generator_resume"):
        spec = {"action": action}
        if action == "generator_stage":
            spec["stage"] = "paper"
        call(state, "POST", "/data/view", view_body("none", generator={"show": True}, extra={"simulator": spec}),
             at=at(2), note=action)
    call(state, "POST", "/data/view", view_body("none", extra={"simulator": {"action": "generator_stage", "stage": "proposals"}}),
         at=at(2), note="generator back to stage A")
    call(state, "POST", "/data/view", view_body("none", extra={"simulator": {"action": "apply_overnight"}}), at=at(2),
         note="apply overnight")
    call(state, "POST", "/data/view", view_body("none", extra={"simulator": {"action": "exit_all"}}), at=at(2),
         note="exit all")
    call(state, "POST", "/data/view", view_body("none", extra={"exit_manager": {"on": False}}), at=at(2),
         note="exit manager off")
    call(state, "GET", "/data/trades", at=at(1), note="trade history", full=True)
    call(state, "GET", "/data/trades?limit=2", at=at(1), note="trade history, 2", full=True)

    # ---- server auto step and background beats --------------------------------------------------------------
    call(state, "POST", "/data/autorun", {"on": True, "pace": "fast"}, at=at(1), note="autorun on", full=True)
    for i in range(4):
        tick(state, at=at(2), note=f"tick {i} (half an interval)")
        tick(state, at=at(2.5), note=f"tick {i} (due)")
    call(state, "POST", "/data/view", view_body("none", extra={"simulator": {"action": "place", "key": "short_strangle",
                                                                               "units": 1, "holding": "intraday"}}),
         at=at(1), note="place while auto stepping")
    for i in range(3):
        tick(state, at=at(4.5), note=f"tick with a trade {i}")
    call(state, "GET", "/data/autorun?since=0", at=at(1), note="autorun events since 0", full=True)
    call(state, "GET", "/data/autorun?since=3", at=at(1), note="autorun events since 3", full=True)
    call(state, "POST", "/data/autorun", {"pace": "realtime"}, at=at(1), note="autorun realtime")
    tick(state, at=at(5), note="tick, realtime not due")
    call(state, "POST", "/data/autorun", {"pace": "warp"}, at=at(1), note="bad pace (400)")
    call(state, "POST", "/data/autorun", {"on": False}, at=at(1), note="autorun off", full=True)
    tick(state, at=at(10), note="tick, off")
    call(state, "POST", "/data/view", view_body("none"), at=at(1), note="view after auto steps")
    snap(state, at=at(1), note="stream snapshot")

    # ---- SimLab ---------------------------------------------------------------------------------------------
    call(state, "GET", "/data/simlab", at=at(1), note="simlab state", full=True)
    call(state, "GET", "/data/simlab?source_mode=synthetic", at=at(1), note="simlab state synthetic")
    call(state, "GET", "/data/indices?for=simlab", at=at(1), note="simlab index strip", full=True)
    call(state, "GET", "/data/indices?for=market", at=at(1), note="index strip for market (400)", full=True)
    vv = call(state, "POST", "/data/view", view_body("none"), at=at(1), note="view for the basket")
    legs, title, rules = basket_from(vv, "short_straddle")
    mult = vv["settings"]["unit_multiple"]
    call(state, "POST", "/data/simlab", {"action": "preview_basket", "legs": legs, "unit_multiple": mult,
                                         "sl_multiple": rules["sl_multiple"], "target_fraction": rules["target_fraction"],
                                         "source_mode": "synthetic"}, at=at(1), note="preview basket", full=True)
    call(state, "POST", "/data/simlab", {"action": "preview_basket", "legs": [], "source_mode": "synthetic"},
         at=at(1), note="preview empty basket", full=True)
    st = call(state, "POST", "/data/simlab", {"action": "execute", "title": title, "legs": legs, "source_mode": "synthetic",
                                              "unit_multiple": mult, "live_mode": False, "sl_gd": None, "target_gd": None,
                                              "sl_multiple": rules["sl_multiple"],
                                              "target_fraction": rules["target_fraction"], "trailing_sl": True},
              at=at(1), note="execute straddle basket", full=True)
    legs2, title2, rules2 = basket_from(vv, "iron_condor")
    st = call(state, "POST", "/data/simlab", {"action": "execute", "title": title2, "legs": legs2, "source_mode": "synthetic",
                                              "unit_multiple": mult, "live_mode": False, "sl_gd": -4000, "target_gd": 2500,
                                              "sl_multiple": rules2["sl_multiple"],
                                              "target_fraction": rules2["target_fraction"], "trailing_sl": False},
              at=at(1), note="execute iron condor with own levels")
    ids = [p["trade_id"] for p in st["positions"]]
    spot = st.get("sim_spot") or vv["spot"]
    call(state, "POST", "/data/simlab", {"action": "set_market", "spot": spot + 60}, at=at(1), note="market up 60")
    call(state, "POST", "/data/simlab", {"action": "set_market", "spot": spot - 40, "vix": 12.0}, at=at(1),
         note="market down, vix down")
    call(state, "POST", "/data/simlab", {"action": "set_market", "days_forward": 0.5}, at=at(1), note="half a day on")
    if ids:
        call(state, "POST", "/data/simlab", {"action": "set_levels", "trade_id": ids[0], "trailing_sl": False}, at=at(1),
             note="trailing off")
        call(state, "POST", "/data/simlab", {"action": "set_levels", "trade_id": ids[0], "sl_gd": -3000.0,
                                             "target_gd": 1500.0, "trailing_sl": True}, at=at(1), note="set levels")
    st = call(state, "POST", "/data/simlab", {"action": "set_market", "spot": spot + 400}, at=at(1),
              note="big move: SL hits", full=True)
    call(state, "POST", "/data/simlab", {"action": "undo_exit"}, at=at(1), note="undo last exit")
    call(state, "POST", "/data/simlab", {"action": "set_auto_exit", "auto_exit": False}, at=at(1), note="auto exit off")
    call(state, "POST", "/data/simlab", {"action": "set_market", "spot": spot - 300}, at=at(1), note="move with auto exit off")
    st = call(state, "POST", "/data/simlab", {"action": "set_auto_exit", "auto_exit": True}, at=at(1), note="auto exit on")
    if ids:
        pos = next(p for p in st["positions"] if p["trade_id"] == ids[-1])
        leg_id = pos["legs"][0]["leg_id"]
        call(state, "POST", "/data/simlab", {"action": "reopen_position", "trade_id": ids[-1]}, at=at(1),
             note="reopen position")
        call(state, "POST", "/data/simlab", {"action": "exit_leg", "trade_id": ids[-1], "leg_id": leg_id}, at=at(1),
             note="exit one leg")
        call(state, "POST", "/data/simlab", {"action": "reopen_leg", "trade_id": ids[-1], "leg_id": leg_id}, at=at(1),
             note="reopen the leg")
        call(state, "POST", "/data/simlab", {"action": "exit_position", "trade_id": ids[-1]}, at=at(1), note="exit position")
    call(state, "POST", "/data/simlab", {"action": "exit_all"}, at=at(1), note="exit all")
    call(state, "POST", "/data/simlab", {"action": "undo_all_exits"}, at=at(1), note="undo all exits", full=True)
    call(state, "POST", "/data/simlab", {"action": "reset_market"}, at=at(1), note="reset market")
    legs3, title3, rules3 = basket_from(vv, "bull_put_spread")
    st = call(state, "POST", "/data/simlab", {"action": "place_gtt", "title": "GTT " + title3, "trigger_type": "spot_above",
                                              "trigger_value": spot + 100, "legs": legs3, "sl_gd": None, "target_gd": 800,
                                              "trailing_sl": True, "unit_multiple": mult}, at=at(1), note="place GTT",
              full=True)
    st = call(state, "POST", "/data/simlab", {"action": "place_gtt", "title": "GTT below", "trigger_type": "spot_below",
                                              "trigger_value": spot - 500, "legs": legs3[:1], "sl_gd": -1000,
                                              "target_gd": None, "trailing_sl": False, "unit_multiple": mult},
              at=at(1), note="place second GTT")
    gtts = [g["gtt_id"] for g in st.get("gtts", [])]
    if gtts:
        call(state, "POST", "/data/simlab", {"action": "cancel_gtt", "gtt_id": gtts[-1]}, at=at(1), note="cancel GTT")
        call(state, "POST", "/data/simlab", {"action": "rearm_gtt", "gtt_id": gtts[-1]}, at=at(1), note="re-arm GTT")
    st = call(state, "POST", "/data/simlab", {"action": "set_market", "spot": spot + 150}, at=at(1),
              note="GTT triggers", full=True)
    if ids:
        call(state, "POST", "/data/simlab", {"action": "remove_position", "trade_id": ids[0]}, at=at(1),
             note="remove a position")
    call(state, "POST", "/data/simlab", {"action": "remove_position", "trade_id": "NOPE"}, at=at(1),
         note="remove unknown position")
    call(state, "POST", "/data/simlab", {"action": "warp"}, at=at(1), note="unknown simlab action (400)", full=True)
    call(state, "POST", "/data/simlab", {"action": "seed", "source_mode": "synthetic"}, at=at(1), note="reseed")
    call(state, "GET", "/data/models", at=at(1), note="models page with simlab positions", full=True)
    call(state, "POST", "/data/simlab", {"action": "clear"}, at=at(1), note="clear simlab", full=True)

    # ---- search, quotes, watchlist on the practice market ---------------------------------------------------
    call(state, "GET", "/data/search?q=nifty", at=at(1), note="search nifty (synthetic)", full=True)
    call(state, "GET", "/data/search?q=24000%20CE&limit=5", at=at(1), note="search strike", full=True)
    call(state, "GET", "/data/search?q=", at=at(1), note="empty search", full=True)
    res = call(state, "GET", "/data/search?q=PE&limit=3", at=at(1), note="search PE", full=True)
    call(state, "GET", "/data/quote?code=SIM:SPOT", at=at(1), note="synthetic spot quote", full=True)
    if res.get("results"):
        call(state, "GET", "/data/quote?code=" + res["results"][0]["ws_code"], at=at(1), note="synthetic option quote",
             full=True)
        call(state, "POST", "/data/watch", {"action": "add", "instrument": res["results"][0]}, at=at(1),
             note="watch an option", full=True)
    call(state, "POST", "/data/watch", {"action": "add", "instrument": "SIM:SPOT"}, at=at(1), note="watch spot", full=True)
    call(state, "POST", "/data/view", view_body("step"), at=at(4), note="step with a watchlist")
    snap(state, at=at(1), note="stream snapshot with a watchlist")
    call(state, "POST", "/data/watch", {"action": "refresh"}, at=at(1), note="refresh watchlist", full=True)
    call(state, "POST", "/data/watch", {"action": "remove", "ws_code": "SIM:SPOT"}, at=at(1), note="unwatch", full=True)
    call(state, "GET", "/data/quote?code=NSE_1", at=at(1), note="quote without broker (400)", full=True)

    # ---- pages ----------------------------------------------------------------------------------------------
    call(state, "GET", "/data/models", at=at(1), note="models page", full=True)
    call(state, "GET", "/data/track_record", at=at(1), note="track record page", full=True)
    call(state, "GET", "/data/footprint", at=at(1), note="footprint demo", full=True)
    call(state, "GET", "/data/footprint?tf=15&count=6&ratio=2.5&row=5", at=at(1), note="footprint options", full=True)
    # "live": the profile simulators (algo_live) are not in the Rust desk yet (part 2 of the cloud-server update);
    # it gives {"sims": [], "status": ...} until then, so the key is left out of these comparisons.
    nolive = ["live"]
    call(state, "GET", "/data/algo", at=at(1), note="algo page", full=True, exclude=nolive)
    call(state, "POST", "/data/algo", {"action": "limits", "limits": {"max_lots": 2, "max_intraday_open": 2}}, at=at(1),
         note="algo limits", full=True, exclude=nolive)
    call(state, "POST", "/data/algo", {"action": "enable", "on": True}, at=at(1), note="algo on", full=True,
         exclude=nolive)
    call(state, "POST", "/data/algo", {"action": "approve", "on": True}, at=at(1), note="algo approve", full=True,
         exclude=nolive)
    call(state, "GET", "/data/algo/report?sim=zz9", note="algo report of an unknown book (400)", full=True)
    call(state, "POST", "/data/algo", {"action": "nope"}, at=at(1), note="algo unknown action (400)", full=True)
    call(state, "GET", "/data/opening", at=at(1), note="opening runs", full=True)
    call(state, "POST", "/data/opening", {"action": "case"}, at=at(1), note="opening worked example", full=True)
    call(state, "POST", "/data/opening", {"action": "inputs"}, at=at(1), note="opening inputs", full=True)
    pred = call(state, "POST", "/data/opening", {"action": "predict", "fut_preopen": 24080, "fut_close": 24010,
                                                 "vix_now": 13.4}, at=at(1), note="opening predict", full=True)
    if isinstance(pred, dict) and pred.get("batch_id") is not None:
        call(state, "POST", "/data/opening", {"action": "batch", "batch_id": pred["batch_id"]}, at=at(1),
             note="opening batch", full=True)
    call(state, "POST", "/data/opening", {"action": "errors"}, at=at(1), note="opening errors", full=True)
    call(state, "GET", "/data/opening", at=at(1), note="opening runs after predict", full=True)
    call(state, "GET", "/data/chart?days=3", at=at(1), note="chart data", full=True)
    call(state, "POST", "/data/notify", {"action": "test"}, at=at(1), note="notify without telegram (400)", full=True)

    # ---- History: demo days, captures, coverage, a stored moment ---------------------------------------------
    call(state, "GET", "/data/captures", at=at(1), note="captures (none)", full=True)
    call(state, "GET", "/data/coverage", at=at(1), note="coverage (none)", full=True)
    call(state, "GET", "/data/stored", at=at(1), note="stored view (empty)", full=True)
    call(state, "POST", "/data/fill-demo?days=2", at=at(1), note="fill demo days", full=True)
    caps = call(state, "GET", "/data/captures", at=at(1), note="captures", full=True)
    call(state, "GET", "/data/coverage", at=at(1), note="coverage", full=True)
    if caps.get("days"):
        call(state, "GET", "/data/captures?day=" + caps["days"][0], at=at(1), note="captures of the first day",
             full=True)
        call(state, "GET", f"/data/coverage?start={caps['days'][0]}&end={caps['days'][-1]}", at=at(1),
             note="coverage range", full=True)
    stamps = [c["ts"] for c in caps.get("captures", [])]
    if stamps:
        mid = stamps[len(stamps) // 2]
        call(state, "GET", "/data/stored?at=" + mid.replace("+", "%2B"), at=at(1), note="stored view at a capture")
        call(state, "POST", "/data/view", view_body(mode="stored", market=stamps[3]), at=at(1),
             note="history tab view")
        call(state, "POST", "/data/view", view_body(mode="stored", market=stamps[-1], rank=True, strategy="iron_condor"),
             at=at(1), note="history tab view, last capture, ranked")
    call(state, "GET", "/data/stored", at=at(1), note="stored view, latest")
    if caps.get("days"):
        call(state, "POST", "/data/history", {"action": "keep", "day": caps["days"][0]}, at=at(1), note="keep a day",
             full=True)
        call(state, "POST", "/data/history", {"action": "unkeep", "day": caps["days"][0]}, at=at(1),
             note="unkeep a day")
        call(state, "POST", "/data/history", {"action": "delete", "day": caps["days"][-1]}, at=at(1),
             note="delete a day", full=True)
    call(state, "POST", "/data/history", {"action": "keep"}, at=at(1), note="history without day (400)", full=True)
    call(state, "GET", "/data/chart?days=5", at=at(1), note="chart data after demo days", full=True)

    # ---- export, then import into the same desk ---------------------------------------------------------------
    call(state, "GET", "/data/export?source=phone", at=at(1), note="export", full=True)
    rec = call(state, "POST", "/data/import", {"bundle": "<the export above>", "prefix": "P-"}, at=at(1),
               note="import own export", full=True, body_override=lambda: {"bundle": webui.export_bundle(state, "phone"),
                                                                           "prefix": "P-"})
    call(state, "GET", "/data/trades", at=at(1), note="trades after import", full=True)
    call(state, "POST", "/data/import", {"format": "something else"}, at=at(1), note="import a bad file (400)", full=True)

    # ---- the fake broker: live market, search, quotes, SimLab on live prices -------------------------------------
    call(state, "POST", "/data/broker", {"action": "connect", "broker": "indstocks", "credentials": {"token": ""}},
         at=at(1), note="connect without token (400)", full=True)
    call(state, "POST", "/data/broker", {"action": "connect", "broker": "nosuch", "credentials": {"token": "x"}},
         at=at(1), note="unknown broker (400)", full=True)
    call(state, "POST", "/data/broker", {"action": "connect", "broker": "indstocks", "credentials": {"token": "tok-123"},
                                         "verify": True}, at=at(1), note="connect fake broker", full=True)
    call(state, "GET", "/data/health", at=at(1), note="health with a broker", full=True)
    call(state, "GET", "/data/search?q=stock&limit=4", at=at(1), note="broker search", full=True)
    call(state, "GET", "/data/quote?code=NSE_3", at=at(1), note="broker quote", full=True)
    call(state, "POST", "/data/watch", {"action": "add", "instrument": "NSE_5"}, at=at(1), note="watch a stock", full=True)
    lv = call(state, "POST", "/data/view", view_body("none", mode="live"), at=at(1), note="live view", full=True)
    call(state, "POST", "/data/view", view_body("refresh", mode="live", rank=True), at=at(20), note="live refresh, ranked")
    call(state, "POST", "/data/view", view_body("none", mode="live", strategy="long_straddle", holding="swing"),
         at=at(5), note="live view, cached chain, buyer")
    call(state, "POST", "/data/view", view_body("step", mode="live"), at=at(1), note="live view bad action (400)",
         full=True)
    snap(state, at=at(1), note="stream snapshot with a broker")
    call(state, "GET", "/data/indices?for=simlab", at=at(1), note="simlab index strip with a broker", full=True)
    st = call(state, "POST", "/data/simlab", {"action": "set_live_mode", "live_mode": True}, at=at(1),
              note="simlab live mode on", full=True)
    if isinstance(lv, dict) and lv.get("strategies"):
        legs4, title4, rules4 = basket_from(lv, "short_strangle")
        call(state, "POST", "/data/simlab", {"action": "execute", "title": title4, "legs": legs4, "source_mode": "live",
                                             "unit_multiple": mult, "live_mode": True, "sl_gd": None, "target_gd": None,
                                             "sl_multiple": rules4["sl_multiple"],
                                             "target_fraction": rules4["target_fraction"], "trailing_sl": True},
             at=at(1), note="execute on live prices", full=True)
    for i in range(3):
        tick(state, at=at(16), note=f"tick, simlab live check {i}")
    call(state, "GET", "/data/simlab", at=at(1), note="simlab state live")
    call(state, "GET", "/data/autorun?since=0", at=at(1), note="events after live checks", full=True)
    call(state, "GET", "/data/models", at=at(1), note="models page, live simlab", full=True)
    call(state, "POST", "/data/simlab", {"action": "set_live_mode", "live_mode": False}, at=at(1),
         note="simlab live mode off")
    call(state, "POST", "/data/broker", {"action": "disconnect"}, at=at(1), note="disconnect", full=True)
    call(state, "POST", "/data/simlab", {"action": "set_live_mode", "live_mode": True}, at=at(1),
         note="live mode without broker (400)", full=True)
    call(state, "POST", "/data/view", view_body("none", mode="live"), at=at(1), note="live view without broker", full=True)

    # ---- Groww without a trader, bad requests ------------------------------------------------------------------
    call(state, "POST", "/data/groww", {"action": "orders"}, at=at(1), note="groww without trader (400)", full=True)
    call(state, "GET", "/data/nothing", at=at(1), note="unknown path (404)", full=True)
    call(state, "POST", "/data/view", "not an object", at=at(1), note="view body not an object (400)", full=True)
    call(state, "POST", "/data/view", view_body("warp"), at=at(1), note="bad action (400)", full=True)
    call(state, "POST", "/data/view", view_body(mode="moon"), at=at(1), note="bad mode (400)", full=True)
    call(state, "POST", "/data/watch", {"action": "fly"}, at=at(1), note="bad watch action (400)", full=True)

    # ---- after the close: the server's own daily bar and the track record -------------------------------------
    close_t = (datetime(2026, 12, 14, 15, 52, tzinfo=IST) - BASE).total_seconds()
    tick(state, at=close_t, note="tick after the close")
    tick(state, at=close_t + 200, note="tick after the close, again")
    call(state, "GET", "/data/health", at=close_t + 201, note="health after the close", full=True)
    call(state, "GET", "/data/track_record", at=close_t + 202, note="track record after the close", full=True)
    call(state, "GET", "/data/autorun?since=0", at=close_t + 203, note="events at the end", full=True)
    call(state, "GET", "/data/synthetic?advance=1", at=close_t + 204, note="synthetic advance")
    call(state, "GET", "/data/synthetic?reset=1&seed=9", at=close_t + 205, note="synthetic reset seed 9", loose=GJR_FIT)


if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else str(ROOT / "rust" / "golden" / "data" / "app.json"))
