#!/usr/bin/env python3
"""Exports Dictate's icons from docs/design/icons.kiln (drawn in Kiln) to app/src/design/drawn_icons.rs, which the
app draws them from. Run it after changing the icons in Kiln and saving: python3 scripts/icons_from_kiln.py

The document: each icon is a group named after it (mic, tidy...), drawn at 10x on the 160-unit cell of the locked
rectangle "frame/<name>" (a 16 px icon: 1 px is 10 units), with a 15-unit border (1.5 px). Every shape in the group
is one part of the icon: its border is drawn if it has one, and it's filled if it has a fill. Paths, rectangles,
ellipses and lines are all fine. The labels are only for reading. A new icon is a new frame and group; Dictate
draws it by its group's name.

Needs kiln on the path, and Kiln's MCP client (KILN_MCP, else ~/Projects/kiln/tools/kiln-mcp.py)."""
import json
import os
import socket
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DOCUMENT = ROOT / "docs/design/icons.kiln"
OUT = ROOT / "app/src/design/drawn_icons.rs"
CLIENT = Path(os.environ.get("KILN_MCP") or Path.home() / "Projects/kiln/tools/kiln-mcp.py")
SCALE, BORDER = 10.0, 15.0  # units per icon px; the border every icon's lines have


def main():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
    kiln = subprocess.Popen(["kiln", "--headless", "--port", str(port), str(DOCUMENT)],
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        call = lambda tool, args: json.loads(subprocess.run(
            [sys.executable, str(CLIENT), "--port", str(port), tool, json.dumps(args)],
            capture_output=True, text=True, check=True).stdout)
        for _ in range(100):
            try:
                agent = call("join", {"name": "icons_from_kiln.py"})["agent"]
                break
            except (subprocess.CalledProcessError, json.JSONDecodeError):
                time.sleep(0.1)
        else:
            sys.exit("Kiln didn't start")
        document = call("inspect", {"agent": agent, "full": True, "render": False})["document"]
    finally:
        kiln.terminate()
        kiln.wait()
        # (kiln may be a launcher, e.g. into a distrobox, whose Kiln outlives it: that one is stopped by its port)
        subprocess.run(["pkill", "-f", f"kiln --headless --port {port} "], check=False)
    icons = export(document["nodes"])
    OUT.write_text(rust(icons))
    print(f"{len(icons)} icons written to {OUT.relative_to(ROOT)}")


def export(nodes):
    """[(name, [(path, filled, stroked)])], in the document's order (row by row)."""
    frames = {n["name"][len("frame/"):]: n["geometry"] for n in nodes if n.get("name", "").startswith("frame/")}
    icons = []
    for node in nodes:
        name = node.get("name", "")
        if node.get("kind") != "group" or name not in frames:
            continue
        frame = frames[name]
        at = lambda x, y, frame=frame: ((x - frame["x"]) / SCALE, (y - frame["y"]) / SCALE)
        parts = []
        for shape in shapes(node):
            stroke = shape.get("stroke")
            if stroke and abs(stroke["width"] - BORDER) > 0.01:
                print(f"{name}: a border {stroke['width']} units wide is drawn {BORDER} (1.5 px), as all are")
            parts.append((path(shape["geometry"], at), bool(shape.get("fill")), bool(stroke)))
        icons.append(((frame["y"], frame["x"]), name, parts))
    return [(name, parts) for _, name, parts in sorted(icons)]


def shapes(node):
    for child in node.get("children", []):
        if child.get("kind") == "group":
            yield from shapes(child)
        elif child.get("kind") == "shape" and not child.get("hidden"):
            yield child


def num(v):
    return f"{v:.3f}".rstrip("0").rstrip(".") or "0"


def path(geometry, at):
    """A shape's outline in icons.rs's notation (m, l, c, z, r, a, n), on the 16 px grid."""
    kind = geometry["type"]
    p = lambda x, y: " ".join(num(v) for v in at(x, y))
    if kind == "rect":
        (x, y), w, h = at(geometry["x"], geometry["y"]), geometry["width"] / SCALE, geometry["height"] / SCALE
        return f"r {num(x)} {num(y)} {num(w)} {num(h)} {num(geometry.get('corner_radius', 0) / SCALE)}"
    if kind == "line":
        return f"m {p(geometry['x1'], geometry['y1'])} l {p(geometry['x2'], geometry['y2'])}"
    if kind == "ellipse":
        x, y, w, h = geometry["x"], geometry["y"], geometry["width"], geometry["height"]
        cx, cy = at(x + w / 2, y + h / 2)
        if abs(w - h) < 0.01:
            return f"n a {num(cx)} {num(cy)} {num(w / 2 / SCALE)} 0 1 z"
        k, rx, ry = 0.5523, w / 2 / SCALE, h / 2 / SCALE  # (four curves: as near an ellipse as cairo needs)
        q = [(cx + rx, cy), (cx, cy + ry), (cx - rx, cy), (cx, cy - ry)]
        out = [f"m {num(q[0][0])} {num(q[0][1])}"]
        for i in range(4):
            (x0, y0), (x1, y1) = q[i], q[(i + 1) % 4]
            h0 = (x0 - k * (y0 - cy) * rx / ry, y0 + k * (x0 - cx) * ry / rx)
            h1 = (x1 + k * (y1 - cy) * rx / ry, y1 - k * (x1 - cx) * ry / rx)
            out.append(f"c {num(h0[0])} {num(h0[1])} {num(h1[0])} {num(h1[1])} {num(x1)} {num(y1)}")
        return " ".join(out + ["z"])
    out = []
    for sub in geometry["subpaths"]:
        points = sub["nodes"]
        out.append(f"m {p(points[0]['x'], points[0]['y'])}")
        pairs = list(zip(points, points[1:])) + ([(points[-1], points[0])] if sub.get("closed") else [])
        for a, b in pairs:
            if a.get("handle_out") or b.get("handle_in"):
                h0, h1 = a.get("handle_out") or (a["x"], a["y"]), b.get("handle_in") or (b["x"], b["y"])
                out.append(f"c {p(*h0)} {p(*h1)} {p(b['x'], b['y'])}")
            elif (a["x"], a["y"]) != (b["x"], b["y"]):
                out.append(f"l {p(b['x'], b['y'])}")
        if sub.get("closed"):
            out.append("z")
    return " ".join(out)


def rust(icons):
    lines = [
        "// Made by scripts/icons_from_kiln.py from docs/design/icons.kiln: change the icons in Kiln, save, run it.",
        "// Not by hand: it's written afresh each time.",
        "",
        "/// Every icon's name, in the document's order.",
        f"pub const NAMES: [&str; {len(icons)}] = [{', '.join(json.dumps(name) for name, _ in icons)}];",
        "",
        "/// Each icon's parts: a path on the 16 px grid (icons.rs's notation), filled, and stroked (1.5 px).",
        "pub const PARTS: &[(&str, &[(&str, bool, bool)])] = &[",
    ]
    for name, parts in icons:
        lines.append(f"    ({json.dumps(name)}, &[")
        lines += [f"        ({json.dumps(d)}, {str(f).lower()}, {str(s).lower()})," for d, f, s in parts]
        lines.append("    ]),")
    lines.append("];")
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    main()
