"""Builds icons.ttf and ../src/glyphs.rs from icons.json. Plain Python, nothing to install.

    python crates/window/icons/build.py [preview.png]

With a name for the preview it also redraws the extension's logo.

Every icon is drawn on a 24 x 24 grid. Strokes are 1.6 wide with round ends. Each piece of
a stroke becomes a contour of its own; all contours turn the same way, so a non-zero fill
joins them without any outline arithmetic. The preview needs Pillow.
"""

import json
import math
import re
import struct
import sys
from pathlib import Path

HERE = Path(__file__).parent
UNIT = 100  # font units per grid unit
EM = 24 * UNIT
HALF = 0.8
FIRST = 0xE000


def parse(d):
    """The subpaths of an absolute SVG path: [(points, closed)]."""
    tokens = re.findall(r"[MLHVCQAZ]|-?\d*\.?\d+(?:e-?\d+)?", d)
    assert re.fullmatch(r"[MLHVCQAZ0-9eE.,\s-]*", d), d
    out, points, i, cmd, at = [], [], 0, "", (0.0, 0.0)

    def take(n):
        nonlocal i
        got = [float(t) for t in tokens[i : i + n]]
        i += n
        return got

    while i < len(tokens):
        if tokens[i].isalpha():
            cmd = tokens[i]
            i += 1
        if cmd == "Z":
            out.append((points, True))
            at, points = points[0], [points[0]]
            cmd = ""
            continue
        if cmd == "M":
            if len(points) > 1:
                out.append((points, False))
            at = tuple(take(2))
            points, cmd = [at], "L"
            continue
        if cmd == "L":
            new = [tuple(take(2))]
        elif cmd == "H":
            new = [(take(1)[0], at[1])]
        elif cmd == "V":
            new = [(at[0], take(1)[0])]
        elif cmd in "CQ":
            v = take(6 if cmd == "C" else 4)
            c = [at] + list(zip(v[::2], v[1::2]))
            new = [bezier(c, k / 10) for k in range(1, 11)]
        else:
            new = arc(at, *take(7))
        points += new
        at = new[-1]
    if len(points) > 1:
        out.append((points, False))
    return out


def bezier(c, t):
    while len(c) > 1:
        c = [((1 - t) * a[0] + t * b[0], (1 - t) * a[1] + t * b[1]) for a, b in zip(c, c[1:])]
    return c[0]


def arc(p, rx, ry, turn, large, sweep, x, y):
    """SVG's endpoint arc, flattened."""
    if p == (x, y):
        return [p]
    phi = math.radians(turn)
    cos, sin = math.cos(phi), math.sin(phi)
    dx, dy = (p[0] - x) / 2, (p[1] - y) / 2
    a, b = cos * dx + sin * dy, -sin * dx + cos * dy
    grow = math.sqrt(max(1.0, (a / rx) ** 2 + (b / ry) ** 2))
    rx, ry = rx * grow, ry * grow
    low = (rx * b) ** 2 + (ry * a) ** 2
    k = math.sqrt(max(0.0, (rx * ry) ** 2 - low) / low) * (-1 if large == sweep else 1)
    u, v = k * rx * b / ry, -k * ry * a / rx
    cx, cy = cos * u - sin * v + (p[0] + x) / 2, sin * u + cos * v + (p[1] + y) / 2
    start = math.atan2((b - v) / ry, (a - u) / rx)
    span = math.atan2((-b - v) / ry, (-a - u) / rx) - start
    if sweep and span < 0:
        span += math.tau
    if not sweep and span > 0:
        span -= math.tau
    n = max(2, math.ceil(abs(span) / math.radians(15)))
    out = []
    for i in range(1, n + 1):
        t = start + span * i / n
        e, f = rx * math.cos(t), ry * math.sin(t)
        out.append((cos * e - sin * f + cx, sin * e + cos * f + cy))
    out[-1] = (x, y)
    return out


def capsule(a, b):
    """One straight piece of a stroke with round ends."""
    t = math.atan2(b[1] - a[1], b[0] - a[0])
    out = []
    for centre, base in ((b, t - math.pi / 2), (a, t + math.pi / 2)):
        for k in range(9):
            v = base + math.pi * k / 8
            out.append((centre[0] + HALF * math.cos(v), centre[1] + HALF * math.sin(v)))
    return out


def same_way(points):
    area = sum(a[0] * b[1] - b[0] * a[1] for a, b in zip(points, points[1:] + points[:1]))
    return points if area > 0 else points[::-1]


def contours(icon):
    out = []
    for d in icon.get("fills", []):
        out += [same_way(p[:-1] if p[0] == p[-1] else p) for p, _ in parse(d)]
    for d in icon.get("strokes", []):
        for points, closed in parse(d):
            if closed and points[0] != points[-1]:
                points = points + [points[0]]
            out += [same_way(capsule(a, b)) for a, b in zip(points, points[1:]) if a != b]
    return out


def glyph(shapes):
    if not shapes:
        return b""
    # The grid's middle sits on the middle of the em box: ascent 20 grid units, descent 4.
    pts = [[(round(x * UNIT), round((20 - y) * UNIT)) for x, y in s] for s in shapes]
    flat = [p for s in pts for p in s]
    xs, ys = [p[0] for p in flat], [p[1] for p in flat]
    out = struct.pack(">hhhhh", len(pts), min(xs), min(ys), max(xs), max(ys))
    end = -1
    for s in pts:
        end += len(s)
        out += struct.pack(">H", end)
    out += struct.pack(">H", 0) + b"\x01" * len(flat)
    for axis in (xs, ys):
        last = 0
        for v in axis:
            out += struct.pack(">h", v - last)
            last = v
    return out + b"\0" * (-len(out) % 4)


def left(g):
    """Where the outline begins. Without it the symbol is drawn from the very left of its place."""
    return struct.unpack_from(">h", g, 2)[0] if g else 0


def font(icons):
    names = list(icons)
    glyphs = [b""] + [glyph(contours(icons[n])) for n in names]
    n = len(glyphs)
    loca, glyf = [0], b""
    for g in glyphs:
        glyf += g
        loca.append(len(glyf))
    points = max(sum(len(s) for s in contours(i)) for i in icons.values())
    most = max(len(contours(i)) for i in icons.values())
    last = FIRST + n - 2
    segments = struct.pack(
        ">HHHHHHHHHHHHHHHH", 4, 32, 0, 4, 4, 1, 0, last, 0xFFFF, 0, FIRST, 0xFFFF,
        (1 - FIRST) & 0xFFFF, 1, 0, 0,
    )
    label = "Sluice Icons"
    names16 = [(1, label), (2, "Regular"), (4, label), (6, "SluiceIcons")]
    text, records = b"", b""
    for key, s in names16:
        raw = s.encode("utf-16-be")
        records += struct.pack(">HHHHHH", 3, 1, 0x409, key, len(raw), len(text))
        text += raw
    up, down = 20 * UNIT, -4 * UNIT
    tables = {
        b"OS/2": struct.pack(
            ">HhHHHhhhhhhhhhhh10sIIII4sHHHhhhHH", 3, EM, 400, 5, 0, *[0] * 10, 0, bytes(10),
            0, 0, 0, 0, b"SLUI", 64, FIRST, last, up, down, 0, up, -down,
        ) + struct.pack(">IIhhHHH", 0, 0, 0, 0, 0, 0, 0),
        b"cmap": struct.pack(">HHHHI", 0, 1, 3, 1, 12) + segments,
        b"glyf": glyf,
        b"head": struct.pack(
            ">IIIIHHqqhhhhHHhhh", 0x10000, 0x10000, 0, 0x5F0F3CF5, 3, EM, 0, 0, 0, down, EM, up,
            0, 8, 2, 1, 0,
        ),
        b"hhea": struct.pack(">IhhhHhhhhhhhhhhhH", 0x10000, up, down, 0, EM, 0, 0, EM, 1, *[0] * 7, n),
        b"hmtx": b"".join(struct.pack(">Hh", EM, left(g)) for g in glyphs),
        b"loca": struct.pack(f">{n + 1}I", *loca),
        b"maxp": struct.pack(">IHHHHHHHHHHHHHH", 0x10000, n, points, most, 0, 0, 2, *[0] * 8),
        b"name": struct.pack(">HHH", 0, len(names16), 6 + len(records)) + records + text,
        b"post": struct.pack(">IIhhIIIII", 0x30000, 0, 0, 0, 1, 0, 0, 0, 0),
    }

    def total(b):
        b += b"\0" * (-len(b) % 4)
        return sum(struct.unpack(f">{len(b) // 4}I", b)) & 0xFFFFFFFF

    k = len(tables)
    power = 1 << (k.bit_length() - 1)
    head = struct.pack(">IHHHH", 0x10000, k, power * 16, power.bit_length() - 1, (k - power) * 16)
    at, directory, body = 12 + 16 * k, b"", b""
    for tag, data in sorted(tables.items()):
        directory += tag + struct.pack(">III", total(data), at + len(body), len(data))
        if tag == b"head":
            mark = at + len(body) + 8
        body += data + b"\0" * (-len(data) % 4)
    whole = bytearray(head + directory + body)
    struct.pack_into(">I", whole, mark, (0xB1B0AFBA - total(bytes(whole))) & 0xFFFFFFFF)
    return bytes(whole)


def preview(icons, path):
    from PIL import Image, ImageDraw, ImageFont

    sizes = [13, 16, 24, 64]
    cell, cols = (170, 92), 8
    rows = -(-len(icons) // cols)
    sheet = Image.new("RGB", (cell[0] * cols, cell[1] * rows), "#1A1F1D")
    draw = ImageDraw.Draw(sheet)
    for i, name in enumerate(icons):
        x, y = i % cols * cell[0] + 6, i // cols * cell[1] + 4
        for size in sizes:
            f = ImageFont.truetype(str(HERE / "icons.ttf"), size)
            draw.text((x, y), chr(FIRST + i), font=f, fill="#E7ECE9")
            x += size + 8
        draw.text((i % cols * cell[0] + 6, y + 72), name, fill="#96A19C")
    sheet.save(path)


def logo(path, size):
    """The extension's icon, from the same shapes as the one in the programs."""
    from PIL import Image, ImageDraw

    text = (HERE.parents[1] / "core" / "src" / "logo.rs").read_text(encoding="utf-8")
    part = text.split("const SMALL" if size <= 24 else "const FULL")[1].split("];")[0]
    zoom = 1024 / 64
    image = Image.new("RGBA", (1024, 1024))
    draw = ImageDraw.Draw(image)
    for kind, numbers, hexes in re.findall(r"(\w+)\(([^)]*)\),\s*light: 0x(\w+)", part):
        v, fill = [float(n) * zoom for n in numbers.split(",")], "#" + hexes
        if kind == "Round":
            draw.rounded_rectangle((v[0], v[1], v[0] + v[2], v[1] + v[3]), v[4], fill)
        else:
            draw.line(v[:4], fill, round(v[4]))
            for x, y in (v[:2], v[2:4]):
                r = v[4] / 2
                draw.ellipse((x - r, y - r, x + r, y + r), fill)
    image.resize((size, size), Image.BOX).save(path, optimize=True)


if __name__ == "__main__":
    icons = json.loads((HERE / "icons.json").read_text(encoding="utf-8"))["icons"]
    for name, icon in icons.items():
        for shape in contours(icon):
            for x, y in shape:
                if not (1.5 <= x <= 22.5 and 1.5 <= y <= 22.5):
                    print(f"{name}: outside the live area at {x:.1f},{y:.1f}")
                    break
    (HERE / "icons.ttf").write_bytes(font(icons))
    lines = ["//! Made by icons/build.py from icons/icons.json; change the icons there.", ""]
    lines += [f"pub const I_{n.upper()}: char = '\\u{{{FIRST + i:X}}}';" for i, n in enumerate(icons)]
    out = HERE.parent / "src" / "glyphs.rs"
    out.write_text("\n".join(lines) + "\n", encoding="utf-8", newline="\n")
    print(len(icons), "icons,", (HERE / "icons.ttf").stat().st_size, "bytes")
    if len(sys.argv) > 1:
        preview(icons, sys.argv[1])
        for size in (16, 32, 48, 128):
            logo(HERE.parents[2] / "extension" / "icons" / f"icon{size}.png", size)
