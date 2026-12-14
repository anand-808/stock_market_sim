"""BTST v2's readings on made-up bars: nothing looks past the entry bar, and each reading says what it should."""

from datetime import date, datetime, time, timedelta
from types import SimpleNamespace

import numpy as np

from optionselling import btst_v2 as v2

N_MIN = 375


def make_bars(closes_by_day=None, n_days=40, seed=3):
    rng = np.random.default_rng(seed)
    days, o, h, l, c, minute, day_id = [], [], [], [], [], [], []
    d, px = date(2026, 9, 1), 25_000.0
    for k in range(n_days):
        while d.weekday() >= 5:
            d += timedelta(days=1)
        days.append(d)
        target = closes_by_day[k] if closes_by_day is not None else None
        steps = rng.normal(0, 4, N_MIN)
        if target is not None:
            steps += (target - px - steps.sum()) / N_MIN
        for m in range(N_MIN):
            op = px
            px = px + steps[m]
            o.append(op), c.append(px), h.append(max(op, px) + 1), l.append(min(op, px) - 1)
            minute.append(m), day_id.append(k)
        d += timedelta(days=1)
    day_id = np.array(day_id)
    starts = np.searchsorted(day_id, np.arange(n_days), side="left")
    ends = np.searchsorted(day_id, np.arange(n_days), side="right")
    return v2.Bars(np.array(o), np.array(h), np.array(l), np.array(c), np.array(minute), day_id, days, starts, ends)


def world(events=()):
    rows, d, spx = [], date(2026, 7, 1), 6000.0
    while d < date(2026, 12, 31):
        if d.weekday() < 5:
            spx *= 1.001
            rows.append({"day": d.isoformat(), "spx": spx, "ndx": spx * 3, "us_vix": 15.0, "nikkei": 40_000.0})
        d += timedelta(days=1)
    return v2.World(rows, list(events))


def test_four_hour_candles_and_atr():
    b = make_bars()
    assert len(b.h4_o) == 2 * len(b.days)
    assert b.minute[b.h4_last[0]] == v2.H4_SPLIT - 1 and b.minute[b.h4_last[1]] == N_MIN - 1
    assert np.isnan(b.atr_prev[0]) and np.all(b.atr_prev[1:] > 0)


def test_nothing_past_the_entry_bar():
    b = make_bars()
    k = 35
    i = b.at(k, time(15, 15))
    nd = b.days[k + 1]
    w = world()
    before = v2.features_at(b, i, nd, w, 14.0)
    b2 = make_bars()
    for arr in (b2.o, b2.h, b2.l, b2.c):
        arr[i + 1:] += 500.0                     # the rest of the session and the days after change wildly
    b2.__post_init__()
    after = v2.features_at(b2, i, nd, w, 14.0)
    assert before == after


def test_streak_and_reversal_into_monday():
    closes = [25_000 + 10 * k for k in range(30)] + [25_400, 25_300, 25_200, 25_100, 25_000, 25_000]
    b = make_bars(closes, n_days=len(closes))
    k = len(closes) - 2                          # the fifth falling session
    i = b.at(k, time(15, 25))
    f = v2.streaks(b, i, k, 50.0, b.days[k] + timedelta(days=3))
    assert f["streak"] <= -4 and f["rev_signal"] == 1.0
    assert f["gap_days"] == 3 and f["next_monday"] == (b.days[k].weekday() == 4)


def test_fibonacci_and_zones():
    hh = np.array([120, 110, 105, 150, 180, 200, 190, 170], float)
    ll = np.array([100, 95, 90, 120, 160, 185, 160, 140], float)
    f = v2.fib(hh, ll, 145.0, 10.0, "f4")        # low 90 then high 200: an up swing, 145 is 50% back
    assert f["f4_dir"] == 1.0 and f["f4_near"] == 0.5 and f["f4_golden"] == 1.0 and abs(f["f4_retr"] - 0.5) < 1e-9
    zs = v2.zones([100.0, 101.0, 102.0, 150.0], 10.0)
    assert zs == [(101.0, 3), (150.0, 1)]


def test_world_reads_only_what_is_known():
    fomc = SimpleNamespace(day="2026-11-19", at="00:30", category="fed", importance=3)
    w = world([fomc])
    now = datetime(2026, 11, 18, 15, 25)
    g = w.at(now, datetime(2026, 11, 19, 9, 30), 14.0)
    assert g["ev_overnight"] == 3 and g["ev_fed_overnight"] == 1 and g["has_global"] == 1
    assert abs(g["us_ret1"] - 0.001) < 1e-6 and g["crisis"] == 0
    assert w.at(now, datetime(2026, 11, 19, 9, 30), 27.0)["crisis"] == 1      # India VIX 27


def test_sided_and_rule_book():
    b = make_bars()
    k = 30
    f = v2.features_at(b, b.at(k, time(15, 25)), b.days[k + 1], world(), 14.0)
    up, dn = v2.sided(f, 1), v2.sided(f, -1)
    assert up["lh_ret_s"] == -dn["lh_ret_s"] and up["room_dist"] == f["z_res_dist"] and dn["room_dist"] == f["z_sup_dist"]
    assert set(up) == set(v2.SIDED_OUT)
    assert v2.rule_side({**f, "crisis": 1.0}) == 0
    calm = {**f, "crisis": 0.0, "rev_signal": 0.0, "lh_ret": 0.5, "z_res_dist": 2.0, "z_res_str": 3.0}
    assert v2.rule_side(calm) == 1
    assert v2.rule_side({**calm, "z_res_dist": 0.2}) == 0                     # a held resistance just ahead


def test_event_times_as_text_or_time():
    a = SimpleNamespace(day="2026-11-19", at="00:30", category="fed", importance=3)
    b = SimpleNamespace(day=date(2026, 11, 19), at=time(0, 30), category="fed", importance=3)
    for e in (a, b):
        g = world([e]).at(datetime(2026, 11, 18, 15, 25), datetime(2026, 11, 19, 9, 30), 14.0)
        assert g["ev_overnight"] == 3, e
