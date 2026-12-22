"""The phase 2 stock models: weights, forecaster panel, trades, lists, roll-up, chart pictures, results nights, tags."""
import numpy as np
import pandas as pd
import pytest

from optionselling import chart_image as ci
from optionselling import index_rollup as ru
from optionselling import index_weights as iw
from optionselling import results_nights as rn
from optionselling import stock_forecaster as sf


def bars(n=700, seed=0, start="2022-01-03", vol=0.015):
    rng = np.random.default_rng(seed)
    r = rng.normal(0.0003, vol, n)
    c = 100 * np.exp(np.cumsum(r))
    o = np.r_[100, c[:-1]] * np.exp(rng.normal(0, vol / 4, n))
    h, lo = np.maximum(o, c) * (1 + rng.uniform(0, vol, n)), np.minimum(o, c) * (1 - rng.uniform(0, vol, n))
    return pd.DataFrame({"open": o, "high": h, "low": lo, "close": c, "volume": rng.uniform(1e7, 3e7, n)},
                        index=pd.bdate_range(start, periods=n, name="day"))


@pytest.fixture(scope="module")
def world():
    names = ["HDFCBANK", "ICICIBANK", "SBIN", "AXISBANK", "INFY", "TCS", "WIPRO", "HCLTECH"]
    stocks = {s: bars(seed=i + 1) for i, s in enumerate(names)}
    nifty = bars(seed=99, vol=0.008)
    vix = pd.Series(15 + np.random.default_rng(5).normal(0, 1, len(nifty)), index=nifty.index)
    return stocks, nifty, vix


@pytest.fixture(scope="module")
def panel(world):
    return sf.panel(*world)


# ---- weights

def test_lists_are_full_and_scaled():
    for index, n in (("nifty", {50}), ("banknifty", {12, 14})):
        w = iw.lists(index)
        assert set(w.notna().sum(axis=1)) <= n
        assert np.allclose(w.sum(axis=1), 100)


def test_members_walk_back_through_the_changes():
    days = pd.DatetimeIndex(["2020-03-18", "2020-03-19", "2026-09-29", "2026-09-30"])
    m = iw.members("nifty", days)
    assert m["YESBANK"].tolist() == [True, False, False, False]
    assert m["SHREECEM"].tolist() == [False, True, False, False]
    assert m["WIPRO"].tolist() == [True, True, True, False] and m["BSE"].tolist() == [False, False, False, True]
    assert (m.sum(axis=1) == 50).all()


def test_weights_move_only_with_price_after_the_last_list():
    w = iw.lists("banknifty").iloc[-1].dropna()
    days = pd.DatetimeIndex(["2026-11-30", "2026-12-01"])
    px = pd.DataFrame(100.0, index=days, columns=w.index)
    px.loc["2026-12-01", "HDFCBANK"] = 110.0
    d = iw.daily("banknifty", px, live=True)
    assert d.iloc[0]["HDFCBANK"] == pytest.approx(w["HDFCBANK"] / 100)
    h = w["HDFCBANK"] * 1.1
    assert d.iloc[1]["HDFCBANK"] == pytest.approx(h / (100 - w["HDFCBANK"] + h))
    assert np.allclose(d.sum(axis=1), 1)


# ---- forecaster

def test_inputs_do_not_look_ahead(world, panel):
    """Cutting the history at a day must leave every input of that day unchanged."""
    stocks, nifty, vix = world
    day = nifty.index[600]
    cut = sf.panel({s: d[:day] for s, d in stocks.items()}, nifty[:day], vix[:day])
    f = sf.inputs(panel)
    a = panel[panel["day"] == day].set_index("symbol")[f]
    b = cut[cut["day"] == day].set_index("symbol")[f]
    pd.testing.assert_frame_equal(a, b)
    assert cut[cut["day"] == day]["y_up"].isna().all()


def test_outcomes_are_the_next_five_closes(world, panel):
    df = world[0]["TCS"]
    r = panel[(panel["symbol"] == "TCS")].iloc[100]
    i = df.index.get_loc(r["day"])
    fut = np.log(df["close"].iloc[i + 1:i + 6] / df["close"].iloc[i]) / r["normal_day"]
    assert r["t_up5"] == pytest.approx(fut.max(), rel=1e-4) and r["t_dn5"] == pytest.approx(fut.min(), rel=1e-4)
    assert r["y_up"] == float(fut.max() >= sf.BIG)


def test_names_and_sectors_are_not_inputs(panel):
    assert not {"symbol", "sector", "f_symbol", "f_sector"} & set(sf.inputs(panel))


def test_a_split_left_in_is_joined_and_a_crash_is_kept():
    d = bars(200)
    s = d.copy()
    s.loc[s.index[:100], ["open", "high", "low", "close"]] *= 2
    j = sf.join_breaks(s)
    r = np.log(j["close"]).diff().abs()
    assert r.max() < 0.12
    crash = d.copy()
    crash.loc[crash.index[100]:, ["open", "high", "low", "close"]] *= 0.5
    crash.iloc[100, 0] = crash.iloc[99, 3]                       # opened flat, fell during the day
    pd.testing.assert_frame_equal(sf.join_breaks(crash), crash)


def test_standard_trade_paths():
    o = np.array([[0, 0.5, 0, 0, 0], [0, -1.8, 0, 0, 0], [0, 0, 0, 0, 0], [0, 0, 0, 0, 0]], float)
    c = np.array([[0.4, 1, 1, 1, 1], [0, 0, 0, 0, 0], [0, 0, 0, 0, 0.7], [0, 0, 0, 0, 0]], float)
    fav = np.array([[1, 2.5, 1, 1, 1], [0, 0, 0, 0, 0], [1, 1, 1, 1, 1], [3, 0, 0, 0, 0]], float)
    adv = np.array([[0, 0, 0, 0, 0], [0, -2, 0, 0, 0], [0, 0, 0, 0, 0], [-1.2, 0, 0, 0, 0]], float)
    assert sf._paths(o, c, fav, adv, 2.0).tolist() == [2.0, -1.8, 0.7, -1.0]    # target, gap past stop, time, both


def test_lists_are_separate_ranked_and_mark_watch_only(panel):
    d = panel[panel["day"] == panel["day"].iloc[-1]].copy()
    n = len(d)
    d["p_up"], d["p_dn"] = np.linspace(0.05, 0.4, n), np.linspace(0.4, 0.05, n)
    d["up5"], d["dn5"], d["base_up"], d["base_dn"] = 2.0, -2.0, 0.11, 0.11
    out = sf.lists(d, fo=set(d["symbol"]) - {d["symbol"].iloc[0]})
    assert [r["rank"] for r in out["up"]] == list(range(1, len(out["up"]) + 1))
    assert all(a["confidence"] >= b["confidence"] for a, b in zip(out["down"], out["down"][1:]))
    assert out["down"][0]["watch_only"] and not out["down"][0]["tradable"]
    assert not any(r["watch_only"] for r in out["up"])
    assert out["up"][0]["expected_move_pct"] > 0 > out["down"][0]["expected_move_pct"]


def test_day_scores_reads_a_perfect_ranking():
    p = pd.DataFrame({"day": np.repeat(pd.bdate_range("2024-01-01", periods=5), 40), "y": ([1.0] * 5 + [0.0] * 35) * 5})
    p["s"] = -np.tile(np.arange(40), 5).astype(float)
    r = sf.day_scores(p, "s", "y", 5)
    assert r["hit"] == 1.0 and r["auc_in_day"] == 1.0 and r["base"] == pytest.approx(0.125)


# ---- roll-up

def test_rollup_is_the_weighted_sum():
    day = pd.Timestamp("2026-12-01")
    p = pd.DataFrame({"day": day, "symbol": ["A", "B"], "p_up": [0.3, 0.1], "p_dn": [0.1, 0.2], "up5": [2.0, 1.0],
                      "dn5": [-1.0, -2.0], "ret1": [0.1, -0.1], "f_hi20": [0.5, -1.0], "f_lo20": [3.0, -0.2]})
    w = pd.DataFrame({"A": [0.75], "B": [0.25]}, index=[day])
    r = ru.columns(p, w, pd.Series([0.2], index=[day])).iloc[0]
    assert r["ru_lean"] == pytest.approx(0.75 * 0.2 - 0.25 * 0.1)
    assert r["ru_break_up"] == 0.75 and r["ru_break_dn"] == 0.25 and r["ru_share_up"] == 0.75 and r["ru_results"] == 0.2


def test_rollup_needs_most_of_the_weight():
    day = pd.Timestamp("2026-12-01")
    p = pd.DataFrame({"day": [day], "symbol": ["A"], "p_up": [0.3], "p_dn": [0.1], "up5": [2.0], "dn5": [-1.0], "ret1": [0.1],
                      "f_hi20": [0.5], "f_lo20": [3.0]})
    assert ru.columns(p, pd.DataFrame({"A": [0.5], "B": [0.5]}, index=[day])).empty


# ---- pictures

def test_picture_draws_the_candles():
    b = ci.Bars.of({"X": bars(100)})
    img = ci.draw(b, np.array([99]))[0]
    assert img.shape == (ci.HEIGHT, ci.WIDTH) and set(np.unique(img)) == {0, 1}
    top = img[: ci.HEIGHT - ci.VOL_H - 1]
    assert top[0].any() and top[-1].any()                       # scaled to the window's own high and low
    win = slice(100 - ci.BARS, 100)
    hi = int(np.argmax(np.maximum(b.h[win], b.ma[win])))
    assert top[0, 3 * hi:3 * hi + 3].any()
    tall = int(np.argmax(b.v[win]))
    assert img[ci.HEIGHT - ci.VOL_H:, 3 * tall + 1].all()        # the busiest day's bar fills the volume strip


# ---- results nights

def test_results_load_lands_on_the_night_that_spans_the_date():
    days = pd.DatetimeIndex(["2026-10-15", "2026-10-16", "2026-10-19"])      # Thu, Fri, Mon
    w = pd.DataFrame({"HDFCBANK": 0.2, "ICICIBANK": 0.15}, index=days)
    r = pd.DataFrame({"symbol": ["HDFCBANK", "ICICIBANK"], "day": pd.to_datetime(["2026-10-17", "2026-10-15"])})
    assert rn.load(w, r).tolist() == [0.15, 0.2, 0.0]


def test_results_rule_only_cuts():
    assert rn.rule(0.25, 0.2, 0.5) == 0.5 and rn.rule(0.1, 0.2, 0.5) == 1.0


# ---- filing tags

@pytest.mark.parametrize("text,want", [
    ("Larsen & Toubro bags orders worth Rs 2,500 crore in the Middle East", "order_win"),
    ("The company has received a letter of award from NHAI", "order_win"),
    ("Unaudited financial results for the quarter ended September 30, 2026", "results"),
    ("Intimation of Board Meeting to consider raising of funds", "results_date"),
    ("USFDA issues Form 483 with 5 observations for the Goa plant", "regulator"),
    ("Receipt of show cause notice from SEBI", "regulator"),
    ("Resignation of Mr. A B as Chief Financial Officer", "management"),
    ("Resignation of Statutory Auditors", "auditor"),
    ("Default in payment of interest on NCDs", "default"),
    ("Interim dividend of Rs 5 per share", "payout"),
    ("Newspaper advertisement", "other"),
])
def test_filing_tags(text, want):
    from optionselling import filings
    assert filings.tag(text) == want


def test_filings_only_cut_risk_for_bad_news_and_count_from_the_right_session():
    from optionselling import filings
    assert filings.risk("Show cause notice from SEBI") and filings.risk("Resignation of the Managing Director")
    assert not filings.risk("Company bags order") and not filings.risk("Appointment of independent director")
    days = pd.DatetimeIndex(["2026-12-17", "2026-12-18", "2026-12-21"])
    ts = pd.Series(pd.to_datetime(["2026-12-17 11:00", "2026-12-17 18:00", "2026-12-19 10:00", "2026-12-21 16:00"]))
    got = filings.session_of(ts, days)
    assert [str(x)[:10] for x in got] == ["2026-12-17", "2026-12-18", "2026-12-21", "NaT"]
    p = pd.DataFrame({"day": days, "symbol": "LT"})
    f = filings.features(p, pd.DataFrame({"symbol": "LT", "ts": ts, "category": "", "text": "bags order"}))
    assert f["f_fil_order_win"].tolist() == [1, 2, 3] and f["f_fil_risk"].sum() == 0


# ---- the picker's learned ranking

def test_the_whole_table_scan_equals_the_desks_scan(world, panel):
    from optionselling import picker_rank as pr
    from optionselling import stock_picker as sp
    d = pr.scan(panel)
    seen = 0
    for i in range(0, len(panel), 97):
        r = panel.iloc[i]
        b = world[0][r["symbol"]].reset_index()
        t = int(np.flatnonzero(b["day"] == r["day"])[0])
        m = sp.measures_at(sp._arrays(b), t)
        x, s = d.iloc[i], sp.score_v0(m)
        for k in ("vol_ratio", "range_atr", "gap_atr", "move_atr", "ret5_atr", "close_loc"):
            assert x[k] == pytest.approx(getattr(m, k), rel=1e-3, abs=1e-3), k
        assert (x["break20"], x["break55"]) == (m.break20, m.break55)
        assert x["v0_score"] == pytest.approx(s.score * s.direction, abs=2e-3)
        seen += 1
    assert seen > 30


def test_candidates_mirror_the_two_sides(panel):
    from optionselling import picker_rank as pr
    p = panel[panel["day"] > "2024-06-01"].assign(p_up=0.2, p_dn=0.1, up5=1.5, dn5=-1.0, ret1=0.05, r_up=1.0, r_dn=-1.0, cost_r=0.04)
    c = pr.candidates(p)
    up, dn = c[c["side"] == 1], c[c["side"] == -1]
    assert len(up) == len(dn) > 0
    assert np.allclose(up["lean"], 0.1) and np.allclose(dn["lean"], -0.1)
    assert np.allclose(up["r"], 0.96) and np.allclose(dn["r"], -1.04)
    assert np.allclose(up["side_move"].to_numpy(), -dn["side_move"].to_numpy())
    best = pr.top(c, c["lean"], 5)
    assert (best["side"] == 1).all() and best.groupby("day").size().max() <= 5
    assert not best.duplicated(["day", "symbol"]).any()
