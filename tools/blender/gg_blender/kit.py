# SPDX-License-Identifier: GPL-3.0-or-later
"""Kit pieces for terrain: cliffs as a dual-grid set, and ramps up them.

Cliffs are pieces of the dual grid, as grounds are (`gg.dual`, whose module says how a piece's
bits name its quadrants). A cliff piece raises its quadrants' ground by `height` and keeps only
what's raised: its top and the walls down to 0, which stand on the ground drawn below. Walls follow
the same edge as a ground's, so a ground and a cliff of one seed and `edge` cut alike.
"""

import bmesh
import bpy
import numpy as np

from . import field
from .bake import _image, _material, _store, bake
from .ground import coverage, plane
from .scene import unwrap

TOP, SIDE = 0, 1


def cliffs(name, top, side, height=1.0, edge=0.25, grid=64, seed=0, size=128, samples=16):
    """A cliff's 16 pieces, `name_00` to `name_15`, each raising its quadrants by `height` metres.

    `top` is the material of what's raised, `side` its walls' (`gg.materials.ground` and
    `gg.materials.stone`, each with `period=1` so pieces meet). The raised ground is a height
    field of `grid` steps a side, its walls a step wide: at 64 steps and 64 pixels a metre, walls
    are a pixel across. Each piece is baked at `size`, without occlusion, which neighbours would
    change. Piece 0 is clear. Returns the 16 objects, in order.
    """
    steps = np.arange(grid + 1) / grid
    x, y = np.meshgrid(steps, steps)
    noise = field.fbm(grid, seed=seed, beta=2.0, highest=max(2, grid // 16))
    jitter = edge * field.sample(noise, x, y)
    pieces = [blank(f"{name}_00")]
    for corners in range(1, 16):
        raised = coverage(corners, x, y) - 0.5 + jitter > 0.0
        ob = _field(f"{name}_{corners:02}", steps, np.where(raised, height, 0.0), top, side)
        unwrap(ob, size=size)
        bake(ob, f"{name}_{corners:02}", size=size, ao=False, samples=samples)
        pieces.append(ob)
    return pieces


def ramp(name, top, side, height=1.0, size=128, samples=16):
    """A ramp across one tile, rising `height` metres from its front to its back, +Y.

    It's a wedge: `top` on its slope, `side` on its sides and back. Baked in four directions, it
    climbs a cliff on any side. Returns the object, baked at `size` with occlusion.
    """
    mesh = bpy.data.meshes.new(name)
    ob = bpy.data.objects.new(name, mesh)
    mesh.materials.append(top)
    mesh.materials.append(side)
    bm = bmesh.new()
    try:
        fl, fr = bm.verts.new((-0.5, -0.5, 0.0)), bm.verts.new((0.5, -0.5, 0.0))
        bl, br = bm.verts.new((-0.5, 0.5, height)), bm.verts.new((0.5, 0.5, height))
        bbl, bbr = bm.verts.new((-0.5, 0.5, 0.0)), bm.verts.new((0.5, 0.5, 0.0))
        for verts, slot in (
            ((fl, fr, br, bl), TOP),
            ((fl, bl, bbl), SIDE),
            ((fr, bbr, br), SIDE),
            ((bbl, bl, br, bbr), SIDE),
        ):
            bm.faces.new(verts).material_index = slot
        bmesh.ops.triangulate(bm, faces=bm.faces[:])
        bm.to_mesh(mesh)
    finally:
        bm.free()
    unwrap(ob, size=size)
    bake(ob, name, size=size, ao=True, samples=samples)
    return ob


def blank(name):
    """A clear piece: a plane whose every texel is transparent, for a set's piece 0."""
    color = _image(f"{name}_color", 4, srgb=True, alpha=True)
    _store(color, np.zeros((16, 4), dtype=np.float32))
    orm = _image(f"{name}_orm", 4, srgb=False)
    _store(orm, np.tile(np.float32([1.0, 1.0, 0.0, 1.0]), (16, 1)))
    return plane(name, _material(name, color, orm, None, alpha=True))


def _field(name, steps, heights, top, side):
    """A height field over one tile, `heights[row, column]` at `steps`, its unraised faces cut.

    Faces turned up are `top`, the rest `side`. Flat runs merge, then all is triangulated, so
    tangents exist.
    """
    mesh = bpy.data.meshes.new(name)
    ob = bpy.data.objects.new(name, mesh)
    mesh.materials.append(top)
    mesh.materials.append(side)
    n = len(steps)
    bm = bmesh.new()
    try:
        verts = [
            [bm.verts.new((steps[i] - 0.5, steps[j] - 0.5, heights[j, i])) for i in range(n)]
            for j in range(n)
        ]
        for j in range(n - 1):
            for i in range(n - 1):
                quad = (verts[j][i], verts[j][i + 1], verts[j + 1][i + 1], verts[j + 1][i])
                if max(v.co.z for v in quad) > 0.0:
                    bm.faces.new(quad)
        bmesh.ops.triangulate(bm, faces=bm.faces[:], quad_method="FIXED")
        loose = [v for v in bm.verts if not v.link_faces]
        bmesh.ops.delete(bm, geom=loose, context="VERTS")
        flat = [f for f in bm.faces if all(v.co.z == f.verts[0].co.z for v in f.verts)]
        # Below about 0.01 radians, dissolve_limit merges nothing, even faces exactly flat. What it
        # merges depends on its inputs' order, so they go in the mesh's order: a set's follows
        # memory addresses, which differ from run to run.
        bmesh.ops.dissolve_limit(
            bm,
            angle_limit=0.01,
            verts=list(dict.fromkeys(v for f in flat for v in f.verts)),
            edges=list(dict.fromkeys(e for f in flat for e in f.edges)),
        )
        bmesh.ops.triangulate(bm, faces=bm.faces[:], quad_method="FIXED", ngon_method="BEAUTY")
        for face in bm.faces:
            face.material_index = TOP if face.normal.z > 0.7 else SIDE
        bm.to_mesh(mesh)
    finally:
        bm.free()
    return ob
