# -*- coding: utf-8 -*-
"""Generates the Windows taskbar / application icon (PNG sizes + .ico).

The look follows the app's "Aurora" glass theme: a frosted azure tile with
soft flowing aurora ribbons, a directional light rim (upper-left key light,
soft bounce below) and a crisp white bin glyph. Pure standard library.

Outputs:
  assets/taskbar/icon_{16,20,24,32,40,48,64,96,128,256}.png
  assets/taskbar.ico

Usage:  python tools/make_taskbar_icon.py
"""
import math
import os
import struct
import zlib

SIZES = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256]
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT_DIR = os.path.join(ROOT, "assets", "taskbar")
ICO_PATH = os.path.join(ROOT, "assets", "taskbar.ico")

LIGHT = (-0.45, -0.82)  # key light from the upper left


def clamp(v, a=0.0, b=1.0):
    return a if v < a else (b if v > b else v)


def smoothstep(e0, e1, x):
    t = clamp((x - e0) / (e1 - e0))
    return t * t * (3.0 - 2.0 * t)


def lerp(a, b, t):
    return a + (b - a) * t


def mix3(a, b, t):
    return (lerp(a[0], b[0], t), lerp(a[1], b[1], t), lerp(a[2], b[2], t))


def rgb(hexv):
    return (((hexv >> 16) & 0xFF) / 255.0, ((hexv >> 8) & 0xFF) / 255.0, (hexv & 0xFF) / 255.0)


def sdf_rrect(px, py, cx, cy, hw, hh, r):
    qx = abs(px - cx) - (hw - r)
    qy = abs(py - cy) - (hh - r)
    ox = max(qx, 0.0)
    oy = max(qy, 0.0)
    return math.hypot(ox, oy) + min(max(qx, qy), 0.0) - r


def sdf_normal(px, py, cx, cy, hw, hh, r):
    r = min(r, hw, hh)
    rx = px - cx
    ry = py - cy
    qx = abs(rx) - (hw - r)
    qy = abs(ry) - (hh - r)
    if qx > 0.0 and qy > 0.0:
        l = max(math.hypot(qx, qy), 1e-5)
        nx, ny = qx / l, qy / l
    elif qx > qy:
        nx, ny = 1.0, 0.0
    else:
        nx, ny = 0.0, 1.0
    if rx < 0.0:
        nx = -nx
    if ry < 0.0:
        ny = -ny
    return nx, ny


def sdf_polygon(px, py, pts):
    inside = True
    d = 1e9
    n = len(pts)
    for i in range(n):
        ax, ay = pts[i]
        bx, by = pts[(i + 1) % n]
        ex, ey = bx - ax, by - ay
        wx, wy = px - ax, py - ay
        t = clamp((wx * ex + wy * ey) / (ex * ex + ey * ey))
        dx, dy = wx - ex * t, wy - ey * t
        d = min(d, math.hypot(dx, dy))
        if ex * wy - ey * wx < 0.0:
            inside = False
    return -d if inside else d


class Canvas:
    """Premultiplied float RGBA accumulator."""

    def __init__(self, size):
        self.s = size
        self.px = [[0.0, 0.0, 0.0, 0.0] for _ in range(size * size)]

    def over(self, i, col, a):
        if a <= 0.0:
            return
        a = clamp(a)
        p = self.px[i]
        k = 1.0 - a
        p[0] = col[0] * a + p[0] * k
        p[1] = col[1] * a + p[1] * k
        p[2] = col[2] * a + p[2] * k
        p[3] = a + p[3] * k


def render(size):
    S = float(size)
    c = Canvas(size)
    detail = size >= 40
    gscale = 1.0 if size >= 48 else (1.10 if size >= 32 else 1.20)
    gcx, gcy = 0.5, 0.53

    margin = 0.04 * S
    cxt = cyt = 0.5 * S
    hwt = hht = 0.5 * S - margin
    rt = 0.235 * S

    c_top = rgb(0x4E8BFF)
    c_mid = rgb(0x2FB0FF)
    c_low = rgb(0x2E7BFF)
    c_end = rgb(0x5C5EFF)
    c_sheen = (1.0, 1.0, 1.0)
    c_glow = rgb(0xB8ECFF)
    c_deep = rgb(0x0A2A8C)
    c_g_hi = (1.0, 1.0, 1.0)
    c_g_lo = rgb(0xF3F6FF)
    c_shadow = (0.02, 0.07, 0.24)

    def gx(u):
        return gcx + (u - gcx) * gscale

    def gy(v):
        return gcy + (v - gcy) * gscale

    body_pts = [(gx(0.295) * S, gy(0.385) * S), (gx(0.705) * S, gy(0.385) * S),
                (gx(0.662) * S, gy(0.775) * S), (gx(0.338) * S, gy(0.775) * S)]
    lid_cx, lid_cy = gx(0.5) * S, gy(0.296) * S
    lid_hw, lid_hh = 0.250 * gscale * S, 0.041 * gscale * S
    hnd_cx, hnd_cy = gx(0.5) * S, gy(0.233) * S
    hnd_hw, hnd_hh = 0.090 * gscale * S, 0.042 * gscale * S
    slot_hw = 0.0225 * gscale * S
    slots = [-0.25, -0.01, 0.23] if detail else []

    for y in range(size):
        fy = y + 0.5
        v = fy / S
        for x in range(size):
            fx = x + 0.5
            u = fx / S
            i = y * size + x
            d = sdf_rrect(fx, fy, cxt, cyt, hwt, hht, rt)
            cov = clamp(0.5 - d, 0.0, 1.0)
            if cov <= 0.0:
                continue
            din = -d

            # ---- azure gradient (theme accent: deep blue → cyan → indigo)
            t = clamp((u * 0.45 + v * 0.72 - 0.10) / 0.80)
            if t < 0.45:
                col = mix3(c_top, c_mid, smoothstep(0.0, 0.45, t))
            elif t < 0.80:
                col = mix3(c_mid, c_low, smoothstep(0.45, 0.80, t))
            else:
                col = mix3(c_low, c_end, smoothstep(0.80, 1.0, t))

            # soft radial key glow near the upper-left
            gr = math.hypot(u - 0.24, v - 0.17)
            col = mix3(col, c_sheen, 0.24 * math.exp(-(gr * gr) / 0.16))

            # depth: lower area absorbs a little light
            col = mix3(col, c_deep, 0.20 * smoothstep(0.52, 1.0, v) ** 1.4)

            # ---- aurora ribbons: two flowing light bands (theme accent)
            for k, (amp, freq, phase, yc, thick, alpha) in enumerate((
                (0.085, 4.4, 0.4, 0.40, 0.115, 0.26),
                (0.070, 3.1, 2.3, 0.64, 0.075, 0.18),
            )):
                wave = yc + amp * math.sin(u * freq + phase)
                dist = abs(v - wave)
                band = smoothstep(thick, 0.0, dist)
                if band > 0.0:
                    tint = mix3(c_glow, c_sheen, 0.35 + 0.45 * (1.0 - k))
                    col = mix3(col, tint, band * alpha * (0.55 + 0.45 * smoothstep(0.0, 0.55, u)))

            # glassy diagonal streak
            band = abs((u * 0.62 + v * 0.38) - 0.30)
            streak = 0.11 * smoothstep(0.17, 0.0, band) * (1.0 - 0.5 * v)
            col = mix3(col, c_sheen, streak)

            # ---- lit rim: directional key crest, fresnel, bottom bounce
            nx, ny = sdf_normal(fx, fy, cxt, cyt, hwt, hht, rt)
            ndl = nx * LIGHT[0] + ny * LIGHT[1]
            lit = max(ndl, 0.0)
            rim = smoothstep(2.6, 0.0, din) * (0.06 + 0.80 * lit ** 1.6)
            col = mix3(col, c_sheen, rim * 0.85)
            env = smoothstep(7.0, 0.0, din) * (0.015 + 0.16 * lit + 0.05 * max(ny, 0.0) ** 2)
            col = mix3(col, c_sheen, env)
            if ny < 0.0:
                shade = smoothstep(0.0, 1.0, -ny) * smoothstep(4.0, 0.0, din) * 0.18
                col = (col[0] * (1.0 - shade), col[1] * (1.0 - shade), col[2] * (1.0 - shade))
            if ny > 0.0:
                low = smoothstep(9.0, 0.0, din) * ny
                col = mix3(col, c_sheen, 0.08 * low)

            c.over(i, col, cov)

            # ---- glyph drop shadow
            sx, sy = fx, fy - 0.020 * S
            sd = min(sdf_polygon(sx, sy, body_pts),
                     sdf_rrect(sx, sy, lid_cx, lid_cy, lid_hw, lid_hh, lid_hh),
                     sdf_rrect(sx, sy, hnd_cx, hnd_cy, hnd_hw, hnd_hh, hnd_hh))
            sh = 0.30 * math.exp(-(max(sd, 0.0) ** 2) / (2.0 * (0.030 * S) ** 2)) * cov
            c.over(i, c_shadow, sh * 0.5)

            # ---- white bin glyph
            bd = sdf_polygon(fx, fy, body_pts)
            b_cov = clamp(0.5 - bd, 0.0, 1.0)
            if slots:
                cut = 0.0
                cx_, cy_ = fx / S, fy / S
                for cval in slots:
                    dl = abs(cx_ - cy_ - cval) / math.sqrt(2.0) * S
                    seg = clamp(0.5 - (dl - slot_hw), 0.0, 1.0)
                    cut = max(cut, seg * smoothstep(0.0, 2.0, -(bd + 0.030 * S)))
                b_cov *= 1.0 - clamp(cut, 0.0, 1.0)
            ld = min(sdf_rrect(fx, fy, lid_cx, lid_cy, lid_hw, lid_hh, lid_hh),
                     sdf_rrect(fx, fy, hnd_cx, hnd_cy, hnd_hw, hnd_hh, hnd_hh))
            ga = max(b_cov, clamp(0.5 - ld, 0.0, 1.0))
            if ga > 0.0:
                gt = clamp((v - 0.22) / 0.58)
                c.over(i, mix3(c_g_hi, c_g_lo, gt), ga * cov)

    return c


def encode_png(canvas, size):
    raw = bytearray()
    px = canvas.px
    for y in range(size):
        raw.append(0)
        for p in px[y * size:(y + 1) * size]:
            a = clamp(p[3])
            if a <= 1e-6:
                raw += b"\0\0\0\0"
            else:
                r = clamp(p[0] / a)
                g = clamp(p[1] / a)
                b = clamp(p[2] / a)
                raw += bytes((int(round(r * 255)), int(round(g * 255)),
                              int(round(b * 255)), int(round(a * 255))))

    def chunk(tag, data):
        return (struct.pack(">I", len(data)) + tag + data +
                struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF))

    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) +
            chunk(b"IDAT", zlib.compress(bytes(raw), 9)) + chunk(b"IEND", b""))


def main():
    os.makedirs(OUT_DIR, exist_ok=True)
    pngs = {}
    for s in SIZES:
        data = encode_png(render(s), s)
        pngs[s] = data
        with open(os.path.join(OUT_DIR, "icon_%d.png" % s), "wb") as f:
            f.write(data)
        print("wrote taskbar/icon_%d.png (%d bytes)" % (s, len(data)))
    count = len(SIZES)
    header = struct.pack("<HHH", 0, 1, count)
    entries = b""
    off = 6 + 16 * count
    payload = b""
    for s in SIZES:
        d = pngs[s]
        w = 0 if s >= 256 else s
        entries += struct.pack("<BBBBHHII", w, w, 0, 0, 1, 32, len(d), off)
        off += len(d)
        payload += d
    with open(ICO_PATH, "wb") as f:
        f.write(header + entries + payload)
    print("wrote %s (%d bytes)" % (ICO_PATH, 6 + 16 * count + len(payload)))


if __name__ == "__main__":
    main()
