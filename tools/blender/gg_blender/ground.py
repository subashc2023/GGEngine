# SPDX-License-Identifier: GPL-3.0-or-later
"""Ground tile sets: a periodic ground baked on one tile, cut into the dual grid's 16 pieces.

The engine draws ground on the dual grid (gg-engine's `Joins::Dual`): a piece sits on each corner
where four tiles meet and spans from their centres. Its quadrants are those tiles: bit 1 up and
left, 2 up and right, 4 down and left, 8 down and right, up being +Y. Piece `k` covers the
quadrants of `k`'s bits, so pieces 0 to 15 make a set's cells in order. Piece 0 never draws, and
is clear.

A piece's edge is a curve through the quadrants it covers, moved by periodic noise. On a piece's
edge the curve reads only the two quadrants beside that edge, and the noise repeats every tile,
so neighbouring pieces' edges meet whatever pieces they are.
"""

import bmesh
import bpy
import numpy as np

from . import field
from .bake import _image, _material, _pixels, _store, bake

UP_LEFT, UP_RIGHT, DOWN_LEFT, DOWN_RIGHT = 1, 2, 4, 8


def plane(name, material=None):
    """A 1×1 m plane on the ground, centred on the origin, its UV map 0 to 1 across it."""
    mesh = bpy.data.meshes.new(name)
    ob = bpy.data.objects.new(name, mesh)
    _with_uv(mesh, [(-0.5, -0.5), (0.5, -0.5), (0.5, 0.5), (-0.5, 0.5)])
    if material is not None:
        mesh.materials.append(material)
    return ob


def _with_uv(mesh, corners):
    bm = bmesh.new()
    try:
        verts = [bm.verts.new((x, y, 0.0)) for x, y in corners]
        face = bm.faces.new(verts)
        uv = bm.loops.layers.uv.new("UVMap")
        for loop in face.loops:
            x, y, _ = loop.vert.co
            loop[uv].uv = (x + 0.5, y + 0.5)
        bm.to_mesh(mesh)
    finally:
        bm.free()


def tile(material, name, size=256, samples=16):
    """`material`, which should repeat every metre, baked on one tile: `plane` and its bake.

    Returns `(plane, baked)`, `baked` as `gg.bake` gives it. A flat plane has no occlusion of
    its own, so none is baked.
    """
    ob = plane(name, material)
    baked = bake(ob, name, size=size, ao=False, samples=samples)
    return ob, baked


def covered(corners, x, y, noise, edge):
    """Where piece `corners` covers its tile at `x` and `y`, from 0 to 1 across it: a bool array.

    `noise` is a periodic field (`gg.field.fbm`) and `edge` how far it moves the edge, under 0.5:
    0.25 moves it up to an eighth of a tile.
    """
    return coverage(corners, x, y) - 0.5 + edge * field.sample(noise, x, y) > 0.0


def coverage(corners, x, y):
    """Piece `corners`' quadrants blended across it, from 0 to 1: 1 inside its quadrants.

    Weights run between the quadrants' centres and stay flat outside them, so on an edge only the
    two quadrants beside it count.
    """
    right = _smooth(np.clip((np.asarray(x) - 0.25) / 0.5, 0.0, 1.0))
    up = _smooth(np.clip((np.asarray(y) - 0.25) / 0.5, 0.0, 1.0))
    left, down = 1.0 - right, 1.0 - up
    total = np.zeros(np.broadcast(right, up).shape)
    for bit, weight in (
        (UP_LEFT, left * up),
        (UP_RIGHT, right * up),
        (DOWN_LEFT, left * down),
        (DOWN_RIGHT, right * down),
    ):
        if corners & bit:
            total = total + weight
    return total


def dual(material, name, size=128, edge=0.25, seed=0, samples=16):
    """A ground's 16 pieces, `name_00` to `name_15`: `material` baked once, each piece cut from it.

    `material` should repeat every metre (`gg.materials.ground`). Each piece is a 1×1 m plane
    centred on the origin, its color's alpha cut to its quadrants, exported as glTF's MASK. They
    share one ORM and normal image. Returns the 16 objects, in order.
    """
    base, baked = tile(material, f"{name}_tile", size=size, samples=samples)
    pixels = _pixels(baked["color"])
    bpy.data.objects.remove(base)
    centres = (np.arange(size) + 0.5) / size
    x, y = np.meshgrid(centres, centres)
    noise = field.fbm(size, seed=seed, beta=2.0, highest=max(2, size // 16))
    pieces = []
    for corners in range(16):
        inside = covered(corners, x, y, noise, edge) if corners else np.zeros_like(x, dtype=bool)
        color = _image(f"{name}_{corners:02}_color", size, srgb=True, alpha=True)
        cut = pixels.copy()
        cut[:, 3] = inside.ravel().astype(np.float32)
        _store(color, cut)
        piece_material = _material(
            f"{name}_{corners:02}", color, baked["orm"], baked["normal"], alpha=True
        )
        pieces.append(plane(f"{name}_{corners:02}", piece_material))
    return pieces


def _smooth(t):
    return t * t * (3.0 - 2.0 * t)
