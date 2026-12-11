"""The opening-price model on its own: inputs fetched, the whole chain predicted at 9:10, scored at 9:15.

Every trading day the desk server does this by itself (`OpeningAuto`, called from its background
runner):

* 09:10, once the futures pre-open price has settled (it is discovered at about 9:08): fetch the
  inputs and predict every strike, calls and puts, of every expiry the broker gives (up to
  AUTO_EXPIRIES), one logged run per expiry, all in one batch;
* from 09:15:20: take the first trades from the live chain and score the batch.

Inputs and where they come from (`gather_inputs`):

* previous closes of each contract: the last snapshot the desk stored before today (the logger's
  close capture). An expiry the store does not have comes from the live chain fetched at 9:10:
  before the open its last traded prices are still the previous session's;
* futures close: the same snapshot (else the broker's previous close for the futures);
* futures pre-open: the live futures price at 9:10;
* India VIX: the previous close (the index is only computed from 9:15).

Anything can be typed in instead (manual runs from the Opening page or the CLI).
"""

from __future__ import annotations

import json
import logging
import math
import threading
from dataclasses import dataclass, field
from datetime import date, datetime, time, timedelta

from .clock import is_operating_day, localize, now_local, previous_operating_day
from .config import DEFAULT, Settings
from .model import ChainFrame, Kind
from .opening import (OpeningParams, contract_tag, ensure_log_schema, log_run, predict_open, regular_open_spec,
                      score_run, summarize)

log = logging.getLogger(__name__)

AUTO_AT = time(9, 10)              # predict from here ...
AUTO_LAST = time(9, 14, 30)        # ... until here (after that it would not be a prediction)
SCORE_AT = time(9, 15, 20)         # the first trades are in the live chain from about here
SCORE_LAST = time(9, 45)           # give up scoring from the live chain after this
AUTO_EXPIRIES = 6                  # how many expiries to fetch from the broker
AUTO_MC = 1500                     # Monte-Carlo paths per contract for the band (whole chains)
RETRY_SECONDS = 60.0
CANDLE_SOURCE = "first trades: 09:15 one-minute candles (broker)"
CATCH_UP_DAYS = 7                  # unscored (or chain-scored) batches this recent are scored from candles
CANDLE_WAIT = time(9, 20)          # until then a missing 09:15 candle means "not in yet", not "no trades"
GIVE_UP_TRIES = 3


@dataclass
class OpenInputs:
    open_date: date
    ref_time: datetime
    fut_close: float
    fut_preopen: float
    vix_ref: float | None
    vix_now: float | None
    books: dict[date, tuple[dict[float, float], dict[float, float]]]   # expiry -> (calls, puts) previous closes
    sources: dict[str, str] = field(default_factory=dict)
    warnings: list[str] = field(default_factory=list)

    def describe(self) -> dict:
        return {"open_date": self.open_date.isoformat(), "ref_time": self.ref_time.isoformat(),
                "fut_close": self.fut_close, "fut_preopen": self.fut_preopen, "vix_ref": self.vix_ref,
                "vix_now": self.vix_now, "expiries": [e.isoformat() for e in sorted(self.books)],
                "contracts": sum(len(c) + len(p) for c, p in self.books.values()),
                "sources": self.sources, "warnings": self.warnings}


def _fin(x) -> float | None:
    try:
        x = float(x)
    except (TypeError, ValueError):
        return None
    return x if math.isfinite(x) and x > 0 else None


def previous_close_frame(store, open_date: date, cfg: Settings = DEFAULT,
                         real_only: bool = False) -> ChainFrame | None:
    """The last snapshot stored before the day of the open (the previous session's close). With
    real_only, demo (synthetic) history is skipped: its prices must never meet a real pre-open price."""
    start = localize(datetime.combine(open_date - timedelta(days=10), time(0)), cfg)
    end = localize(datetime.combine(open_date, time(0)), cfg)
    caps = store.captures_between(start, end)
    if real_only:
        ids = [c["capture_id"] for c in caps]
        if ids:
            marks = ",".join("?" * len(ids))
            real = {r[0] for r in store.conn.execute(
                f"SELECT capture_id FROM snapshots WHERE capture_id IN ({marks}) AND COALESCE(source, '') != 'synthetic'", ids)}
            caps = [c for c in caps if c["capture_id"] in real]
    return store.load_frame(caps[-1]["capture_id"]) if caps else None


def fetch_live(feed, now: datetime, expiries: int = AUTO_EXPIRIES) -> ChainFrame:
    """The broker's chain, asking for more expiries than the desk usually shows."""
    before = getattr(feed, "expiries", None)
    try:
        if isinstance(before, int) and before < expiries:
            feed.expiries = expiries
        return feed.fetch_frame(now)
    finally:
        if isinstance(before, int):
            feed.expiries = before


def _book(frame: ChainFrame, expiry: date, kind: Kind) -> dict[float, float]:
    out = {}
    for r in frame.rows_for(expiry, kind):
        px = r.ltp if math.isfinite(r.ltp) and r.ltp > 0 else r.mid()
        if math.isfinite(px) and px >= 0.05:
            out[r.strike] = px
    return out


def _futures_prev_close(feed) -> float | None:
    fut_id = getattr(feed, "_fut_id", None)
    if not fut_id or not hasattr(feed, "fetch_quote"):
        return None
    try:
        return _fin(feed.fetch_quote(f"NFO_{fut_id}").get("prev_close"))
    except Exception:
        return None


def gather_inputs(store, feed, now: datetime, open_date: date | None = None, cfg: Settings = DEFAULT, *,
                  fut_preopen: float | None = None, fut_close: float | None = None, vix_now: float | None = None,
                  expiries: int = AUTO_EXPIRIES, live: ChainFrame | None = None) -> OpenInputs:
    """Everything the model needs for the next open, fetched; typed values win."""
    now = localize(now, cfg)
    holidays = frozenset(store.holidays())
    if open_date is None:
        open_date = now.date()
        if now.time() >= cfg.market_open or not is_operating_day(open_date, holidays):
            open_date += timedelta(days=1)
            while not is_operating_day(open_date, holidays):
                open_date += timedelta(days=1)
    sources: dict[str, str] = {}
    warnings: list[str] = []

    if live is None and feed is not None:
        try:
            live = fetch_live(feed, now, expiries)
        except Exception as err:
            warnings.append(f"live chain not fetched: {type(err).__name__}: {err}")
    real_live = live is not None and live.source != "synthetic"
    close = previous_close_frame(store, open_date, cfg, real_only=real_live)
    if real_live and close is None and previous_close_frame(store, open_date, cfg) is not None:
        warnings.append("the stored history before this open is demo (synthetic) data, so it is not used: "
                        "previous closes come from the live chain")

    # Futures. On the morning of the open the broker's live price is the pre-open price and its
    # "previous close" is the last session's close. Any earlier (the evening before), the live
    # price IS the last close, and the pre-open price does not exist yet.
    preopen_phase = now.date() == open_date and now.time() < cfg.market_open
    live_fut = float(live.futures) if live is not None and _fin(live.futures) else None
    if fut_close is not None:
        sources["fut_close"] = "typed in"
    elif close is not None and _fin(close.futures):
        fut_close, sources["fut_close"] = float(close.futures), f"stored snapshot {close.ts:%d %b %H:%M}"
    elif not preopen_phase and live_fut is not None:
        fut_close, sources["fut_close"] = live_fut, f"live futures at {live.ts:%d %b %H:%M} (the last close)"
    else:
        fut_close = _futures_prev_close(feed) if feed is not None else None
        if fut_close is None:
            raise ValueError("no futures close: the desk has no snapshot of the previous session; type it in")
        sources["fut_close"] = "broker's previous close"
    if fut_preopen is not None:
        sources["fut_preopen"] = "typed in"
    elif preopen_phase and live_fut is not None:
        fut_preopen, sources["fut_preopen"] = live_fut, f"live futures at {live.ts:%H:%M:%S}"
        if now.time() < time(9, 8):
            warnings.append("before 9:08 the pre-open price is not settled yet: the 9:10 run will use the settled one")
    elif not preopen_phase:
        raise ValueError(f"no futures pre-open price yet: it is known from about 9:08 on {open_date:%d %b}. "
                         "The desk predicts by itself at 9:10, or type a price to try the model now")
    else:
        raise ValueError("no futures pre-open price: connect the live broker (Settings) or type it in")
    if abs(fut_preopen - fut_close) < 1e-9 and sources["fut_preopen"] != "typed in" and now.time() >= time(9, 8):
        warnings.append("the futures price has not moved from the close: the broker may not show the "
                        "pre-open price yet, so the model assumes no gap")

    # Previous closes of every contract, expiry by expiry.
    books: dict[date, tuple[dict, dict]] = {}
    for frame, label in ((close, "stored snapshot"), (live, "live chain (previous session's prices)")):
        if frame is None:
            continue
        for expiry in frame.expiries():
            if expiry < open_date or expiry in books:
                continue
            ce, pe = _book(frame, expiry, Kind.UPPER), _book(frame, expiry, Kind.LOWER)
            if set(ce) & set(pe):
                books[expiry] = (ce, pe)
                sources[f"closes {expiry.isoformat()}"] = label
    books = dict(sorted(books.items())[:max(1, expiries)])
    if not books:
        raise ValueError("no previous option prices for any expiry: run the data logger, or connect the live broker")

    if close is not None:
        ref_time = close.ts.replace(tzinfo=None)
    else:
        prev = previous_operating_day(open_date, holidays)
        ref_time = datetime.combine(prev, cfg.market_close)
        warnings.append("no stored close snapshot: the previous session's close time is assumed")
    vix_ref = _fin(close.vix) if close is not None else None
    if vix_ref is None and live is not None:
        vix_ref = _fin(live.vix)
    sources["vix"] = "previous close" + ("; live VIX typed in" if vix_now is not None else " (VIX starts at 9:15)")
    return OpenInputs(open_date, ref_time, float(fut_close), float(fut_preopen), vix_ref, vix_now, books,
                      sources, warnings)


def predict_batch(conn, store, inputs: OpenInputs, made_at: datetime, source: str = "manual",
                  params: OpeningParams = OpeningParams(), cfg: Settings = DEFAULT, n_mc: int = AUTO_MC) -> dict:
    """Predict every contract of every expiry; one logged run per expiry, in one batch."""
    ensure_log_schema(conn)
    holidays = frozenset(store.holidays())
    bars = store.daily_bars(end=inputs.open_date - timedelta(days=1))
    closes = [b["close"] for b in bars[-51:] if b.get("close")]
    made = made_at.replace(tzinfo=None).isoformat(timespec="seconds")
    open_time = datetime.combine(inputs.open_date, cfg.market_open)
    with conn:
        batch_id = int(conn.execute(
            "INSERT INTO opening_batches (made_at, open_time, source, inputs) VALUES (?, ?, ?, ?)",
            (made, open_time.isoformat(), source, json.dumps(inputs.describe()))).lastrowid)
    out = []
    for expiry, (ce, pe) in inputs.books.items():
        try:
            spec = regular_open_spec(inputs.open_date, expiry, inputs.ref_time, inputs.fut_close, inputs.fut_preopen,
                                     ce, pe, vix_ref=inputs.vix_ref, vix_now=inputs.vix_now, holidays=holidays,
                                     closes=closes, cfg=cfg, spec_id=f"{inputs.open_date.isoformat()}-open-{expiry.isoformat()}")
            preds = predict_open(spec, params, n_mc)
        except Exception as err:
            inputs.warnings.append(f"{expiry}: not predicted ({type(err).__name__}: {err})")
            continue
        run_id = log_run(conn, spec, preds, params, made_at, batch_id=batch_id)
        out.append({"run_id": run_id, "expiry": expiry.isoformat(), "contracts": len(preds)})
    with conn:
        conn.execute("UPDATE opening_batches SET inputs = ? WHERE batch_id = ?", (json.dumps(inputs.describe()), batch_id))
    return {"batch_id": batch_id, "made_at": made, "open_time": open_time.isoformat(), "runs": out,
            "late": made_at.replace(tzinfo=None) >= open_time, "inputs": inputs.describe()}


def prints_from_frame(frame: ChainFrame) -> dict[date, dict[str, float]]:
    """Last traded prices by expiry. When the broker reports volume, only contracts that have traded
    today count: an untraded contract still shows the previous close, which is not a first print."""
    traded_only = any(r.volume > 0 for r in frame.rows)
    out: dict[date, dict[str, float]] = {}
    for r in frame.rows:
        if math.isfinite(r.ltp) and r.ltp > 0 and (r.volume > 0 or not traded_only):
            out.setdefault(r.expiry, {})[contract_tag(r.strike, r.kind)] = r.ltp
    return out


def first_prints_by_expiry(store, open_date: date, cfg: Settings = DEFAULT,
                          within_minutes: float = 3.0) -> tuple[dict[date, dict[str, float]], str]:
    """First trades from the logger's first snapshot within `within_minutes` of the open."""
    open_dt = localize(datetime.combine(open_date, cfg.market_open), cfg)
    caps = store.captures_between(open_dt, open_dt + timedelta(minutes=within_minutes))
    if not caps:
        return {}, ""
    frame = store.load_frame(caps[0]["capture_id"])
    return prints_from_frame(frame), f"stored snapshot {frame.ts:%H:%M:%S}"


def wanted_contracts(conn, batch_id: int) -> dict[date, set[str]]:
    """The contracts a batch predicted, by expiry."""
    out: dict[date, set[str]] = {}
    for expiry, tag in conn.execute("SELECT r.expiry, p.contract FROM opening_runs r JOIN opening_predictions p "
                                    "USING (run_id) WHERE r.batch_id = ?", (batch_id,)):
        if expiry:
            out.setdefault(date.fromisoformat(expiry), set()).add(tag)
    return out


def prints_from_candles(feed, open_date: date, wanted: dict[date, set[str]], cfg: Settings = DEFAULT,
                        today: date | None = None) -> dict[date, dict[str, float]]:
    """Each contract's first trade: the open of its 09:15 one-minute candle, from the broker's history (works
    any time after the open, unlike the live chain, which shows later prices). A contract without a 09:15
    candle with volume did not trade in the first minute and is left out."""
    from .history_days import IndstocksHistory
    from .opening import parse_tag

    hist = IndstocksHistory(feed, cfg)
    today = today or now_local(cfg).date()
    first = int(localize(datetime.combine(open_date, cfg.market_open), cfg).timestamp())
    out: dict[date, dict[str, float]] = {}
    for expiry, tags in sorted(wanted.items()):
        codes = hist.contracts(expiry, today)
        need = {}
        for tag in tags:
            strike, kind = parse_tag(tag)
            code = codes.get((strike, kind))
            if code:
                need[code] = tag
        if not need:
            continue
        fetch = hist.expired_candles if expiry < today else hist.candles
        for code, rows in fetch(sorted(need), open_date, 1).items():
            bar = next((r for r in rows if int(r.get("ts") or 0) == first), None)
            if bar and float(bar.get("v") or 0) > 0 and float(bar.get("o") or 0) > 0 and code in need:
                out.setdefault(expiry, {})[need[code]] = float(bar["o"])
    return out


def has_candles(feed) -> bool:
    """Whether the broker feed has the INDstocks history endpoints (the 09:15 candles)."""
    return feed is not None and callable(getattr(feed, "_get", None))


def pending_scores(conn, now: datetime, days: int = CATCH_UP_DAYS) -> list[dict]:
    """Batches to score from candles: opens of the last `days` days (today's from SCORE_AT on) that were never
    scored or were scored from a chain rather than the 09:15 candles. Automatic runs first, oldest first."""
    since = datetime.combine(now.date() - timedelta(days=days), time(0)).isoformat()
    rows = conn.execute("SELECT batch_id, open_time, source, scored_at, score_source FROM opening_batches "
                        "WHERE open_time >= ? ORDER BY open_time, source != 'auto', batch_id", (since,)).fetchall()
    out = []
    for batch_id, open_time, source, scored_at, score_source in rows:
        ot = datetime.fromisoformat(open_time)
        if ot.date() == now.date() and now.time() < SCORE_AT or ot.date() > now.date():
            continue
        if scored_at is None or score_source != CANDLE_SOURCE:
            out.append({"batch_id": batch_id, "open_time": ot, "source": source, "scored": scored_at is not None})
    return out


def batch_runs(conn, batch_id: int) -> list[dict]:
    rows = conn.execute("SELECT run_id, expiry FROM opening_runs WHERE batch_id = ? ORDER BY expiry", (batch_id,)).fetchall()
    return [{"run_id": r[0], "expiry": r[1]} for r in rows]


def score_batch(conn, batch_id: int, prints: dict[date, dict[str, float]], source: str,
                scored_at: datetime | None = None, n_mc: int = AUTO_MC) -> dict:
    """Store the first prints for every run of a batch; per-expiry and overall summaries."""
    per, allp = [], []
    for run in batch_runs(conn, batch_id):
        expiry = date.fromisoformat(run["expiry"]) if run["expiry"] else None
        got = prints.get(expiry, {})
        if not got:
            per.append({"expiry": run["expiry"], "run_id": run["run_id"], "summary": {"scored": 0}})
            continue
        preds = score_run(conn, run["run_id"], got, source, n_mc)
        allp.extend(preds)
        per.append({"expiry": run["expiry"], "run_id": run["run_id"], "summary": summarize(preds)})
    with conn:
        conn.execute("UPDATE opening_batches SET scored_at = ?, score_source = ? WHERE batch_id = ?",
                     ((scored_at or datetime.now()).replace(tzinfo=None).isoformat(timespec="seconds"), source, batch_id))
    return {"batch_id": batch_id, "source": source, "expiries": per, "summary": summarize(allp)}


def score_timing(open_time: datetime, now: datetime) -> str:
    """Where a batch's first trades can come from at `now`: 'live' (the broker's chain, on the open day
    between SCORE_AT and SCORE_LAST) or 'stored' (the logger's snapshot of the open, any time later).
    Before SCORE_AT the chain still shows yesterday's closes, so scoring then is refused."""
    open_day, t = open_time.date(), now.time()
    if now.date() < open_day or (now.date() == open_day and t < SCORE_AT):
        raise ValueError(f"too early to score: the market opens at {open_time:%H:%M} on {open_day:%d %b} and the "
                         f"first trades are in from {SCORE_AT:%H:%M:%S}; before that the chain shows yesterday's closes")
    return "live" if now.date() == open_day and t <= SCORE_LAST else "stored"


def clear_score(conn, batch_id: int) -> int:
    """Forget a batch's first prints and daily errors (a score made from bad data). Returns rows removed."""
    ensure_log_schema(conn)
    runs = [r["run_id"] for r in batch_runs(conn, batch_id)]
    with conn:
        removed = 0
        for run_id in runs:
            conn.execute("UPDATE opening_predictions SET actual = NULL, actual_source = NULL WHERE run_id = ?", (run_id,))
            removed += conn.execute("DELETE FROM opening_scores WHERE run_id = ?", (run_id,)).rowcount
        conn.execute("UPDATE opening_batches SET scored_at = NULL, score_source = NULL WHERE batch_id = ?", (batch_id,))
    return removed


def batches(conn, limit: int = 30) -> list[dict]:
    ensure_log_schema(conn)
    rows = conn.execute("SELECT batch_id, made_at, open_time, source, inputs, scored_at, score_source FROM opening_batches "
                        "ORDER BY batch_id DESC LIMIT ?", (limit,)).fetchall()
    out = []
    for r in rows:
        item = dict(zip(("batch_id", "made_at", "open_time", "source", "inputs", "scored_at", "score_source"), r))
        item["inputs"] = json.loads(item["inputs"] or "{}")
        item["runs"] = batch_runs(conn, item["batch_id"])
        out.append(item)
    return out


def _fmt_summary(sm: dict) -> str:
    if not sm.get("scored"):
        return "no contract traded yet"
    mae = sm["mae"]
    return (f"{sm['scored']} contracts: model off by {mae['model']:.2f} on average vs {mae['prev_close']:.2f} for "
            f"the previous close; {sm['in_band']}/{sm['scored']} inside the band")


class OpeningAuto:
    """The daily 9:10 prediction and 9:15 score, run from the desk server's background beat.
    Work that talks to the broker runs on its own thread, so the beat never waits for it."""

    def __init__(self, cfg: Settings = DEFAULT, clock=None):
        self.cfg = cfg
        self.clock = clock or (lambda: now_local(cfg))
        self.enabled = True
        self.status: dict = {"state": "waiting", "message": "next run at 09:10 on a trading day"}
        self._busy = threading.Lock()
        self._last_try: dict[str, datetime] = {}
        self._tries: dict[int, int] = {}       # failed candle scores per batch (given up after GIVE_UP_TRIES)

    def due(self, conn, store, now: datetime, candles: bool = False) -> str | None:
        """'predict', 'score', 'catch_up' (only with a broker that has candle history) or None."""
        if not self.enabled or not is_operating_day(now.date(), frozenset(store.holidays())):
            return None
        ensure_log_schema(conn)
        today = datetime.combine(now.date(), self.cfg.market_open).isoformat()
        row = conn.execute("SELECT batch_id, scored_at FROM opening_batches WHERE open_time = ? AND source = 'auto' "
                           "ORDER BY batch_id DESC LIMIT 1", (today,)).fetchone()
        t = now.time()
        if row is None and AUTO_AT <= t <= AUTO_LAST:
            return "predict"
        if row is not None and row[1] is None and SCORE_AT <= t <= SCORE_LAST:
            return "score"
        if candles and any(self._tries.get(b["batch_id"], 0) < GIVE_UP_TRIES for b in pending_scores(conn, now)):
            return "catch_up"
        return None

    def tick(self, state) -> None:
        """Called every beat; starts a job when one is due and none is running."""
        store = state.sim.store if state.sim is not None else None
        if store is None or self._busy.locked():
            return
        now = localize(self.clock(), self.cfg)
        with state.lock:
            job = self.due(store.conn, store, now, candles=has_candles(state.live_feed))
        if job is None:
            return
        last = self._last_try.get(job)
        if last is not None and (now - last).total_seconds() < RETRY_SECONDS:
            return
        self._last_try[job] = now
        threading.Thread(target=self._run, args=(state, job, now), name=f"opening-{job}", daemon=True).start()

    def _run(self, state, job: str, now: datetime) -> None:
        with self._busy:
            try:
                {"predict": self._predict, "score": self._score, "catch_up": self._catch_up}[job](state, now)
            except Exception as err:
                self.status = {"state": "error", "job": job, "at": now.isoformat(timespec="seconds"),
                               "message": f"{type(err).__name__}: {err}"}
                log.warning("opening model %s failed: %s", job, err)
                if "not traded yet" in str(err) or "has traded yet" in str(err):
                    return   # normal in the first seconds after 9:15: try again in a minute
                self._tell(state, f"Opening model: {job} failed ({err}). Retrying every minute.",
                           key=f"opening-{job}-fail-{now.date()}")

    def _predict(self, state, now: datetime) -> None:
        store = state.sim.store
        feed = state.live_feed
        if feed is None:
            raise ValueError("no live broker connected, so there is no futures pre-open price")
        live = fetch_live(feed, now)   # the network call, outside the desk lock
        with state.lock:
            inputs = gather_inputs(store, feed, now, now.date(), self.cfg, live=live)
            result = predict_batch(store.conn, store, inputs, now, "auto", cfg=self.cfg)
        n = sum(r["contracts"] for r in result["runs"])
        self.status = {"state": "predicted", "at": now.isoformat(timespec="seconds"), "batch_id": result["batch_id"],
                       "message": f"{n} contracts over {len(result['runs'])} expiries"}
        i = inputs
        self._tell(state, f"Opening model: predicted {n} contracts over {len(result['runs'])} expiries for the 9:15 "
                          f"open. Futures {i.fut_close:.1f} -> {i.fut_preopen:.1f} ({i.fut_preopen - i.fut_close:+.1f}).",
                   key=f"opening-predict-{now.date()}")

    def _score(self, state, now: datetime) -> None:
        store = state.sim.store
        feed = state.live_feed
        with state.lock:
            today = datetime.combine(now.date(), self.cfg.market_open).isoformat()
            batch_id = store.conn.execute("SELECT batch_id FROM opening_batches WHERE open_time = ? AND source = 'auto' "
                                          "ORDER BY batch_id DESC LIMIT 1", (today,)).fetchone()[0]
        if feed is None:
            raise ValueError("no live broker connected to read the first trades")
        prints, source = {}, ""
        try:
            with state.lock:
                wanted = wanted_contracts(store.conn, batch_id)
            prints, source = prints_from_candles(feed, now.date(), wanted, self.cfg, now.date()), CANDLE_SOURCE
        except Exception as err:      # a broker without candle history: the live chain below
            log.info("opening model: no candles (%s); using the live chain", err)
        if not any(prints.values()):
            if now.time() < CANDLE_WAIT and has_candles(feed):
                raise ValueError("no contract has traded yet")      # the 09:15 candles are not in yet
            frame = fetch_live(feed, now)
            prints, source = prints_from_frame(frame), f"live chain at {frame.ts:%H:%M:%S}"
        if not any(prints.values()):
            raise ValueError("no contract has traded yet")
        with state.lock:
            result = score_batch(store.conn, batch_id, prints, source, now)
        self.status = {"state": "scored", "at": now.isoformat(timespec="seconds"), "batch_id": batch_id,
                       "message": _fmt_summary(result["summary"])}
        self._tell(state, "Opening model scored: " + _fmt_summary(result["summary"]) + ".",
                   key=f"opening-score-{now.date()}")

    def _catch_up(self, state, now: datetime) -> None:
        """Score (or re-score) one recent batch from the 09:15 candles: one that was never scored, or was scored
        from a chain taken after the open had moved on."""
        store = state.sim.store
        feed = state.live_feed
        if feed is None:
            raise ValueError("no live broker connected to read the 09:15 candles")
        with state.lock:
            todo = [b for b in pending_scores(store.conn, now) if self._tries.get(b["batch_id"], 0) < GIVE_UP_TRIES]
            if not todo:
                return
            b = todo[0]
            wanted = wanted_contracts(store.conn, b["batch_id"])
        try:
            prints = prints_from_candles(feed, b["open_time"].date(), wanted, self.cfg, now.date())
            if not any(prints.values()):
                raise ValueError(f"no 09:15 candles for the {b['open_time']:%d %b} open")
        except Exception:
            self._tries[b["batch_id"]] = self._tries.get(b["batch_id"], 0) + 1
            raise
        with state.lock:
            result = score_batch(store.conn, b["batch_id"], prints, CANDLE_SOURCE, now)
        what = "re-scored" if b["scored"] else "scored"
        self.status = {"state": "scored", "at": now.isoformat(timespec="seconds"), "batch_id": b["batch_id"],
                       "message": f"{what} the {b['open_time']:%d %b} open from the 09:15 candles: "
                                  + _fmt_summary(result["summary"])}
        with state.lock:
            state._note("opening", f"Opening model {what} the {b['open_time']:%d %b} open "
                                   f"({'automatic' if b['source'] == 'auto' else 'by hand'}) from the 09:15 candles: "
                                   + _fmt_summary(result["summary"]) + ".")

    @staticmethod
    def _tell(state, text: str, key: str) -> None:
        with state.lock:
            state._note("opening", text)
        if state.notifier is not None:
            try:
                state.notifier.notify("opening", text, key=key, cooldown=6 * 3600)
            except Exception:
                pass
