"""Golden data for the opening crate (opening, opening_auto, option_estimator, algo_auto).

Run from the repository root:  python3 -I python/golden/gen_opening.py [out.json]
Writes rust/golden/data/opening.json by default. Inputs made by other modules (SyntheticFeed frames, synthetic
minute bars, the starter rules' settings, the backtests' trades) are stored compactly under "inputs" so the Rust
tests read the same inputs; "golden" holds what the Python code made of them."""
import dataclasses
import json
import math
import sqlite3
import sys
import tempfile
import threading
from datetime import date, datetime, time, timedelta
from pathlib import Path
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "python"))
sys.path.insert(0, str(Path(__file__).resolve().parent))

import numpy as np  # noqa: E402
import pandas as pd  # noqa: E402

from optionselling import algo_auto as aa  # noqa: E402
from optionselling import npcore  # noqa: E402
from optionselling import opening as op  # noqa: E402
from optionselling import opening_auto as oa  # noqa: E402
from optionselling import option_estimator as oe  # noqa: E402
from optionselling.algo_risk import EventTime, RiskLimits  # noqa: E402
from optionselling.charges import Charges  # noqa: E402
from optionselling.clock import localize, market_zone  # noqa: E402
from optionselling.config import DEFAULT  # noqa: E402
from optionselling.feeds import SyntheticFeed  # noqa: E402
from optionselling.model import ChainFrame, Kind  # noqa: E402
from optionselling.telemetry import TelemetryStore  # noqa: E402
from optionselling.trained import history_bars  # noqa: E402

cfg = DEFAULT
Z = market_zone(cfg)
TMP = Path(tempfile.mkdtemp(prefix="gen_opening_"))


def clean(o):
    """JSON-ready copy: NaN and infinities become None, dataclasses dicts, dates ISO text."""
    if isinstance(o, bool) or o is None or isinstance(o, str):
        return o
    if isinstance(o, (int, np.integer)):
        return int(o)
    if isinstance(o, (float, np.floating)):
        x = float(o)
        return x if math.isfinite(x) else None
    if isinstance(o, np.bool_):
        return bool(o)
    if isinstance(o, Kind):
        return o.value
    if isinstance(o, (datetime, date, time)):
        return o.isoformat()
    if dataclasses.is_dataclass(o) and not isinstance(o, type):
        return {f.name: clean(getattr(o, f.name)) for f in dataclasses.fields(o)}
    if isinstance(o, dict):
        return {(k.isoformat() if isinstance(k, date) else k.value if isinstance(k, Kind) else str(k)): clean(v)
                for k, v in o.items()}
    if isinstance(o, np.ndarray):
        return [clean(x) for x in o.tolist()]
    if isinstance(o, (list, tuple, set, frozenset)):
        return [clean(x) for x in o]
    raise TypeError(type(o))


def compact_frame(f: ChainFrame) -> dict:
    expiries = sorted({r.expiry for r in f.rows})
    rows = [[expiries.index(r.expiry), r.strike, r.kind.value, r.ltp, r.bid, r.ask, r.bid_qty, r.ask_qty, r.volume, r.oi,
             r.iv] for r in f.rows]
    return clean({"ts": f.ts.isoformat(), "spot": f.spot, "futures": f.futures, "vix": f.vix, "source": f.source,
                  "expiries": [e.isoformat() for e in expiries], "rows": rows})


out: dict = {"inputs": {}, "golden": {}}
G = out["golden"]
I = out["inputs"]
FRAMES: dict = {}
I["frames"] = FRAMES


def at(day, hh, mm, ss=0):
    return localize(datetime.combine(day, time(hh, mm, ss)), cfg)


def feed_frame(key, spot, expiries, seed, when, source=None):
    """A SyntheticFeed frame, stored under `key` for the Rust side."""
    f = SyntheticFeed(spot=spot, expiries=expiries, move_spot=False, seed=seed, cfg=cfg).fetch_frame(when)
    if source:
        f.source = source
    FRAMES[key] = compact_frame(f)
    return f


def preds_json(preds):
    return [clean(p.to_dict()) for p in preds]


def errtext(fn):
    try:
        fn()
    except Exception as err:   # noqa: BLE001
        return f"{type(err).__name__}: {err}"
    return None


# =============================================================================================== opening
O = G["opening"] = {}
O["model_version"] = op.model_version()
GUIDE = op.OpeningParams(iv_from="contract", parity_strikes=0)
PARAMS = {
    "default": op.OpeningParams(),
    "guide": GUIDE,
    "futures": op.OpeningParams(anchor="futures"),
    "contract12": op.OpeningParams(iv_from="contract"),
    "no_gap": op.OpeningParams(gap_weekend=0.0),
    "flat_smile": op.OpeningParams(smile_beta=0.0, w_rv=0.0),
    "wide": op.OpeningParams(iv_sd=0.25, f_sd_pts=30.0, muhurat_w=1.4, vix_beta=1.5, parity_strikes=3),
}
I["params"] = {k: dataclasses.asdict(v) for k, v in PARAMS.items()}
spec = op.muhurat_case()
O["muhurat_spec"] = clean(spec.to_dict())
O["muhurat"] = {}
for name, p in PARAMS.items():
    preds = op.predict_open(spec, p)
    O["muhurat"][name] = {"preds": preds_json(preds), "summary": clean(op.summarize(preds)),
                          "errors": [clean(x.errors()) for x in preds]}
vix_spec = op.muhurat_case()
vix_spec.vix_now = 18.3
O["muhurat_vix_now"] = preds_json(op.predict_open(vix_spec, op.OpeningParams(), n_mc=1000))
# one contract with the order book and the OI change, other seeds and path counts
pc = []
for strike, kind, kw in [(25000.0, Kind.UPPER, dict(buy_qty=900.0, sell_qty=300.0, oi_chg=0.05)),
                         (24900.0, Kind.LOWER, dict(buy_qty=0.0, sell_qty=0.0, oi_chg=-0.5)),
                         (25150.0, Kind.UPPER, dict(n_mc=500, seed=11)),
                         (25200.0, Kind.LOWER, dict(n_mc=3, seed=1, buy_qty=10.0, sell_qty=40.0, oi_chg=0.25))]:
    p = op.OpeningParams(k_imb=0.1, k_oi=0.05)
    pc.append({"strike": strike, "kind": kind.value, "kw": kw,
               "pred": clean(op.predict_contract(spec, strike, kind, p, **kw).to_dict())})
O["predict_contract"] = pc
O["loss"] = {name: clean(op.loss([spec], p)) for name, p in PARAMS.items()}
best, best_l = op.calibrate([spec])
O["calibrate"] = {"params": dataclasses.asdict(best), "loss": best_l}

# the stale in-the-money close (test_stale_in_the_money_close_does_not_break_the_iv)
stale = op.muhurat_case()
low = min(stale.ce)
stale.ce[low] = max(stale.parity_forward() - low - 30.0, 1.0)
O["stale_itm"] = {"default": preds_json(op.predict_open(stale)), "guide": preds_json(op.predict_open(stale, GUIDE))}

# the variance clock
segs = op.make_segments([date(2026, 12, 4), date(2026, 12, 7), date(2026, 12, 8), date(2026, 12, 10)])
segs2 = op.make_segments([date(2026, 12, 8), date(2026, 12, 9)], "weekend", time(9, 0), time(15, 0))
muh = op.MUHURAT_2026["segments"]
odd = [dict(muh[0], gap_before=None), dict(muh[1]), {"start": "2026-11-10T09:15:00", "end": "2026-11-10T15:30:00",
                                                     "kind": "normal"}]
SEGS = {"week": segs, "early": segs2, "muhurat": muh, "odd": odd}
I["segments"] = SEGS
clock_cases = []
for sname, ss in SEGS.items():
    for now_text in ["2026-11-06T15:30:00", "2026-11-08T14:20:00", "2026-11-08T15:00:00", "2026-11-09T12:00:00",
                     "2026-12-03T15:30:00", "2026-12-04T09:15:00", "2026-12-04T09:15:30", "2026-12-04T12:07:13",
                     "2026-12-07T08:00:00", "2026-12-07T15:29:00", "2026-12-08T09:00:00", "2026-12-08T09:20:00",
                     "2026-12-09T23:00:00", "2026-12-10T15:30:00", "2026-12-04T09:15:00+00:00"]:
        for pname in ("default", "wide", "no_gap"):
            for reflects in (False, True):
                v = op.remaining_var_minutes(now_text, ss, PARAMS[pname], reflects)
                clock_cases.append({"segs": sname, "now": now_text, "params": pname, "reflects": reflects, "var": v,
                                    "tau": op.tau_years(now_text, ss, PARAMS[pname], reflects)})
O["clock"] = clock_cases
O["make_segments"] = {"week": segs, "early": segs2}
O["ushape"] = op._CUM
O["ewma"] = {"muhurat": op.ewma_vol_annual(op.MUHURAT_CLOSES), "short": op.ewma_vol_annual(op.MUHURAT_CLOSES[:11]),
             "twelve": op.ewma_vol_annual(op.MUHURAT_CLOSES[:12]),
             "lam": op.ewma_vol_annual(op.MUHURAT_CLOSES, lam=0.8),
             "history": op.ewma_vol_annual([b["close"] for b in history_bars()[-300:]])}
O["tags"] = {t: [*map(clean, op.parse_tag(t))] for t in ["25000CE", " 24900 pe", "24850.5U", "25000l", "100CE"]}
O["tag_errors"] = {t: errtext(lambda t=t: op.parse_tag(t)) for t in ["25000XX", "abcCE"]}
O["contract_tags"] = [op.contract_tag(k, kd) for k, kd in [(24900.0, Kind.LOWER), (25000.4, Kind.UPPER),
                                                            (24850.5, Kind.UPPER), (24750.5, Kind.LOWER)]]
O["parity"] = {str(n): spec.parity_forward(n) for n in (0, 1, 2, 3, 4, 12)}
O["roundtrip"] = clean(op.OpeningSpec.from_dict(json.loads(json.dumps(spec.to_dict()))).to_dict())
O["params_from_dict"] = dataclasses.asdict(op.OpeningParams.from_dict({"gap_weekend": 0.5, "anchor": "futures",
                                                                       "nope": 3, "parity_strikes": 4}))
O["no_trading_day"] = errtext(lambda: op.regular_open_spec(date(2026, 12, 12), date(2026, 12, 13),
                                                           datetime(2026, 12, 11, 15, 30), 1, 1, {}, {}))

# the store pipeline (test_predict_from_the_store_log_and_score)
store = TelemetryStore(TMP / "desk.db", cfg)
f1 = feed_frame("store_fri", 24000.0, None, 3, datetime(2026, 12, 4, 15, 29, tzinfo=Z))
f2 = feed_frame("store_mon", 24000.0, None, 3, datetime(2026, 12, 7, 9, 16, tzinfo=Z))
store.save_frame(f1)
store.save_frame(f2)
S = O["store"] = {}
for name, side in (("three", 3), ("six", 6), ("all", None)):
    sp = op.spec_from_store(store, date(2026, 12, 7), fut_preopen=24060.0, strikes_each_side=side, cfg=cfg,
                            vix_now=13.5 if side == 6 else None)
    S[f"spec_{name}"] = clean(sp.to_dict())
S["spec_errors"] = {
    "no_snapshot": errtext(lambda: op.spec_from_store(store, date(2026, 11, 7), fut_preopen=1.0, cfg=cfg)),
    "no_expiry": errtext(lambda: op.spec_from_store(store, date(2026, 12, 7), fut_preopen=1.0,
                                                   expiry=date(2027, 1, 1), cfg=cfg)),
}
spec3 = op.spec_from_store(store, date(2026, 12, 7), fut_preopen=24060.0, strikes_each_side=3, cfg=cfg)
preds3 = op.predict_open(spec3)
S["preds"] = preds_json(preds3)
run_id = op.log_run(store.conn, spec3, preds3, op.OpeningParams(), datetime(2026, 12, 7, 9, 10))
S["runs"] = op.runs(store.conn)
prints, source = op.first_prints_from_store(store, date(2026, 12, 7), cfg=cfg)
S["prints"] = {"prints": prints, "source": source}
S["prints_none"] = list(op.first_prints_from_store(store, date(2026, 12, 8), cfg=cfg))
scored = op.score_run(store.conn, run_id, prints, source)
S["scored"] = preds_json(scored)
S["scored_summary"] = clean(op.summarize(scored))
again, params, meta = op.load_run(store.conn, run_id)
S["load_run"] = {"spec": clean(again.to_dict()), "params": dataclasses.asdict(params), "meta": meta}
S["stored"] = preds_json(op.stored_predictions(store.conn, run_id))
S["save_score"] = clean(op.save_score(store.conn, run_id, again, scored, "again", datetime(2026, 12, 7, 9, 20)))
S["daily_scores"] = clean(op.daily_scores(store.conn))
names, rows = op.error_rows(store.conn)
S["error_rows"] = {"names": names, "rows": clean(rows)}
csv_path = TMP / "errors.csv"
S["csv_rows"] = op.write_errors_csv(store.conn, csv_path)
S["csv"] = csv_path.read_bytes().decode("utf-8")   # csv writes \r\n line ends
best_s, best_sl = op.calibrate([again])
S["calibrate"] = {"params": dataclasses.asdict(best_s), "loss": best_sl}
# a second score: only some contracts, one at its stale close
some = dict(list(prints.items())[:5])
closes = dict(store.conn.execute("SELECT contract, prev_close FROM opening_predictions WHERE run_id = ?", (run_id,)))
first_tag = sorted(closes)[0]
some[first_tag] = closes[first_tag]
some["24000 ce"] = 77.0
S["rescore_prints"] = some
S["rescored"] = preds_json(op.score_run(store.conn, run_id, some, "partial"))
S["rescored_daily"] = [{k: v for k, v in r.items() if k != "scored_at"} for r in clean(op.daily_scores(store.conn))]
S["is_stale"] = [op.is_stale_print(10.0, 10.0), op.is_stale_print(10.0, 10.1), op.is_stale_print(10.0, None),
                 op.is_stale_print(10.0, math.nan)]
store.close()

# =============================================================================================== opening_auto
A = G["opening_auto"] = {}
OPEN = date(2026, 12, 9)
STORED = [date(2026, 12, 15), date(2026, 12, 22), date(2026, 12, 29)]
LATER = STORED + [date(2027, 1, 26)]


def store_with_close(name):
    s = TelemetryStore(str(TMP / f"{name}.db"), cfg)
    s.save_frame(close_frame, kind="eod")
    return s


close_frame = feed_frame("auto_close", 24000.0, STORED, 7, at(date(2026, 12, 8), 15, 35))
live_frame = feed_frame("auto_live", 24080.0, LATER, 7, at(OPEN, 9, 10))
first_frame = feed_frame("auto_first", 24085.0, LATER, 8, at(OPEN, 9, 15, 30))
late_frame = feed_frame("auto_late", 24140.0, LATER, 3, at(OPEN, 9, 21, 51))
evening_frame = feed_frame("auto_evening", 24080.0, LATER, 7, at(date(2026, 12, 8), 21, 0), source="indstocks")
real_live = feed_frame("auto_live_real", 24080.0, LATER, 7, at(OPEN, 9, 10), source="indstocks")
early_live = feed_frame("auto_live_early", 24070.0, LATER, 7, at(OPEN, 9, 5))

store = store_with_close("auto")
inputs = oa.gather_inputs(store, None, at(OPEN, 9, 10), live=live_frame)
A["inputs"] = clean(inputs.describe())
A["inputs_books"] = {e.isoformat(): [clean(ce), clean(pe)] for e, (ce, pe) in inputs.books.items()}
result = oa.predict_batch(store.conn, store, inputs, at(OPEN, 9, 10), "auto", n_mc=200)
A["predict_batch"] = clean(result)
A["prints_first"] = clean(oa.prints_from_frame(first_frame))
A["prints_live"] = clean(oa.prints_from_frame(live_frame))
A["score_batch"] = clean(oa.score_batch(store.conn, result["batch_id"], oa.prints_from_frame(first_frame), "test",
                                        datetime(2026, 12, 9, 9, 16), n_mc=200))
A["batches"] = clean(oa.batches(store.conn))
A["daily_scores"] = [{k: v for k, v in r.items() if k != "scored_at"} for r in clean(op.daily_scores(store.conn))]
names, rows = op.error_rows(store.conn)
A["error_rows"] = {"names": names, "n": len(rows), "first": clean(rows[0]), "last": clean(rows[-1])}
A["preds_run1"] = preds_json(op.stored_predictions(store.conn, result["runs"][0]["run_id"]))
manual = oa.predict_batch(store.conn, store, inputs, at(OPEN, 9, 12), "manual", n_mc=50)
A["manual"] = clean(manual)
A["pending"] = {}
for label, when in (("before", at(OPEN, 9, 15)), ("after", at(OPEN, 9, 16)), ("evening", at(OPEN, 15, 40)),
                    ("later", at(date(2026, 12, 15), 10, 0)), ("too_late", at(date(2026, 12, 20), 10, 0))):
    A["pending"][label] = [dict(clean(b), open_time=b["open_time"].isoformat()) for b in oa.pending_scores(store.conn, when)]
A["clear_score"] = oa.clear_score(store.conn, result["batch_id"])
A["batches_cleared"] = clean(oa.batches(store.conn, limit=1))
A["fmt_summary"] = [oa._fmt_summary({"scored": 0}), oa._fmt_summary(A["score_batch"]["summary"])]
timing = {}
open_time = datetime.combine(OPEN, time(9, 15))
for label, when in (("early1", at(OPEN, 9, 11, 4)), ("early2", at(OPEN, 9, 15, 17)), ("day_before", at(date(2026, 12, 8), 16, 0)),
                    ("live", at(OPEN, 9, 15, 20)), ("live_end", at(OPEN, 9, 45)), ("stored", at(OPEN, 9, 50)),
                    ("next_day", at(date(2026, 12, 10), 9, 20))):
    try:
        timing[label] = oa.score_timing(open_time, when)
    except ValueError as err:
        timing[label] = f"ValueError: {err}"
A["score_timing"] = timing

# gather_inputs in every situation the tests cover
cases = {}


def gi(label, **kw):
    s = kw.pop("store", store)
    try:
        got = oa.gather_inputs(s, None, **kw)
        cases[label] = {"describe": clean(got.describe())}
    except Exception as err:   # noqa: BLE001
        cases[label] = {"error": f"{type(err).__name__}: {err}"}


gi("typed", now=at(OPEN, 8, 0), fut_preopen=24111.0, fut_close=24001.0, vix_now=14.0)
gi("missing_preopen", now=at(OPEN, 8, 0))
gi("demo_history", now=at(OPEN, 9, 10), live=real_live, fut_close=24050.0)
gi("early_live", now=at(OPEN, 9, 5), live=early_live)
gi("one_expiry", now=at(OPEN, 9, 10), live=live_frame, expiries=1)
gi("open_date_given", now=at(OPEN, 9, 10), open_date=date(2026, 12, 10), live=live_frame, fut_preopen=24090.0)
gi("after_open", now=at(OPEN, 10, 0), live=live_frame, fut_preopen=24090.0)
gi("weekend", now=at(date(2026, 12, 12), 11, 0), live=live_frame, fut_preopen=24090.0)
empty = TelemetryStore(str(TMP / "empty.db"), cfg)
gi("evening", store=empty, now=at(date(2026, 12, 8), 21, 0), live=evening_frame)
gi("evening_typed", store=empty, now=at(date(2026, 12, 8), 21, 0), live=evening_frame, fut_preopen=24100.0)
gi("nothing", store=empty, now=at(OPEN, 9, 10), fut_preopen=24100.0, fut_close=24000.0)
gi("no_close", store=empty, now=at(OPEN, 9, 10), fut_preopen=24100.0)
empty.close()
A["gather"] = cases
store.close()


# the day replayed: OpeningAuto through the morning, then the catch-up from the 09:15 candles
class Note:
    def __init__(self):
        self.lines = []

    def __call__(self, kind, text):
        self.lines.append([kind, text])


class Notifier:
    def __init__(self):
        self.sent = []

    def notify(self, category, text, key=None, cooldown=None):
        self.sent.append([category, text, key, cooldown])


class CandleBroker:
    """tests/test_opening_auto._CandleBroker: each contract's 09:15 candle opens at first[expiry][tag]."""

    def __init__(self, first, frame=None):
        self.first, self.frame, self.calls = first, frame, []
        self.ids = {}
        for expiry, tags in first.items():
            for tag in tags:
                self.ids[(expiry, tag)] = f"{len(self.ids) + 1000}"

    def fetch_frame(self, now):
        return self.frame

    def _get(self, path, params=None, timeout=None):
        self.calls.append(path)
        if path == "/market/instruments/search":
            expiry = date.fromisoformat(params["expiry"])
            rows = []
            for (e, tag), sid in self.ids.items():
                if e == expiry:
                    strike, kind = op.parse_tag(tag)
                    rows.append({"option_type": "CE" if tag.endswith("CE") else "PE", "strike_price": strike,
                                 "security_id": sid})
            data = {"instruments": rows, "count": len(rows)}
        elif path == "/market/historical/1minute":
            start = int(params["start_time"]) // 1000
            data = {}
            for code in params["scrip-codes"].split(","):
                (e, tag), = [k for k, v in self.ids.items() if f"NFO_{v}" == code]
                px = self.first[e][tag]
                data[code] = {"candles": [] if px is None else
                              [{"ts": start, "o": px, "h": px, "l": px, "c": px, "v": 100},
                               {"ts": start + 60, "o": px * 2, "h": px * 2, "l": px * 2, "c": px * 2, "v": 100}]}
        else:
            raise AssertionError(path)
        return SimpleNamespace(json=lambda: {"data": data})


replay_frames = {"09:10:05": feed_frame("replay_0910", 24060.0, LATER, 7, at(OPEN, 9, 10, 5)),
                 "09:15:25": feed_frame("replay_0915", 24070.0, LATER, 9, at(OPEN, 9, 15, 25))}


class ReplayFeed:
    def __init__(self):
        self.expiries = 2
        self.asked = []

    def fetch_frame(self, now):
        self.asked.append([now.isoformat(), self.expiries])
        return replay_frames[now.strftime("%H:%M:%S")]


store = store_with_close("replay")
note = Note()
notifier = Notifier()
state = SimpleNamespace(sim=SimpleNamespace(store=store), live_feed=ReplayFeed(), lock=threading.RLock(), _note=note,
                        notifier=notifier)
auto = oa.OpeningAuto(cfg)
R = A["replay"] = {"steps": []}


def step(label, when, job=None, candles=False):
    rec = {"label": label, "now": when.isoformat(), "due": auto.due(store.conn, store, when, candles=candles)}
    if job:
        auto._run(state, job, when)
        rec["status"] = clean(auto.status)
        rec["due_after"] = auto.due(store.conn, store, when, candles=candles)
    R["steps"].append(rec)


step("too_early", at(OPEN, 9, 5))
step("predict", at(OPEN, 9, 10, 5), "predict")
step("predict_late", at(OPEN, 9, 14, 31))
step("score_too_early", at(OPEN, 9, 15, 10))
step("score", at(OPEN, 9, 15, 25), "score")
step("after", at(OPEN, 9, 30))
step("weekend", at(date(2026, 12, 12), 9, 11))
R["notes"] = note.lines
R["sent"] = notifier.sent
R["feed_asked"] = state.live_feed.asked
R["batches"] = clean(oa.batches(store.conn))
R["daily_scores"] = [{k: v for k, v in r.items() if k != "scored_at"} for r in clean(op.daily_scores(store.conn))]
# a failing predict (no live broker) and a score with nothing traded
state.live_feed = None
auto2 = oa.OpeningAuto(cfg)
auto2._run(state, "predict", at(date(2026, 12, 10), 9, 10, 5))
R["no_broker"] = clean(auto2.status)
R["notes_after"] = note.lines[len(R["notes"]):]
store.close()

# the catch-up from candles (test_first_trades_come_from_the_0915_candles_and_late_chains_are_rescored)
store = store_with_close("candles")
inputs = oa.gather_inputs(store, None, at(OPEN, 9, 10), live=feed_frame("candle_live", 24060.0, LATER, 7, at(OPEN, 9, 10)))
result = oa.predict_batch(store.conn, store, inputs, at(OPEN, 9, 10), "auto", n_mc=100)
bid = result["batch_id"]
preds = {}
for run in result["runs"]:
    rows = store.conn.execute("SELECT contract, point FROM opening_predictions WHERE run_id = ?", (run["run_id"],)).fetchall()
    preds[date.fromisoformat(run["expiry"])] = dict(rows)
first = {e: {t: round(px * 1.02, 2) for t, px in rows.items()} for e, rows in preds.items()}
for rows in first.values():
    rows[sorted(rows)[0]] = None
I["candle_first"] = {e.isoformat(): rows for e, rows in first.items()}
C = A["candles"] = {"predict_batch": clean(result)}
oa.score_batch(store.conn, bid, oa.prints_from_frame(late_frame), "live chain at 09:21:51", datetime(2026, 12, 9, 9, 22),
               n_mc=100)
auto = oa.OpeningAuto(cfg)
now = at(OPEN, 15, 40)
C["pending"] = [dict(clean(b), open_time=b["open_time"].isoformat()) for b in oa.pending_scores(store.conn, now)]
C["due_plain"] = auto.due(store.conn, store, now)
C["due_candles"] = auto.due(store.conn, store, now, candles=True)
note = Note()
broker = CandleBroker(first)
state = SimpleNamespace(sim=SimpleNamespace(store=store), live_feed=broker, lock=threading.RLock(), _note=note, notifier=None)
C["wanted"] = {e.isoformat(): sorted(v) for e, v in oa.wanted_contracts(store.conn, bid).items()}
C["prints"] = clean(oa.prints_from_candles(broker, OPEN, oa.wanted_contracts(store.conn, bid), cfg, OPEN))
auto._run(state, "catch_up", now)
C["status"] = clean(auto.status)
C["due_after"] = auto.due(store.conn, store, now, candles=True)
C["notes"] = note.lines
C["daily_scores"] = [{k: v for k, v in r.items() if k != "scored_at"} for r in clean(op.daily_scores(store.conn))]
C["batches"] = clean(oa.batches(store.conn))
store.close()

# =============================================================================================== option_estimator
E = G["option_estimator"] = {}
est = oe.OptionEstimator.load()
E["save_text"] = json.dumps(dataclasses.asdict(est), indent=1)
E["x_grid"] = list(oe.X_GRID)
hist_days = [date.fromisoformat(b["day"]) for b in history_bars()]
clock = oe.TradingClock(hist_days)
grid_rows = []
for spot in (21500.0, 24000.0, 25723.3):
    for dte in (0.0, 0.05, 0.4, 1.0, 2.6, 6.0, 13.0, 40.0, 70.0):
        tau = dte / oe.YEAR_DAYS
        for vix in (0.5, 11.0, 14.5, 28.0):
            for mny in (-0.06, -0.02, -0.004, 0.0, 0.003, 0.01, 0.05):
                strike = round(spot * (1 + mny) / 50) * 50.0
                for call in (True, False):
                    grid_rows.append([spot, strike, tau, vix, call,
                                      float(est.atm_iv(tau, vix)), float(est.iv(spot, strike, tau, vix)),
                                      float(est.price(spot, strike, tau, vix, call)),
                                      float(est.delta(spot, strike, tau, vix, call))])
E["grid"] = clean(grid_rows)
E["smile_ratio"] = clean([[x, t, float(est.smile_ratio(x, t))] for x in (-7.0, -5.0, -1.3, 0.0, 0.11, 2.5, 5.0, 9.0)
                          for t in (0.0, 0.5 / 252, 2.5 / 252, 4.0 / 252, 30 / 252, 100 / 252)])
E["forward"] = [float(est.forward(24000.0, t)) for t in (0.0, 0.01, 0.1)]
E["strike_for_delta"] = clean([[spot, tau, vix, call, target, step,
                                est.strike_for_delta(spot, tau, vix, call, target, step)]
                               for spot in (24012.0, 25723.3) for tau in (1 / 252, 5 / 252, 20 / 252)
                               for vix in (12.0, 22.0) for call in (True, False) for target in (0.15, 0.3, 0.5)
                               for step in (50.0, 100.0)])
# the trading clock on the shipped days
clock_rows = []
for ts in ["2026-12-01T08:00:00", "2026-12-01T09:15:00", "2026-12-01T09:16:00", "2026-12-01T12:22:30",
           "2026-12-01T15:30:00", "2026-12-01T16:10:00", "2026-12-05T11:00:00", "2026-12-10T09:40:00",
           "2026-12-11T10:00:00", "2026-12-14T15:29:59", "2026-12-24T09:15:00", "2027-01-05T10:00:00",
           "2019-03-21T10:00:00", "2008-03-03T09:00:00"]:
    t = datetime.fromisoformat(ts)
    for e in (date(2026, 12, 1), date(2026, 12, 2), date(2026, 12, 9), date(2026, 12, 16), date(2026, 12, 30),
              date(2027, 1, 27), date(2019, 3, 28)):
        clock_rows.append([ts, e.isoformat(), clock.tau(t, e)])
E["clock"] = clean(clock_rows)
E["clock_array"] = clean(clock.tau(np.array(["2026-12-01T09:15", "2026-12-01T12:22", "2026-12-01T15:30"],
                                             dtype="datetime64[ns]"), date(2026, 12, 9)))
E["tau_at_close"] = clean([[d.isoformat(), e.isoformat(), clock.tau_at_close(d, e)]
                           for d in (date(2026, 11, 13), date(2026, 12, 10), date(2026, 12, 31))
                           for e in (date(2026, 12, 15), date(2027, 1, 27))])
hol_clock = oe.TradingClock(hist_days, weekend_weight=0.3, overnight_share=0.25,
                            holidays=[date(2026, 12, 25), date(2027, 1, 26)])
E["clock_holidays"] = clean([[ts, e, hol_clock.tau(datetime.fromisoformat(ts), date.fromisoformat(e))]
                             for ts in ("2026-12-22T11:00:00", "2026-12-24T15:00:00", "2027-01-20T08:30:00")
                             for e in ("2026-12-29", "2027-01-27")])
cal = oe.expiry_calendar(hist_days)
E["calendar"] = [d.isoformat() for d in cal]
E["calendar_window"] = [d.isoformat() for d in oe.expiry_calendar(hist_days, date(2025, 8, 1), date(2025, 10, 1))]
E["next_expiries"] = clean([[ts, [d.isoformat() for d in oe.next_expiries(cal, datetime.fromisoformat(ts), n)]]
                            for ts in ("2026-12-15T15:29:00", "2026-12-15T15:30:00", "2026-12-20T10:00:00")
                            for n in (1, 2, 5)])
iv_rows = []
for fwd in (24000.0, 25700.0):
    for tau in (0.5 / 252, 5 / 252, 30 / 252, 0.0):
        for strike in (22000.0, 23500.0, 24000.0, 24500.0, 26000.0):
            for call in (True, False):
                for vol in (0.05, 0.13, 0.4):
                    px = float(oe.black_76_value_array(np.array([fwd]), strike, tau, vol, oe.RATE,
                                                       "U" if call else "L")[0])
                    iv_rows.append([px, fwd, strike, tau, call, float(oe.implied_vol(px, fwd, strike, tau, call))])
iv_rows.append([0.0, 24000.0, 25000.0, 5 / 252, True, float(oe.implied_vol(0.0, 24000.0, 25000.0, 5 / 252, True))])
iv_rows.append([30000.0, 24000.0, 25000.0, 5 / 252, False, float(oe.implied_vol(30000.0, 24000.0, 25000.0, 5 / 252, False))])
E["implied_vol"] = clean(iv_rows)


def synthetic_estimator():
    s = oe.OptionEstimator()
    s.atm_a = [0.0] * len(s.dte_edges)
    s.atm_b = [1.0] * len(s.dte_edges)
    grid = np.asarray(s.x_grid)
    s.smile = [list(1.0 + 0.02 * grid ** 2 - 0.03 * grid) for _ in s.smile_groups]
    s.carry = 0.07
    return s


syn = synthetic_estimator()
E["synthetic_smile"] = clean(syn.smile[0])
E["synthetic_prices"] = clean([[k, float(syn.price(24000.0, k, 3 / 252, 14.0, c))] for k in np.arange(23000.0, 25001.0, 250.0)
                               for c in (True, False)])
# anchored surfaces, built by hand on the trained estimator
surf = {}
for day, expiry, atm, vix, tau, carry, shape in [
        (date(2026, 12, 8), date(2026, 12, 15), 0.112, 13.9, 5 / 252, 0.061, 1.0),
        (date(2026, 12, 9), date(2026, 12, 15), 0.118, 14.4, 4 / 252, 0.072, 1.4),
        (date(2026, 12, 9), date(2026, 12, 22), 0.121, 14.4, 9 / 252, 0.066, 0.7),
        (date(2026, 11, 20), date(2026, 12, 29), 0.13, 15.0, 25 / 252, 0.05, 1.1)]:
    smile = tuple(round(float(1.0 + shape * 0.015 * x * x - 0.02 * x), 5) for x in oe.X_GRID)
    surf[(day, expiry)] = oe.Surface(day, expiry, atm, vix, tau, carry, smile)
I["surfaces"] = [clean(s) for s in surf.values()]
cs = oe.ChainSurfaces(est, surf, clock)
E["anchor"] = clean([[d.isoformat(), e.isoformat(), (lambda s: None if s is None else [s.day.isoformat(), s.expiry.isoformat()])(
    cs.anchor(d, e))] for d in (date(2026, 12, 8), date(2026, 12, 9), date(2026, 12, 10), date(2026, 12, 14),
                                 date(2026, 12, 18), date(2026, 12, 1))
    for e in (date(2026, 12, 15), date(2026, 12, 22), date(2026, 12, 29))])
ts_path = np.array(["2026-12-10T09:15", "2026-12-10T11:03", "2026-12-10T15:29", "2026-12-10T15:30"], dtype="datetime64[ns]")
paths = []
for d, e in ((date(2026, 12, 10), date(2026, 12, 15)), (date(2026, 12, 10), date(2026, 12, 22)),
             (date(2026, 12, 10), date(2026, 12, 29)), (date(2026, 12, 10), date(2027, 1, 27))):
    for strike in (23900.0, 24000.0, 24350.0):
        for call in (True, False):
            paths.append([d.isoformat(), e.isoformat(), strike, call,
                          clean(cs.price_path(d, e, ts_path, np.array([24010.0, 23980.0, 24100.0, 24120.0]),
                                              np.array([13.5, 14.1, 13.0, 12.9]), strike, call))])
E["price_path"] = paths
E["ts_path"] = ["2026-12-10T09:15:00", "2026-12-10T11:03:00", "2026-12-10T15:29:00", "2026-12-10T15:30:00"]

# =============================================================================================== algo_auto
AL = G["algo_auto"] = {}
from optionselling.rules import starter_rules  # noqa: E402
from test_algo_auto import (EXPIRY, NO_SLIP, LinearOptions, StubClock, StubEstimator, bars_df, run_engine,  # noqa: E402
                            source_for)

RULES = {r.name: r for r in starter_rules()}
I["rules"] = {r.name: {"style": r.style, "atr_col": r.atr_col, "window": [t.strftime("%H:%M") for t in r.window],
                       "max_per_day": r.max_per_day} for r in starter_rules()}


def minutes_json(m: pd.DataFrame) -> dict:
    ts = m.index.values.astype("datetime64[m]").astype(np.int64)
    return {"ts": ts.tolist(), "o": m["open"].tolist(), "h": m["high"].tolist(), "l": m["low"].tolist(),
            "c": m["close"].tolist()}


ROW_KEYS = None


def rows_json(rows):
    return clean(rows)


def engine_dump(eng):
    return {"rows": rows_json(eng.rows("1=1")),
            "decisions": clean(eng.decisions),
            "events": [list(r) for r in eng.conn.execute("SELECT ts, kind, source, text FROM algo_events ORDER BY rowid")],
            "scoreboard": clean(eng.scoreboard())}


m4 = bars_df(days=4, seed=5)
m3 = bars_df(days=3, seed=5)
I["m4"] = minutes_json(m4)
I["m3"] = minutes_json(m3)

# the backtests' trades the shadows must match (test_shadow_trades_match_the_backtest)
from optionselling.backtest import Market, Setup, simulate  # noqa: E402
from optionselling.indicators import feature_frame  # noqa: E402
from optionselling.rules import Exits  # noqa: E402

rule = RULES["ema_cross_5m"].with_(exits=Exits(stop_atr=0.75, target_r=1.5, trail_after_r=1.0, trail_atr=1.0,
                                               premium_stop=0.5))
setup = Setup(est=StubEstimator(), clock=StubClock(), calendar=[EXPIRY], prices=LinearOptions(), charges=Charges(),
              slippage=NO_SLIP)
bt = simulate(rule, Market(feature_frame(m4, None)), setup)
AL["backtest"] = [{"entry_ts": b["entry_ts"].isoformat(), "exit_ts": b["exit_ts"].isoformat(), "side": int(b["side"]),
                   "kind": b["kind"], "spot_in": float(b["spot_in"]), "prem_in": float(b["prem_in"]),
                   "prem_out": float(b["prem_out"]), "reason": b["reason"]} for _, b in bt.iterrows()]

SYN = {}
for name in ("ema_cross_5m", "orb_15m", "rsi_reversal_5m", "supertrend_15m", "vwap_pullback", "bb_squeeze_15m"):
    r = RULES[name]
    for passed in (False, True):
        eng = run_engine(m4 if name == "ema_cross_5m" else m3, source_for(r, passed=passed, expected_r=0.3))
        SYN[f"{name}|{passed}"] = engine_dump(eng)
src = source_for(RULES["ema_cross_5m"], passed=True, expected_r=0.3)
SYN["ema_cross_5m|tight"] = engine_dump(run_engine(m3, src, limits=RiskLimits(max_daily_loss=0.0001)))
plain = run_engine(m3, src)
first_book = plain.rows("shadow = 0")[0]
ev_at = pd.Timestamp(first_book["entry_ts"] + 19800, unit="s").to_pydatetime() + timedelta(minutes=30)
I["event_at"] = ev_at.isoformat()
SYN["ema_cross_5m|event"] = engine_dump(run_engine(m3, src, events=[EventTime(ev_at, "RBI policy", 3)]))
src_off = source_for(RULES["ema_cross_5m"])
first_any = run_engine(m3, src_off).rows("1 = 1")[0]
off_at = pd.Timestamp(first_any["entry_ts"] + 19800 + 60, unit="s").to_pydatetime()
I["off_at"] = off_at.isoformat()
SYN["ema_cross_5m|off"] = engine_dump(run_engine(m3, src_off, off_after=off_at))
AL["synthetic"] = SYN

# the shipped playbook on the shipped daily history, with synthetic minutes after it and the trained estimator
playbook = aa.load_playbook()
AL["playbook"] = [s.to_json() for s in playbook]
hist = history_bars()
last_close = hist[-1]["close"]
rng = np.random.default_rng(21)
idx, d = [], date(2026, 12, 11)
while len({i.date() for i in idx}) < 3:
    if d.weekday() < 5:
        idx += list(pd.date_range(f"{d} 09:15", periods=375, freq="min"))
    d += timedelta(days=1)
n = len(idx)
close = last_close * np.exp(np.cumsum(rng.normal(0, 0.0007, n)))
open_ = np.r_[last_close * (1 + 0.002), close[:-1]] * (1 + rng.normal(0, 0.0001, n))
high = np.maximum(open_, close) * (1 + np.abs(rng.normal(0, 0.0003, n)))
low = np.minimum(open_, close) * (1 - np.abs(rng.normal(0, 0.0003, n)))
mts = np.asarray(idx, dtype="datetime64[m]")
I["live_minutes"] = {"ts": mts.astype(np.int64).tolist(), "o": open_.tolist(), "h": high.tolist(), "l": low.tolist(),
                     "c": close.tolist()}
# VIX 5-minute bars
vts = mts[::5]
vix_c = 14.2 + np.cumsum(rng.normal(0, 0.04, len(vts)))
I["live_vix"] = {"ts": vts.astype(np.int64).tolist(), "c": vix_c.tolist()}
vbars = npcore.Bars(vts, vix_c, vix_c + 0.05, vix_c - 0.05, vix_c)
sources = []
for k, s in enumerate(playbook):
    sources.append(dataclasses.replace(s, passed=k in (1, 3, 6, 7), expected_r=[0.3, 0.2, 0.25, 0.4][k % 4]))
I["live_passed"] = [k for k in (1, 3, 6, 7)]
holder = SimpleNamespace(db_path=str(TMP / "algo.db"))
astore = TelemetryStore(holder.db_path, cfg, shared=True)
lock = threading.RLock()
hol = frozenset()
aclock = oe.TradingClock(hist_days)
I["live_min_reward_risk"] = 1.0
eng = aa.AlgoEngine(astore.conn, cfg, sources, RiskLimits(min_reward_risk=1.0), est, aclock, hol, lock=lock)
ev_time = datetime(2026, 12, 14, 13, 0)
events = [EventTime(ev_time, "Fed decision", 3), EventTime(datetime(2026, 12, 15, 11, 0), "CPI", 2)]
steps = []
for j in range(1, n):
    start = pd.Timestamp(mts[j]).to_pydatetime()
    now = (start + timedelta(seconds=4)).replace(tzinfo=Z)
    bo, bh, bl, bc = open_[: j + 1].copy(), high[: j + 1].copy(), low[: j + 1].copy(), close[: j + 1].copy()
    bh[j] = bl[j] = bc[j] = bo[j]
    b = npcore.Bars(mts[: j + 1], bo, bh, bl, bc)
    lo = now.date() - timedelta(days=aa.DAILY_DAYS)
    drows = [r for r in hist if lo <= date.fromisoformat(r["day"]) <= now.date() - timedelta(days=1)]
    daily = npcore.daily_bars([r["day"] for r in drows], [r["open"] for r in drows], [r["high"] for r in drows],
                              [r["low"] for r in drows], [r["close"] for r in drows])
    daily = aa._join_today(daily, b)
    spot = float(open_[j])
    naive = now.replace(tzinfo=None)

    def quote(e, k, is_call, spot=spot, naive=naive):
        if k % 100 == 50 and k > spot + 300:      # a strike without a live price
            return None
        return aa.Quote(float(est.price(spot, k, aclock.tau(naive, e), 14.0, is_call)))
    out_step = eng.step(now, b, vbars, daily, quote, None, None, events, entries=not (j > 2 * 375 + 200))
    if out_step["opened"] or out_step["closed"] or out_step["skipped"]:
        steps.append({"j": j, "now": now.isoformat(), "out": clean({"opened": out_step["opened"],
                                                                     "closed": out_step["closed"],
                                                                     "decision_bar": out_step["decision_bar"],
                                                                     "skipped": out_step["skipped"]})})
L = AL["live"] = engine_dump(eng)
L["steps"] = steps
L["day_summary"] = {dd: clean(eng.day_summary(date.fromisoformat(dd))) for dd in ("2026-12-11", "2026-12-14", "2026-12-15")}
book_now = datetime(2026, 12, 15, 15, 40, tzinfo=Z)
bk = eng.book(book_now)
L["book"] = {"closed": [[c.day.isoformat(), c.net, c.style] for c in bk.closed], "open_styles": bk.open_styles,
             "opened_today": bk.opened_today, "peak": bk.peak, "equity": bk.equity(),
             "today_net": bk.pnl_since(book_now.date())}
# the page's view of the same book
auto = aa.AlgoAuto(cfg, clock=lambda: book_now)
auto.engine = eng
desk = SimpleNamespace(sim=SimpleNamespace(store=astore), lock=lock, background=True, db_path=holder.db_path,
                       _history_feed=lambda: None, _notify=lambda *a, **k: None)
view = auto.view(desk)
view["events"] = view["events"][:5]
L["view"] = clean(view)
L["expiry_for"] = clean([[s.name, ts, (lambda g: None if g is None else [g[0].isoformat(), g[1]])(
    eng._expiry(datetime.fromisoformat(ts).replace(tzinfo=Z), s, exp))]
    for s in sources[:1] + sources[6:7] for ts in ("2026-12-11T10:00:00", "2026-12-14T15:20:00", "2026-12-29T10:00:00")
    for exp in (None, [date(2026, 12, 15)], [date(2026, 12, 15), date(2026, 12, 22)], [date(2026, 12, 1)])])
L["last_ts"] = [[s.name, ts, eng._last_ts(datetime.fromisoformat(ts).replace(tzinfo=Z), s)]
                for s in sources for ts in ("2026-12-11T10:00:00", "2026-12-24T10:00:00")]
astore.close()

# settings, texts and small helpers
H = AL["helpers"] = {}
conn = sqlite3.connect(":memory:")
lock = threading.RLock()
auto = aa.AlgoAuto(cfg)
H["settings_default"] = auto.settings(conn, lock)
seq = []
for kw in ({"enabled": False}, {"limits": {"capital": "200000", "max_lots": 3.7}}, {"approve": True},
           {"limits": {"risk_per_trade": 1.5}}, {"limits": {"nope": 1}}, {"limits": {"max_lots": -1}},
           {"limits": {"event_min_importance": 4}}, {"limits": {"capital": 300000}},
           {"limits": {"max_intraday_trades": 2, "min_reward_risk": 2.5}}, {"limits": {"max_daily_loss": float("nan")}},
           {"enabled": True, "approve": False}, {"limits": {"max_intraday_open": 2, "max_btst_open": 3}},
           {"limits": {"max_btst_open": "x"}}):
    try:
        seq.append({"kw": kw, "out": clean(auto.save_settings(conn, lock, **kw))})
    except Exception as err:   # noqa: BLE001
        seq.append({"kw": clean(kw), "error": f"{type(err).__name__}: {err}"})
H["save_settings"] = seq
H["settings_saved_text"] = conn.execute("SELECT value FROM algo_settings").fetchone()[0]
sample_rows = [r for r in L["rows"]][:6] + SYN["ema_cross_5m|True"]["rows"][:4]
I["sample_rows"] = sample_rows
H["row_view"] = [clean(aa._row_view(r)) for r in sample_rows]
H["entry_text"] = [aa._entry_text(r) for r in sample_rows]
H["exit_text"] = [aa._exit_text(r) for r in sample_rows if r.get("prem_out") is not None]
H["stats"] = clean(aa._stats(sample_rows))
H["by_source"] = clean(aa._by_source(sample_rows))
cand = [(1765426500 + 60 * k, 100.0 + k, 101.0 + k, 99.0 + k, None if k == 2 else 100.5 + k) for k in (3, 1, 2, 0, 1)]
I["candle_rows"] = clean(cand)
bf = aa._bars_from(cand)
H["bars_from"] = {"ts": bf.ts.astype(np.int64).tolist(), "o": clean(bf.o), "h": clean(bf.h), "l": clean(bf.l),
                  "c": clean(bf.c)}
dr = hist[-30:]
dd = npcore.daily_bars([r["day"] for r in dr], [r["open"] for r in dr], [r["high"] for r in dr], [r["low"] for r in dr],
                       [r["close"] for r in dr])
lb = npcore.Bars(mts[:400], open_[:400], high[:400], low[:400], close[:400])
jt = aa._join_today(dd, lb)
H["join_today"] = {"label": jt.label.astype(np.int64).tolist(), "o": clean(jt.o), "h": clean(jt.h), "l": clean(jt.l),
                   "c": clean(jt.c), "shown_from": jt.shown_from.astype(np.int64).tolist()}
H["source_round_trip"] = [aa.Source.from_json(s.to_json()).to_json() for s in playbook[:3]]
H["source_minimal"] = aa.Source.from_json({"name": "orb_15m", "window": ["09:20", "11:00:00"], "target_r": None}).to_json()
day_sum = {"book": {"trades": 2, "net": 12345, "wins": 1, "by_source": {"a": 100}},
           "shadow": {"trades": 5, "net": -2500, "wins": 2, "by_source": {"orb_15m": -2600, "ema_cross_5m": 100}},
           "open": 1}
I["day_summary"] = day_sum


class ReportDesk:
    def __init__(self):
        self.told = []

    def _notify(self, category, text, key=None):
        self.told.append(text)


class FakeEngine:
    def day_summary(self, d):
        return day_sum


rauto = aa.AlgoAuto(cfg)
rauto.engine = FakeEngine()
rdesk = ReportDesk()
rauto._engine = lambda state: rauto.engine
rauto._report(rdesk, datetime(2026, 12, 14, 15, 36, tzinfo=Z))
H["report"] = rdesk.told[0]

text = json.dumps(out, separators=(",", ":"), allow_nan=False)
target = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "rust" / "golden" / "data" / "opening.json"
target.write_text(text, encoding="utf-8")
print(f"wrote {target} ({len(text) / 1e6:.2f} MB)")
