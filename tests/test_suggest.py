"""Best for now: every strategy scored for the situation, the front-runners simulated, the best three."""
import json
from datetime import date

import pytest

from optionselling.picker import Situation, _clean
from optionselling.strategies import FULL_LIBRARY, build, payoff_at_expiry
from optionselling.suggest import LATE_MINUTES, fit, holding_view, profile, suggest
from optionselling.volatility import synthetic_daily_bars


def sit(**kw) -> Situation:
    base = dict(day="2026-11-30", spot=24000.0, regime="calm", regime_probability=0.9, regime_source="given", trend=0,
                trend_z=0.2, strong_trend=False, iv=0.14, forecast=0.11, iv_gap=0.03, iv_verdict="rich",
                call_wall=24300.0, put_wall=23700.0, inside_range=True, event=None, sharp_fall=False,
                iv_spiked=False)
    base.update(kw)
    return Situation(**base)


@pytest.fixture
def profiles(priced, cfg):
    out = {}
    for key, t in FULL_LIBRARY.items():
        b = build(t, priced, priced.nearest_expiry(), cfg=cfg)
        out[key] = (t.family, profile(b, priced, *holding_view(t.family, 2, 0.12)))
    return out


def fits(profiles, s, sessions_left=2, minutes_left=300):
    return {k: fit(p, s, fam, sessions_left, minutes_left) for k, (fam, p) in profiles.items()}


def test_profiles_point_the_right_way(profiles):
    p = {k: v[1] for k, v in profiles.items()}
    assert p["long_call"].direction > 0.5 and p["long_put"].direction < -0.5
    assert p["bull_put_spread"].direction > 0.3 and p["bear_call_spread"].direction < -0.3
    assert p["short_straddle"].volatility < -0.5 and p["long_straddle"].volatility > 0.5
    assert abs(p["iron_condor"].direction) < 0.3 and p["iron_condor"].defined_risk
    assert not p["short_strangle"].defined_risk and p["short_strangle"].theta > 0 > p["long_strangle"].theta


def test_trend_favours_strategies_that_lean_with_it(profiles):
    up = fits(profiles, sit(regime="trending", trend=1, trend_z=1.8))
    down = fits(profiles, sit(regime="trending", trend=-1, trend_z=-1.8))
    assert up["bull_put_spread"].score > up["bear_call_spread"].score
    assert up["bull_put_spread"].score > up["iron_condor"].score          # a trend can run through a range trade
    assert down["bear_call_spread"].score > down["bull_put_spread"].score
    assert down["bear_put_spread"].score > down["bull_call_spread"].score
    assert any("trend up" in t for _, t in up["bull_put_spread"].reasons)


def test_rich_iv_favours_selling_volatility_and_cheap_iv_buying_it(profiles):
    rich = fits(profiles, sit())
    cheap = fits(profiles, sit(iv=0.10, forecast=0.13, iv_gap=-0.03, iv_verdict="cheap"))
    assert rich["iron_condor"].score > rich["long_iron_condor"].score
    assert rich["short_straddle"].score > rich["long_straddle"].score
    assert cheap["long_straddle"].score > rich["long_straddle"].score
    assert cheap["short_straddle"].score < rich["short_straddle"].score


def test_event_and_stress_cut_open_risk(profiles):
    calm = fits(profiles, sit())
    event = fits(profiles, sit(event="RBI policy"))
    stressed = fits(profiles, sit(regime="stressed"))
    assert event["short_strangle"].score < calm["short_strangle"].score - 0.25
    assert abs(event["iron_condor"].score - calm["iron_condor"].score) < 0.05
    assert stressed["short_strangle"].score < calm["short_strangle"].score
    assert any("RBI policy" in t for _, t in event["short_strangle"].reasons)


def test_the_clock_and_expiry_count(profiles):
    s = sit(regime="trending", trend=1, trend_z=1.8)
    morning = fits(profiles, s, minutes_left=300)
    late = fits(profiles, s, minutes_left=LATE_MINUTES - 15)
    assert late["long_call"].score < morning["long_call"].score - 0.25          # little session left for a buy
    assert late["bull_put_spread"].score == morning["bull_put_spread"].score     # a sale is held to expiry
    near, later = fits(profiles, sit(), sessions_left=1), fits(profiles, sit(), sessions_left=2)
    assert near["short_straddle"].score < later["short_straddle"].score                  # expiry-day gamma
    assert near["long_straddle"].score < later["long_straddle"].score                    # bought time melts
    assert near["iron_condor"].score == later["iron_condor"].score                       # capped: no penalty


@pytest.fixture
def bars():
    return synthetic_daily_bars(date(2025, 1, 1), 160, seed=5)


def test_suggest_gives_three_ranked_with_reasons_and_numbers(priced, bars, cfg):
    r = suggest(priced, bars, cfg=cfg)
    assert r["considered"] == len(FULL_LIBRARY) and r["evaluated"] >= 3
    top = r["top"]
    assert len(top) == 3 and all(x["key"] in FULL_LIBRARY for x in top)
    assert all(x["reasons"] and x["numbers"].get("prob_profit") is not None for x in top)
    unblocked = [x for x in top if not x["blocked"]]
    assert [x["score"] for x in unblocked] == sorted((x["score"] for x in unblocked), reverse=True)
    assert r["no_trade"]["best"] in (True, False) and r["next"]
    # one of each payoff: no two shown strategies end the same
    spot = priced.frame.spot
    grid = [spot * (0.85 + 0.01 * i) for i in range(31)]
    shown = [build(FULL_LIBRARY[x["key"]], priced, priced.nearest_expiry(), cfg=cfg) for x in top]
    ends = [tuple(round(v) for v in payoff_at_expiry(b, grid)) for b in shown]
    assert len(set(ends)) == 3 and r["shown_once"] >= 1
    json.dumps(_clean(r), allow_nan=False)


def test_a_major_headline_says_stand_aside(priced, bars, cfg, now):
    from optionselling.news import NewsItem

    item = NewsItem(ts=now, headline="Exchange halts trading after a system failure", source="test", importance=3,
                    sentiment=-0.9)
    r = suggest(priced, bars, now, news=[item], cfg=cfg, evaluate=2)
    assert r["no_trade"]["best"] is True and "headline" in r["no_trade"]["reasons"][0]
    assert len(r["top"]) == 3                       # the best three are still there, for if you do trade
