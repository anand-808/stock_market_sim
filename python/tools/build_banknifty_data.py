"""Build Bank Nifty's reference files from the downloaded data.

    python tools/build_banknifty_data.py --eod <banknifty_fo_eod_2015_2023.csv> <banknifty_fo_eod.csv> \
        --daily-json <kite daily JSON files ...>

* optionselling/trained/banknifty/expiries.csv: every Bank Nifty option expiry seen in the NSE F&O bhavcopy
  (files from tools/fetch_nse_fo_bhavcopy.py --symbol BANKNIFTY), the calendar the labs and the estimator use.
* optionselling/trained/banknifty/banknifty_vix_daily.csv (with --daily-json): Kite daily candles of NIFTY BANK
  (token 260105) with the India VIX close taken from the Nifty history on the same day.
"""
from __future__ import annotations

import argparse
import csv
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "optionselling" / "trained" / "banknifty"


WEEKLY_UNTIL = "2024-11-13"


def pick_expiries(rows: dict[str, int]) -> list[str]:
    """The contracts the near-expiry trading used: long-dated options listed under an older weekday rule
    (a Thursday next to a Wednesday or Tuesday expiry) are dropped. Up to the last weekly expiry, of two
    expiries within 2 days the busier one is kept; after it, one expiry a month, the busiest."""
    from datetime import date
    out: list[str] = []
    for e in sorted(e for e, n in rows.items() if n >= 20 and e <= WEEKLY_UNTIL):
        if out and (date.fromisoformat(e) - date.fromisoformat(out[-1])).days <= 2:
            if rows[e] > rows[out[-1]]:
                out[-1] = e
            continue
        out.append(e)
    months: dict[str, str] = {}
    for e, n in rows.items():
        if e > WEEKLY_UNTIL and n >= 20 and (e[:7] not in months or n > rows[months[e[:7]]]):
            months[e[:7]] = e
    return out + sorted(months.values())


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--eod", nargs="+", required=True)
    ap.add_argument("--daily-json", nargs="*", default=[])
    args = ap.parse_args()
    OUT.mkdir(parents=True, exist_ok=True)
    expiries: dict[str, int] = {}
    for p in args.eod:
        with open(p, newline="", encoding="utf-8") as fh:
            for r in csv.DictReader(fh):
                if r["instrument"] == "OPT":
                    expiries[r["expiry"]] = expiries.get(r["expiry"], 0) + 1
    keep = pick_expiries(expiries)
    with open(OUT / "expiries.csv", "w", newline="", encoding="utf-8") as fh:
        w = csv.writer(fh, lineterminator="\n")
        w.writerow(["expiry"])
        w.writerows([e] for e in keep)
    print(f"{len(keep)} expiries {keep[0]} .. {keep[-1]} -> {OUT / 'expiries.csv'}")
    if args.daily_json:
        bars = {}
        for p in args.daily_json:
            for c in json.loads(Path(p).read_text(encoding="utf-8"))["data"]:
                bars[c["date"][:10]] = c
        with open(ROOT / "optionselling" / "trained" / "nifty_vix_daily.csv", newline="", encoding="utf-8") as fh:
            vix = {r["day"]: r["vix_close"] for r in csv.DictReader(fh)}
        with open(OUT / "banknifty_vix_daily.csv", "w", newline="", encoding="utf-8") as fh:
            w = csv.writer(fh, lineterminator="\n")
            w.writerow(["day", "open", "high", "low", "close", "vix_close"])
            for d in sorted(bars):
                c = bars[d]
                w.writerow([d, c["open"], c["high"], c["low"], c["close"], vix.get(d, "")])
        print(f"{len(bars)} daily bars -> {OUT / 'banknifty_vix_daily.csv'}")


if __name__ == "__main__":
    main()
