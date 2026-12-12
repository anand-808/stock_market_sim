"""Copy new expired-option day files from the desk server and merge them into data/options_1m.

    python tools/pull_option_minutes.py                   # defaults: the Oracle desk, ~/.ssh/oracle_desk

The server fetches them after the close (optionselling/option_fetch.py). This copies every day the server
holds with more expiries than the laptop (new days, and days that were written short) into
Downloads/optionselling_training_data/options_1m_raw, then merges them (option_store.OptionStore.merge).
"""
from __future__ import annotations

import argparse
import io
import json
import subprocess
import sys
import tarfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

REMOTE = "/opt/optionselling/data/expired_1m/days"
RAW = Path.home() / "Downloads" / "optionselling_training_data" / "options_1m_raw"


def local_index(raw: Path) -> dict[str, int]:
    import pandas as pd
    path = raw / "index.json"
    idx = json.loads(path.read_text(encoding="utf-8")) if path.exists() else {}
    for f in raw.glob("*.csv.gz"):
        if f.name[:10] not in idx:
            idx[f.name[:10]] = int(pd.read_csv(f, usecols=["expiry"])["expiry"].nunique())
    return idx


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--server", default="ubuntu@129.225.114.185")
    ap.add_argument("--key", default=str(Path.home() / ".ssh" / "oracle_desk"))
    ap.add_argument("--raw", type=Path, default=RAW)
    ap.add_argument("--no-merge", action="store_true")
    args = ap.parse_args()
    ssh = ["ssh", "-i", args.key, "-o", "BatchMode=yes", "-o", "ConnectTimeout=20", args.server]
    remote = json.loads(subprocess.run(ssh + [f"cat {REMOTE}/index.json"], capture_output=True, check=True,
                                       text=True).stdout)
    args.raw.mkdir(parents=True, exist_ok=True)
    have = local_index(args.raw)
    want = sorted(d for d, n in remote.items() if n > have.get(d, 0))
    if not want:
        print(f"nothing new (server {len(remote)} days, laptop {len(have)})")
        return
    names = " ".join(f"{d}.csv.gz" for d in want)
    tar = subprocess.run(ssh + [f"tar cf - -C {REMOTE} {names}"], capture_output=True, check=True).stdout
    with tarfile.open(fileobj=io.BytesIO(tar)) as tf:
        for m in tf.getmembers():
            if m.isfile() and m.name.endswith(".csv.gz") and "/" not in m.name:
                (args.raw / m.name).write_bytes(tf.extractfile(m).read())
    for d in want:
        have[d] = remote[d]
    (args.raw / "index.json").write_text(json.dumps(dict(sorted(have.items())), indent=0), encoding="utf-8")
    print(f"copied {len(want)} days: {want[0]} .. {want[-1]}")
    if not args.no_merge:
        from optionselling.option_store import OptionStore
        print(OptionStore().merge([args.raw / f"{d}.csv.gz" for d in want]))


if __name__ == "__main__":
    main()
