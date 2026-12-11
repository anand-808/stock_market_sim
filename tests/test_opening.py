import json
from datetime import date, datetime

import pytest

from optionselling import cli
from optionselling.clock import market_zone
from optionselling.feeds import SyntheticFeed
from optionselling.model import Kind
from optionselling.opening import (OpeningParams, OpeningSpec, calibrate, contract_tag, first_prints_from_store,
                                   load_run, log_run, make_segments, muhurat_case, parse_tag, predict_open,
                                   remaining_var_minutes, runs, score_run, spec_from_store, summarize)
from optionselling.telemetry import TelemetryStore

# The guide's results on the Muhurat open of 8 Nov 2026 (section 6).
GUIDE_POINTS = {"24900CE": 221.0, "25000CE": 164.1, "25100CE": 118.5, "25150CE": 99.7,
                "24900PE": 99.8, "25000PE": 141.7, "25100PE": 196.5}


GUIDE = OpeningParams(iv_from="contract", parity_strikes=0)     # the guide's own method


def test_reproduces_the_guides_muhurat_results():
    preds = {p.contract: p for p in predict_open(muhurat_case(), GUIDE)}
    for tag, want in GUIDE_POINTS.items():
        assert preds[tag].point == pytest.approx(want, abs=0.06), tag
    s = summarize(list(preds.values()))
    assert s["scored"] == 7 and s["in_band"] == 7 and s["prev_close_closer"] == 3
    assert s["mae"]["model"] == pytest.approx(7.1, abs=0.05)
    assert s["mae"]["prev_close"] == pytest.approx(12.4, abs=0.05)
    assert s["mae"]["calendar"] == pytest.approx(51.6, abs=0.05)


def test_only_the_weekend_gap_moves_the_answer_much():
    spec = muhurat_case()
    base = summarize(predict_open(spec))["mae"]["model"]
    no_gap = summarize(predict_open(spec, OpeningParams(gap_weekend=0.0)))["mae"]["model"]
    smile = summarize(predict_open(spec, OpeningParams(smile_beta=0.0)))["mae"]["model"]
    assert no_gap > base + 3          # guide: 0 -> MAE about 12
    assert abs(smile - base) < 0.5    # guide: every other setting moves it by under 0.5


def test_variance_clock_weekend_gap_and_segments():
    segs = make_segments([date(2026, 12, 4), date(2026, 12, 7)])
    assert segs[1]["gap_before"] == "weekend" and segs[0]["gap_before"] == "overnight"
    p = OpeningParams()
    at_open = remaining_var_minutes("2026-12-04T09:15:00", segs, p, reflects_next_open=True)
    before = remaining_var_minutes("2026-12-03T15:30:00", segs, p, reflects_next_open=False)
    assert at_open == pytest.approx(375 + 0.30 * 375 + 375)        # this session, weekend gap, Monday
    assert before == pytest.approx(at_open + 0.25 * 375)           # plus the overnight gap still to come
    assert parse_tag("25000 ce") == (25000.0, Kind.UPPER) and contract_tag(24900, Kind.LOWER) == "24900PE"


def test_spec_json_round_trip():
    spec = muhurat_case()
    again = OpeningSpec.from_dict(json.loads(json.dumps(spec.to_dict())))
    assert [p.point for p in predict_open(again)] == [p.point for p in predict_open(spec)]


def _store(tmp_path, cfg):
    zone = market_zone(cfg)
    store = TelemetryStore(tmp_path / "desk.db", cfg)
    feed = SyntheticFeed(seed=3, move_spot=False, cfg=cfg)
    store.save_frame(feed.fetch_frame(datetime(2026, 12, 4, 15, 29, tzinfo=zone)))      # Friday close
    store.save_frame(feed.fetch_frame(datetime(2026, 12, 7, 9, 16, tzinfo=zone)))       # Monday, first minutes
    return store


def test_predict_from_the_store_log_and_score(tmp_path, cfg):
    store = _store(tmp_path, cfg)
    try:
        spec = spec_from_store(store, date(2026, 12, 7), fut_preopen=24060.0, strikes_each_side=3, cfg=cfg)
        assert spec.ref_time == datetime(2026, 12, 4, 15, 29)
        assert spec.expiry == date(2026, 12, 7) and spec.segments[0]["gap_before"] == "weekend"
        assert len(spec.ce) == 7 and len(spec.pe) == 7 and spec.vix_ref == 13.0
        preds = predict_open(spec)
        assert all(p.p10 <= p.point <= p.p90 for p in preds)

        run_id = log_run(store.conn, spec, preds, OpeningParams(), datetime(2026, 12, 7, 9, 10))
        assert runs(store.conn)[0]["made_at"] == "2026-12-07T09:10:00"
        prints, source = first_prints_from_store(store, date(2026, 12, 7), cfg=cfg)
        assert source == "snapshot 09:16:00" and prints
        scored = score_run(store.conn, run_id, prints, source)
        assert summarize(scored)["scored"] == len(preds)
        again, params, meta = load_run(store.conn, run_id)
        assert again.truth and params == OpeningParams() and meta["made_at"] == "2026-12-07T09:10:00"
        best, _ = calibrate([again])
        assert isinstance(best, OpeningParams)
    finally:
        store.close()


def test_cli_predict_and_score(tmp_path, cfg, capsys):
    _store(tmp_path, cfg).close()
    db = str(tmp_path / "desk.db")
    cli.main(["opening", "predict", "--db", db, "--open-date", "2026-12-07", "--fut-preopen", "24060",
              "--strikes", "2", "--save-spec", str(tmp_path / "spec.json")])
    out = capsys.readouterr().out
    assert "logged as run 1" in out and "made after the open" in out
    truth = tmp_path / "truth.json"
    truth.write_text(json.dumps({"24000CE": 60.0}))
    cli.main(["opening", "score", "--db", db, "--truth", str(truth)])
    assert "scored 1" in capsys.readouterr().out
    cli.main(["opening", "predict", "--spec", str(tmp_path / "spec.json"), "--db", db, "--no-log"])
    assert "logged" not in capsys.readouterr().out


def test_stale_in_the_money_close_does_not_break_the_iv():
    """A deep in-the-money call whose close sits under intrinsic (it did not trade near the close) used to get an
    IV of about zero, and its neighbour a negative one through the smile slope. Its IV now comes from the
    out-of-the-money put at the same strike, as put-call parity requires."""
    spec = muhurat_case()
    low = min(spec.ce)
    fwd = spec.parity_forward()
    spec.ce[low] = max(fwd - low - 30.0, 1.0)            # 30 points under intrinsic: a stale close
    preds = {p.contract: p for p in predict_open(spec)}
    for p in preds.values():
        assert p.iv >= 0.03
    tag = f"{int(low)}CE"
    put = preds[f"{int(low)}PE"]
    assert preds[tag].iv == pytest.approx(put.iv, rel=1e-9)
    assert preds[tag].point - put.point == pytest.approx(spec.parity_forward() - low + (spec.fut_preopen - spec.fut_close), abs=1.0)
    guide = {p.contract: p for p in predict_open(spec, GUIDE)}
    assert guide[tag].iv_ref < 0.01                       # what the guide's method made of it
    s = summarize(list(preds.values()))
    assert s["mae"]["model"] < 9.0
