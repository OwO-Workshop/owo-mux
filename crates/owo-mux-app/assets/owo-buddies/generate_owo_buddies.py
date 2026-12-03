#!/usr/bin/env python3
"""Deterministic 2-color chunky pixel-art sprite generator for The OwO Line.

Generates the 8 canonical OwO Buddy characters (`IconPackId::OwOStandard`) in the
chunky, ultra-simple Pincer-line pocket-critter aesthetic on a 16x16 logical pixel
grid, integer-upscaled 4x nearest-neighbor to 64x64 Retina RGBA frames.

Color discipline (enforced by assertion on all 256 frames + 6 markers):
  - Strictly 2 opaque colors per frame: ONE flat signature token color from
    `../../tokens/tokens.json` + pure `#FFFFFF` (uniformly dimmed to 62% luma in
    `snoozing`). Zero outlines, zero highlights, zero shadows, zero gradients.

Usage:
    python3 generate_owo_buddies.py
"""

from __future__ import annotations

import json
import struct
import zlib
from pathlib import Path
from typing import Callable, Dict, List, Optional, Sequence, Set, Tuple

RGB = Tuple[int, int, int]
RGBA = Tuple[int, int, int, int]

TRANSPARENT: RGBA = (0, 0, 0, 0)
PURE_WHITE: RGB = (255, 255, 255)

LOGICAL_SIZE = 16
UPSCALE_FACTOR = 4
FRAME_SIZE = LOGICAL_SIZE * UPSCALE_FACTOR  # 64
FRAMES_PER_POSE = 8
POSE_COUNT = 4
MAX_COLORS_PER_FRAME = 2

MARKER_LOGICAL_SIZE = 16
MARKER_UPSCALE_FACTOR = 2
MARKER_CELL_SIZE = MARKER_LOGICAL_SIZE * MARKER_UPSCALE_FACTOR  # 32

SNOOZING_LUMA_SCALE = 0.62

POSES = [
    {
        "slug": "typing",
        "row": 0,
        "status": "Running",
        "frameCount": 8,
        "frameDurationMs": 125,
        "fps": 8.0,
        "lumaScale": 1.0,
        "expressions": ["o w o", "◔ w ◔", "- w -"],
        "badge": None,
        "dx": [0, 0, 0, 0, 0, 0, 0, 0],
        "dy": [0, 0, 0, 0, 0, 0, 0, 0],
    },
    {
        "slug": "waving",
        "row": 1,
        "status": "NeedsAttention",
        "frameCount": 8,
        "frameDurationMs": 125,
        "fps": 8.0,
        "lumaScale": 1.0,
        "expressions": ["^ w ^"],
        "badge": "!",
        "dx": [0, 0, 0, 0, 0, 0, 0, 0],
        "dy": [0, -1, -2, -1, 0, -1, -2, -1],
    },
    {
        "slug": "snoozing",
        "row": 2,
        "status": "Stopped",
        "frameCount": 8,
        "frameDurationMs": 500,
        "fps": 2.0,
        "lumaScale": SNOOZING_LUMA_SCALE,
        "expressions": ["u _ u", "- _ -"],
        "badge": "z",
        "dx": [0, 0, 0, 0, 0, 0, 0, 0],
        "dy": [0, 0, 0, 0, 1, 1, 1, 0],
    },
    {
        "slug": "alarmed",
        "row": 3,
        "status": "Error",
        "frameCount": 8,
        "frameDurationMs": 110,
        "fps": 9.09,
        "lumaScale": 1.0,
        "expressions": ["! w !", "> w <"],
        "badge": "?",
        "dx": [-1, 1, -1, 1, -1, 1, -1, 1],
        "dy": [0, 0, 0, 0, 0, 0, 0, 0],
    },
]


# ---------------------------------------------------------------------------
# Color & token helpers
# ---------------------------------------------------------------------------

def rgba(rgb: RGB) -> RGBA:
    return (rgb[0], rgb[1], rgb[2], 255)


def dim_rgb(rgb: RGB, scale: float) -> RGB:
    return (
        max(0, min(255, int(round(rgb[0] * scale)))),
        max(0, min(255, int(round(rgb[1] * scale)))),
        max(0, min(255, int(round(rgb[2] * scale)))),
    )


def rgb_to_hex(rgb: RGB) -> str:
    return f"#{rgb[0]:02X}{rgb[1]:02X}{rgb[2]:02X}"


def load_token_rgb(raw_tokens: Dict[str, object], token_path: str) -> Tuple[RGB, str]:
    group, key = token_path.split(".", 1)
    entry = raw_tokens[group][key]  # type: ignore[index]
    vals = entry["rgb"]
    return (int(vals[0]), int(vals[1]), int(vals[2])), str(entry["hex"])


# ---------------------------------------------------------------------------
# Pure-Python RGBA pixel canvas & PNG/SVG encoders
# ---------------------------------------------------------------------------

class Canvas:
    """Crisp integer-grid RGBA canvas (binary alpha: 0 or 255)."""

    def __init__(self, width: int, height: int) -> None:
        self.width = width
        self.height = height
        self.pixels: List[RGBA] = [TRANSPARENT] * (width * height)

    def set(self, x: int, y: int, color: RGBA) -> None:
        if 0 <= x < self.width and 0 <= y < self.height:
            self.pixels[y * self.width + x] = color

    def rect(self, x: int, y: int, w: int, h: int, color: RGBA) -> None:
        for yy in range(y, y + h):
            for xx in range(x, x + w):
                self.set(xx, yy, color)

    def rrect(self, x: int, y: int, w: int, h: int, color: RGBA) -> None:
        """1px chamfer-rounded filled rectangle."""
        for yy in range(y, y + h):
            for xx in range(x, x + w):
                on_x_edge = xx == x or xx == x + w - 1
                on_y_edge = yy == y or yy == y + h - 1
                if on_x_edge and on_y_edge:
                    continue
                self.set(xx, yy, color)

    def hline(self, x0: int, x1: int, y: int, color: RGBA) -> None:
        lo, hi = (x0, x1) if x0 <= x1 else (x1, x0)
        for xx in range(lo, hi + 1):
            self.set(xx, y, color)

    def vline(self, x: int, y0: int, y1: int, color: RGBA) -> None:
        lo, hi = (y0, y1) if y0 <= y1 else (y1, y0)
        for yy in range(lo, hi + 1):
            self.set(x, yy, color)

    def bitmap(self, x: int, y: int, rows: Sequence[str], cmap: Dict[str, RGBA]) -> None:
        for dy, row in enumerate(rows):
            for dx, ch in enumerate(row):
                col = cmap.get(ch)
                if col is not None:
                    self.set(x + dx, y + dy, col)

    def blit(self, src: "Canvas", dx: int = 0, dy: int = 0) -> None:
        for sy in range(src.height):
            ty = sy + dy
            if ty < 0 or ty >= self.height:
                continue
            row_off = sy * src.width
            for sx in range(src.width):
                tx = sx + dx
                if tx < 0 or tx >= self.width:
                    continue
                col = src.pixels[row_off + sx]
                if col[3] > 0:
                    self.set(tx, ty, col)

    def upscale_nearest(self, factor: int) -> "Canvas":
        out = Canvas(self.width * factor, self.height * factor)
        dst_w = out.width
        dst_px = out.pixels
        src_w = self.width
        src_px = self.pixels
        for sy in range(self.height):
            src_row_off = sy * src_w
            for dy in range(factor):
                dst_row_off = (sy * factor + dy) * dst_w
                for sx in range(src_w):
                    c = src_px[src_row_off + sx]
                    base = dst_row_off + sx * factor
                    for dx in range(factor):
                        dst_px[base + dx] = c
        return out

    def unique_opaque_colors(self) -> Set[RGB]:
        colors: Set[RGB] = set()
        for r, g, b, a in self.pixels:
            assert a in (0, 255), f"Unexpected semi-transparent alpha {a}"
            if a == 255:
                colors.add((r, g, b))
        return colors

    def opaque_count(self) -> int:
        return sum(1 for p in self.pixels if p[3] == 255)


def _png_chunk(tag: bytes, data: bytes) -> bytes:
    crc = zlib.crc32(tag + data) & 0xFFFFFFFF
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)


def encode_rgba_png(canvas: Canvas) -> bytes:
    """Encodes a Canvas into a standard 8-bit RGBA PNG byte string."""
    w, h = canvas.width, canvas.height
    raw_rows = bytearray()
    px = canvas.pixels
    for y in range(h):
        raw_rows.append(0)
        row_off = y * w
        for x in range(w):
            r, g, b, a = px[row_off + x]
            raw_rows.extend((r, g, b, a))

    ihdr = struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)
    idat = zlib.compress(bytes(raw_rows), level=9)
    return (
        b"\x89PNG\r\n\x1a\n"
        + _png_chunk(b"IHDR", ihdr)
        + _png_chunk(b"IDAT", idat)
        + _png_chunk(b"IEND", b"")
    )


def canvas_to_svg(canvas: Canvas, title: str, display_size: int = 64) -> str:
    """Exports a 16x16 logical Canvas into a crisp 2-color SVG master."""
    lines: List[str] = [
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {canvas.width} {canvas.height}" '
        f'width="{display_size}" height="{display_size}" shape-rendering="crispEdges" role="img" aria-label="{title}">',
        f"  <title>{title}</title>",
    ]
    w, h = canvas.width, canvas.height
    px = canvas.pixels
    for y in range(h):
        x = 0
        row_off = y * w
        while x < w:
            col = px[row_off + x]
            if col[3] == 0:
                x += 1
                continue
            run_end = x + 1
            while run_end < w and px[row_off + run_end] == col:
                run_end += 1
            hex_col = f"#{col[0]:02X}{col[1]:02X}{col[2]:02X}"
            lines.append(
                f'  <rect x="{x}" y="{y}" width="{run_end - x}" height="1" fill="{hex_col}"/>'
            )
            x = run_end
    lines.append("</svg>\n")
    return "\n".join(lines)


# ---------------------------------------------------------------------------
# Crisp 16x16 White OwO Face & Floating Pose Badges
# ---------------------------------------------------------------------------

def draw_face_16(
    c: Canvas,
    cx: int,
    ey: int,
    pose: str,
    frame: int,
    eye_style: str,
    mouth_style: str,
    white: RGBA,
    eye_sep: int = 3,
) -> None:
    """Draws pure-white OwO eyes & mouth on a 16x16 critter centered at (cx, ey).

    eye_style: 'pill' (1x2 o), 'big' (2x2 O/▪), 'dot' (1x1 •)
    mouth_style: 'w', 'smile' (ᴗ), 'u_smile' (◡)
    """
    # Whole-face subtle right glance on typing frames 2-3 (keeps eyes & mouth cleanly inside silhouette)
    glance = 1 if (pose == "typing" and frame in (2, 3)) else 0
    fx = cx + glance
    lx = fx - eye_sep
    rx = fx + eye_sep
    my = ey + 3

    def draw_mouth(style: str, flat: bool = False, y_off: int = 0) -> None:
        m_y = my + y_off
        if flat:
            c.hline(fx - 1, fx + 1, m_y, white)
            return
        if style == "w":
            c.bitmap(fx - 2, m_y, ["#.#.#", ".#.#."], {"#": white})
        elif style == "smile":
            c.bitmap(fx - 2, m_y, ["#...#", ".###."], {"#": white})
        elif style == "u_smile":
            c.bitmap(fx - 1, m_y, ["#.#", ".#."], {"#": white})

    # --- SNOOZING ---
    if pose == "snoozing":
        if frame < 4:
            # u _ u
            c.bitmap(lx - 1, ey, ["#.#", ".#."], {"#": white})
            c.bitmap(rx - 1, ey, ["#.#", ".#."], {"#": white})
        else:
            # - _ -
            c.hline(lx, lx + 1, ey + 1, white)
            c.hline(rx - 1, rx, ey + 1, white)
        draw_mouth(mouth_style, flat=True)
        return

    # --- WAVING ---
    if pose == "waving":
        # ^ w ^
        c.bitmap(lx - 1, ey, [".#.", "#.#"], {"#": white})
        c.bitmap(rx - 1, ey, [".#.", "#.#"], {"#": white})
        draw_mouth(mouth_style)
        return

    # --- ALARMED ---
    if pose == "alarmed":
        if frame in (0, 1, 4, 5):
            # ! w ! (crisp 1px gap above mouth so '!' never merges into mouth)
            c.bitmap(lx, ey - 1, ["#", "#", ".", "#"], {"#": white})
            c.bitmap(rx, ey - 1, ["#", "#", ".", "#"], {"#": white})
            # Compact crisp mouth 1px lower (or 3px 'w' / 'o' safely separated from '!')
            c.bitmap(fx - 1, my + 1, ["#.#", ".#."], {"#": white})
        else:
            # > w <
            c.bitmap(lx - 1, ey, ["#.", ".#", "#."], {"#": white})
            c.bitmap(rx, ey, [".#", "#.", ".#"], {"#": white})
            draw_mouth(mouth_style, y_off=1)
        return

    # --- TYPING ---
    if frame == 6:
        # Clean 2px blink: - w - (fits cleanly inside even tapered bodies)
        c.hline(lx, lx + 1, ey + 1, white)
        c.hline(rx - 1, rx, ey + 1, white)
        draw_mouth(mouth_style)
        return

    if eye_style == "pill":
        c.vline(lx, ey, ey + 1, white)
        c.vline(rx, ey, ey + 1, white)
    elif eye_style == "big":
        # 2x2 eyes inset so +1 glance stays strictly inside body border
        c.rect(lx, ey, 2, 2, white)
        c.rect(rx - 1, ey, 2, 2, white)
    elif eye_style == "dot":
        c.set(lx, ey + 1, white)
        c.set(rx, ey + 1, white)

    draw_mouth(mouth_style)


def draw_pose_badge_16(c: Canvas, pose: str, frame: int, white: RGBA) -> None:
    """Draws ultra-crisp pure-white floating pose badge (!, z, ?) in top-right."""
    if pose == "waving":
        bob_y = 0 if frame % 2 == 1 else 1
        c.bitmap(14, bob_y, ["#", "#", "#", ".", "#"], {"#": white})
    elif pose == "snoozing":
        # Slow upward-right drift of crisp white z
        pos = [(12, 3), (12, 2), (13, 1), (13, 0), (13, 0), (12, 1), (12, 2), (12, 3)][frame]
        c.bitmap(pos[0], pos[1], ["###", "..#", ".#.", "###"], {"#": white})
    elif pose == "alarmed":
        # Flashing crisp white ? top-right
        by = 0 if frame % 2 == 0 else 1
        if frame % 4 != 3:
            c.bitmap(13, by, ["###", "..#", ".##", "...", ".#."], {"#": white})
        else:
            # Brief bright flash emphasis (shifted 1px up)
            c.bitmap(13, 0, ["###", "#.#", ".##", "...", ".#."], {"#": white})


# ---------------------------------------------------------------------------
# The 8 Canonical 2-Color Pincer-Family Characters (16x16 Logical Grid)
# ---------------------------------------------------------------------------

def render_pincer(pose: str, frame: int, col: RGBA, white: RGBA) -> Canvas:
    """1. Pincer: Chunky blocky Alert Coral crab with raised claws & 4 little legs."""
    c = Canvas(LOGICAL_SIZE, LOGICAL_SIZE)

    # Animated claw height & snip
    if pose == "typing":
        l_up = 1 if frame in (1, 2, 3) else 0
        r_up = 1 if frame in (5, 6, 7) else 0
    elif pose == "waving":
        l_up = 2 if frame % 2 == 0 else 1
        r_up = 0 if frame % 2 == 0 else 1
    elif pose == "snoozing":
        l_up = -1
        r_up = -1
    else:  # alarmed
        l_up = 1
        r_up = 0

    # Left claw + arm (x=0..2)
    l_y = 4 - l_up
    c.bitmap(0, l_y, ["#.#", "###", ".##", "..#"], {"#": col})
    c.vline(1, l_y + 3, 8, col)
    # Right claw + arm (x=12..14) — kept cleanly below top-right badge on waving/alarmed
    r_y = 6 if pose in ("waving", "alarmed") else 4 - r_up
    c.bitmap(12, r_y, ["#.#", "###", "##.", "#.."], {"#": col})
    c.vline(13, r_y + 3, 8, col)

    # Chunky crab torso (x=2..12, y=5..12)
    c.rrect(2, 5, 11, 8, col)

    # 4 little pixel legs (x=3, 5, 9, 11, y=13..14)
    for i, lx in enumerate((3, 5, 9, 11)):
        lift = 1 if (pose == "typing" and (frame + i) % 4 == 0) else 0
        if pose == "waving" and frame in (1, 2, 5, 6):
            lift = 1
        c.vline(lx, 13, 14 - lift, col)

    draw_face_16(c, cx=7, ey=6, pose=pose, frame=frame, eye_style="pill", mouth_style="w", white=white)
    return c


def render_owo_bot(pose: str, frame: int, col: RGBA, white: RGBA) -> Canvas:
    """2. Owo: Chunky blocky Starlight Blue invader-bot with 2 short top antenna nubs."""
    c = Canvas(LOGICAL_SIZE, LOGICAL_SIZE)

    # 2 short top antenna nubs with subtle wiggle
    a_off = 1 if (pose == "typing" and frame in (2, 3)) else 0
    if pose == "waving" and frame % 2 == 1:
        a_off = 1
    c.rect(4 - a_off, 2, 1, 2, col)
    c.rect(10 + a_off, 2, 1, 2, col)

    # Boxy invader-bot body (x=2..12, y=4..12) + tiny side ear nubs
    c.rrect(2, 4, 11, 9, col)
    c.vline(1, 7, 9, col)
    c.vline(13, 7, 9, col)

    # 2 stubby feet (x=4..5 and x=9..10, y=13..14)
    l_lift = 1 if (pose == "typing" and frame in (1, 2)) else 0
    r_lift = 1 if (pose == "typing" and frame in (5, 6)) else 0
    if pose == "waving" and frame in (1, 2, 5, 6):
        l_lift = r_lift = 1
    c.rect(4, 13, 2, 2 - l_lift, col)
    c.rect(9, 13, 2, 2 - r_lift, col)

    draw_face_16(c, cx=7, ey=6, pose=pose, frame=frame, eye_style="big", mouth_style="w", white=white)
    return c


def render_neko(pose: str, frame: int, col: RGBA, white: RGBA) -> Canvas:
    """3. Neko: Chunky blocky Idle Violet cat-critter with 2 triangle ears & tiny tail."""
    c = Canvas(LOGICAL_SIZE, LOGICAL_SIZE)

    # 2 crisp triangle pixel cat ears (twitch 1px on frames 2 and 5)
    l_twitch = 1 if (pose == "typing" and frame == 2) else 0
    r_twitch = 1 if (pose == "typing" and frame == 5) else 0
    if pose == "snoozing" and frame >= 4:
        l_twitch = r_twitch = 1

    c.bitmap(2, 2 + l_twitch, ["#..", "##.", "###"], {"#": col})
    c.bitmap(10, 2 + r_twitch, ["..#", ".##", "###"], {"#": col})

    # Tiny wagging side tail pixel on bottom-left
    tail_y = 10 if (pose in ("typing", "waving") and frame % 4 < 2) else 11
    c.set(0, tail_y, col)
    c.set(1, tail_y + 1, col)

    # Chunky cat-critter body (x=2..12, y=5..12)
    c.rrect(2, 5, 11, 8, col)

    # 2 stubby feet
    l_lift = 1 if (pose == "typing" and frame in (1, 2)) else 0
    r_lift = 1 if (pose == "typing" and frame in (5, 6)) else 0
    if pose == "waving" and frame in (1, 2, 5, 6):
        l_lift = r_lift = 1
    c.rect(4, 13, 2, 2 - l_lift, col)
    c.rect(9, 13, 2, 2 - r_lift, col)

    draw_face_16(c, cx=7, ey=6, pose=pose, frame=frame, eye_style="pill", mouth_style="w", white=white)
    return c


def render_clack(pose: str, frame: int, col: RGBA, white: RGBA) -> Canvas:
    """4. Clack: Chunky blocky Satin Brass trapezoid keycap-critter with switch-stem nub."""
    c = Canvas(LOGICAL_SIZE, LOGICAL_SIZE)

    # Keypress clack bounce (1px down on frames 3 & 7 of typing)
    press = 1 if (pose == "typing" and frame in (3, 7)) else 0

    # Tiny top switch-stem nub (x=6..7, y=2..3)
    nub_x = 7 if (pose == "typing" and frame in (2, 3)) else 6
    c.rect(nub_x, 2 + press, 2, 2, col)

    # Sculpted blocky trapezoid keycap body (clean flat top -> wider full-width skirt)
    c.hline(4, 10, 4 + press, col)
    c.hline(3, 11, 5 + press, col)
    c.rect(2, 6 + press, 11, 7 - press, col)

    # 2 stubby switch-stem feet (y=13..14)
    l_lift = 1 if (pose == "typing" and frame in (2, 3)) else 0
    r_lift = 1 if (pose == "typing" and frame in (6, 7)) else 0
    if pose == "waving" and frame in (1, 2, 5, 6):
        l_lift = r_lift = 1
    c.rect(4, 13, 2, 2 - l_lift, col)
    c.rect(9, 13, 2, 2 - r_lift, col)

    draw_face_16(c, cx=7, ey=6 + press, pose=pose, frame=frame, eye_style="dot", mouth_style="w", white=white)
    return c


def render_pip(pose: str, frame: int, col: RGBA, white: RGBA) -> Canvas:
    """5. Pip: Chunky rounded Status Green blob/frog-bot with tiny nub arms & stubby feet."""
    c = Canvas(LOGICAL_SIZE, LOGICAL_SIZE)

    # Plump rounded blob/frog body (x=2..12, y=4..12)
    c.hline(4, 10, 4, col)
    c.rect(3, 5, 9, 1, col)
    c.rect(2, 6, 11, 6, col)
    c.hline(3, 11, 12, col)

    # Tiny nub arms that lift when waving or typing
    arm_y = 8
    if pose == "waving":
        arm_y = 6 if frame % 2 == 0 else 7
    elif pose == "typing" and frame in (1, 2, 5, 6):
        arm_y = 7
    c.rect(1, arm_y, 1, 2, col)
    c.rect(13, arm_y, 1, 2, col)

    # 2 stubby feet
    l_lift = 1 if (pose == "typing" and frame in (1, 2)) else 0
    r_lift = 1 if (pose == "typing" and frame in (5, 6)) else 0
    if pose == "waving" and frame in (1, 2, 5, 6):
        l_lift = r_lift = 1
    c.rect(4, 13, 2, 2 - l_lift, col)
    c.rect(9, 13, 2, 2 - r_lift, col)

    draw_face_16(c, cx=7, ey=6, pose=pose, frame=frame, eye_style="pill", mouth_style="smile", white=white)
    return c


def render_hex(pose: str, frame: int, col: RGBA, white: RGBA) -> Canvas:
    """6. Hex: Chunky blocky Telemetry Cyan hexagonal chip-critter with 2 feelers & 3 pin-feet."""
    c = Canvas(LOGICAL_SIZE, LOGICAL_SIZE)

    # 2 little top feelers
    f_wiggle = 1 if (pose == "typing" and frame in (2, 3, 6)) else 0
    c.bitmap(3, 2, ["#." if f_wiggle else ".#", ".#"], {"#": col})
    c.bitmap(10, 2, [".#" if f_wiggle else "#.", "#."], {"#": col})

    # Chunky chamfered hexagon body (y=4..12)
    c.hline(4, 10, 4, col)
    c.hline(3, 11, 5, col)
    c.rect(2, 6, 11, 5, col)
    c.hline(3, 11, 11, col)
    c.hline(4, 10, 12, col)

    # 3 tiny IC pin-feet (x=4, 7, 10, y=13..14)
    for i, fx in enumerate((4, 7, 10)):
        lift = 1 if (pose == "typing" and (frame + i) % 3 == 0) else 0
        if pose == "waving" and frame in (1, 2, 5, 6):
            lift = 1
        c.vline(fx, 13, 14 - lift, col)

    draw_face_16(c, cx=7, ey=6, pose=pose, frame=frame, eye_style="big", mouth_style="w", white=white)
    return c


def render_spark(pose: str, frame: int, col: RGBA, white: RGBA) -> Canvas:
    """7. Spark: Chunky blocky Working Amber axolotl/star-tuft critter with side frills."""
    c = Canvas(LOGICAL_SIZE, LOGICAL_SIZE)

    # Cute top star-tuft pixel
    c.set(7, 3, col)
    c.hline(6, 8, 4, col)

    # Chunky axolotl body (x=2..12, y=5..12)
    c.rrect(2, 5, 11, 8, col)

    # 2 cute fluttering axolotl side frills (left x=0..1, right x=13..14, y=6..10 safely below badges)
    frill_shift = 1 if (pose in ("typing", "waving") and frame % 4 < 2) else 0
    # Left frills
    c.hline(0, 1, 6 + frill_shift, col)
    c.hline(0, 1, 9 + (1 - frill_shift), col)
    # Right frills
    c.hline(13, 14, 6 + (1 - frill_shift), col)
    c.hline(13, 14, 9 + frill_shift, col)

    # 2 stubby feet
    l_lift = 1 if (pose == "typing" and frame in (1, 2)) else 0
    r_lift = 1 if (pose == "typing" and frame in (5, 6)) else 0
    if pose == "waving" and frame in (1, 2, 5, 6):
        l_lift = r_lift = 1
    c.rect(4, 13, 2, 2 - l_lift, col)
    c.rect(9, 13, 2, 2 - r_lift, col)

    draw_face_16(c, cx=7, ey=6, pose=pose, frame=frame, eye_style="pill", mouth_style="w", white=white)
    return c


def render_wisp(pose: str, frame: int, col: RGBA, white: RGBA) -> Canvas:
    """8. Wisp: Chunky blocky Keycap Gray pixel ghost with 3-bump wavy bottom hem."""
    c = Canvas(LOGICAL_SIZE, LOGICAL_SIZE)

    # Gentle 1px float in typing
    fy = -1 if (pose == "typing" and frame in (2, 3, 4, 5)) else 0

    # Smooth rounded dome ghost body (x=2..12, y=4..12)
    c.hline(4, 10, 4 + fy, col)
    c.hline(3, 11, 5 + fy, col)
    c.rect(2, 6 + fy, 11, 7, col)

    # Animated 3-bump wavy bottom hem (y=13..14 + fy)
    phase = frame % 4
    if phase in (0, 1):
        # Bumps at left, center, right
        c.rect(2, 13 + fy, 3, 2, col)
        c.rect(6, 13 + fy, 3, 2, col)
        c.rect(10, 13 + fy, 3, 2, col)
        # Soft connectors at y=13
        c.set(5, 13 + fy, col) if phase == 1 else None
        c.set(9, 13 + fy, col) if phase == 1 else None
    else:
        # Shifted ripple
        c.rect(2, 13 + fy, 2, 1, col)
        c.rect(4, 13 + fy, 3, 2, col)
        c.rect(8, 13 + fy, 3, 2, col)
        c.rect(11, 13 + fy, 2, 1, col)

    draw_face_16(c, cx=7, ey=6 + fy, pose=pose, frame=frame, eye_style="pill", mouth_style="u_smile", white=white)
    return c


# ---------------------------------------------------------------------------
# Canonical Character Registry (Pincer #1 Flagship)
# ---------------------------------------------------------------------------

CHARACTERS: List[Dict[str, object]] = [
    {
        "slug": "pincer",
        "label": "Pincer",
        "archetype": "Chunky blocky pixel crab with raised claws and 4 little legs",
        "colorToken": "states.alert",
        "faceExpression": "o w o",
        "signatureAnimation": "Snipping/raising claws and 4 scuttling pixel legs",
        "renderer": render_pincer,
    },
    {
        "slug": "owo_bot",
        "label": "Owo",
        "archetype": "Chunky blocky pixel invader-bot with 2 short top antenna nubs",
        "colorToken": "brand.starlight",
        "faceExpression": "O w O",
        "signatureAnimation": "Wiggling antenna nubs and alternating stubby feet",
        "renderer": render_owo_bot,
    },
    {
        "slug": "neko",
        "label": "Neko",
        "archetype": "Chunky blocky pixel cat-critter with triangle ears and side tail",
        "colorToken": "states.idle",
        "faceExpression": "o w o",
        "signatureAnimation": "Alternating pixel cat-ear twitch and wagging side tail",
        "renderer": render_neko,
    },
    {
        "slug": "clack",
        "label": "Clack",
        "archetype": "Chunky blocky trapezoid keycap-critter with top switch-stem nub",
        "colorToken": "brand.brass",
        "faceExpression": "• w •",
        "signatureAnimation": "Keypress bounce and wiggling switch-stem nub",
        "renderer": render_clack,
    },
    {
        "slug": "pip",
        "label": "Pip",
        "archetype": "Chunky rounded pixel blob/frog-bot with tiny nub arms",
        "colorToken": "states.happy",
        "faceExpression": "o ᴗ o",
        "signatureAnimation": "Bouncing nub arms and alternating stubby frog feet",
        "renderer": render_pip,
    },
    {
        "slug": "hex",
        "label": "Hex",
        "archetype": "Chunky blocky hexagonal chip-critter with 2 feelers and 3 pin-feet",
        "colorToken": "states.thinking",
        "faceExpression": "▪ w ▪",
        "signatureAnimation": "Wiggling feelers and 3 marching IC pin-feet",
        "renderer": render_hex,
    },
    {
        "slug": "spark",
        "label": "Spark",
        "archetype": "Chunky blocky axolotl/star-tuft critter with side frills",
        "colorToken": "states.working",
        "faceExpression": "o w o",
        "signatureAnimation": "Fluttering axolotl side frills and alternating stubby feet",
        "renderer": render_spark,
    },
    {
        "slug": "wisp",
        "label": "Wisp",
        "archetype": "Chunky blocky pixel ghost with 3-bump wavy bottom hem",
        "colorToken": "brand.keycapGray",
        "faceExpression": "o ◡ o",
        "signatureAnimation": "Rippling 3-bump bottom hem and gentle float",
        "renderer": render_wisp,
    },
]


def compose_logical_frame(
    renderer: Callable[[str, int, RGBA, RGBA], Canvas],
    pose_info: Dict[str, object],
    frame: int,
    base_rgb: RGB,
) -> Canvas:
    """Composes one 16x16 strictly-2-color logical frame and asserts <= 2 unique opaque RGB colors."""
    pose_slug = str(pose_info["slug"])
    dx = int(pose_info["dx"][frame])  # type: ignore[index]
    dy = int(pose_info["dy"][frame])  # type: ignore[index]
    luma_scale = float(pose_info["lumaScale"])

    effective_body_rgb = dim_rgb(base_rgb, luma_scale) if luma_scale < 0.999 else base_rgb
    effective_white_rgb = dim_rgb(PURE_WHITE, luma_scale) if luma_scale < 0.999 else PURE_WHITE

    body_col = rgba(effective_body_rgb)
    white_col = rgba(effective_white_rgb)

    body = renderer(pose_slug, frame, body_col, white_col)
    out = Canvas(LOGICAL_SIZE, LOGICAL_SIZE)
    out.blit(body, dx, dy)
    draw_pose_badge_16(out, pose_slug, frame, white_col)

    unique = out.unique_opaque_colors()
    assert len(unique) <= MAX_COLORS_PER_FRAME, (
        f"Color limit exceeded in {renderer.__name__} pose={pose_slug} frame={frame}: "
        f"{len(unique)} colors ({unique})"
    )
    assert out.opaque_count() > 20, f"Empty frame in {renderer.__name__} pose={pose_slug} frame={frame}"
    return out


# ---------------------------------------------------------------------------
# Standalone 192x32 2-Color Retina Marker Strip (6 x 32x32 cells, NO outlines)
# ---------------------------------------------------------------------------

def build_markers_strip(raw_tokens: Dict[str, object]) -> Tuple[Canvas, List[Dict[str, object]]]:
    """Builds 6 crisp 2-color (flat token badge + pure white glyph) 32x32 markers."""
    white = rgba(PURE_WHITE)

    specs = [
        {
            "slug": "attention",
            "glyph": "!",
            "token": "states.working",
            "meaning": "Needs attention / waving prompt",
            "art": [
                "..##..",
                "..##..",
                "..##..",
                "..##..",
                "..##..",
                "......",
                "..##..",
                "..##..",
            ],
            "ox": 5,
            "oy": 4,
        },
        {
            "slug": "alarm",
            "glyph": "?",
            "token": "states.alert",
            "meaning": "Error / blocked / alarmed",
            "art": [
                ".####.",
                "##..##",
                "....##",
                "..###.",
                "..##..",
                "......",
                "..##..",
                "..##..",
            ],
            "ox": 5,
            "oy": 4,
        },
        {
            "slug": "snooze",
            "glyph": "zZ",
            "token": "brand.starlight",
            "meaning": "Stopped / snoozing",
            "art": [
                ".....#####",
                "........##",
                ".......##.",
                "......##..",
                ".....#####",
                "..........",
                "####......",
                "..#.......",
                ".#........",
                "####......",
            ],
            "ox": 3,
            "oy": 3,
        },
        {
            "slug": "thinking",
            "glyph": "...",
            "token": "states.thinking",
            "meaning": "Thinking / reading / reasoning",
            "art": [
                "##..##..##",
                "##..##..##",
            ],
            "ox": 3,
            "oy": 7,
        },
        {
            "slug": "ok",
            "glyph": "ok!",
            "token": "states.happy",
            "meaning": "Turn complete / checks passing",
            "art": [
                ".....#...#",
                ".##..#.#.#",
                "#..#.###.#",
                "#..#.##..#",
                "#..#.#.#..",
                ".##..#.#.#",
            ],
            "ox": 3,
            "oy": 5,
        },
        {
            "slug": "star",
            "glyph": "★",
            "token": "brand.brass",
            "meaning": "Featured / favorite / starred",
            "art": [
                "....##....",
                "....##....",
                "...####...",
                "##########",
                ".########.",
                "..######..",
                "..##..##..",
                ".##....##.",
            ],
            "ox": 3,
            "oy": 4,
        },
    ]

    strip = Canvas(len(specs) * MARKER_CELL_SIZE, MARKER_CELL_SIZE)
    manifest_items: List[Dict[str, object]] = []

    for idx, spec in enumerate(specs):
        tok_rgb, tok_hex = load_token_rgb(raw_tokens, str(spec["token"]))
        cell = Canvas(MARKER_LOGICAL_SIZE, MARKER_LOGICAL_SIZE)
        # Flat rounded 2-color badge pill (no black outline)
        cell.rrect(1, 1, 14, 14, rgba(tok_rgb))
        cell.bitmap(int(spec["ox"]), int(spec["oy"]), spec["art"], {"#": white})  # type: ignore[arg-type]

        unique = cell.unique_opaque_colors()
        assert len(unique) <= MAX_COLORS_PER_FRAME, (
            f"Marker {spec['slug']} exceeded 2 colors: {unique}"
        )

        up = cell.upscale_nearest(MARKER_UPSCALE_FACTOR)
        strip.blit(up, idx * MARKER_CELL_SIZE, 0)
        manifest_items.append(
            {
                "index": idx,
                "slug": spec["slug"],
                "glyph": spec["glyph"],
                "token": spec["token"],
                "hex": tok_hex,
                "glyphHex": "#FFFFFF",
                "meaning": spec["meaning"],
                "x": idx * MARKER_CELL_SIZE,
                "y": 0,
                "width": MARKER_CELL_SIZE,
                "height": MARKER_CELL_SIZE,
            }
        )

    return strip, manifest_items


# ---------------------------------------------------------------------------
# Main build pipeline
# ---------------------------------------------------------------------------

def main() -> None:
    out_dir = Path(__file__).resolve().parent
    tokens_path = out_dir.parent.parent / "tokens" / "tokens.json"
    if not tokens_path.is_file():
        raise FileNotFoundError(f"Expected brand tokens at {tokens_path}")

    raw_tokens = json.loads(tokens_path.read_text(encoding="utf-8"))

    strips_dir = out_dir / "strips"
    svg_dir = out_dir / "svg"
    strips_dir.mkdir(parents=True, exist_ok=True)
    svg_dir.mkdir(parents=True, exist_ok=True)

    atlas_width = FRAMES_PER_POSE * FRAME_SIZE  # 512
    atlas_height = len(CHARACTERS) * POSE_COUNT * FRAME_SIZE  # 2048
    master_atlas = Canvas(atlas_width, atlas_height)

    manifest_characters: List[Dict[str, object]] = []
    verified_frames = 0
    max_observed_colors = 0

    for char_idx, char_def in enumerate(CHARACTERS):
        slug = str(char_def["slug"])
        label = str(char_def["label"])
        token_name = str(char_def["colorToken"])
        base_rgb, base_hex = load_token_rgb(raw_tokens, token_name)
        renderer = char_def["renderer"]  # type: ignore[assignment]

        strip = Canvas(atlas_width, POSE_COUNT * FRAME_SIZE)  # 512x256
        flagship_logical: Optional[Canvas] = None

        for pose_info in POSES:
            pose_row = int(pose_info["row"])
            for frame_idx in range(FRAMES_PER_POSE):
                logical = compose_logical_frame(renderer, pose_info, frame_idx, base_rgb)  # type: ignore[arg-type]
                max_observed_colors = max(max_observed_colors, len(logical.unique_opaque_colors()))
                verified_frames += 1

                if pose_row == 0 and frame_idx == 0:
                    flagship_logical = logical

                upscaled = logical.upscale_nearest(UPSCALE_FACTOR)
                assert len(upscaled.unique_opaque_colors()) <= MAX_COLORS_PER_FRAME

                dst_x = frame_idx * FRAME_SIZE
                dst_y = pose_row * FRAME_SIZE
                strip.blit(upscaled, dst_x, dst_y)

                atlas_y = (char_idx * POSE_COUNT + pose_row) * FRAME_SIZE
                master_atlas.blit(upscaled, dst_x, atlas_y)

        # Write per-character strip PNG (512x256)
        strip_path = strips_dir / f"{slug}.png"
        strip_path.write_bytes(encode_rgba_png(strip))

        # Write flagship typing frame 0 SVG master (16x16 viewBox, strictly 2 colors)
        assert flagship_logical is not None
        svg_path = svg_dir / f"{slug}.svg"
        svg_path.write_text(
            canvas_to_svg(flagship_logical, title=f"OwO Buddy - {label}", display_size=FRAME_SIZE),
            encoding="utf-8",
        )

        manifest_characters.append(
            {
                "index": char_idx,
                "slug": slug,
                "label": label,
                "archetype": char_def["archetype"],
                "faceExpression": char_def["faceExpression"],
                "colorToken": token_name,
                "colorHex": base_hex,
                "accentHex": "#FFFFFF",
                "paletteTokens": {
                    token_name: base_hex,
                    "accent.white": "#FFFFFF",
                },
                "signatureAnimation": char_def["signatureAnimation"],
                "stripPath": f"strips/{slug}.png",
                "svgPath": f"svg/{slug}.svg",
                "sheetRowOffset": char_idx * POSE_COUNT,
                "sheetYOffsetPx": char_idx * POSE_COUNT * FRAME_SIZE,
            }
        )

    assert verified_frames == len(CHARACTERS) * POSE_COUNT * FRAMES_PER_POSE == 256
    assert max_observed_colors <= MAX_COLORS_PER_FRAME

    # Write combined master atlas PNG (512x2048)
    atlas_path = out_dir / "owo-buddies-sheet.png"
    atlas_path.write_bytes(encode_rgba_png(master_atlas))

    # Write standalone markers strip PNG (192x32)
    markers_canvas, marker_items = build_markers_strip(raw_tokens)
    markers_path = out_dir / "markers.png"
    markers_path.write_bytes(encode_rgba_png(markers_canvas))

    # Write machine-readable manifest (owo-buddies.json)
    manifest = {
        "schemaVersion": "2.0.0",
        "brand": "The OwO Line",
        "packSlug": "owo_standard",
        "iconPackId": "OwOStandard",
        "style": "two-color-pincer-line",
        "generator": "generate_owo_buddies.py",
        "tokensSource": "../../tokens/tokens.json",
        "logical_grid_size": LOGICAL_SIZE,
        "upscale_factor": UPSCALE_FACTOR,
        "max_colors_per_frame": MAX_COLORS_PER_FRAME,
        "grid": {
            "logicalSize": LOGICAL_SIZE,
            "upscaleFactor": UPSCALE_FACTOR,
            "frameSize": FRAME_SIZE,
            "framesPerPose": FRAMES_PER_POSE,
            "poseCount": POSE_COUNT,
            "stripWidth": atlas_width,
            "stripHeight": POSE_COUNT * FRAME_SIZE,
            "scaling": "nearest-neighbor",
            "background": "transparent-rgba",
            "maxColorsPerFrame": MAX_COLORS_PER_FRAME,
        },
        "sheet": {
            "path": "owo-buddies-sheet.png",
            "width": atlas_width,
            "height": atlas_height,
            "columns": FRAMES_PER_POSE,
            "rows": len(CHARACTERS) * POSE_COUNT,
            "rowsPerCharacter": POSE_COUNT,
        },
        "markers": {
            "path": "markers.png",
            "width": markers_canvas.width,
            "height": markers_canvas.height,
            "cellSize": MARKER_CELL_SIZE,
            "logicalCellSize": MARKER_LOGICAL_SIZE,
            "upscaleFactor": MARKER_UPSCALE_FACTOR,
            "maxColorsPerCell": MAX_COLORS_PER_FRAME,
            "items": marker_items,
        },
        "poses": POSES,
        "characters": manifest_characters,
    }
    manifest_path = out_dir / "owo-buddies.json"
    manifest_path.write_text(json.dumps(manifest, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")

    print(
        f"Generated {len(CHARACTERS)} 2-color character strips ({verified_frames} frames verified <= {max_observed_colors} colors/frame), "
        f"master atlas ({atlas_width}x{atlas_height}), markers ({markers_canvas.width}x{markers_canvas.height}), "
        f"{len(CHARACTERS)} SVGs (16x16), and owo-buddies.json."
    )


if __name__ == "__main__":
    main()
