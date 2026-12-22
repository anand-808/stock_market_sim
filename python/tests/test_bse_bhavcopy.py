"""BSE's daily F&O files: every known layout reads to the same rows, and an unknown one is refused, not skipped."""
import sys
import zipfile
from datetime import date
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "tools"))
import fetch_bse_fo_bhavcopy as bse  # noqa: E402

UDIFF = ("TradDt,BizDt,Sgmt,Src,FinInstrmTp,FinInstrmId,ISIN,TckrSymb,SctySrs,XpryDt,FininstrmActlXpryDt,StrkPric,OptnTp,"
         "FinInstrmNm,OpnPric,HghPric,LwPric,ClsPric,LastPric,PrvsClsgPric,UndrlygPric,SttlmPric,OpnIntrst,ChngInOpnIntrst,"
         "TtlTradgVol,TtlTrfVal,TtlNbOfTxsExctd,SsnId,NewBrdLotQty,Rmks\n")
U_ROW = ("2026-12-18,2026-12-18,FO,BSE,{t},1,,{s},,2026-12-24,2026-12-24,{k},{o},X,10,12,9,11.5,11.5,10,83000,11.5,400,20,"
         "5000,1,1,F1,20,\n")
MS = ("Market Summary Date,Expiry Date,Series Code,Product Type,Asset Code,Strike Price,Option Type (Call/Put),Open Price,"
      "High Price,Low Price,Close Price,Total Traded Quantity,Open Interest\n")


def test_udiff_keeps_sensex_only(tmp_path):
    p = tmp_path / "BhavCopy_BSE_FO_0_0_0_20261218_F_0000.CSV"
    p.write_text(UDIFF + U_ROW.format(t="IDO", s="SENSEX", k="83000.00", o="CE") + U_ROW.format(t="IDF", s="SENSEX", k="", o="")
                 + U_ROW.format(t="IDO", s="SENSEX50", k="83000", o="CE") + U_ROW.format(t="IDO", s="BANKEX", k="83000", o="PE"))
    rows = list(bse.rows_of(p))
    assert [r["instrument"] for r in rows] == ["OPT", "FUT"]
    assert rows[0] == {"day": "2026-12-18", "instrument": "OPT", "expiry": "2026-12-24", "strike": "83000.00", "kind": "CE",
                       "open": "10", "high": "12", "low": "9", "close": "11.5", "settle": "11.5", "contracts": "5000",
                       "oi": "400", "oi_change": "20", "underlying": "83000", "lot": "20"}


def test_older_layouts(tmp_path):
    text = (MS + "18 Dec 2023,22 Dec 2023,A,IO,BSX,\"71,000\",Call,10,12,9,11,2500,40\n"
            + "18 Dec 2023,22 Dec 2023,A,IO,BSX,71000,Put,10,12,9,11,2500,40\n"
            + "18 Dec 2023,22 Dec 2023,A,IO,SX50,20000,Put,10,12,9,11,2500,40\n"
            + "18 Dec 2023,29 Dec 2023,A,IF,BSX,,,71500,71600,71400,71550,5,40\n")
    p = tmp_path / "MS_20231218-01.csv"
    p.write_text(text)
    z = tmp_path / "bhavcopy18-12-23.zip"
    with zipfile.ZipFile(z, "w") as fh:
        fh.writestr("bhavcopy18-12-23.csv", text)
    rows = list(bse.rows_of(p))
    assert rows == list(bse.rows_of(z))
    assert [(r["instrument"], r["strike"], r["kind"], r["expiry"]) for r in rows] == [
        ("OPT", "71000", "CE", "2023-12-22"), ("OPT", "71000", "PE", "2023-12-22"), ("FUT", "", "", "2023-12-29")]
    assert set(rows[0]) == set(bse.FIELDS)


def test_unknown_layout_and_error_pages(tmp_path):
    p = tmp_path / "MS_20231218-01.csv"
    p.write_text("a,b,c\n1,2,3\n")
    with pytest.raises(bse.UnknownLayout):
        list(bse.rows_of(p))
    assert not bse.is_data("x.csv", b"<!DOCTYPE html><html>, not found")
    assert not bse.is_data("x.zip", b"<html>") and bse.is_data("x.zip", b"PK\x03\x04")


def test_file_names_by_date():
    assert bse.names(date(2024, 7, 8))[0] == "BhavCopy_BSE_FO_0_0_0_20240708_F_0000.CSV"
    assert bse.names(date(2023, 8, 4)) == ["MS_20230804-01.csv", "bhavcopy04-08-23.zip",
                                           "BhavCopy_BSE_FO_0_0_0_20230804_F_0000.CSV"]


def _run(monkeypatch, tmp_path, *extra):
    out = tmp_path / "sensex_fo_eod.csv"
    monkeypatch.setattr(sys, "argv", ["x", "--start", "2026-12-14", "--end", "2026-12-31", "--raw-dir", str(tmp_path / "raw"),
                                      "--out", str(out), "--pause", "0", *extra])
    return out


def test_whole_run_from_saved_files(monkeypatch, tmp_path, capsys):
    out = _run(monkeypatch, tmp_path, "--offline")
    (tmp_path / "raw").mkdir()
    (tmp_path / "raw" / "BhavCopy_BSE_FO_0_0_0_20261218_F_0000.CSV").write_text(
        UDIFF + U_ROW.format(t="IDO", s="SENSEX", k="83000.00", o="CE"))
    bse.main()
    assert len(out.read_text().splitlines()) == 2 and "1 files, 13 weekdays without one" in capsys.readouterr().out


def test_stops_early_when_bse_serves_nothing(monkeypatch, tmp_path):
    out = _run(monkeypatch, tmp_path)
    asked = []

    def refuse(req, timeout):
        asked.append(req.full_url)
        raise bse.urllib.error.HTTPError(req.full_url, 403, "no", None, None)
    monkeypatch.setattr(bse.urllib.request, "urlopen", refuse)
    with pytest.raises(SystemExit, match="none of the first 8 weekdays"):
        bse.main()
    assert len(asked) <= 24 and not out.exists() and not list(tmp_path.glob("*.part"))
