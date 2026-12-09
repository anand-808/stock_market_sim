"""Where the desk keeps broker credentials: outside the project folder.

Broker tokens, API keys and secrets never go in the project or its data folder (that folder may be
synced, shared or zipped). They live in a private folder, by default ~/.config/optionselling (or the
folder in OPTIONSELLING_SECRETS_DIR), under brokers/, in files readable by their owner only.

Files that older versions kept next to the database (data/desk.broker.json, data/desk.groww.json)
are moved there the first time they are needed, and the old copy is deleted.
"""

from __future__ import annotations

import logging
import os
from pathlib import Path

log = logging.getLogger(__name__)

SECRETS_DIR_ENV = "OPTIONSELLING_SECRETS_DIR"
DEFAULT_SECRETS_DIR = Path("~/.config/optionselling")


def secrets_dir(env=None) -> Path:
    env = os.environ if env is None else env
    return Path(env.get(SECRETS_DIR_ENV) or DEFAULT_SECRETS_DIR).expanduser()


def write_private(path: str | Path, text: str) -> Path:
    """Write text to path, readable and writable by the owner only (where the OS supports it)."""
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as fh:
        fh.write(text)
    try:
        os.chmod(path, 0o600)
    except OSError:
        pass
    return path


def broker_file(db_path: str | Path, kind: str, env=None) -> Path | None:
    """The private file for one desk's broker settings, e.g. kind "broker" or "groww".

    One file per desk database, named after it: data/desk.db -> brokers/desk.broker.json.
    None for an in-memory desk. Moves a file an older version left next to the database.
    """
    if str(db_path) == ":memory:":
        return None
    db = Path(db_path)
    target = secrets_dir(env) / "brokers" / f"{db.stem}.{kind}.json"
    legacy = db.with_suffix(f".{kind}.json")
    if legacy.exists():
        try:
            if not target.exists():
                write_private(target, legacy.read_text(encoding="utf-8"))
                log.warning("moved broker settings out of the project: %s -> %s", legacy, target)
            legacy.unlink()
        except OSError as err:
            log.warning("could not move %s out of the project: %s", legacy, err)
    return target
