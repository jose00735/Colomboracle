"""Draws the Colomboracle icon (a red masked-hero face with web lines and big white
eye lenses, in the app's palette) and writes every size the project needs.

    python -I tools/make_icon.py <repo-root>

Outputs:
  assets/icon/colomboracle.ico      (16-256, exe icon for app and installer)
  assets/icon/colomboracle-256.png  (preview)
  assets/icon/icon-64.rgba          (raw RGBA for the cpui window icon)
  extension/icons/icon-{16,32,48,128}.png
Original drawing for personal use; not official artwork.
"""
import math
import sys
from pathlib import Path

from PIL import Image, ImageChops, ImageDraw, ImageFilter

S = 1024
RED = (215, 38, 61, 255)
RED_DEEP = (158, 27, 43, 255)
WEB = (92, 14, 26, 255)
BLACK = (14, 14, 20, 255)
WHITE = (245, 247, 255, 255)
BLUE_NIGHT = (12, 22, 51, 255)


def bez(p0, p1, p2, p3, n=40):
    pts = []
    for i in range(n + 1):
        t = i / n
        a, b, c, d = (1 - t) ** 3, 3 * (1 - t) ** 2 * t, 3 * (1 - t) * t ** 2, t ** 3
        pts.append((a * p0[0] + b * p1[0] + c * p2[0] + d * p3[0], a * p0[1] + b * p1[1] + c * p2[1] + d * p3[1]))
    return pts


def head_polygon(cx, cy, rx, ry, n=360):
    pts = []
    for i in range(n):
        t = 2 * math.pi * i / n
        s = math.sin(t)
        # narrower toward the chin (lower half), slightly fuller cheeks
        squeeze = 1 - 0.24 * max(0.0, s) ** 1.6
        pts.append((cx + rx * math.cos(t) * squeeze, cy + ry * s))
    return pts


def eye(points_unit, mirror=False):
    out = []
    for x, y in points_unit:
        x = 1 - x if mirror else x
        out.append((x * S, y * S))
    return out


def eye_shape():
    # Left lens: a big angled teardrop, pointed toward the nose, round at the outer top.
    top = bez((0.475, 0.545), (0.43, 0.43), (0.33, 0.34), (0.215, 0.37))
    outer = bez((0.215, 0.37), (0.17, 0.39), (0.17, 0.50), (0.25, 0.555))
    bottom = bez((0.25, 0.555), (0.32, 0.60), (0.42, 0.60), (0.475, 0.545))
    pts = top + outer[1:] + bottom[1:]
    # enlarge around the nose bridge: bigger, more expressive lenses
    return [(0.5 - (0.5 - x) * 1.2, 0.47 + (y - 0.47) * 1.3) for x, y in pts]


def draw(size=S):
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    cx, cy, rx, ry = S / 2, S * 0.52, S * 0.40, S * 0.46

    # soft shadow for depth
    shadow = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    ImageDraw.Draw(shadow).polygon(head_polygon(cx, cy + 18, rx, ry), fill=(0, 0, 0, 110))
    img = Image.alpha_composite(img, shadow.filter(ImageFilter.GaussianBlur(18)))

    head = head_polygon(cx, cy, rx, ry)
    mask = Image.new("L", (S, S), 0)
    ImageDraw.Draw(mask).polygon(head, fill=255)

    face = Image.new("RGBA", (S, S), RED)
    # gentle shading: darker toward the edges
    shade = Image.new("L", (S, S), 0)
    sd = ImageDraw.Draw(shade)
    for i in range(60):
        f = i / 60
        sd.ellipse((cx - rx * (1 - f) - 40, cy - ry * (1 - f) - 60, cx + rx * (1 - f) + 40, cy + ry * (1 - f)), fill=int(90 * (1 - f)))
    face = Image.composite(Image.new("RGBA", (S, S), RED_DEEP), face, shade.filter(ImageFilter.GaussianBlur(30)).point(lambda v: 90 - v if v < 90 else 0))

    # web: radial lines from between the eyes + sagging rings
    web = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    wd = ImageDraw.Draw(web)
    ox, oy = cx, cy + S * 0.03
    angles = [math.radians(a) for a in range(0, 360, 24)]
    lw = int(S * 0.011)
    for a in angles:
        wd.line([(ox, oy), (ox + math.cos(a) * S, oy + math.sin(a) * S)], fill=WEB, width=lw)
    for k in range(1, 9):
        r = S * 0.075 * k ** 1.12
        for i, a in enumerate(angles):
            b = angles[(i + 1) % len(angles)]
            mid = (a + b) / 2 if b > a else (a + b + 2 * math.pi) / 2
            p0 = (ox + math.cos(a) * r, oy + math.sin(a) * r)
            p3 = (ox + math.cos(b) * r, oy + math.sin(b) * r)
            sag = r * 0.80
            c = (ox + math.cos(mid) * sag, oy + math.sin(mid) * sag)
            wd.line(bez(p0, c, c, p3, 16), fill=WEB, width=lw, joint="curve")
    face = Image.alpha_composite(face, web)

    img.paste(face, (0, 0), mask)
    outline = ImageDraw.Draw(img)
    outline.line(head + [head[0]], fill=RED_DEEP, width=int(S * 0.018), joint="curve")

    # eyes: thick black frame, white lens, small highlight
    d = ImageDraw.Draw(img)
    for mirror in (False, True):
        pts = eye(eye_shape(), mirror)
        d.polygon(pts, fill=BLACK)
        # inner lens = shrink toward centroid
        mx = sum(p[0] for p in pts) / len(pts)
        my = sum(p[1] for p in pts) / len(pts)
        inner = [(mx + (x - mx) * 0.80, my + (y - my) * 0.78) for x, y in pts]
        d.polygon(inner, fill=WHITE)
        hx = mx + (-0.03 if not mirror else 0.03) * S
        d.ellipse((hx - S * 0.025, my - S * 0.05, hx + S * 0.012, my - S * 0.015), fill=(255, 255, 255, 255))
    return img.resize((size, size), Image.Resampling.LANCZOS) if size != S else img


def main(root: Path):
    big = draw()
    icon_dir = root / "assets" / "icon"
    icon_dir.mkdir(parents=True, exist_ok=True)
    big.resize((256, 256), Image.Resampling.LANCZOS).save(icon_dir / "colomboracle-256.png")
    big.save(icon_dir / "colomboracle.ico", sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)])
    (icon_dir / "icon-64.rgba").write_bytes(big.resize((64, 64), Image.Resampling.LANCZOS).tobytes())
    ext = root / "extension" / "icons"
    ext.mkdir(parents=True, exist_ok=True)
    for n in (16, 32, 48, 128):
        big.resize((n, n), Image.Resampling.LANCZOS).save(ext / f"icon-{n}.png")
    print("icons written")


if __name__ == "__main__":
    main(Path(sys.argv[1]))
