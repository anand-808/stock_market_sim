"""Draw the pictures: node build.js TMP, then WeasyPrint on each file (no browser needed), trimmed to the page's end.

    python shoot.py OUT SHOTS.json      # needs node, weasyprint, pdftoppm and Pillow"""
import subprocess
import sys
import tempfile
from multiprocessing import Pool
from pathlib import Path

from PIL import Image, ImageChops, ImageDraw, ImageFont

HERE = Path(__file__).resolve().parent


def draw(a):
    from weasyprint import HTML

    f, out = a
    pdf = f.with_suffix(".pdf")
    HTML(filename=str(f)).write_pdf(pdf)
    subprocess.run(["pdftoppm", "-r", "192", "-f", "1", "-l", "1", "-png", "-singlefile", str(pdf), str(f.with_suffix(""))], check=True)
    im = Image.open(f.with_suffix(".png")).convert("RGB")
    if not f.name.startswith("dock"):
        last = im.crop((im.width - 1, im.height - 1, im.width, im.height)).resize(im.size)
        side = 480 if f.name.startswith("desk") else 0
        box = ImageChops.difference(im, last).crop((side, 0, im.width, im.height)).getbbox()
        im = im.crop((0, 0, im.width, min(im.height, box[3] + 32)))
    im.save(out / f"{f.stem}.png")
    return f.stem, im.size


def sheet(out: Path, name: str, theme: str, shots: list[tuple[str, str]]) -> None:
    """Phones side by side, each with its title above and the Stocks | F&O switch below."""
    f = [ImageFont.truetype("/usr/share/fonts/opentype/inter/Inter-Bold.otf", 40)] if Path("/usr/share/fonts/opentype/inter/Inter-Bold.otf").exists() else [ImageFont.load_default(40)]
    ims = [Image.open(out / f"{n}-{theme}.png") for n, _ in shots]
    dock = Image.open(out / f"dock-{theme}.png")
    h = max(i.height for i in ims) + dock.height
    c = Image.new("RGB", (48 + sum(i.width + 48 for i in ims), h + 152), "#e9ebef")
    d, x = ImageDraw.Draw(c), 48
    for im, (n, title) in zip(ims, shots):
        d.text((x, 40), title, fill="#1b1b1e", font=f[0])
        c.paste(im, (x, 112))
        if not n.startswith("chat"):
            c.paste(dock, (x, 112 + im.height))
        x += im.width + 48
    c.save(out / f"{name}.png")


if __name__ == "__main__":
    out = Path(sys.argv[1])
    out.mkdir(parents=True, exist_ok=True)
    tmp = Path(tempfile.mkdtemp())
    subprocess.run(["node", str(HERE / "build.js"), str(tmp), sys.argv[2]], check=True)
    with Pool() as p:
        for r in p.imap(draw, [(f, out) for f in sorted(tmp.glob("*.html"))]):
            print(*r)
    phones = [("phone-morning", "1. Before the open"), ("phone-live", "2. During the day"), ("phone-days", "3. Day by day")]
    sheet(out, "plan-phone-light", "light", phones)
    sheet(out, "plan-phone-dark", "dark", phones)
    sheet(out, "plan-phone-quiet-day-and-message", "light", [("phone-none", "A morning with no plan"), ("chat", "The morning message")])
