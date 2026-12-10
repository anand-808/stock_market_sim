#!/usr/bin/env python3
"""Build the offline, in-browser version of the desk into web/.

    python tools/build_web.py [--relay-url https://option-desk-relay.<you>.workers.dev]

web/ is a static site (no server code): Python runs in the visitor's browser through Pyodide.
Host the folder anywhere that serves static files (GitHub Pages, Cloudflare Pages, ...).
"""
from __future__ import annotations

import argparse
import hashlib
import json
import shutil
import struct
import zipfile
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "web"
VENDOR = ROOT / "web_vendor" / "pyodide"
SRC = ROOT / "web_src"
UI = ROOT / "optionselling" / "ui_static"
BG = (26, 26, 25)
FG = (110, 190, 140)


def png(size: int) -> bytes:
    """Plain dark square with a light diamond (no image libraries needed)."""
    rows = []
    c = (size - 1) / 2
    r = size * 0.30
    for y in range(size):
        row = bytearray([0])
        for x in range(size):
            inside = abs(x - c) + abs(y - c) < r
            row += bytes(FG if inside else BG)
        rows.append(bytes(row))
    raw = b"".join(rows)

    def chunk(tag: bytes, data: bytes) -> bytes:
        body = tag + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body) & 0xFFFFFFFF)

    head = struct.pack(">IIBBBBB", size, size, 8, 2, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", head) + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--relay-url", default="", help="address of your deployed relay (optional)")
    args = ap.parse_args()
    relay_url = args.relay_url.strip().rstrip("/")
    if relay_url and not relay_url.startswith(("https://", "http://localhost", "http://127.0.0.1")):
        raise SystemExit("--relay-url must start with https://")

    if OUT.exists():
        shutil.rmtree(OUT)
    (OUT / "pyodide").mkdir(parents=True)

    # Pyodide runtime + the two packages the app needs
    for f in VENDOR.iterdir():
        shutil.copy2(f, OUT / "pyodide" / f.name)

    # The app's Python code, as one zip the worker unpacks
    with zipfile.ZipFile(OUT / "optionselling.zip", "w", zipfile.ZIP_DEFLATED) as z:
        for f in sorted((ROOT / "optionselling").glob("*.py")):
            z.write(f, f"optionselling/{f.name}")
        # trained models and the real history they were trained on (optionselling/trained)
        for f in sorted((ROOT / "optionselling" / "trained").glob("*")):
            if f.suffix in (".py", ".json", ".csv"):
                z.write(f, f"optionselling/trained/{f.name}")
        z.write(SRC / "browser_runtime.py", "browser_runtime.py")  # phone-only glue (relay, no threads)

    # The page: unchanged app.js/style.css, index.html pointed at relative files + the bridge
    shutil.copy2(UI / "app.js", OUT / "app.js")
    shutil.copy2(UI / "style.css", OUT / "style.css")
    # Every other page script (shell.js, footprint.js, ...): the login page's is not needed here.
    page_scripts = sorted(f.name for f in UI.glob("*.js") if f.name not in ("app.js", "login.js"))
    for name in page_scripts:
        shutil.copy2(UI / name, OUT / name)
    html = (UI / "index.html").read_text(encoding="utf-8")
    html = html.replace('href="/style.css"', 'href="style.css"')
    for name in page_scripts:
        html = html.replace(f'<script src="/{name}"></script>', f'<script src="{name}"></script>')
    html = html.replace(
        '<script src="/app.js"></script>',
        '<script src="relay-config.js"></script>\n<script src="bridge.js"></script>\n<script src="app.js"></script>',
    )
    html = html.replace(
        "<title>",
        '<link rel="manifest" href="manifest.webmanifest">\n'
        '<link rel="apple-touch-icon" href="icon-180.png">\n<title>',
        1,
    )
    assert "bridge.js" in html and 'href="style.css"' in html and '"shell.js"' in html and 'src="/' not in html, "index.html patch did not apply"
    (OUT / "index.html").write_text(html, encoding="utf-8")

    for name in ("bridge.js", "worker.js"):
        shutil.copy2(SRC / name, OUT / name)
    # The relay address is not secret; the relay key is (it is typed into the app, never built in).
    (OUT / "relay-config.js").write_text(
        "// Written by tools/build_web.py\nwindow.DESK_RELAY_URL = " + json.dumps(relay_url) + ";\n",
        encoding="utf-8")

    for size in (180, 192, 512):
        (OUT / f"icon-{size}.png").write_bytes(png(size))
    (OUT / "manifest.webmanifest").write_text(json.dumps({
        "name": "Option selling Desk",
        "short_name": "Desk",
        "start_url": "./",
        "scope": "./",
        "display": "standalone",
        "background_color": "#1a1a19",
        "theme_color": "#1a1a19",
        "icons": [
            {"src": "icon-192.png", "sizes": "192x192", "type": "image/png"},
            {"src": "icon-512.png", "sizes": "512x512", "type": "image/png"},
        ],
    }, indent=2), encoding="utf-8")

    # Service worker: cache every file (version = hash of all contents)
    files = sorted(p.relative_to(OUT).as_posix() for p in OUT.rglob("*") if p.is_file())
    digest = hashlib.sha256()
    for rel in files:
        digest.update(rel.encode())
        digest.update((OUT / rel).read_bytes())
    sw = (SRC / "sw.js").read_text(encoding="utf-8")
    sw = sw.replace("__VERSION__", digest.hexdigest()[:12])
    sw = sw.replace("__FILES__", json.dumps(["./"] + files))
    (OUT / "sw.js").write_text(sw, encoding="utf-8")

    total = sum(p.stat().st_size for p in OUT.rglob("*") if p.is_file())
    print(f"built {OUT}  ({len(files) + 1} files, {total / 1e6:.1f} MB)"
          + (f", relay {relay_url}" if relay_url else ", no relay (offline only)"))


if __name__ == "__main__":
    main()
