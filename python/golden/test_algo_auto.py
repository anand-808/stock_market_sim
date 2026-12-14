"""The paper loop must trade like the backtests: same entries, same exits, minute by minute."""
import sqlite3
from datetime import date, datetime, time, timedelta

import numpy as np
import pandas as pd

from optionselling import npcore
from optionselling.algo_auto import AlgoEngine, Quote, Source
from optionselling.algo_risk import EventTime, RiskLimits
from optionselling.backtest import Market, OptionPath, Setup, simulate
from optionselling.charges import Charges, Slippage
from optionselling.clock import market_zone
from optionselling.indicators import feature_frame
from optionselling.rules import Exits, starter_rules
from test_indicators import minute_bars

EXPIRY = date(2026, 12, 31)
NO_SLIP = Slippage(floor=0.0, limit_share=0.0, stop_share=0.0, cheap_floor=0.0)


def value(spot, is_call):
    return spot - 23900.0 if is_call else 24100.0 - spot


class LinearOptions:
    def path(self, mkt, i0, i1, expiry, strike, is_call):
        sl = slice(i0, i1)
        o, h, l, c = mkt.o[sl], mkt.h[sl], mkt.l[sl], mkt.c[sl]
        if is_call:
            return OptionPath(o - 23900, h - 23900, l - 23900, c - 23900, np.zeros(i1 - i0, bool))
        return OptionPath(24100 - o, 24100 - l, 24100 - h, 24100 - c, np.zeros(i1 - i0, bool))


class StubEstimator:
    def strike_for_delta(self, spot, tau, vix, is_call, target, step=50.0):
        return 24000.0

    def delta(self, spot, strike, tau, vix, is_call):
        return np.asarray(1.0 if is_call else -1.0)


class StubClock:
    def tau(self, ts, expiry):
        return 3 / 252


def bars_df(days=4, seed=5):
    m = minute_bars(days=days, seed=seed)
    return m * (24000.0 / m["close"].iloc[0])


def run_engine(m: pd.DataFrame, src: Source, limits=None, events=None, off_after=None):
    conn = sqlite3.connect(":memory:")
    eng = AlgoEngine(conn, sources=[src], limits=limits or RiskLimits(), est=StubEstimator(), clock=StubClock(),
                     charges=Charges(), slippage=NO_SLIP)
    ts = m.index.values.astype("datetime64[m]")
    o, h, l, c = (m[k].to_numpy(float) for k in ("open", "high", "low", "close"))
    zone = market_zone()
    for j in range(1, len(m)):
        start = pd.Timestamp(ts[j]).to_pydatetime()
        now = (start + timedelta(seconds=4)).replace(tzinfo=zone)
        # bars up to j-1 complete; bar j in progress (only its open is known)
        bo, bh, bl, bc = o[: j + 1].copy(), h[: j + 1].copy(), l[: j + 1].copy(), c[: j + 1].copy()
        bh[j] = bl[j] = bc[j] = bo[j]
        b = npcore.Bars(ts[: j + 1], bo, bh, bl, bc)
        spot = o[j]

        def option_bars(e, k, is_call, j=j):
            # the contract's candles so far, from the same linear model (complete bars only)
            vo, vc = value(o[:j], is_call), value(c[:j], is_call)
            vh = value(h[:j], True) if is_call else value(l[:j], False)
            vl = value(l[:j], True) if is_call else value(h[:j], False)
            return npcore.Bars(ts[:j], vo, vh, vl, vc)
        eng.step(now, b, None, None, lambda e, k, is_call: Quote(value(spot, is_call)), [EXPIRY], option_bars,
                 events, entries=off_after is None or start < off_after)
    return eng


def source_for(rule, stop=0.75, target=1.5, passed=False, expected_r=0.0):
    return Source(name=rule.name, style=rule.style, trade="buy", atr_col=rule.atr_col, window=rule.window,
                  stop_atr=stop, target_r=target, trail_after_r=1.0, trail_atr=1.0, premium_stop=0.5,
                  exit_by=time(15, 15), hold_days=0, delta=0.5, min_days_left=1.0, max_per_day=rule.max_per_day,
                  passed=passed, expected_r=expected_r)


def test_shadow_trades_match_the_backtest():
    m = bars_df(days=4, seed=5)
    rule = next(r for r in starter_rules() if r.name == "ema_cross_5m")
    rule = rule.with_(exits=Exits(stop_atr=0.75, target_r=1.5, trail_after_r=1.0, trail_atr=1.0, premium_stop=0.5))
    setup = Setup(est=StubEstimator(), clock=StubClock(), calendar=[EXPIRY], prices=LinearOptions(),
                  charges=Charges(), slippage=NO_SLIP)
    bt = simulate(rule, Market(feature_frame(m, None)), setup)
    assert len(bt) >= 3
    eng = run_engine(m, source_for(rule))
    live = eng.rows("shadow = 1")
    assert len(live) == len(bt)
    zone = market_zone()
    for (_, b), r in zip(bt.iterrows(), live):
        entry = datetime.fromtimestamp(r["entry_ts"], zone).replace(tzinfo=None, second=0)
        assert entry == b["entry_ts"].to_pydatetime(), (entry, b["entry_ts"])
        assert r["side"] == b["side"] and r["kind"] == b["kind"] and r["status"] == "closed"
        assert abs(r["spot_in"] - b["spot_in"]) < 1e-9 and abs(r["prem_in"] - b["prem_in"]) < 1e-9
        assert r["reason"] == b["reason"], (r["reason"], b["reason"])
        out = datetime.fromtimestamp(r["exit_ts"], zone).replace(tzinfo=None, second=0)
        lag = (out - b["exit_ts"].to_pydatetime()).total_seconds() / 60
        # the backtest fills a stop or target inside the bar that touches it; live acts when that bar closes
        assert lag == (0 if b["reason"] == "time" else 1), (r["reason"], lag)
        if b["reason"] == "time":
            assert abs(r["prem_out"] - b["prem_out"]) < 1e-9


def test_book_takes_only_passed_sources_and_respects_the_limits():
    m = bars_df(days=3, seed=5)
    rule = next(r for r in starter_rules() if r.name == "ema_cross_5m")
    eng = run_engine(m, source_for(rule, passed=False, expected_r=0.3))
    assert eng.rows("shadow = 0") == []                       # not passed: shadow only
    eng = run_engine(m, source_for(rule, passed=True, expected_r=0.3))
    book = eng.rows("shadow = 0")
    shadow = eng.rows("shadow = 1")
    assert 0 < len(book) <= len(shadow)
    budget = RiskLimits().risk_per_trade * RiskLimits().capital
    for r in book:
        # sized on the loss at the nearer of the Nifty stop and the premium stop
        loss_unit = min(abs(r["delta"]) * r["stop_dist"], 0.5 * r["prem_in_mid"])
        assert r["lots"] >= 1 and loss_unit * r["qty"] <= budget + 1e-6
    per_day = pd.Series([pd.Timestamp(r["entry_ts"], unit="s").date() for r in book]).value_counts()
    assert per_day.max() <= RiskLimits().max_intraday_trades
    # a tiny daily loss limit stops the book after its first losing trade of the day
    tight = RiskLimits(max_daily_loss=0.0001)
    eng = run_engine(m, source_for(rule, passed=True, expected_r=0.3), limits=tight)
    rows = eng.rows("shadow = 0")
    days: dict = {}
    for r in rows:
        d = pd.Timestamp(r["entry_ts"], unit="s").date()
        days.setdefault(d, []).append(r)
    for trades in days.values():
        losses = [k for k, t in enumerate(trades) if (t["net"] or 0) < 0]
        if losses:
            assert losses[0] == len(trades) - 1                # nothing opened after the first loss


def test_events_keep_the_book_out_but_not_the_shadows():
    m = bars_df(days=3, seed=5)
    rule = next(r for r in starter_rules() if r.name == "ema_cross_5m")
    src = source_for(rule, passed=True, expected_r=0.3)
    plain = run_engine(m, src)
    first = plain.rows("shadow = 0")[0]
    ist = lambda ts: pd.Timestamp(ts + 19800, unit="s").to_pydatetime()      # noqa: E731
    at = ist(first["entry_ts"]) + timedelta(minutes=30)       # the first book trade falls in the hour before it
    blocked = run_engine(m, src, events=[EventTime(at, "RBI policy", 3)])
    assert len(blocked.rows("shadow = 1")) == len(plain.rows("shadow = 1"))     # shadows run as in the backtest
    for r in blocked.rows("shadow = 0"):
        t, until = ist(r["entry_ts"]), ist(r["last_ts"])
        assert not (at - timedelta(minutes=60) <= t <= at + timedelta(minutes=30))
        assert not (t < at <= until)
    assert first["entry_ts"] not in {r["entry_ts"] for r in blocked.rows("shadow = 0")}
    logged = [t for (t,) in blocked.conn.execute("SELECT text FROM algo_events WHERE kind = 'decision'")]
    assert any("event blackout: RBI policy" in t for t in logged)


class FakeDesk:
    """Just enough of the desk for AlgoAuto's checks and alerts."""

    def __init__(self, tmp_path, feed=None):
        import threading
        from types import SimpleNamespace

        from optionselling.telemetry import TelemetryStore
        self.db_path = str(tmp_path / "desk.db")
        self.sim = SimpleNamespace(store=TelemetryStore(self.db_path, shared=True))
        self.lock = threading.RLock()
        self.background = True
        self.feed = feed
        self.told: list[tuple[str, str, str]] = []

    def _history_feed(self):
        return self.feed

    def _notify(self, category, text, key=None):
        self.told.append((category, text, key))


def test_preopen_check_reports_a_missing_token(tmp_path):
    from optionselling.algo_auto import AlgoAuto
    desk = FakeDesk(tmp_path)
    auto = AlgoAuto()
    now = datetime(2026, 12, 14, 9, 0, 5, tzinfo=market_zone())
    auto._preopen(desk, now)
    assert auto.preopen["ok"] is False and "INDstocks token" in auto.preopen["problems"][0]
    assert len(desk.told) == 1 and desk.told[0][0] == "algo" and "pre-open" in desk.told[0][1]
    view = auto.view(desk)
    assert view["preopen"]["problems"] and view["playbook"]["sources"] >= 1


def test_stale_bars_alert_once_a_day(tmp_path):
    from optionselling.algo_auto import AlgoAuto
    desk = FakeDesk(tmp_path)
    auto = AlgoAuto()
    z = market_zone()
    at = lambda h, m: datetime(2026, 12, 14, h, m, 4, tzinfo=z)      # noqa: E731
    auto._watch_stale(desk, at(9, 40), "2026-12-14T09:39")               # fresh
    for m in range(41, 47):                                             # stale from 09:42 (3 minutes old)
        auto._watch_stale(desk, at(9, m), "2026-12-14T09:39")
    assert desk.told == []
    auto._watch_stale(desk, at(9, 47), "2026-12-14T09:39")               # 5 minutes stale
    assert len(desk.told) == 1 and "no fresh Nifty minute bar" in desk.told[0][1]
    for m in range(48, 59):
        auto._watch_stale(desk, at(9, m), None)
    assert len(desk.told) == 1                                          # once a day
    auto._watch_stale(desk, at(15, 45), None)                           # after the close: nothing
    assert len(desk.told) == 1


def test_switched_off_opens_nothing_but_still_exits():
    m = bars_df(days=3, seed=5)
    rule = next(r for r in starter_rules() if r.name == "ema_cross_5m")
    src = source_for(rule)
    plain = run_engine(m, src)
    first = plain.rows("1 = 1")[0]
    off_at = pd.Timestamp(first["entry_ts"] + 19800 + 60, unit="s").to_pydatetime()   # just after the first entry
    eng = run_engine(m, src, off_after=off_at)
    rows = eng.rows("1 = 1")
    assert len(rows) == 1 and rows[0]["status"] == "closed"            # nothing new, and the open one exited
    assert rows[0]["reason"] == first["reason"] and rows[0]["exit_ts"] == first["exit_ts"]
