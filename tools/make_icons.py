"""Make the app icons in src-tauri/icons from the masters in src-tauri/icons-src.

Needs Pillow, which is not a dependency of the app or its build: the build
uses the committed icons. Run it from a throwaway virtual environment
(src-tauri/icons-src/README.md has the commands and explains the choices).

Steps:

    masters <app-icon-2048.jpg>      crop the two masters out of the artwork
                                     (only needed when the artwork changes)
    build                            write src-tauri/icons/* from the masters
    readme <project-icon-2048.jpg>   write the README picture (the artwork
                                     with the name under it)

Every icon is the master scaled down (Lanczos) and cut to a rounded square
with transparent corners. 16, 24, 32 and 48 px come from the small master
(the head), 64 px and up from the large one (the whole picture).
"""
import io
import struct
import sys
from pathlib import Path

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parent.parent
SRC = ROOT / "src-tauri" / "icons-src"
OUT = ROOT / "src-tauri" / "icons"
LARGE_MASTER = SRC / "app-icon-large.png"
SMALL_MASTER = SRC / "app-icon-small.png"
README_PICTURE = ROOT / "docs" / "assets" / "aniwhale-readme.jpg"
README_SIZE = 512  # shown at 256 in the README, sharp on 2x screens

# crop boxes in the 2048x2048 artwork (left, top, right, bottom)
LARGE_BOX = (133, 80, 1933, 1880)  # the ring, the moon and the tail, centred on the ring
SMALL_BOX = (660, 330, 1350, 1020)  # the head with both fins (their tips cut a little)
LARGE_MASTER_SIZE = 1024
SMALL_MASTER_SIZE = 512

RADIUS = 0.1875  # corner radius as a share of the side (48 px at 256)
SMALL_SIZES = (16, 24, 32, 48)  # these use the small master (head)
ICO_SIZES = (16, 24, 32, 48, 64, 256)
PNGS = {"32x32.png": 32, "64x64.png": 64, "128x128.png": 128, "128x128@2x.png": 256, "icon.png": 512}


def rounded_mask(size, radius=RADIUS, oversample=8):
    """An anti-aliased rounded square: drawn 8x larger, then averaged down."""
    big = size * oversample
    m = Image.new("L", (big, big), 0)
    ImageDraw.Draw(m).rounded_rectangle((0, 0, big - 1, big - 1), radius=round(radius * big), fill=255)
    return m.resize((size, size), Image.BOX)  # area average: exact coverage, no ringing past the corner


def tile(master, size, radius=RADIUS):
    """The master at `size` px with transparent rounded corners (RGBA)."""
    im = master.convert("RGB").resize((size, size), Image.LANCZOS).convert("RGBA")
    im.putalpha(rounded_mask(size, radius))
    return im


def icon(size, large, small):
    return tile(small if size in SMALL_SIZES else large, size)


def png_bytes(im):
    b = io.BytesIO()
    im.save(b, "PNG", optimize=True)
    return b.getvalue()


def ico_bytes(images):
    """An .ico whose every layer is a 32-bit RGBA PNG (as `cargo tauri icon` writes it)."""
    blobs = [png_bytes(im) for im in images]
    head = struct.pack("<HHH", 0, 1, len(images))
    offset = 6 + 16 * len(images)
    entries = b""
    for im, blob in zip(images, blobs):
        w, h = im.size
        entries += struct.pack("<BBBBHHII", w % 256, h % 256, 0, 0, 1, 32, len(blob), offset)
        offset += len(blob)
    return head + entries + b"".join(blobs)


def masters(jpg):
    art = Image.open(jpg).convert("RGB")
    assert art.size == (2048, 2048), art.size
    SRC.mkdir(exist_ok=True)
    for box, size, path in ((LARGE_BOX, LARGE_MASTER_SIZE, LARGE_MASTER), (SMALL_BOX, SMALL_MASTER_SIZE, SMALL_MASTER)):
        art.crop(box).resize((size, size), Image.LANCZOS).save(path, "PNG", optimize=True)
        print("wrote", path.relative_to(ROOT))


def build():
    large, small = Image.open(LARGE_MASTER), Image.open(SMALL_MASTER)
    for name, size in PNGS.items():
        (OUT / name).write_bytes(png_bytes(icon(size, large, small)))
        print("wrote", (OUT / name).relative_to(ROOT))
    (OUT / "icon.ico").write_bytes(ico_bytes([icon(s, large, small) for s in ICO_SIZES]))
    print("wrote", (OUT / "icon.ico").relative_to(ROOT))


def readme(jpg):
    art = Image.open(jpg).convert("RGB")
    assert art.size == (2048, 2048), art.size
    README_PICTURE.parent.mkdir(parents=True, exist_ok=True)
    pic = art.resize((README_SIZE, README_SIZE), Image.LANCZOS)
    pic.save(README_PICTURE, "JPEG", quality=85, optimize=True, progressive=True)
    print("wrote", README_PICTURE.relative_to(ROOT))


if __name__ == "__main__":
    if sys.argv[1:2] == ["masters"] and len(sys.argv) == 3:
        masters(sys.argv[2])
    elif sys.argv[1:] == ["build"]:
        build()
    elif sys.argv[1:2] == ["readme"] and len(sys.argv) == 3:
        readme(sys.argv[2])
    else:
        sys.exit(__doc__)
