"""Download NSE F&O end-of-day bhavcopy files and keep the Nifty futures and options rows.

    python tools/fetch_nse_fo_bhavcopy.py --start 2023-12-11 --end 2026-12-10 \
        --raw-dir C:/Users/anand/Downloads/nse_fo_bhavcopy \
        --out C:/Users/anand/Downloads/optionselling_training_data/premium/nifty_fo_eod.csv

One zip per trading day from NSE's public archive (nsearchives.nseindia.com): the UDiFF file from 8 Jul 2024,
the older fo<DD><MON><YYYY>bhav file before (each format is tried as a fallback for the other). Days with no
file (weekends, holidays) are skipped. Zips already in --raw-dir are not downloaded again.

The output has one row per Nifty contract and day, in one layout for both formats:
day, instrument (OPT / FUT), expiry, strike, kind (CE / PE, empty for futures), open, high, low, close, settle,
contracts (traded that day), oi, oi_change, underlying (UDiFF only), lot (UDiFF only). --symbol BANKNIFTY keeps Bank Nifty instead. A contract that did not trade keeps NSE's
carried-over close: filter on contracts > 0 for prices that traded that day.
"""
from __future__ import annotations

import argparse
import csv
import io
import time
import urllib.error
import urllib.request
import zipfile
from datetime import date, datetime, timedelta
from pathlib import Path

UDIFF_FROM = date(2024, 7, 8)
UA = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36"
FIELDS = ("day", "instrument", "expiry", "strike", "kind", "open", "high", "low", "close", "settle", "contracts",
          "oi", "oi_change", "underlying", "lot")
MONTHS = ("JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC")


def urls(day: date) -> list[str]:
    udiff = f"https://nsearchives.nseindia.com/content/fo/BhavCopy_NSE_FO_0_0_0_{day:%Y%m%d}_F_0000.csv.zip"
    mon = MONTHS[day.month - 1]
    old = (f"https://nsearchives.nseindia.com/content/historical/DERIVATIVES/{day.year}/{mon}/"
           f"fo{day.day:02d}{mon}{day.year}bhav.csv.zip")
    return [udiff, old] if day >= UDIFF_FROM else [old, udiff]


def fetch(day: date, raw_dir: Path, pause: float) -> Path | None:
    for url in urls(day):
        path = raw_dir / url.rsplit("/", 1)[1]
        if path.exists() and zipfile.is_zipfile(path):
            return path
        for attempt in range(3):
            req = urllib.request.Request(url, headers={"User-Agent": UA, "Accept": "*/*",
                                                       "Referer": "https://www.nseindia.com/"})
            try:
                with urllib.request.urlopen(req, timeout=60) as resp:
                    data = resp.read()
                time.sleep(pause)
                if data[:2] != b"PK":
                    break
                path.write_bytes(data)
                return path
            except urllib.error.HTTPError as err:
                time.sleep(pause)
                if err.code == 404:
                    break
                time.sleep(2 + 3 * attempt)
            except (urllib.error.URLError, TimeoutError):
                time.sleep(2 + 3 * attempt)
    return None


def _num(text) -> str:
    text = (text or "").strip()
    return "" if text in ("", "-") else text


def nifty_rows(path: Path, symbol: str = "NIFTY"):
    with zipfile.ZipFile(path) as z:
        name = z.namelist()[0]
        reader = csv.DictReader(io.TextIOWrapper(z.open(name), encoding="utf-8-sig"))
        for r in reader:
            if "TckrSymb" in r:     # UDiFF
                if r["TckrSymb"].strip() != symbol or r["FinInstrmTp"] not in ("IDO", "IDF"):
                    continue
                opt = r["FinInstrmTp"] == "IDO"
                yield {"day": r["TradDt"], "instrument": "OPT" if opt else "FUT", "expiry": r["XpryDt"],
                       "strike": _num(r["StrkPric"]) if opt else "", "kind": r["OptnTp"] if opt else "",
                       "open": _num(r["OpnPric"]), "high": _num(r["HghPric"]), "low": _num(r["LwPric"]),
                       "close": _num(r["ClsPric"]), "settle": _num(r["SttlmPric"]),
                       "contracts": _num(r["TtlTradgVol"]), "oi": _num(r["OpnIntrst"]),
                       "oi_change": _num(r["ChngInOpnIntrst"]), "underlying": _num(r["UndrlygPric"]), "lot": _num(r.get("NewBrdLotQty"))}
            else:                    # older format
                if r["SYMBOL"].strip() != symbol or r["INSTRUMENT"] not in ("OPTIDX", "FUTIDX"):
                    continue
                opt = r["INSTRUMENT"] == "OPTIDX"
                yield {"day": datetime.strptime(r["TIMESTAMP"].strip(), "%d-%b-%Y").date().isoformat(),
                       "instrument": "OPT" if opt else "FUT",
                       "expiry": datetime.strptime(r["EXPIRY_DT"].strip(), "%d-%b-%Y").date().isoformat(),
                       "strike": _num(r["STRIKE_PR"]) if opt else "", "kind": r["OPTION_TYP"] if opt else "",
                       "open": _num(r["OPEN"]), "high": _num(r["HIGH"]), "low": _num(r["LOW"]),
                       "close": _num(r["CLOSE"]), "settle": _num(r["SETTLE_PR"]), "contracts": _num(r["CONTRACTS"]),
                       "oi": _num(r["OPEN_INT"]), "oi_change": _num(r["CHG_IN_OI"]), "underlying": "", "lot": ""}


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--start", required=True)
    ap.add_argument("--end", required=True)
    ap.add_argument("--raw-dir", required=True, help="where the zips are kept")
    ap.add_argument("--out", required=True, help="the combined Nifty CSV")
    ap.add_argument("--symbol", default="NIFTY", help="index symbol in the bhavcopy: NIFTY or BANKNIFTY")
    ap.add_argument("--pause", type=float, default=0.4, help="seconds between requests")
    args = ap.parse_args()
    raw_dir = Path(args.raw_dir)
    raw_dir.mkdir(parents=True, exist_ok=True)
    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    day, end = date.fromisoformat(args.start), date.fromisoformat(args.end)
    got = missing = rows = 0
    with open(out, "w", newline="", encoding="utf-8") as fh:
        w = csv.DictWriter(fh, FIELDS, lineterminator="\n")
        w.writeheader()
        while day <= end:
            if day.weekday() < 5:
                path = fetch(day, raw_dir, args.pause)
                if path is None:
                    missing += 1
                else:
                    got += 1
                    for r in nifty_rows(path, args.symbol):
                        w.writerow(r)
                        rows += 1
                    if got % 50 == 0:
                        print(f"{day}: {got} days, {rows} Nifty rows", flush=True)
            day += timedelta(days=1)
    print(f"done: {got} trading days, {missing} weekdays without a file (holidays), {rows} Nifty rows -> {out}")


if __name__ == "__main__":
    main()
