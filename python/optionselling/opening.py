"""Opening-price model: predict each Nifty option's first print at 9:15 from pre-open information.

Ported from the "Nifty option opening-price model: guide and code" (8 Nov 2026). The model is a
pricing model, not machine learning: nothing is trained, and its settings are priors.

Inputs, all known before 9:15:
  * the previous close of every strike, calls and puts, of one expiry;
  * the futures close and the futures pre-open equilibrium price (visible from about 9:08);
  * India VIX at the previous close (and live, if available);
  * daily Nifty closes, for a small realised-volatility blend.

Steps:
  1. Implied volatility from each contract's previous close (Black-76, solved backwards).
  2. Time is counted in variance minutes, not calendar days: a session counts by an intraday
     U-shape, a Muhurat session by its own weight, and each closed period adds a gap block
     (a fraction of one session's variance: `gap_overnight`, `gap_weekend`).
  3. The forward comes from put-call parity at the previous close (K + C - P), shifted by the
     futures move: F_new = F_parity + (futures pre-open - futures close).
  4. IV adjustments: smile slope from neighbouring strikes, VIX scaling (VIX_now / VIX_ref)^beta,
     a realised-volatility blend. Order-book factors default to 0 (the option book is empty
     before the open).
  5. Black-76 at the new forward and remaining variance gives the point; a Monte-Carlo over the
     futures level and the IV level gives P10 to P90.

Every prediction is compared with two baselines it must beat: the previous close, and the previous
close moved by delta times the futures move (plus the old calendar-time model).

Honest use (guide section 8): freeze the model, log the predictions before 9:15 (`log_run` keeps the
time they were made), score them against the first prints after the open, and do not re-fit the
settings before at least 5 to 10 weekend or holiday opens.
"""

from __future__ import annotations

import hashlib
import json
import math
import random
from dataclasses import asdict, dataclass, field, fields, replace
from datetime import date, datetime, time, timedelta
from pathlib import Path

from .clock import localize, trading_days
from .config import DEFAULT, Settings
from .model import Kind
from .pricing import black_76_value, norm_cdf, norm_pdf, solve_iv

SESSION_MIN = 375.0                    # 09:15-15:30
MIN_PER_YEAR = SESSION_MIN * 250.0     # trading minutes per year
PARITY_STRIKES = 12                    # strikes nearest the futures used for the parity forward
IV_VALID = 0.01                        # an IV below this came from a price at or under intrinsic: not usable
IV_FLOOR = 0.03                        # the adjusted IV never goes below this


def model_version() -> str:
    """Short hash of this file: the record of which model made a prediction."""
    return hashlib.sha256(Path(__file__).read_bytes()).hexdigest()[:10]


# --------------------------------------------------------------------------------------------
# Pricing (Black-76 on the futures, no discounting, as in the guide)
# --------------------------------------------------------------------------------------------


def _price(fwd: float, strike: float, tau: float, iv: float, kind: Kind) -> float:
    return black_76_value(fwd, strike, tau, iv, 0.0, kind)


def _implied_vol(price: float, fwd: float, strike: float, tau: float, kind: Kind) -> float:
    """The package's solver; a price at or below intrinsic falls back to the guide's bisection,
    which settles near the 0.01% floor instead of giving up."""
    iv = solve_iv(price, fwd, strike, tau, 0.0, kind, hi=6.0)
    if math.isfinite(iv):
        return iv
    lo, hi = 1e-4, 6.0
    for _ in range(120):
        mid = 0.5 * (lo + hi)
        if _price(fwd, strike, tau, mid, kind) > price:
            hi = mid
        else:
            lo = mid
    return 0.5 * (lo + hi)


def _delta_gamma(fwd: float, strike: float, tau: float, iv: float, kind: Kind) -> tuple[float, float]:
    s = iv * math.sqrt(tau)
    d1 = (math.log(fwd / strike) + 0.5 * s * s) / s
    delta = norm_cdf(d1) if kind is Kind.UPPER else norm_cdf(d1) - 1
    return delta, norm_pdf(d1) / (fwd * s)


# --------------------------------------------------------------------------------------------
# Settings (priors, not fitted)
# --------------------------------------------------------------------------------------------


@dataclass(frozen=True)
class OpeningParams:
    gap_weekend: float = 0.30    # closed-market gap variance after a weekend or holiday, fraction of a session
    gap_overnight: float = 0.25  # the same for a normal overnight gap
    muhurat_w: float = 1.00      # variance per minute in a Muhurat session vs a normal one
    vix_beta: float = 1.00       # how strongly a VIX change scales IV
    smile_beta: float = 0.50     # 0 = IV sticks to the strike, 1 = IV moves with moneyness
    w_rv: float = 0.10           # weight of realised vol in the IV blend
    k_imb: float = 0.00          # option-book imbalance: the book is empty at pre-open, so 0
    k_oi: float = 0.00           # open-interest build since the previous close (unvalidated)
    anchor: str = "parity"       # "parity": forward from the call/put closes; "futures": futures close
    iv_sd: float = 0.10          # log-sd of IV uncertainty for the band
    f_sd_pts: float = 10.0       # sd of the futures at the print vs the input level, in points
    iv_from: str = "otm"         # "otm": a strike's IV from its out-of-the-money side; "contract": each contract's
                                 # own close (the guide's method: a stale in-the-money close breaks it)
    parity_strikes: int = PARITY_STRIKES   # strikes nearest the futures for the parity forward; 0 = all (the guide)

    @classmethod
    def from_dict(cls, data: dict | None) -> "OpeningParams":
        names = {f.name for f in fields(cls)}
        return cls(**{k: v for k, v in (data or {}).items() if k in names})


# --------------------------------------------------------------------------------------------
# Variance clock
# --------------------------------------------------------------------------------------------


def _ushape(a=1.0, b=0.6, t1=0.06, t2=0.08) -> list[float]:
    w = []
    for i in range(int(SESSION_MIN)):
        x = (i + 0.5) / SESSION_MIN
        w.append(1 + a * math.exp(-x / t1) + b * math.exp(-(1 - x) / t2))
    k = SESSION_MIN / sum(w)
    cum = [0.0]
    for v in w:
        cum.append(cum[-1] + v * k)
    return cum


_CUM = _ushape()


def _naive(value) -> datetime:
    """Market-local wall time without a zone (segments and times are compared as wall time)."""
    if isinstance(value, str):
        value = datetime.fromisoformat(value)
    return value.replace(tzinfo=None) if value.tzinfo is None else localize(value).replace(tzinfo=None)


def _cum_at(m: float) -> float:
    i = int(m)
    return _CUM[i] + (m - i) * (_CUM[min(i + 1, int(SESSION_MIN))] - _CUM[i])


def _segment_var(seg: dict, t0: datetime, t1: datetime, p: OpeningParams) -> float:
    if seg["kind"] == "muhurat":
        return max((t1 - t0).total_seconds() / 60.0, 0.0) * p.muhurat_w
    s0 = _naive(seg["start"])
    i0 = min(max((t0 - s0).total_seconds() / 60.0, 0.0), SESSION_MIN)
    i1 = min(max((t1 - s0).total_seconds() / 60.0, 0.0), SESSION_MIN)
    return _cum_at(i1) - _cum_at(i0)


def remaining_var_minutes(now, segments: list[dict], p: OpeningParams, reflects_next_open: bool) -> float:
    """Remaining variance to expiry, in session-equivalent minutes."""
    now = _naive(now)
    total, seen = 0.0, False
    for seg in segments:
        end = _naive(seg["end"])
        if now >= end:
            continue
        start = _naive(seg["start"])
        if now < start:
            if not (reflects_next_open and not seen):   # a gap the price already reflects is skipped
                frac = {"weekend": p.gap_weekend, "overnight": p.gap_overnight}.get(seg.get("gap_before", "overnight"), 0.0)
                total += frac * SESSION_MIN
            t0 = start
        else:
            t0 = now
        seen = True
        total += _segment_var(seg, t0, end, p)
    return total


def tau_years(now, segments: list[dict], p: OpeningParams, reflects_next_open: bool) -> float:
    return remaining_var_minutes(now, segments, p, reflects_next_open) / MIN_PER_YEAR


def make_segments(trading_dates, first_gap: str = "overnight", session_open: time = time(9, 15),
                  session_close: time = time(15, 30)) -> list[dict]:
    """Regular sessions for each trading date up to expiry. A closed gap longer than one calendar
    day (weekend or holiday) is labelled "weekend"."""
    segs, prev = [], None
    for d in trading_dates:
        d = date.fromisoformat(d) if isinstance(d, str) else d
        gap = first_gap if prev is None else ("weekend" if (d - prev).days > 1 else "overnight")
        segs.append({"start": datetime.combine(d, session_open).isoformat(),
                     "end": datetime.combine(d, session_close).isoformat(), "kind": "normal", "gap_before": gap})
        prev = d
    return segs


# --------------------------------------------------------------------------------------------
# Realised vol
# --------------------------------------------------------------------------------------------


def ewma_vol_annual(closes: list[float], lam: float = 0.94) -> float | None:
    """EWMA realised vol of daily closes, annualised; None with fewer than 12 closes."""
    if len(closes) < 12:
        return None
    r = [math.log(closes[i] / closes[i - 1]) for i in range(1, len(closes))]
    v = sum(x * x for x in r[:10]) / 10
    for x in r[10:]:
        v = lam * v + (1 - lam) * x * x
    return math.sqrt(v * 250.0)


# --------------------------------------------------------------------------------------------
# Inputs
# --------------------------------------------------------------------------------------------


def contract_tag(strike: float, kind: Kind) -> str:
    return f"{int(round(strike))}{'CE' if kind is Kind.UPPER else 'PE'}"


def parse_tag(tag: str) -> tuple[float, Kind]:
    text = tag.strip().upper().replace(" ", "")
    for suffix, kind in (("CE", Kind.UPPER), ("PE", Kind.LOWER), ("U", Kind.UPPER), ("L", Kind.LOWER)):
        if text.endswith(suffix):
            return float(text[: -len(suffix)]), kind
    raise ValueError(f"not a contract: {tag!r} (use e.g. 25000CE or 25000PE)")


@dataclass
class OpeningSpec:
    """Everything the model needs for one open. JSON form matches the guide's spec.json, plus
    optional `closes` (daily closes for the realised-vol blend) and `expiry`."""

    id: str
    ref_time: datetime          # time of the previous close the prices come from
    open_time: datetime         # the open being predicted (09:15)
    fut_close: float
    fut_preopen: float
    ce: dict[float, float]      # strike -> previous close, calls
    pe: dict[float, float]      # strike -> previous close, puts
    segments: list[dict]        # sessions to expiry (see make_segments)
    vix_ref: float | None = None
    vix_now: float | None = None
    closes: list[float] = field(default_factory=list)
    expiry: date | None = None
    truth: dict[str, float] = field(default_factory=dict)   # "25000CE" -> first print, filled in after the open

    def parity_forward(self, strikes: int = PARITY_STRIKES) -> float | None:
        """K + C - P at the `strikes` nearest the futures, median: far strikes trade rarely and their stale
        closes would drag an average off by tens of points. strikes=0: the mean over all (the guide)."""
        both = [k for k in self.ce if k in self.pe]
        if not both:
            return None
        if strikes <= 0:
            return sum(k + self.ce[k] - self.pe[k] for k in both) / len(both)
        near = sorted(both, key=lambda k: abs(k - self.fut_close))[:strikes]
        f = sorted(k + self.ce[k] - self.pe[k] for k in near)
        mid = len(f) // 2
        return f[mid] if len(f) % 2 else 0.5 * (f[mid - 1] + f[mid])

    def to_dict(self) -> dict:
        return {"id": self.id, "ref_time": _naive(self.ref_time).isoformat(),
                "open_time": _naive(self.open_time).isoformat(), "fut_close": self.fut_close,
                "fut_preopen": self.fut_preopen, "vix_ref": self.vix_ref, "vix_now": self.vix_now,
                "ce": {_strike_key(k): v for k, v in self.ce.items()},
                "pe": {_strike_key(k): v for k, v in self.pe.items()},
                "segments": self.segments, "closes": self.closes,
                "expiry": self.expiry.isoformat() if self.expiry else None, "truth": dict(self.truth)}

    @classmethod
    def from_dict(cls, d: dict) -> "OpeningSpec":
        return cls(id=str(d["id"]), ref_time=_naive(d["ref_time"]), open_time=_naive(d["open_time"]),
                   fut_close=float(d["fut_close"]), fut_preopen=float(d["fut_preopen"]),
                   ce={float(k): float(v) for k, v in d["ce"].items()},
                   pe={float(k): float(v) for k, v in d["pe"].items()},
                   segments=list(d["segments"]), vix_ref=d.get("vix_ref"), vix_now=d.get("vix_now"),
                   closes=[float(x) for x in d.get("closes") or []],
                   expiry=date.fromisoformat(d["expiry"]) if d.get("expiry") else None,
                   truth={str(k).upper(): float(v) for k, v in (d.get("truth") or {}).items()})


def _strike_key(k: float) -> str:
    return str(int(k)) if float(k).is_integer() else str(k)


def regular_open_spec(open_date: date, expiry: date, ref_time: datetime, fut_close: float, fut_preopen: float,
                      ce: dict, pe: dict, vix_ref=None, vix_now=None, holidays=frozenset(), closes=(),
                      cfg: Settings = DEFAULT, spec_id: str | None = None) -> OpeningSpec:
    """Spec for a normal 09:15 open. The sessions run from open_date to expiry, skipping weekends
    and holidays; the gap before the open is a "weekend" one when the previous close was more than
    one calendar day earlier."""
    ref = _naive(ref_time)
    days = trading_days(open_date, expiry, holidays)
    if not days:
        raise ValueError(f"no trading day from {open_date} to expiry {expiry}")
    first_gap = "weekend" if (open_date - ref.date()).days > 1 else "overnight"
    return OpeningSpec(id=spec_id or f"{open_date.isoformat()}-open", ref_time=ref,
                       open_time=datetime.combine(open_date, cfg.market_open), fut_close=float(fut_close),
                       fut_preopen=float(fut_preopen), ce={float(k): float(v) for k, v in ce.items()},
                       pe={float(k): float(v) for k, v in pe.items()},
                       segments=make_segments(days, first_gap, cfg.market_open, cfg.market_close),
                       vix_ref=vix_ref, vix_now=vix_now, closes=list(closes), expiry=expiry)


# --------------------------------------------------------------------------------------------
# Prediction
# --------------------------------------------------------------------------------------------


@dataclass
class OpeningPrediction:
    contract: str
    strike: float
    kind: Kind
    point: float
    p10: float
    p50: float
    p90: float
    iv: float
    iv_ref: float
    delta: float
    gamma: float
    var_minutes: float
    prev_close: float
    base_delta: float
    base_calendar: float
    truth: float | None = None

    def errors(self) -> dict | None:
        if self.truth is None:
            return None
        return {"model": self.point - self.truth, "prev_close": self.prev_close - self.truth,
                "delta_adjusted": self.base_delta - self.truth, "calendar": self.base_calendar - self.truth,
                "in_band": self.p10 <= self.truth <= self.p90}

    def to_dict(self) -> dict:
        d = asdict(self)
        d["kind"] = self.kind.value
        return d


def _ref_forward(spec: OpeningSpec, p: OpeningParams) -> float:
    f_par = spec.parity_forward(p.parity_strikes)
    return f_par if p.anchor == "parity" and f_par else spec.fut_close


def _new_forward(spec: OpeningSpec, p: OpeningParams) -> float:
    """Parity forward shifted by the futures move (or the futures pre-open price itself)."""
    f_par = spec.parity_forward(p.parity_strikes)
    if p.anchor == "parity" and f_par:
        return f_par + (spec.fut_preopen - spec.fut_close)
    return spec.fut_preopen


def _strike_iv(spec: OpeningSpec, strike: float, f_ref: float, tau_ref: float, kind: Kind,
               iv_from: str = "otm") -> float | None:
    """IV at a strike from its out-of-the-money option (mostly time value, traded often); the contract's own
    close when that is missing. A call and a put at one strike share it, as put-call parity requires: a stale
    in-the-money close (at or under intrinsic) would otherwise give an IV of nearly zero. None if neither works."""
    if iv_from == "contract":
        book = spec.ce if kind is Kind.UPPER else spec.pe
        return _implied_vol(book[strike], f_ref, strike, tau_ref, kind) if strike in book else None
    otm = Kind.UPPER if strike >= f_ref else Kind.LOWER
    for k in (otm, kind):
        book = spec.ce if k is Kind.UPPER else spec.pe
        if strike in book and book[strike] > 0:
            iv = _implied_vol(book[strike], f_ref, strike, tau_ref, k)
            if math.isfinite(iv) and iv >= IV_VALID:
                return iv
    return None


def predict_contract(spec: OpeningSpec, strike: float, kind: Kind, p: OpeningParams = OpeningParams(),
                     n_mc: int = 4000, seed: int = 7, buy_qty=None, sell_qty=None, oi_chg: float = 0.0
                     ) -> OpeningPrediction:
    book = spec.ce if kind is Kind.UPPER else spec.pe
    prev = book[strike]
    strikes = sorted(book)
    i = strikes.index(strike)
    neighbours = strikes[max(0, i - 1): i + 2]

    # 1. IV anchored on the previous close (the strike's out-of-the-money side), on the variance clock, plus the
    #    local smile slope from the neighbours' usable IVs.
    tau_ref = tau_years(spec.ref_time, spec.segments, p, reflects_next_open=False)
    f_ref = _ref_forward(spec, p)
    iv_ref = _strike_iv(spec, strike, f_ref, tau_ref, kind, p.iv_from)
    if iv_ref is None:
        iv_ref = max(_implied_vol(prev, f_ref, strike, tau_ref, kind), IV_FLOOR)
    pts = [(math.log(k / f_ref), v) for k in neighbours
           if (v := _strike_iv(spec, k, f_ref, tau_ref, kind, p.iv_from)) is not None
           and (p.iv_from == "contract" or v >= IV_VALID)]
    slope = 0.0
    if len(pts) >= 2:
        mx = sum(x for x, _ in pts) / len(pts)
        my = sum(y for _, y in pts) / len(pts)
        den = sum((x - mx) ** 2 for x, _ in pts)
        slope = sum((x - mx) * (y - my) for x, y in pts) / den if den else 0.0

    # 2-4. Remaining variance at the open, the shifted forward, the IV adjustments.
    tau = tau_years(spec.open_time, spec.segments, p, reflects_next_open=True)
    fwd = _new_forward(spec, p)
    iv = iv_ref + slope * p.smile_beta * (math.log(strike / fwd) - math.log(strike / f_ref))
    if spec.vix_now and spec.vix_ref:
        iv *= (spec.vix_now / spec.vix_ref) ** p.vix_beta
    rv = ewma_vol_annual(spec.closes)
    if rv is not None:
        iv = (1 - p.w_rv) * iv + p.w_rv * rv
    imb = (buy_qty - sell_qty) / (buy_qty + sell_qty) if buy_qty is not None and sell_qty is not None \
        and (buy_qty + sell_qty) > 0 else 0.0
    iv *= 1 + p.k_imb * imb + p.k_oi * max(-1.0, min(1.0, (oi_chg or 0.0) / 0.10))
    iv = max(iv, IV_FLOOR)

    # 5. Point and band.
    point = _price(fwd, strike, tau, iv, kind)
    rng = random.Random(seed)
    sims = sorted(_price(fwd + rng.gauss(0, p.f_sd_pts), strike, tau, iv * math.exp(rng.gauss(0, p.iv_sd)), kind)
                  for _ in range(n_mc))

    def q(x: float) -> float:
        return sims[int(x * (n_mc - 1))]

    delta, gamma = _delta_gamma(fwd, strike, tau, iv, kind)

    # Baselines the model must beat.
    d_ref, _ = _delta_gamma(spec.fut_close, strike, tau_ref, iv_ref, kind)
    base_delta = max(prev + d_ref * (spec.fut_preopen - spec.fut_close), 0.0)
    expiry_end = _naive(spec.segments[-1]["end"])
    cal_ref = (expiry_end - _naive(spec.ref_time)).total_seconds() / 86400 / 365
    cal_now = (expiry_end - _naive(spec.open_time)).total_seconds() / 86400 / 365
    iv_cal = _implied_vol(prev, spec.fut_close, strike, cal_ref, kind)
    base_calendar = _price(spec.fut_preopen, strike, cal_now, iv_cal, kind)

    tag = contract_tag(strike, kind)
    return OpeningPrediction(tag, strike, kind, point, q(0.10), q(0.50), q(0.90), iv, iv_ref, delta, gamma,
                             tau * MIN_PER_YEAR, prev, base_delta, base_calendar, spec.truth.get(tag))


def predict_open(spec: OpeningSpec, p: OpeningParams = OpeningParams(), n_mc: int = 4000) -> list[OpeningPrediction]:
    """One prediction per strike with a previous close, calls then puts."""
    return [predict_contract(spec, k, kind, p, n_mc=n_mc)
            for kind, book in ((Kind.UPPER, spec.ce), (Kind.LOWER, spec.pe)) for k in sorted(book)]


def summarize(preds: list[OpeningPrediction]) -> dict:
    """Mean absolute error of the model and the baselines over the scored contracts."""
    scored = [(p, p.errors()) for p in preds if p.truth is not None]
    if not scored:
        return {"scored": 0}
    n = len(scored)
    mae = {k: sum(abs(e[k]) for _, e in scored) / n for k in ("model", "prev_close", "delta_adjusted", "calendar")}
    return {"scored": n, "mae": mae, "in_band": sum(e["in_band"] for _, e in scored),
            "prev_close_closer": sum(abs(e["prev_close"]) < abs(e["model"]) for _, e in scored)}


def loss(specs: list[OpeningSpec], p: OpeningParams) -> float:
    errs = [math.log(max(r.point, 0.05) / r.truth) ** 2
            for spec in specs for r in predict_open(spec, p) if r.truth]
    return sum(errs) / len(errs) if errs else float("inf")


CALIBRATION_GRID = {"gap_weekend": [0.0, 0.15, 0.3, 0.5, 0.8], "gap_overnight": [0.1, 0.25, 0.4],
                    "k_imb": [0.0, 0.05, 0.10, 0.2], "k_oi": [0.0, 0.05, 0.1], "vix_beta": [0.5, 1.0, 1.5]}
MIN_EVENTS_TO_FIT = 10


def calibrate(specs: list[OpeningSpec], start: OpeningParams = OpeningParams()) -> tuple[OpeningParams, float]:
    """Two coordinate-descent sweeps over CALIBRATION_GRID. With fewer than MIN_EVENTS_TO_FIT opens
    the result is noise: report it, do not adopt it."""
    best, best_l = start, loss(specs, start)
    for _ in range(2):
        for name, vals in CALIBRATION_GRID.items():
            for v in vals:
                cand = replace(best, **{name: v})
                cand_l = loss(specs, cand)
                if cand_l < best_l:
                    best, best_l = cand, cand_l
    return best, best_l


# --------------------------------------------------------------------------------------------
# Inputs from the desk's own store, and the prediction log
# --------------------------------------------------------------------------------------------

LOG_SCHEMA = """
CREATE TABLE IF NOT EXISTS opening_runs (
    run_id INTEGER PRIMARY KEY AUTOINCREMENT,
    made_at TEXT NOT NULL,          -- when the predictions were made (market-local wall time)
    open_time TEXT NOT NULL,        -- the open they are for
    spec_id TEXT NOT NULL,
    model_version TEXT NOT NULL,
    params TEXT NOT NULL,
    spec TEXT NOT NULL              -- every input, so a run can be re-scored or re-run later
);
CREATE TABLE IF NOT EXISTS opening_predictions (
    run_id INTEGER NOT NULL REFERENCES opening_runs (run_id),
    contract TEXT NOT NULL,
    point REAL, p10 REAL, p50 REAL, p90 REAL,
    prev_close REAL, base_delta REAL, base_calendar REAL, iv REAL,
    actual REAL,                    -- the first print, filled in by score_run
    actual_source TEXT,
    PRIMARY KEY (run_id, contract)
);
CREATE TABLE IF NOT EXISTS opening_batches (
    batch_id INTEGER PRIMARY KEY AUTOINCREMENT,
    made_at TEXT NOT NULL,
    open_time TEXT NOT NULL,
    source TEXT NOT NULL,           -- "auto" (the desk at 9:10) or "manual"
    inputs TEXT NOT NULL,           -- what was fetched or typed, and where it came from
    scored_at TEXT,
    score_source TEXT
);
"""


SCORES_SCHEMA = """
CREATE TABLE IF NOT EXISTS opening_scores (
    run_id INTEGER PRIMARY KEY REFERENCES opening_runs (run_id),
    batch_id INTEGER,
    open_date TEXT NOT NULL,
    expiry TEXT,
    scored_at TEXT NOT NULL,
    source TEXT,
    model_version TEXT,
    gap REAL,                       -- futures pre-open minus close
    contracts INTEGER NOT NULL,     -- contracts with a first print
    mae_model REAL, mae_prev_close REAL, mae_delta REAL, mae_calendar REAL,
    bias_model REAL,                -- mean of (predicted - actual): above 0 means the model guessed high
    mape_model REAL,                -- mean of |predicted - actual| / actual
    in_band INTEGER                 -- first prints inside P10-P90
);
"""

# One row per scored contract with everything known about it: the data set for improving the model.
ERRORS_VIEW = """
CREATE VIEW opening_errors AS
SELECT substr(r.open_time, 1, 10) AS open_date, r.expiry,
       CAST(julianday(r.expiry) - julianday(substr(r.open_time, 1, 10)) AS INTEGER) AS days_to_expiry,
       b.source AS run_source, r.model_version, r.made_at, r.run_id, p.contract,
       CAST(substr(p.contract, 1, length(p.contract) - 2) AS REAL) AS strike, substr(p.contract, -2) AS kind,
       json_extract(r.spec, '$.fut_close') AS fut_close, json_extract(r.spec, '$.fut_preopen') AS fut_preopen,
       json_extract(r.spec, '$.fut_preopen') - json_extract(r.spec, '$.fut_close') AS gap,
       json_extract(r.spec, '$.vix_ref') AS vix_ref, json_extract(r.spec, '$.vix_now') AS vix_now,
       p.prev_close, p.point, p.p10, p.p50, p.p90, p.iv, p.iv_ref, p.delta, p.gamma, p.var_minutes,
       p.base_delta, p.base_calendar, p.actual, p.actual_source,
       p.point - p.actual AS error, abs(p.point - p.actual) AS abs_error,
       (p.point - p.actual) / p.actual AS pct_error,
       p.prev_close - p.actual AS prev_close_error, p.base_delta - p.actual AS delta_error,
       CASE WHEN p.actual BETWEEN p.p10 AND p.p90 THEN 1 ELSE 0 END AS in_band
FROM opening_predictions p
JOIN opening_runs r ON r.run_id = p.run_id
LEFT JOIN opening_batches b ON b.batch_id = r.batch_id
WHERE p.actual IS NOT NULL AND p.actual > 0
"""


def ensure_log_schema(conn) -> None:
    """The log tables, with the columns later versions added (one run per expiry, in a batch; the
    features of every prediction; daily scores; the opening_errors view)."""
    conn.executescript(LOG_SCHEMA + SCORES_SCHEMA)
    for table, columns in (("opening_runs", ("batch_id INTEGER", "expiry TEXT")),
                           ("opening_predictions", ("iv_ref REAL", "delta REAL", "gamma REAL", "var_minutes REAL"))):
        have = {r[1] for r in conn.execute(f"PRAGMA table_info({table})")}
        for column in columns:
            if column.split()[0] not in have:
                conn.execute(f"ALTER TABLE {table} ADD COLUMN {column}")
    row = conn.execute("SELECT sql FROM sqlite_master WHERE type = 'view' AND name = 'opening_errors'").fetchone()
    if row is None or row[0].strip() != ERRORS_VIEW.strip():
        conn.execute("DROP VIEW IF EXISTS opening_errors")
        conn.execute(ERRORS_VIEW)
    conn.commit()


def spec_from_store(store, open_date: date, fut_preopen: float, vix_now: float | None = None,
                    fut_close: float | None = None, expiry: date | None = None, strikes_each_side: int | None = 6,
                    cfg: Settings = DEFAULT) -> OpeningSpec:
    """Build the spec from the last snapshot before the open: its calls and puts of the nearest
    expiry (last traded prices), futures and VIX, plus the store's daily closes and holidays."""
    open_dt = datetime.combine(open_date, cfg.market_open)
    caps = store.captures_between(localize(open_dt - timedelta(days=10), cfg), localize(open_dt, cfg))
    if not caps:
        raise ValueError(f"no snapshot in the 10 days before {open_dt:%Y-%m-%d %H:%M}; run the data logger first")
    frame = store.load_frame(caps[-1]["capture_id"])
    expiry = expiry or frame.nearest_expiry(open_date)
    if expiry is None:
        raise ValueError(f"the snapshot at {frame.ts:%Y-%m-%d %H:%M} has no expiry on or after {open_date}")
    f_close = fut_close if fut_close is not None else frame.futures
    if f_close is None or not math.isfinite(f_close):
        raise ValueError("the last snapshot has no futures price; give the futures close (--fut-close)")

    def closes_of(kind: Kind) -> dict[float, float]:
        out = {}
        for r in frame.rows_for(expiry, kind):
            px = r.ltp if math.isfinite(r.ltp) and r.ltp > 0 else r.mid()
            if math.isfinite(px) and px > 0:
                out[r.strike] = px
        return out

    ce, pe = closes_of(Kind.UPPER), closes_of(Kind.LOWER)
    common = sorted(set(ce) & set(pe), key=lambda k: abs(k - f_close))
    if not common:
        raise ValueError(f"no strike of {expiry} has both a call and a put price")
    atm = common[0]
    ladder = sorted(set(ce) | set(pe))
    i = ladder.index(atm)
    keep = set(ladder if strikes_each_side is None else ladder[max(0, i - strikes_each_side): i + strikes_each_side + 1])
    bars = store.daily_bars(end=open_date - timedelta(days=1))
    closes = [b["close"] for b in bars[-51:] if b.get("close")]
    vix_ref = frame.vix if math.isfinite(frame.vix) else None
    return regular_open_spec(open_date, expiry, frame.ts, f_close, fut_preopen,
                             {k: v for k, v in ce.items() if k in keep}, {k: v for k, v in pe.items() if k in keep},
                             vix_ref=vix_ref, vix_now=vix_now, holidays=store.holidays(), closes=closes, cfg=cfg)


def log_run(conn, spec: OpeningSpec, preds: list[OpeningPrediction], p: OpeningParams,
            made_at: datetime, batch_id: int | None = None) -> int:
    ensure_log_schema(conn)
    with conn:
        cur = conn.execute(
            "INSERT INTO opening_runs (made_at, open_time, spec_id, model_version, params, spec, batch_id, expiry) "
            "VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            (_naive(made_at).isoformat(timespec="seconds"), _naive(spec.open_time).isoformat(), spec.id,
             model_version(), json.dumps(asdict(p)), json.dumps(spec.to_dict()), batch_id,
             spec.expiry.isoformat() if spec.expiry else None))
        run_id = int(cur.lastrowid)
        conn.executemany(
            "INSERT INTO opening_predictions (run_id, contract, point, p10, p50, p90, prev_close, base_delta, "
            "base_calendar, iv, iv_ref, delta, gamma, var_minutes) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            [(run_id, r.contract, r.point, r.p10, r.p50, r.p90, r.prev_close, r.base_delta, r.base_calendar, r.iv,
              r.iv_ref, r.delta, r.gamma, r.var_minutes) for r in preds])
    return run_id


RUN_FIELDS = ("run_id", "made_at", "open_time", "spec_id", "model_version", "batch_id", "expiry", "contracts", "scored")


def runs(conn) -> list[dict]:
    ensure_log_schema(conn)
    rows = conn.execute(
        "SELECT r.run_id, r.made_at, r.open_time, r.spec_id, r.model_version, r.batch_id, r.expiry, "
        "COUNT(p.contract), COUNT(p.actual) FROM opening_runs r LEFT JOIN opening_predictions p ON p.run_id = r.run_id "
        "GROUP BY r.run_id ORDER BY r.run_id").fetchall()
    return [dict(zip(RUN_FIELDS, r)) for r in rows]


def load_run(conn, run_id: int) -> tuple[OpeningSpec, OpeningParams, dict]:
    ensure_log_schema(conn)
    row = conn.execute("SELECT made_at, model_version, params, spec FROM opening_runs WHERE run_id = ?",
                       (run_id,)).fetchone()
    if row is None:
        raise ValueError(f"no opening run {run_id}")
    spec = OpeningSpec.from_dict(json.loads(row[3]))
    for contract, actual in conn.execute(
            "SELECT contract, actual FROM opening_predictions WHERE run_id = ? AND actual IS NOT NULL", (run_id,)):
        spec.truth[contract] = actual
    return spec, OpeningParams.from_dict(json.loads(row[2])), {"made_at": row[0], "model_version": row[1]}


def first_prints_from_store(store, open_date: date, within_minutes: float = 3.0,
                            cfg: Settings = DEFAULT, expiry: date | None = None) -> tuple[dict[str, float], str]:
    """Last traded prices in the first snapshot at or after 9:15, if it is within `within_minutes`
    of the open. Only an approximation of the first print: say so in the score."""
    open_dt = datetime.combine(open_date, cfg.market_open)
    caps = store.captures_between(localize(open_dt, cfg), localize(open_dt + timedelta(minutes=within_minutes), cfg))
    if not caps:
        return {}, ""
    frame = store.load_frame(caps[0]["capture_id"])
    expiry = expiry or frame.nearest_expiry(open_date)
    prints = {contract_tag(r.strike, r.kind): r.ltp for r in frame.rows
              if r.expiry == expiry and math.isfinite(r.ltp) and r.ltp > 0}
    return prints, f"snapshot {frame.ts:%H:%M:%S}"


def is_stale_print(price: float, prev_close: float | None) -> bool:
    """A last price exactly equal to the previous close is the broker repeating yesterday's close for a
    contract that has not traded yet today, not a first print. (A real trade at exactly the old close is
    rare, and losing it costs one row; counting untraded contracts would make the close look perfect.)"""
    return prev_close is not None and math.isfinite(prev_close) and abs(price - prev_close) < 1e-9


def score_run(conn, run_id: int, prints: dict[str, float], source: str, n_mc: int = 4000) -> list[OpeningPrediction]:
    """Store the first prints for a run and return its predictions, scored."""
    spec, p, _ = load_run(conn, run_id)
    closes = dict(conn.execute("SELECT contract, prev_close FROM opening_predictions WHERE run_id = ?", (run_id,)))
    wanted = {}
    for tag, px in prints.items():
        strike, kind = parse_tag(tag)
        t = contract_tag(strike, kind)
        if t in closes and px is not None and not is_stale_print(float(px), closes[t]):
            wanted[t] = float(px)
    # A new score replaces the old one: earlier first prints (and the day's summary) go.
    with conn:
        conn.execute("UPDATE opening_predictions SET actual = NULL, actual_source = NULL WHERE run_id = ?", (run_id,))
        conn.execute("DELETE FROM opening_scores WHERE run_id = ?", (run_id,))
        conn.executemany("UPDATE opening_predictions SET actual = ?, actual_source = ? WHERE run_id = ? AND contract = ?",
                         [(px, source, run_id, t) for t, px in wanted.items()])
    spec.truth.clear()
    spec.truth.update(wanted)
    preds = stored_predictions(conn, run_id)     # what was predicted before the open, not today's code re-run
    save_score(conn, run_id, spec, preds, source)
    return preds


def stored_predictions(conn, run_id: int) -> list[OpeningPrediction]:
    """The predictions saved for a run before the open, with their first prints."""
    rows = conn.execute("SELECT contract, point, p10, p50, p90, prev_close, base_delta, base_calendar, iv, actual "
                        "FROM opening_predictions WHERE run_id = ?", (run_id,)).fetchall()
    out = []
    for tag, point, p10, p50, p90, prev, bd, bc, iv, actual in rows:
        strike, kind = parse_tag(tag)
        out.append(OpeningPrediction(tag, strike, kind, point, p10, p50, p90, iv if iv is not None else math.nan,
                                     math.nan, math.nan, math.nan, math.nan, prev, bd, bc, actual))
    return sorted(out, key=lambda r: (r.kind.value, r.strike))


def save_score(conn, run_id: int, spec: OpeningSpec, preds: list[OpeningPrediction], source: str,
               scored_at: datetime | None = None) -> dict | None:
    """The day's error for one run (one expiry), kept in opening_scores to follow the model over time."""
    scored = [(r, r.errors()) for r in preds if r.truth]
    if not scored:
        return None
    n = len(scored)
    row = conn.execute("SELECT batch_id, model_version FROM opening_runs WHERE run_id = ?", (run_id,)).fetchone()
    rec = {
        "run_id": run_id, "batch_id": row[0] if row else None, "open_date": spec.open_time.date().isoformat(),
        "expiry": spec.expiry.isoformat() if spec.expiry else None,
        "scored_at": (scored_at or datetime.now()).replace(tzinfo=None).isoformat(timespec="seconds"),
        "source": source, "model_version": row[1] if row else model_version(),
        "gap": spec.fut_preopen - spec.fut_close, "contracts": n,
        "mae_model": sum(abs(e["model"]) for _, e in scored) / n,
        "mae_prev_close": sum(abs(e["prev_close"]) for _, e in scored) / n,
        "mae_delta": sum(abs(e["delta_adjusted"]) for _, e in scored) / n,
        "mae_calendar": sum(abs(e["calendar"]) for _, e in scored) / n,
        "bias_model": sum(e["model"] for _, e in scored) / n,
        "mape_model": sum(abs(e["model"]) / r.truth for r, e in scored) / n,
        "in_band": sum(e["in_band"] for _, e in scored),
    }
    with conn:
        conn.execute(f"INSERT OR REPLACE INTO opening_scores ({', '.join(rec)}) VALUES ({', '.join('?' * len(rec))})",
                     tuple(rec.values()))
    return rec


def daily_scores(conn, limit: int = 120) -> list[dict]:
    """The saved daily errors, newest first: one batch per open (the automatic run when it was scored, else the
    latest scored one), with the errors as a share of the price: the sum of the misses over the sum of the
    first prints (a 1-point miss on a 5-rupee option does not count as 20%), and the median miss in %."""
    ensure_log_schema(conn)
    cur = conn.execute("SELECT s.*, b.source AS batch_source FROM opening_scores s "
                       "LEFT JOIN opening_batches b ON b.batch_id = s.batch_id ORDER BY s.open_date DESC, s.expiry")
    names = [d[0] for d in cur.description]
    rows = [dict(zip(names, r)) for r in cur.fetchall()]
    chosen: dict[str, int | None] = {}
    for r in sorted(rows, key=lambda r: (r["batch_source"] != "auto", -(r["batch_id"] or 0))):
        chosen.setdefault(r["open_date"], r["batch_id"])
    out = []
    for r in rows:
        if r["batch_id"] != chosen[r["open_date"]]:
            continue
        got = conn.execute("SELECT point, prev_close, base_delta, actual FROM opening_predictions "
                           "WHERE run_id = ? AND actual IS NOT NULL AND actual > 0", (r["run_id"],)).fetchall()
        total = sum(a for *_, a in got)
        if total > 0:
            r["pct_model"] = sum(abs(pt - a) for pt, _, _, a in got) / total
            r["pct_prev_close"] = sum(abs(pc - a) for _, pc, _, a in got) / total
            r["pct_delta"] = sum(abs(bd - a) for _, _, bd, a in got if bd is not None) / total
            pcts = sorted(abs(pt - a) / a for pt, _, _, a in got)
            r["pct_median"] = pcts[len(pcts) // 2]
        out.append(r)
    return out[:limit]


def error_rows(conn, since: date | None = None) -> tuple[list[str], list[tuple]]:
    """Every scored contract (the opening_errors view), oldest first, plus a moneyness column."""
    ensure_log_schema(conn)
    cur = conn.execute("SELECT * FROM opening_errors WHERE open_date >= ? ORDER BY open_date, expiry, strike, kind",
                       ((since or date(2000, 1, 1)).isoformat(),))
    names = [d[0] for d in cur.description]
    i_k, i_f = names.index("strike"), names.index("fut_preopen")
    rows = [(*r, (r[i_k] / r[i_f] - 1) if r[i_f] else None) for r in cur.fetchall()]
    return names + ["moneyness"], rows


def write_errors_csv(conn, path, since: date | None = None) -> int:
    import csv

    names, rows = error_rows(conn, since)
    with open(path, "w", newline="", encoding="utf-8") as fh:
        w = csv.writer(fh)
        w.writerow(names)
        w.writerows(rows)
    return len(rows)


# --------------------------------------------------------------------------------------------
# The guide's built-in case: Diwali Muhurat open, 8 Nov 2026 (in-sample: the model was written
# after seeing this day)
# --------------------------------------------------------------------------------------------

MUHURAT_CLOSES = [
    24334.55, 24207.75, 24090.85, 24175.65, 24080.4, 24055.8, 23914.45, 23873.45, 23897.7, 23779.15, 23635.1,
    23431.5, 23477.8, 23398.1, 23118.6, 23217.6, 23270.6, 23346.4, 23414.3, 23329.0, 23446.8, 23063.1, 23140.5,
    22780.25, 22716.2, 22620.45, 22421.95, 22555.75, 22776.1, 22603.05, 22231.8, 22520.45, 22363.35, 22721.95,
    22622.7, 22997.35, 23146.15, 22888.95, 22811.35, 22687.65, 22600.0, 22753.2, 22749.75, 22698.85, 22936.75,
    23053.1, 23440.8, 23810.85, 23960.6, 24536.6, 25030.35]

MUHURAT_2026 = {
    "id": "2026-11-08-muhurat",
    "ref_time": "2026-11-06T15:30:00", "open_time": "2026-11-08T14:20:00",
    "fut_close": 25032.4, "fut_preopen": 25055.0, "vix_ref": 17.47, "vix_now": None,
    "ce": {"24800": 286.35, "24900": 223.25, "25000": 169.4, "25100": 125.95, "25150": 107.95, "25200": 92.6},
    "pe": {"24800": 89.2, "24900": 124.7, "25000": 169.4, "25100": 226.45, "25200": 292.0},
    "segments": [
        {"start": "2026-11-08T14:20:00", "end": "2026-11-08T15:40:00", "kind": "muhurat", "gap_before": "weekend"},
        {"start": "2026-11-09T09:15:00", "end": "2026-11-09T15:30:00", "kind": "normal", "gap_before": "overnight"},
    ],
    "closes": MUHURAT_CLOSES,
    "expiry": "2026-11-09",
    "truth": {"24900CE": 220.0, "24900PE": 98.25, "25000CE": 159.0, "25000PE": 135.5,
              "25100CE": 127.45, "25100PE": 216.2, "25150CE": 106.9},
}


def muhurat_case() -> OpeningSpec:
    return OpeningSpec.from_dict(MUHURAT_2026)
