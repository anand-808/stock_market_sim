"""Run the strategy reviewer (optionselling/reviewer.py) on a result and write its report.

  python tools/review_result.py RESULT.json [--fills desk.db] [--out STEM]
      any result in the reviewer's format (see reviewer.review)
  python tools/review_result.py btst-v2 [--report reports/btst_v2/data.json] [--fills desk.db] [--out STEM]
      the BTST v2 book from its report: every trade 2021-2026, the 59 test trades with their legs and costs
  python tools/review_result.py btst-v2-fixed [--report ...]
      the same book with the two stop exits booked at 15:29 re-estimated under the lab's 15:27 rule
      (tools/btst_v2_rework.py late_exits; estimates until the laptop re-runs the simulation)
  python tools/review_result.py btst-v2-rework [--rule NAME] [--report ...]
      that book with the rework chosen on 2021-2025 (tools/btst_v2_rework.py; another rule with --rule)
  python tools/review_result.py multiday-v2 [--trades data/lab/multiday/review_trades.json] [--fills desk.db] [--out STEM]
      the multi-day v2 books: the evidence recorded when it was chosen (ALGO_PROGRESS.md, 15 Dec 2026), plus the trades
      when exported on the laptop (python tools/run_multiday_tune.py export)

--fills reads the desk's fill records (the fills table: expected against filled price, with the bid and ask) so the
reviewer can use measured slippage instead of the fixed model. Reports go to reports/reviews/ unless --out is given.
Exit code 1 when the verdict is fail.
"""

from __future__ import annotations

import csv
import json
import sqlite3
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / "tools"))

from optionselling import reviewer  # noqa: E402

REVIEWS = ROOT / "reports" / "reviews"
DAILY = ROOT / "optionselling" / "trained" / "nifty_vix_daily.csv"
CAPITAL = 250_000.0
# The most Anand would accept losing has not been set yet (the risk plan asks for one day and one month). Until it is,
# the reviewer judges falls against the desk's own pause: a book pauses after a fall of 10% of its capital.
PAUSE_SHARE = 0.10
ACCEPTABLE_NOTE = ("stand-in: the desk's pause at a fall of 10% of the Rs 2.5 lakh capital, until the acceptable "
                   "day and month losses are set")


def opens(path: Path = DAILY) -> dict[str, float]:
    with open(path, newline="", encoding="utf-8") as f:
        return {r["day"]: float(r["open"]) for r in csv.DictReader(f)}


def fills_summary(db: str | Path, book: str | None = None) -> dict:
    """The fills table's summary, computed the same way as dcore::fills::summary (paper and real fills, undone exits
    left out)."""
    con = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
    try:
        rows = con.execute(
            "SELECT book, source, trade, phase, side, qty, expected, mid, bid, ask, filled, model_slip FROM fills "
            "WHERE (? IS NULL OR book = ?) ORDER BY ts, id", (book, book)).fetchall()
    finally:
        con.close()
    cancelled = [False] * len(rows)
    exits: dict[tuple, list[int]] = {}
    for i, (bk, src, tr, ph, *_rest) in enumerate(rows):
        if ph == "exit":
            exits.setdefault((bk, src, tr), []).append(i)
        elif ph == "undo":
            cancelled[i] = True
            if exits.get((bk, src, tr)):
                cancelled[exits[(bk, src, tr)].pop()] = True
    n = wq = 0
    slip = model = touch = short = rs_short = 0.0
    trades: set = set()
    for c, (bk, src, tr, ph, side, qty, exp, mid, bid, ask, filled, ms) in zip(cancelled, rows):
        if c or src == "practice":
            continue
        n += 1
        trades.add((bk, tr.split("/")[0]))
        if exp is not None:
            slip += (filled - exp) * side
        if ms is not None:
            model += ms
        t = ask if side > 0 else bid
        if t and t > 0 and mid is not None:
            wq += 1
            touch += (t - mid) * side
            short += (t - filled) * side
            rs_short += (t - filled) * side * qty
    per = lambda s, k: s / k if k else None  # noqa: E731
    return {"all": {"n": n, "with_quote": wq, "slip": per(slip, n), "model_slip": per(model, n),
                    "touch_slip": per(touch, wq), "shortfall": per(short, wq), "shortfall_rs": rs_short},
            "fills_per_trade": per(n, len(trades)) or 2.0}


# ---- BTST v2 -------------------------------------------------------------------------------------------------------

def card_trade(t: dict) -> dict:
    c = t["card"]
    legs = []
    for leg in c["legs"]:
        sign = -1 if leg["leg"].startswith("-") else 1
        legs.append({"q": sign * c["qty"], "in": leg["in"], "out": leg.get("out")})
    return {"day": c["day"], "net": c["net"], "exit_day": c["exit_ts"][:10], "costs": c["costs"], "legs": legs,
            "qty": c["qty"], "reason": c["reason"], "entry_ts": c["entry_ts"], "exit_ts": c["exit_ts"],
            "overnight": True, "side": c["side"], "stop": c["stop"], "spot_out": c["spot_out"], "margin": c["margin"],
            "mae": c.get("mae")}


def btst_v2(report: Path) -> dict:
    d = json.loads(report.read_text(encoding="utf-8"))
    cards = {c["card"]["day"]: card_trade(c) for c in d["trades"]}
    trades = [cards.get(t["day"], {"day": t["day"], "net": t["net"], "exit_day": t.get("exit"), "reason": None})
              for t in d["all"]]
    y2026 = [t for t in trades if t["day"] >= "2026-01-01"]
    sel = [t for t in trades if t["day"] < "2026-01-01"]
    return {
        "name": "BTST v2 (one BTST a day, 2% risk; report of 14 Dec 2026)",
        "capital": d.get("capital", CAPITAL),
        "acceptable_fall": PAUSE_SHARE * d.get("capital", CAPITAL),
        "acceptable_fall_note": ACCEPTABLE_NOTE,
        # the model (LightGBM, network or their average) and the bar were chosen on predictions before 2026
        "periods": {"choose": ["2021-01-01", "2025-12-31"], "test": ["2026-01-01", "2026-12-11"]},
        "trades": trades,
        "evidence": {
            "settings_tuned": 15,   # 3 models x 5 bars, chosen on 2020-2025 (run_btst_v2_lab.py report)
            "tries": 15,
            "later": [{"chosen": {"name": "2021-2025", "net": sum(t["net"] for t in sel), "n": len(sel)},
                       "later": {"name": "10 Aug-11 Dec 2026 test", "net": d["test"]["net"], "n": d["test"]["n"]}}],
            "lead": {"kept": True, "note": ("Chosen from 3 models x 5 bars on 2020-2025. On the unseen 2026 it still beat "
                                            "the first BTST model (-Rs 18,372 against -Rs 25,450; test +Rs 9,719 against "
                                            "+Rs 3,929), and random choice lost Rs 92,356 in 2026; no shuffled-label "
                                            "rerun was made.")},
        },
        "opens": opens(),
        "notes": [
            f"{len(trades)} trades 2021 to 11 Dec 2026 from the report; legs, costs and times only for the "
            f"{len(cards)} test trades (10 Aug-11 Dec 2026), so the fill checks cover those.",
            "The model and bar were chosen on 2020-2025; 2026 is the later period here. The report's own selection "
            "period (to 7 Aug 2026) was used for the profile settings.",
            "Built before the 15 Dec change that lets one lot risk up to 3%; the live book now takes more trades.",
            f"2026 so far: {len(y2026)} trades, {reviewer.rs(sum(t['net'] for t in y2026))}.",
        ],
    }


def btst_v2_fixed(report: Path) -> dict:
    """The BTST v2 book with the late stop exits re-estimated under the 15:27 rule."""
    import btst_v2_rework as rw
    result = btst_v2(report)
    late = {c["day"]: c for c in rw.late_exits(report)}
    for i, t in enumerate(result["trades"]):
        if t["day"] in late:
            result["trades"][i] = card_trade({"card": late[t["day"]]})
    test = [t for t in result["trades"] if t.get("legs")]
    result["evidence"]["later"][0]["later"]["net"] = sum(t["net"] for t in test)
    y2026 = [t for t in result["trades"] if t["day"] >= "2026-01-01"]
    result["name"] = "BTST v2 with the 15:27 rule (late stop exits re-estimated)"
    result["notes"][-1] = f"2026 so far: {len(y2026)} trades, {reviewer.rs(sum(t['net'] for t in y2026))}."
    result["notes"] += [f"{len(late)} stop exits booked after 15:27 re-estimated: " + "; ".join(
        f"{d} {reviewer.rs(c['was']['net'])} -> about {reviewer.rs(c['net'])} ({c['estimated']})" for d, c in late.items())]
    return result


def btst_v2_rework(report: Path, rule: str | None = None) -> dict:
    """The fixed book, keeping only the trades the rework's rule allows (chosen on 2021-2025 unless --rule)."""
    import btst_v2_rework as rw
    result = btst_v2_fixed(report)
    d = rw.daily()
    t = rw.with_inputs(rw.trades(report), d)
    rule = rule or rw.choose(t.assign(net=[x["net"] for x in result["trades"]]))
    kept = set(t.loc[rw.keep(t, rw.RULES[rule]), "day"].dt.strftime("%Y-%m-%d"))
    trades = [x for x in result["trades"] if x["day"] in kept]
    run = rw.run()
    sel = [x for x in trades if x["day"] <= rw.CHOOSE_END]
    test = [x for x in trades if x.get("legs")]
    wf = run["walk_forward"]
    wf_net, booked = sum(w["net"] for w in wf), sum(w["as_booked"] for w in wf)
    result.update({
        "name": f"BTST v2 reworked: {rw.LABELS[rule]} (rule '{rule}', chosen on 2021-2025)",
        "trades": trades,
    })
    ev = result["evidence"]
    ev["settings_tuned"] = ev["tries"] = 15 + len(rw.RULES) - 1     # the model's 15 plus the rework's rules
    ev["later"] = [{"chosen": {"name": "2021-2025", "net": sum(x["net"] for x in sel), "n": len(sel)},
                    "later": {"name": "10 Aug-11 Dec 2026 test", "net": sum(x["net"] for x in test), "n": len(test)}}]
    base = run["rules"][rule]["net_choose"] if rule == run["chosen"] else None
    if base is not None:
        ev["nearby"] = {"base": base, "results": [v["net_choose"] for v in run["nearby"].values()]}
        ev["shifted"] = {"base": base, "shifted": run["shifted_choose_net"]}
    ev["lead"] = {"kept": wf_net > booked, "note": (
        f"Walk-forward over 2022-2026 (each year the rule with the best total on the years before it): "
        f"{reviewer.rs(wf_net)} against {reviewer.rs(booked)} taking every trade, so picking a rule this way "
        + ("added to the result." if wf_net > booked else "did not beat taking every trade."))}
    y2026 = [x for x in trades if x["day"] >= "2026-01-01"]
    result["notes"] = [
        f"{len(trades)} of the book's trades kept by the rule; legs, costs and times only for the test trades "
        f"(10 Aug-11 Dec 2026), {len(test)} of them kept.",
        "The rule was one of " + str(len(rw.RULES)) + " fixed before scoring and chosen on 2021-2025; 2026 only "
        "scores it. Trades it skips are left flat (the model's next-best trade that day is not known here).",
        f"2026 so far: {len(y2026)} trades, {reviewer.rs(sum(x['net'] for x in y2026))}.",
    ] + result["notes"][4:]
    return result


# ---- multi-day v2 --------------------------------------------------------------------------------------------------

def multiday_v2(trades_file: Path | None) -> dict:
    """Profiles 2 and 4 (bar 0.31) as the main book; Profile 5 and Profile 3 in the evidence. The numbers are the
    walk-forward books recorded on 15 Dec 2026 (ALGO_PROGRESS.md)."""
    result = {
        "name": "Multi-day v2 (Profiles 2 and 4 at bar 0.31; Profiles 5 and 3 alongside)",
        "capital": CAPITAL,
        "acceptable_fall": PAUSE_SHARE * CAPITAL,
        "acceptable_fall_note": ACCEPTABLE_NOTE,
        "periods": {"choose": ["2021-01-01", "2025-12-31"], "test": ["2026-08-10", "2026-12-11"]},
        "trades": [],
        "evidence": {
            "settings_tuned": 27,   # 21 recipes and 6 blends, scored on 2021-25; then the bar
            "tries": 27,
            # 2021-25 is 60 months; the test (10 Aug-11 Dec 2026) about 4.1. 1 Jan-7 Aug 2026 was read for the choice.
            "later": [
                {"chosen": {"name": "Profiles 2 and 4, 2021-25", "net": 217_787, "months": 60},
                 "later": {"name": "test 10 Aug-11 Dec 2026", "net": 6_841, "months": 4.1}},
                {"chosen": {"name": "Profile 5, 2021-25", "net": 239_859, "months": 60},
                 "later": {"name": "test", "net": 9_170, "months": 4.1}},
                {"chosen": {"name": "Profile 3 (hedged), 2021-25", "net": -59_857, "n": 54},
                 "later": {"name": "test", "net": 12_093, "n": 3}},
            ],
            "lead": {"kept": False, "note": (
                "Chosen from 21 recipes and 6 blends on 2021-25. With ten fresh networks its 2021-25 lead over the first "
                "model at bar 0 (Rs 3,32,307 against Rs 1,96,127 in the search) was gone: the notes call the choice luck. "
                "Over every 2026 signal it earned Rs 216 less a signal at bar 0 (95% range -711 to 239).")},
            "seeds": {"min": 144_727, "max": 303_306, "n": 10, "base": 239_859,
                      "note": "the first model's recipe, ten networks, 2021-25 at bar 0, against Profile 5's v2 book; "
                              "the second model's ten networks were not booked one by one"},
        },
        "opens": opens(),
        "notes": [
            "The trade lists are on the laptop (data/lab/multiday): run `python tools/run_multiday_tune.py export` there, "
            "then this with --trades, for the concentration, bootstrap and fill checks.",
            "Profiles 2 and 4, 1 Jan-7 Aug 2026: -Rs 3,847; Profile 5: +Rs 7,766. That stretch was read to make the choice.",
        ],
    }
    if trades_file:
        exp = json.loads(Path(trades_file).read_text(encoding="utf-8"))
        book = exp["books"]["Profiles 2 and 4"]
        result["trades"] = book["trades"]
        if exp.get("seeds"):
            result["evidence"]["seeds"] = {"results": exp["seeds"]["Profiles 2 and 4"], "base": sum(
                t["net"] for t in book["trades"] if t["day"] <= "2025-12-31")}
        result["evidence"]["test_trades"] = sum(1 for t in book["trades"] if "2026-08-10" <= t["day"] <= "2026-12-11")
        result["notes"] = result["notes"][1:] + [f"Trades from {trades_file} (exported {exp.get('exported', '?')})."]
    return result


def main(argv: list[str]) -> int:
    if not argv:
        print(__doc__)
        return 2
    opt = lambda k: argv[argv.index(k) + 1] if k in argv else None  # noqa: E731
    what = argv[0]
    report = Path(opt("--report") or ROOT / "reports" / "btst_v2" / "data.json")
    if what == "btst-v2":
        result = btst_v2(report)
        stem = REVIEWS / "btst_v2"
    elif what == "btst-v2-fixed":
        result = btst_v2_fixed(report)
        stem = REVIEWS / "btst_v2_fixed"
    elif what == "btst-v2-rework":
        result = btst_v2_rework(report, opt("--rule"))
        stem = REVIEWS / ("btst_v2_rework" + (f"_{opt('--rule')}" if opt("--rule") else ""))
    elif what == "multiday-v2":
        tf = opt("--trades")
        result = multiday_v2(Path(tf) if tf else None)
        stem = REVIEWS / "multiday_v2"
    else:
        result = json.loads(Path(what).read_text(encoding="utf-8"))
        stem = Path(what).with_name(Path(what).stem + "_review")
    if opt("--fills"):
        result["fills"] = fills_summary(opt("--fills"), opt("--book"))
    stem = Path(opt("--out") or stem)
    ok = reviewer.gate(result, stem)
    print(f"report: {stem.with_suffix('.md')}")
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
