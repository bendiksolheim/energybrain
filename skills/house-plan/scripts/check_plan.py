#!/usr/bin/env python3
"""Check a house.toml the way energybrain does, and draw a preview.

    python3 check_plan.py house.toml [preview-basename]

Prints errors (energybrain refuses the file) and warnings (it accepts the file, but something
looks wrong), then writes <preview-basename>.svg, plus <preview-basename>.png when matplotlib is
installed. Exit code 0: no errors (warnings allowed); 1: errors; 2: usage.

Mirrors energybrain's `energybrain-house` crate. Standard library only, except the optional PNG.
The preview draws every storey in the same frame (they share one origin), bottom storey first,
with the storey below as a faint dashed outline, so you can see that they line up.
"""

import math
import re
import sys
import tomllib

MIN_AREA = 0.01  # m²: smaller outlines are mistakes
AREA_TOLERANCE = 0.10  # outline area vs area_m2
OVERLAP_TOLERANCE = 0.05  # m: walls drawn twice are fine
OVERLAP_STEP = 0.05  # m: grid of the overlap check
ID = re.compile(r"^[a-z0-9_-]+$")
HOUSE_KEYS = {"view", "storey"}
STOREY_KEYS = {"id", "name", "default", "room"}
VIEWS = ["ne", "nw", "se", "sw"]
ROOM_KEYS = {"id", "name", "outline", "area_m2", "outdoor"}


class PlanError(Exception):
    pass


def fail(key, reason):
    raise PlanError(f"{key}: {reason}")


# ---- geometry -------------------------------------------------------------------------------


def cross(a, b, c):
    return (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])


def dot(u, v):
    return u[0] * v[0] + u[1] * v[1]


def within(a, b, p):
    return min(a[0], b[0]) <= p[0] <= max(a[0], b[0]) and min(a[1], b[1]) <= p[1] <= max(a[1], b[1])


def segments_touch(a, b, c, d):
    d1, d2, d3, d4 = cross(c, d, a), cross(c, d, b), cross(a, b, c), cross(a, b, d)
    if ((d1 > 0 > d2) or (d1 < 0 < d2)) and ((d3 > 0 > d4) or (d3 < 0 < d4)):
        return True
    return (
        (d1 == 0 and within(c, d, a))
        or (d2 == 0 and within(c, d, b))
        or (d3 == 0 and within(a, b, c))
        or (d4 == 0 and within(a, b, d))
    )


def area(points):
    n = len(points)
    twice = sum(points[i][0] * points[(i + 1) % n][1] - points[(i + 1) % n][0] * points[i][1] for i in range(n))
    return abs(twice) / 2


def contains(points, p):
    inside = False
    n = len(points)
    for i in range(n):
        (x1, y1), (x2, y2) = points[i], points[(i + 1) % n]
        if (y1 > p[1]) != (y2 > p[1]) and p[0] < x1 + (p[1] - y1) * (x2 - x1) / (y2 - y1):
            inside = not inside
    return inside


def distance_to_outline(points, p):
    best = math.inf
    n = len(points)
    for i in range(n):
        a, b = points[i], points[(i + 1) % n]
        ab = (b[0] - a[0], b[1] - a[1])
        t = max(0.0, min(1.0, dot((p[0] - a[0], p[1] - a[1]), ab) / dot(ab, ab)))
        best = min(best, math.hypot(p[0] - (a[0] + t * ab[0]), p[1] - (a[1] + t * ab[1])))
    return best


def bounds(points):
    xs, ys = [p[0] for p in points], [p[1] for p in points]
    return (min(xs), min(ys)), (max(xs), max(ys))


def check_outline(points):
    """The outline without a repeated closing point, or a PlanError reason."""
    for i, p in enumerate(points):
        if not (math.isfinite(p[0]) and math.isfinite(p[1])):
            raise PlanError(f"point {i} is not a finite number")
    if len(points) > 1 and points[0] == points[-1]:
        points = points[:-1]
    if len(points) < 3:
        raise PlanError("needs at least 3 points")
    n = len(points)
    for i in range(n):
        if points[i] == points[(i + 1) % n]:
            raise PlanError(f"point {(i + 1) % n} repeats the point before it")
    edge = lambda i: (points[i], points[(i + 1) % n])  # noqa: E731
    for first in range(n):
        a, b = edge(first)
        c = edge((first + 1) % n)[1]
        if cross(a, b, c) == 0 and dot((b[0] - a[0], b[1] - a[1]), (c[0] - b[0], c[1] - b[1])) < 0:
            lo, hi = sorted((first, (first + 1) % n))
            raise PlanError(f"edge {lo} ({lo}→{lo + 1}) crosses edge {hi} ({hi}→{hi + 1})")
        for second in range(first + 2, n):
            if first == 0 and second == n - 1:
                continue
            if segments_touch(a, b, *edge(second)):
                raise PlanError(f"edge {first} ({first}→{first + 1}) crosses edge {second} ({second}→{second + 1})")
    if area(points) < MIN_AREA:
        raise PlanError(f"encloses less than {MIN_AREA} m²")
    return points


def overlap(a, b):
    (ax0, ay0), (ax1, ay1) = bounds(a)
    (bx0, by0), (bx1, by1) = bounds(b)
    lo, hi = (max(ax0, bx0), max(ay0, by0)), (min(ax1, bx1), min(ay1, by1))
    deep = lambda poly, p: contains(poly, p) and distance_to_outline(poly, p) > OVERLAP_TOLERANCE  # noqa: E731
    y = lo[1] + OVERLAP_STEP / 2
    while y < hi[1]:
        x = lo[0] + OVERLAP_STEP / 2
        while x < hi[0]:
            if deep(a, (x, y)) and deep(b, (x, y)):
                return True
            x += OVERLAP_STEP
        y += OVERLAP_STEP
    return False


def label_point(points):
    """Roughly where energybrain puts the room's name: the deepest point inside."""
    (x0, y0), (x1, y1) = bounds(points)
    step = max(x1 - x0, y1 - y0) / 40
    best, best_d = None, -1.0
    y = y0 + step / 2
    while y < y1:
        x = x0 + step / 2
        while x < x1:
            if contains(points, (x, y)):
                d = distance_to_outline(points, (x, y))
                if d > best_d + 0.01:
                    best, best_d = (x, y), d
            x += step
        y += step
    return best or ((x0 + x1) / 2, (y0 + y1) / 2)


# ---- the format -----------------------------------------------------------------------------


def unknown(table, allowed, key):
    extra = sorted(set(table) - allowed)
    if extra:
        fail(key, f"unknown field `{extra[0]}`, expected one of {sorted(allowed)}")


def parse(text):
    """The validated plan as a list of storeys, or raises PlanError."""
    try:
        raw = tomllib.loads(text)
    except tomllib.TOMLDecodeError as e:
        raise PlanError(f"not valid TOML: {e}") from e
    unknown(raw, HOUSE_KEYS, "(top level)")
    view = raw.get("view", "se")
    if view not in VIEWS:
        fail("view", f"unknown variant `{view}`, expected one of " + ", ".join(f"`{v}`" for v in VIEWS))
    storeys = raw.get("storey", [])
    if not storeys:
        fail("storey", "at least one [[storey]] is required")
    storey_ids, room_ids, out, default = {}, {}, [], None
    for i, s in enumerate(storeys):
        at = f"storey[{i}]"
        unknown(s, STOREY_KEYS, at)
        if not isinstance(s.get("default", False), bool):
            fail(f"{at}.default", "must be true or false")
        if s.get("default", False):
            if default is not None:
                fail(f"{at}.default", f"only one storey can be the default (also storey[{default}])")
            default = i
        sid = s.get("id")
        if not isinstance(sid, str) or not sid:
            fail(f"{at}.id", "must not be empty")
        if not ID.match(sid):
            fail(f"{at}.id", f"{sid!r} may only contain a-z, 0-9, '_' and '-'")
        if sid in storey_ids:
            fail(f"{at}.id", f"duplicate id {sid!r} (also {storey_ids[sid]})")
        storey_ids[sid] = at
        rooms = s.get("room", [])
        if not rooms:
            fail(f"{at}.room", "at least one [[storey.room]] is required")
        checked = []
        for j, r in enumerate(rooms):
            rat = f"{at}.room[{j}]"
            unknown(r, ROOM_KEYS, rat)
            rid = r.get("id")
            if not isinstance(rid, str) or not rid:
                fail(f"{rat}.id", "must not be empty")
            if not ID.match(rid):
                fail(f"{rat}.id", f"{rid!r} may only contain a-z, 0-9, '_' and '-'")
            if rid in room_ids:
                fail(f"{rat}.id", f"duplicate id {rid!r} (also {room_ids[rid]})")
            room_ids[rid] = rat
            outline = r.get("outline")
            if not isinstance(outline, list) or not all(
                isinstance(p, list) and len(p) == 2 and all(isinstance(v, (int, float)) for v in p) for p in outline
            ):
                fail(f"{rat}.outline", "must be a list of [x, y] numbers")
            try:
                points = check_outline([(float(x), float(y)) for x, y in outline])
            except PlanError as e:
                fail(f"{rat}.outline", str(e))
            printed = r.get("area_m2")
            if printed is not None and not (
                isinstance(printed, (int, float)) and math.isfinite(printed) and printed > 0
            ):
                fail(f"{rat}.area_m2", "must be a positive number")
            checked.append(
                {
                    "id": rid,
                    "name": r.get("name", rid),
                    "points": points,
                    "printed": printed,
                    "outdoor": bool(r.get("outdoor", False)),
                }
            )
        out.append({"id": sid, "name": s.get("name", sid), "default": bool(s.get("default", False)), "rooms": checked})
    return out


def warnings(storeys):
    found = []
    for s in storeys:
        for r in s["rooms"]:
            drawn = area(r["points"])
            if r["printed"] and abs(drawn - r["printed"]) > AREA_TOLERANCE * r["printed"]:
                found.append(f"room {r['id']}: the outline encloses {drawn:.1f} m², the drawing says {r['printed']:.1f} m²")
        rooms = s["rooms"]
        for i, a in enumerate(rooms):
            for b in rooms[i + 1 :]:
                if overlap(a["points"], b["points"]):
                    found.append(f"rooms {a['id']} and {b['id']} overlap")
    return found


# ---- preview --------------------------------------------------------------------------------

PX = 40  # pixels per metre
PAD = 0.6  # metres around each storey
GAP = 30  # pixels between storeys


def layout(storeys):
    """Each storey's offset and size in pixels, side by side, all in the same frame (the
    storeys share one origin), together with the storey below it (or None)."""
    pts = [p for s in storeys for r in s["rooms"] for p in r["points"]]
    (x0, y0), (x1, y1) = bounds(pts)
    w, h = (x1 - x0 + 2 * PAD) * PX, (y1 - y0 + 2 * PAD) * PX + 24
    panels = [(s, i * (w + GAP), (x0 - PAD, y0 - PAD), w, h, storeys[i - 1] if i else None) for i, s in enumerate(storeys)]
    return panels, len(storeys) * (w + GAP) - GAP, h


def svg(storeys):
    panels, width, height = layout(storeys)
    out = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width:.0f}" height="{height:.0f}" '
        f'viewBox="0 0 {width:.0f} {height:.0f}" font-family="sans-serif">',
        f'<rect width="{width:.0f}" height="{height:.0f}" fill="#fcfcfb"/>',
    ]
    for s, ox, (mx, my), w, h, below in panels:
        out.append(f'<text x="{ox + 4:.0f}" y="16" font-size="14" font-weight="600">{esc(s["name"])}</text>')
        to_px = lambda p: (ox + (p[0] - mx) * PX, 24 + (p[1] - my) * PX)  # noqa: E731,B023
        for r in below["rooms"] if below else []:
            d = " ".join(f"{x:.1f},{y:.1f}" for x, y in map(to_px, r["points"]))
            out.append(f'<polygon points="{d}" fill="none" stroke="#c3c2b7" stroke-width="1" stroke-dasharray="3 3"/>')
        for r in s["rooms"]:
            d = " ".join(f"{x:.1f},{y:.1f}" for x, y in map(to_px, r["points"]))
            dash = ' stroke-dasharray="6 4" fill="none"' if r["outdoor"] else ' fill="#f0efec"'
            out.append(f'<polygon points="{d}" stroke="#52514e" stroke-width="1.5"{dash}/>')
            lx, ly = to_px(label_point(r["points"]))
            printed = f" / {r['printed']:g}" if r["printed"] else ""
            out.append(
                f'<text x="{lx:.0f}" y="{ly:.0f}" font-size="11" text-anchor="middle">{esc(r["name"])}</text>'
                f'<text x="{lx:.0f}" y="{ly + 13:.0f}" font-size="9" fill="#898781" text-anchor="middle">'
                f'{esc(r["id"])} · {area(r["points"]):.1f}{printed} m²</text>'
            )
        # A 1 m scale bar.
        bx, by = ox + 6, h - 6
        out.append(f'<line x1="{bx:.0f}" y1="{by:.0f}" x2="{bx + PX:.0f}" y2="{by:.0f}" stroke="#0b0b0b" stroke-width="2"/>')
        out.append(f'<text x="{bx + PX + 4:.0f}" y="{by + 3:.0f}" font-size="9">1 m</text>')
    out.append("</svg>")
    return "\n".join(out)


def esc(s):
    return str(s).replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")


def png(storeys, path):
    """Same picture with matplotlib, if it is installed. Returns whether a file was written."""
    try:
        import matplotlib

        matplotlib.use("Agg")
        import matplotlib.pyplot as plt
        from matplotlib.patches import Polygon as Patch
    except ImportError:
        return False
    fig, axes = plt.subplots(1, len(storeys), figsize=(6 * len(storeys), 6), squeeze=False)
    everything = [p for s in storeys for r in s["rooms"] for p in r["points"]]
    (x0, y0), (x1, y1) = bounds(everything)
    for i, (ax, s) in enumerate(zip(axes[0], storeys, strict=True)):
        for r in storeys[i - 1]["rooms"] if i else []:
            ax.add_patch(Patch(r["points"], closed=True, facecolor="none", edgecolor="#c3c2b7", linestyle=":"))
        for r in s["rooms"]:
            ax.add_patch(
                Patch(
                    r["points"],
                    closed=True,
                    facecolor="none" if r["outdoor"] else "#f0efec",
                    edgecolor="#52514e",
                    linestyle="--" if r["outdoor"] else "-",
                )
            )
            lx, ly = label_point(r["points"])
            printed = f" / {r['printed']:g}" if r["printed"] else ""
            ax.text(lx, ly, f"{r['name']}\n{r['id']} · {area(r['points']):.1f}{printed} m²", ha="center", va="center", fontsize=8)
        ax.set_xlim(x0 - PAD, x1 + PAD)
        ax.set_ylim(y1 + PAD, y0 - PAD)  # y grows downwards, as on the drawing
        ax.set_aspect("equal")
        ax.set_title(s["name"])
        ax.grid(True, linewidth=0.3)
    fig.tight_layout()
    fig.savefig(path, dpi=120)
    plt.close(fig)
    return True


def main(argv):
    if len(argv) not in (2, 3):
        print(__doc__.strip().splitlines()[2].strip(), file=sys.stderr)
        return 2
    path, base = argv[1], argv[2] if len(argv) == 3 else "house-preview"
    with open(path, encoding="utf-8") as f:
        text = f.read()
    try:
        storeys = parse(text)
    except PlanError as e:
        print(f"ERROR {e}")
        return 1
    for w in warnings(storeys):
        print(f"WARNING {w}")
    for s in storeys:
        print(f"storey {s['id']} ({s['name']}){' [default]' if s['default'] else ''}:")
        for r in s["rooms"]:
            printed = f", drawing says {r['printed']:g}" if r["printed"] else ""
            print(f"  {r['id']:<14} {r['name']:<20} {area(r['points']):6.1f} m²{printed}{' (outdoor)' if r['outdoor'] else ''}")
    with open(f"{base}.svg", "w", encoding="utf-8") as f:
        f.write(svg(storeys))
    written = [f"{base}.svg"] + ([f"{base}.png"] if png(storeys, f"{base}.png") else [])
    print("preview: " + ", ".join(written))
    print("OK: energybrain will accept this file")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
