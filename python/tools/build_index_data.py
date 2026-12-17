"""Build an index's reference files for the desk's selector (Sensex, Fin Nifty, Midcap Select, Next 50).

    python tools/build_index_data.py --key finnifty --eod <finnifty_fo_eod.csv ...> --daily-json <kite daily JSON ...>

* optionselling/trained/<key>/expiries.csv: every option expiry seen in the F&O end-of-day file, the calendar the
  labs and the desk use (the desk's rule takes over after the last one). For the NSE indices the file comes from
  tools/fetch_nse_fo_bhavcopy.py --symbol FINNIFTY (or MIDCPNIFTY, NIFTYNXT50). Sensex options trade on BSE, whose
  bhavcopy is a different file: this repo has no fetcher for it yet, so a Sensex EOD CSV in the same columns
  (instrument, expiry) has to be made first.
* optionselling/trained/<key>/<key>_vix_daily.csv (with --daily-json): Kite daily candles of the index (its token
  is in optionselling/underlyings.py) with the India VIX close taken from the Nifty history on the same day.

Bank Nifty keeps tools/build_banknifty_data.py.
"""
from __future__ import annotations

import argparse
import csv
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from optionselling import underlyings  # noqa: E402


def pick_expiries(rows: dict[str, int], weekly_until: str | None, min_rows: int = 20) -> list[str]:
    """The contracts the near-expiry trading used. Up to the last weekly expiry (or always, for an index that is
    still weekly), of two expiries within 2 days the busier one is kept; after it, one expiry a month, the
    busiest."""
    from datetime import date
    cut = weekly_until or "9999-12-31"
    out: list[str] = []
    for e in sorted(e for e, n in rows.items() if n >= min_rows and e <= cut):
        if out and (date.fromisoformat(e) - date.fromisoformat(out[-1])).days <= 2:
            if rows[e] > rows[out[-1]]:
                out[-1] = e
            continue
        out.append(e)
    months: dict[str, str] = {}
    for e, n in rows.items():
        if e > cut and n >= min_rows and (e[:7] not in months or n > rows[months[e[:7]]]):
            months[e[:7]] = e
    return out + sorted(months.values())


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--key", required=True, help="sensex, finnifty, midcpnifty or niftynxt50")
    ap.add_argument("--eod", nargs="+", required=True)
    ap.add_argument("--daily-json", nargs="*", default=[])
    args = ap.parse_args()
    u = underlyings.get(args.key)
    if u.key in ("nifty", "banknifty"):
        ap.error(f"{u.key} has its own data files; use build_banknifty_data.py for Bank Nifty")
    out_dir = u.trained_dir
    out_dir.mkdir(parents=True, exist_ok=True)
    expiries: dict[str, int] = {}
    for p in args.eod:
        with open(p, newline="", encoding="utf-8") as fh:
            for r in csv.DictReader(fh):
                if r["instrument"] == "OPT":
                    expiries[r["expiry"]] = expiries.get(r["expiry"], 0) + 1
    keep = pick_expiries(expiries, u.weekly_until.isoformat() if u.weekly_until else None)
    if not keep:
        sys.exit("no option expiries found in the EOD files")
    with open(out_dir / "expiries.csv", "w", newline="", encoding="utf-8") as fh:
        w = csv.writer(fh, lineterminator="\n")
        w.writerow(["expiry"])
        w.writerows([e] for e in keep)
    print(f"{len(keep)} expiries {keep[0]} .. {keep[-1]} -> {out_dir / 'expiries.csv'}")
    if args.daily_json:
        bars = {}
        for p in args.daily_json:
            for c in json.loads(Path(p).read_text(encoding="utf-8"))["data"]:
                bars[c["date"][:10]] = c
        with open(ROOT / "optionselling" / "trained" / "nifty_vix_daily.csv", newline="", encoding="utf-8") as fh:
            vix = {r["day"]: r["vix_close"] for r in csv.DictReader(fh)}
        target = out_dir / u.history_name
        with open(target, "w", newline="", encoding="utf-8") as fh:
            w = csv.writer(fh, lineterminator="\n")
            w.writerow(["day", "open", "high", "low", "close", "vix_close"])
            for d in sorted(bars):
                c = bars[d]
                w.writerow([d, c["open"], c["high"], c["low"], c["close"], vix.get(d, "")])
        print(f"{len(bars)} daily bars -> {target}")


if __name__ == "__main__":
    main()
