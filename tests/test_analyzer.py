import math
from datetime import date, timedelta

import pytest

from optionselling.analyzer import (
    BUILDUP_LABELS,
    FLAT,
    LONG_BUILD_UP,
    LONG_UNWINDING,
    SHORT_BUILD_UP,
    SHORT_COVERING,
    analyze,
    classify_buildup,
    density_levels,
    put_call_ratio,
    max_pain,
    wall_band_study,
    summary_text,
)
from optionselling.model import Kind, ChainFrame, ChainRow

H = date(2026, 12, 3)
STRIKES = [23800.0, 23900.0, 24000.0, 24100.0, 24200.0]
UPPER_OI = [100.0, 300.0, 600.0, 900.0, 700.0]
LOWER_OI = [800.0, 650.0, 500.0, 200.0, 50.0]


def hand_frame(ts, spot=24030.0, upper_oi=UPPER_OI, lower_oi=LOWER_OI, upper_ltp=None, lower_ltp=None):
    rows = []
    for i, strike in enumerate(STRIKES):
        rows.append(ChainRow(H, strike, Kind.UPPER, ltp=(upper_ltp or [250, 170, 100, 50, 20])[i],
                              bid_qty=300, ask_qty=100, volume=10 * upper_oi[i], oi=upper_oi[i]))
        rows.append(ChainRow(H, strike, Kind.LOWER, ltp=(lower_ltp or [20, 45, 80, 140, 220])[i],
                              bid_qty=100, ask_qty=200, volume=5 * lower_oi[i], oi=lower_oi[i]))
    return ChainFrame(ts=ts, spot=spot, rows=rows, vix=12.5)


@pytest.fixture
def ts(now):
    return now


def brute_force_extremum(frame):
    best = None
    for s in STRIKES:
        owed = sum(r.oi * max(s - r.strike, 0) for r in frame.rows if r.kind is Kind.UPPER)
        owed += sum(r.oi * max(r.strike - s, 0) for r in frame.rows if r.kind is Kind.LOWER)
        if best is None or owed < best[0]:
            best = (owed, s)
    return best[1]


def test_classify_buildup():
    assert classify_buildup(+5, +100) == LONG_BUILD_UP
    assert classify_buildup(-5, +100) == SHORT_BUILD_UP
    assert classify_buildup(+5, -100) == SHORT_COVERING
    assert classify_buildup(-5, -100) == LONG_UNWINDING
    assert classify_buildup(0.1, 100, price_eps=0.5) == FLAT
    assert classify_buildup(math.nan, 100) == FLAT


def test_hand_frame_levels_and_ratios(ts):
    f = hand_frame(ts)
    feats = analyze(f, expiry=H)
    assert feats.call_wall.strike == 24100.0
    assert feats.call_wall.distance_points == pytest.approx(70.0)
    assert feats.call_wall.distance_pct == pytest.approx(70.0 / 24030.0 * 100)
    assert feats.put_wall.strike == 23800.0
    assert feats.put_wall.distance_points == pytest.approx(-230.0)
    assert [p.strike for p in feats.top_walls] == [24100.0, 24200.0, 24000.0]
    assert feats.pcr_oi == pytest.approx(sum(LOWER_OI) / sum(UPPER_OI))
    assert feats.pcr_volume == pytest.approx(5 * sum(LOWER_OI) / (10 * sum(UPPER_OI)))
    assert feats.max_pain == brute_force_extremum(f)
    assert feats.max_pain_distance == pytest.approx(feats.max_pain - 24030.0)
    # 3 near steps of 100 around 24000 covers every strike: bid 5*300+5*100, ask 5*100+5*200
    assert feats.queue_imbalance == pytest.approx((2000 - 1500) / 3500)
    assert feats.queue_imbalance_by_option["24000U"] == pytest.approx(0.5)
    assert feats.volume_leader_upper == 24100.0 and feats.volume_leader_lower == 23800.0
    assert density_levels(f, H) == {"call_wall": 24100.0, "put_wall": 23800.0}
    assert all(v == 0 for v in feats.buildup_counts.values())


def test_max_pain_simple():
    rows = [ChainRow(H, 100, Kind.UPPER, oi=10), ChainRow(H, 200, Kind.UPPER, oi=1),
            ChainRow(H, 100, Kind.LOWER, oi=1), ChainRow(H, 200, Kind.LOWER, oi=10)]
    # at 100: lower 200 owes 10*100 = 1000; at 200: upper 100 owes 10*100 = 1000, ties go to the lower strike
    assert max_pain(rows) == 100
    assert put_call_ratio(rows, "oi") == pytest.approx(1.0)


def test_buildup_labels_from_previous_frame(ts):
    prev = hand_frame(ts - timedelta(minutes=3))
    upper_oi = [100.0, 350.0, 550.0, 900.0, 700.0]
    upper_ltp = [250, 180, 95, 50, 20]
    lower_oi = [850.0, 600.0, 500.0, 200.0, 50.0]
    lower_ltp = [18, 50, 80, 140, 220]
    cur = hand_frame(ts, upper_oi=upper_oi, upper_ltp=upper_ltp, lower_oi=lower_oi, lower_ltp=lower_ltp)
    feats = analyze(cur, expiry=H, prev=prev)
    by_strike = {a.strike: a for a in feats.activity}
    assert by_strike[23900.0].upper_label == LONG_BUILD_UP     # LTP 170->180, OI 300->350
    assert by_strike[24000.0].upper_label == LONG_UNWINDING    # LTP 100->95, OI 600->550
    assert by_strike[23800.0].lower_label == SHORT_BUILD_UP     # LTP 20->18, OI 800->850
    assert by_strike[23900.0].lower_label == SHORT_COVERING     # LTP 45->50, OI 650->600
    assert by_strike[24100.0].upper_label == FLAT
    assert feats.buildup_counts[LONG_BUILD_UP] == 1
    assert sum(feats.buildup_counts.values()) == 10
    assert set(feats.buildup_counts) == set(BUILDUP_LABELS)


def test_synthetic_walls_and_asymmetry(frame, priced, cfg):
    feats = analyze(frame, priced=priced, cfg=cfg)
    step = feats.strike_step
    center = round(frame.spot / step) * step
    assert feats.call_wall.strike == center + 4 * step
    assert feats.put_wall.strike == center - 6 * step
    assert feats.asymmetry > 0       # synthetic curve makes lower options richer
    assert feats.curve_asymmetry > 0
    text = summary_text(feats)
    assert "Call wall" in text and "Max pain" in text and "Cautions" in text
    flat = feats.as_dict()
    assert flat["call_wall"] == feats.call_wall.strike
    assert "count_long_build_up" in flat


def test_wall_band_study(ts):
    feats = analyze(hand_frame(ts), expiry=H)   # band 23800..24100 (width 300), spot 24030
    pairs = [(feats, 23850.0), (feats, 24050.0), (feats, 24300.0), (feats, math.nan)]
    stats = wall_band_study(pairs)
    assert stats["samples"] == 3
    assert stats["band_hit_rate"] == pytest.approx(2 / 3)
    assert stats["baseline_hit_rate"] == pytest.approx(1 / 3)   # baseline 23880..24180
    assert stats["lift"] == pytest.approx(1 / 3)
    assert wall_band_study([])["samples"] == 0
