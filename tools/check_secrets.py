"""Refuse to commit anything that looks like a key, token or private settings file.

Run by .githooks/pre-commit on the staged files; it can also be run by hand on any paths:
    python tools/check_secrets.py FILE ...
Exit code 1, with the file and line, when something is found. A line that must stay as it is can
end with the comment `secret-ok` (for example a test's fake token).
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

# Files that hold private settings and never belong in the repository (settings_examples/ excepted).
FORBIDDEN_NAMES = re.compile(
    r"(^|/)(\.relay_key|relay_key|\.deploy\.env|deploy\.env|telegram\.json|desk_login\.json|\.desk_password"
    r"|[^/]*\.broker\.json|[^/]*\.groww\.json|[^/]*\.pickle|\.dev\.vars|\.env)$"
)
FORBIDDEN_SUFFIXES = (".db", ".db-wal", ".db-shm", ".sqlite", ".pem", ".key", ".p12", ".pfx")
ALLOWED_PREFIX = "settings_examples/"

PATTERNS = [
    ("private key", re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----")),
    ("Telegram bot token", re.compile(r"\b\d{8,10}:AA[A-Za-z0-9_-]{30,}\b")),
    ("JSON web token", re.compile(r"\beyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}")),
    ("AWS access key", re.compile(r"\bAKIA[0-9A-Z]{16}\b")),
    ("GitHub token", re.compile(r"\bgh[pousr]_[A-Za-z0-9]{30,}\b")),
    ("Cloudflare API token", re.compile(r"(?i)\bcf[_-]?api[_-]?token\s*[=:]\s*['\"]?[A-Za-z0-9_-]{30,}")),
    ("relay key", re.compile(r"\b[a-hj-km-np-z2-9]{5}(?:-[a-hj-km-np-z2-9]{5}){4}\b")),
    ("assigned secret", re.compile(
        r"(?i)[\"']?\b(?:access_token|api_key|api_secret|secret|password|token|relay_key)\b[\"']?\s*[:=]\s*"
        r"[\"'][A-Za-z0-9+/_.\-]{20,}[\"']")),
]


def problems(path: str, text: str) -> list[str]:
    rel = path.replace("\\", "/")
    if rel.startswith(ALLOWED_PREFIX):
        return []
    found = []
    if FORBIDDEN_NAMES.search(rel) or rel.endswith(FORBIDDEN_SUFFIXES):
        found.append(f"{path}: private settings or data file; keep it outside the repository")
    for n, line in enumerate(text.splitlines(), 1):
        if line.rstrip().endswith("secret-ok"):
            continue
        for label, pattern in PATTERNS:
            if pattern.search(line):
                found.append(f"{path}:{n}: looks like a secret ({label})")
                break
    return found


def main(paths: list[str]) -> int:
    found: list[str] = []
    for path in paths:
        p = Path(path)
        if not p.is_file():
            continue
        try:
            text = p.read_text(encoding="utf-8")
        except (UnicodeDecodeError, OSError):
            text = ""
        found += problems(path, text)
    for line in found:
        print(line, file=sys.stderr)
    if found:
        print("\nCommit refused: remove the secret (and rotate it if it was ever shared), or mark a fake "
              "value with a trailing `secret-ok` comment.", file=sys.stderr)
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
