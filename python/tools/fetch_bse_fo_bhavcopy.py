"""Download BSE F&O end-of-day files and keep the Sensex futures and options rows.

    python tools/fetch_bse_fo_bhavcopy.py --start 2023-05-15 --end 2026-12-21 \
        --raw-dir C:/Users/anand/Downloads/bse_fo_bhavcopy \
        --out C:/Users/anand/Downloads/optionselling_training_data/sensex/premium/sensex_fo_eod.csv

One file per trading day from BSE's public download folder. Three layouts are known and tried in this order:
  * UDiFF from 8 Jul 2024: BhavCopy_BSE_FO_0_0_0_<YYYYMMDD>_F_0000.CSV (a plain CSV, the same columns as NSE's);
  * the market summary before it: MS_<YYYYMMDD>-01.csv ("Asset Code" BSX is Sensex, "Product Type" IO / IF);
  * the older bhavcopy<DD-MM-YY>.zip.
Files already in --raw-dir are not downloaded again. Columns are found by name, so a layout that changes its order
still reads; a file whose columns are not recognised is kept, counted and named at the end, never skipped silently.
Sensex weekly options restarted on 15 May 2023: nothing useful is expected before it. How far back BSE still serves
the older files is not known here (BSE is blocked from the cloud machine): the closing line says the first day found.

The output has the columns of tools/fetch_nse_fo_bhavcopy.py, so everything that reads an NSE chain reads this one.
SENSEX 50 (SX50) and BANKEX are other contracts and are left out.
"""
from __future__ import annotations

import argparse
import csv
import io
import sys
import time
import urllib.error
import urllib.request
import zipfile
from datetime import date, datetime, timedelta
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from fetch_nse_fo_bhavcopy import FIELDS, UA, UDIFF_FROM  # noqa: E402

BASE = "https://www.bseindia.com/download/Bhavcopy/Derivative/"
FIRST_WEEKLY = date(2023, 5, 15)
SYMBOLS = {"SENSEX": "BSX", "BANKEX": "BKX"}       # UDiFF ticker -> the older files' asset code
DAY_FORMATS = ("%Y-%m-%d", "%d %b %Y", "%d-%b-%Y", "%d/%m/%Y", "%d-%m-%Y", "%d %B %Y", "%d-%b-%y", "%Y%m%d")

# our field -> the names it has in the older layouts (compared in lower case, letters and digits only)
OLD_NAMES = {
    "day": ("marketsummarydate", "tradedate", "date", "tradingdate"),
    "asset": ("assetcode", "underlyingassetcode", "productcode", "underlying"),
    "type": ("producttype", "instrumenttype"),
    "expiry": ("expirydate", "expiry"),
    "strike": ("strikeprice", "strike"),
    "kind": ("optiontypecallput", "optiontype", "callput"),
    "open": ("openprice", "open"), "high": ("highprice", "high"), "low": ("lowprice", "low"),
    "close": ("closeprice", "close"), "settle": ("settlementprice", "settleprice"),
    "contracts": ("totaltradedquantity", "nooftradedcontracts", "tradedquantity", "noofcontracts", "volume"),
    "oi": ("openinterest",), "oi_change": ("changeinopeninterest", "changeinoi"),
    "underlying": ("underlyingclose", "underlyingcloseprice", "underlyingprice"),
}


class UnknownLayout(ValueError):
    pass


def names(day: date) -> list[str]:
    udiff = f"BhavCopy_BSE_FO_0_0_0_{day:%Y%m%d}_F_0000.CSV"
    old = [f"MS_{day:%Y%m%d}-01.csv", f"bhavcopy{day:%d-%m-%y}.zip"]
    return [udiff] + old if day >= UDIFF_FROM else old + [udiff]


def is_data(name: str, data: bytes) -> bool:
    """BSE answers a missing file with an HTML page (often status 200): only a zip or a CSV header counts."""
    if name.endswith(".zip"):
        return data[:2] == b"PK"
    head = data[:400].lstrip(b"\xef\xbb\xbf \r\n").lower()
    return bool(head) and not head.startswith(b"<") and b"," in head and b"<html" not in head


def fetch(day: date, raw_dir: Path, pause: float, offline: bool = False) -> Path | None:
    for name in names(day):
        path = raw_dir / name
        if path.exists() and is_data(name, path.read_bytes()[:400]):
            return path
    if offline:
        return None
    for name in names(day):
        for attempt in range(3):
            req = urllib.request.Request(BASE + name, headers={"User-Agent": UA, "Accept": "*/*",
                                                               "Referer": "https://www.bseindia.com/"})
            try:
                with urllib.request.urlopen(req, timeout=60) as resp:
                    data = resp.read()
                time.sleep(pause)
                if not is_data(name, data):
                    break
                (raw_dir / name).write_bytes(data)
                return raw_dir / name
            except urllib.error.HTTPError as err:
                time.sleep(pause)
                if err.code in (403, 404):
                    break
                time.sleep(2 + 3 * attempt)
            except (urllib.error.URLError, TimeoutError, ConnectionError) as err:
                if attempt == 2:      # never count a lost connection as a holiday
                    sys.exit(f"{day}: no connection to BSE ({err}). Run it again: the files already here are kept")
                time.sleep(2 + 3 * attempt)
    return None


def _key(text: str) -> str:
    return "".join(c for c in (text or "").lower() if c.isalnum())


def _num(text) -> str:
    text = (text or "").strip().replace(",", "")
    return "" if text in ("", "-", "NA") else text


def _iso(text: str) -> str:
    text = text.strip()
    for f in DAY_FORMATS:
        try:
            return datetime.strptime(text[:11].strip(), f).date().isoformat()
        except ValueError:
            continue
    raise UnknownLayout(f"date {text!r}")


def _text(path: Path) -> str:
    if path.suffix.lower() == ".zip":
        with zipfile.ZipFile(path) as z:
            return z.read(z.namelist()[0]).decode("utf-8-sig", "replace")
    return path.read_text(encoding="utf-8-sig", errors="replace")


def rows_of(path: Path, symbol: str = "SENSEX"):
    """The symbol's futures and options in one file, in the common layout. UnknownLayout when it cannot be read."""
    reader = csv.DictReader(io.StringIO(_text(path)))
    head = [h.strip() for h in (reader.fieldnames or [])]
    reader.fieldnames = head
    if "TckrSymb" in head:
        for r in reader:
            if (r["TckrSymb"] or "").strip() != symbol or r["FinInstrmTp"] not in ("IDO", "IDF"):
                continue
            opt = r["FinInstrmTp"] == "IDO"
            yield {"day": r["TradDt"], "instrument": "OPT" if opt else "FUT", "expiry": r["XpryDt"],
                   "strike": _num(r["StrkPric"]) if opt else "", "kind": r["OptnTp"].strip() if opt else "",
                   "open": _num(r["OpnPric"]), "high": _num(r["HghPric"]), "low": _num(r["LwPric"]),
                   "close": _num(r["ClsPric"]), "settle": _num(r["SttlmPric"]), "contracts": _num(r["TtlTradgVol"]),
                   "oi": _num(r["OpnIntrst"]), "oi_change": _num(r["ChngInOpnIntrst"]),
                   "underlying": _num(r["UndrlygPric"]), "lot": _num(r.get("NewBrdLotQty"))}
        return
    by_key = {_key(h): h for h in head}
    col = {f: next((by_key[n] for n in ns if n in by_key), None) for f, ns in OLD_NAMES.items()}
    need = [f for f in ("day", "asset", "type", "expiry", "strike", "kind", "close", "contracts") if col[f] is None]
    if need:
        raise UnknownLayout(f"no column for {', '.join(need)} in {head[:8]}")

    def get(r, f):
        return r.get(col[f]) if col[f] else ""
    for r in reader:
        if (get(r, "asset") or "").strip().upper() not in (SYMBOLS[symbol], symbol):
            continue
        kind_ = (get(r, "type") or "").strip().upper()
        if kind_ not in ("IO", "IF"):
            continue
        opt = kind_ == "IO"
        side = (get(r, "kind") or "").strip().upper()[:1]
        if opt and side not in ("C", "P"):
            raise UnknownLayout(f"option type {get(r, 'kind')!r}")
        close = _num(get(r, "close"))
        yield {"day": _iso(get(r, "day")), "instrument": "OPT" if opt else "FUT", "expiry": _iso(get(r, "expiry")),
               "strike": _num(get(r, "strike")) if opt else "", "kind": side + "E" if opt else "",
               "open": _num(get(r, "open")), "high": _num(get(r, "high")), "low": _num(get(r, "low")),
               "close": close, "settle": _num(get(r, "settle")) or close, "contracts": _num(get(r, "contracts")),
               "oi": _num(get(r, "oi")), "oi_change": _num(get(r, "oi_change")),
               "underlying": _num(get(r, "underlying")), "lot": ""}


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--start", default=FIRST_WEEKLY.isoformat())
    ap.add_argument("--end", default=date.today().isoformat())
    ap.add_argument("--raw-dir", required=True, type=Path, help="where the files are kept")
    ap.add_argument("--out", required=True, type=Path, help="the combined CSV")
    ap.add_argument("--symbol", default="SENSEX", choices=sorted(SYMBOLS))
    ap.add_argument("--pause", type=float, default=0.4, help="seconds between requests")
    ap.add_argument("--offline", action="store_true", help="only the files already in --raw-dir")
    args = ap.parse_args()
    args.raw_dir.mkdir(parents=True, exist_ok=True)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    day, end = date.fromisoformat(args.start), date.fromisoformat(args.end)
    got, missing, rows, unread, first = 0, 0, 0, [], None
    part = args.out.with_suffix(".part")
    with open(part, "w", newline="", encoding="utf-8") as fh:
        w = csv.DictWriter(fh, FIELDS, lineterminator="\n")
        w.writeheader()
        while day <= end:
            if day.weekday() < 5:
                path = fetch(day, args.raw_dir, args.pause, args.offline)
                if path is None:
                    missing += 1
                    if not got and missing >= 8 and not args.offline:      # no market is shut this long
                        fh.close()
                        part.unlink()
                        sys.exit(f"{day}: BSE has served none of the first {missing} weekdays. It refuses this connection, or the files moved. Open "
                                 f"{names(day)[0]} in a browser to see which; files saved by hand go in {args.raw_dir}")
                else:
                    try:
                        found = list(rows_of(path, args.symbol))
                    except (UnknownLayout, KeyError, zipfile.BadZipFile) as err:
                        unread.append(f"{path.name}: {err}")
                        found = []
                    got += 1
                    if found and first is None:
                        first = day
                    w.writerows(found)
                    rows += len(found)
                    if got % 50 == 0:
                        print(f"{day}: {got} days, {rows} {args.symbol} rows", flush=True)
            day += timedelta(days=1)
    print(f"done: {got} files, {missing} weekdays without one (holidays or not served), first day with "
          f"{args.symbol} rows {first}, {rows} rows -> {args.out}")
    for line in unread[:10]:
        print(f"  not read: {line}")
    if unread:
        print(f"  {len(unread)} files in a layout this tool does not know")
    if not rows:
        part.unlink()
        sys.exit(f"no {args.symbol} rows: BSE refused every file or changed its layout; nothing written")
    part.replace(args.out)


if __name__ == "__main__":
    main()
