"""A 3D-game-like PlayStation scene, rendered three ways, as clips for SovEmu's encode bench.

dither:  16-bit colour with the PS1 GPU's 4x4 dither, as the console draws shaded polygons
banded:  16-bit colour without dithering
smooth:  32-bit colour without dithering (Beetle PSX's `depth=32bpp`, `dither_mode=disabled`)

The dither matrix is the PS1 GPU's (offsets added before truncating each channel to 5 bits),
fixed to the screen like the console's.
"""
import math
import os
import sys

import numpy as np
from PIL import Image

W, H, FRAMES = 320, 240, 600
DITHER = np.array([[-4, 0, -3, 1], [2, -2, 3, -1], [-3, 1, -4, 0], [3, -1, 2, -2]], dtype=np.float32)
DMAP = np.tile(DITHER, (H // 4, W // 4))[:, :, None]

yy, xx = np.mgrid[0:H, 0:W].astype(np.float32)


def scene(t):
    """The frame in full precision (floats, 0-255)."""
    f = t / 60.0
    # Sky: a dusk gradient drifting as the camera tilts.
    tilt = 20 * math.sin(f * 0.7)
    s = np.clip((yy + tilt) / (H * 0.55), 0, 1)[:, :, None]
    sky = (1 - s) * np.array([30, 50, 120]) + s * np.array([200, 110, 80])
    img = sky.astype(np.float32)
    # Floor: a plane receding to the horizon, lit by a light that sweeps across it.
    horizon = H * 0.55 + tilt
    below = yy > horizon
    depth = np.clip((yy - horizon) / (H - horizon + 1e-3), 0, 1)
    light = 0.35 + 0.65 * np.clip(1 - np.abs(xx / W - 0.5 - 0.3 * math.sin(f * 0.9)) * 1.6, 0, 1)
    floor = (np.array([40, 70, 35])[None, None, :] * (0.4 + 0.9 * depth[:, :, None]) * light[:, :, None])
    img = np.where(below[:, :, None], floor, img)
    # A rotating, Gouraud-shaded shape in front: a big lit sphere-like disc.
    cx = W * 0.5 + 60 * math.sin(f * 0.8)
    cy = H * 0.45 + 15 * math.cos(f * 1.1)
    r = 55
    dx, dy = (xx - cx) / r, (yy - cy) / r
    d2 = dx * dx + dy * dy
    inside = d2 < 1
    lx, ly = math.cos(f * 1.3), math.sin(f * 1.3)
    nz = np.sqrt(np.clip(1 - d2, 0, 1))
    shade = np.clip(0.15 + 0.85 * (dx * lx * 0.7 + dy * ly * 0.7 + nz * 0.7), 0, 1)
    ball = np.array([210, 60, 60])[None, None, :] * shade[:, :, None]
    img = np.where(inside[:, :, None], ball, img)
    return img


def to5(img, dither):
    v = img + (DMAP if dither else 0)
    v = np.clip(v, 0, 255).astype(np.uint8) >> 3
    return (v << 3) | (v >> 2)  # 5 bits widened back to 8, as an emulator shows it


def main(out):
    for mode in ("dither", "banded", "smooth"):
        d = os.path.join(out, f"psx-synth-{mode}")
        os.makedirs(d, exist_ok=True)
        for t in range(FRAMES):
            img = scene(t)
            if mode == "smooth":
                px = np.clip(np.rint(img), 0, 255).astype(np.uint8)
            else:
                px = to5(img, mode == "dither")
            rgba = np.dstack([px, np.full((H, W), 255, np.uint8)])
            Image.fromarray(rgba, "RGBA").save(os.path.join(d, f"frame_{t:06d}.png"))


if __name__ == "__main__":
    main(sys.argv[1])
