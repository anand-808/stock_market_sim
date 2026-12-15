"""Make the phone site's login secret: a salted PBKDF2 hash of the password, never the password.

    printf '%s' "$PASSWORD" | python3 tools/make_site_login.py USERNAME

Reads the password from standard input (never the command line, so it is not in the process
list or shell history) and prints {"user": ..., "hash": "pbkdf2_sha256$<iterations>$<salt>$<hash>"},
which deploy_phone.sh stores as the Cloudflare secret DESK_LOGIN. The check runs in
site/functions/_middleware.js. 20,000 rounds keep each login inside Cloudflare's free CPU limit;
the lockout (5 tries, then 60 s doubling) is what stops guessing.
"""

import base64
import hashlib
import json
import os
import sys

ITERATIONS = 20_000
MIN_LENGTH = 10


def main() -> int:
    if len(sys.argv) != 2 or not sys.argv[1].strip():
        print("usage: printf '%s' PASSWORD | python3 tools/make_site_login.py USERNAME", file=sys.stderr)
        return 2
    password = sys.stdin.read()
    if len(password) < MIN_LENGTH:
        print(f"Use a password of at least {MIN_LENGTH} characters.", file=sys.stderr)
        return 1
    salt = os.urandom(16)
    digest = hashlib.pbkdf2_hmac("sha256", password.encode("utf-8"), salt, ITERATIONS)
    hashed = "$".join(["pbkdf2_sha256", str(ITERATIONS), base64.b64encode(salt).decode(), base64.b64encode(digest).decode()])
    print(json.dumps({"user": sys.argv[1].strip(), "hash": hashed}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
