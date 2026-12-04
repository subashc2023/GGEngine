# SPDX-License-Identifier: GPL-3.0-or-later
"""Kit pieces for terrain: cliffs as a dual-grid set, ramps up them, and walls and decks that join.

Cliffs are pieces of the dual grid, as grounds are (`gg.dual`, whose module says how a piece's
bits name its quadrants). A cliff piece raises its quadrants' ground by `height` and keeps only
what's raised: its top and the walls down to 0, which stand on the ground drawn below. Walls follow
the same edge as a ground's, so a ground and a cliff of one seed and `edge` cut alike.

Walls and decks are sets of gg-engine's `Joins::Sides`: piece `k` reaches toward the sides of
`k`'s bits, 1 up (+Y), 2 right (+X), 4 down (-Y) and 8 left (-X).
"""

import bmesh
import bpy
import numpy as np
from mathutils import Matrix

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


def turned(ob, quarters, name):
    """A copy of `ob` turned `quarters` quarter turns clockwise seen from above, its mesh its own.

    Its materials are `ob`'s, so a baked model turns without a bake: up to right is one quarter.
    """
    copy = ob.copy()
    copy.data = ob.data.copy()
    copy.name = name
    copy.data.transform(Matrix.Rotation(-quarters * np.pi / 2.0, 4, "Z"))
    return copy


UP, RIGHT, DOWN, LEFT = 1, 2, 4, 8
# Each side's bit and the direction it reaches, +Y up.
SIDES = ((UP, (0.0, 1.0)), (RIGHT, (1.0, 0.0)), (DOWN, (0.0, -1.0)), (LEFT, (-1.0, 0.0)))


def walls(name, stone, height=0.8, thick=0.35, size=64, samples=16):
    """A wall's 16 pieces, `name_00` to `name_15`: a post `thick` metres square, `height` tall,
    with an arm to each side of its bits.

    Piece 0 is the post alone. Each is baked at `size` with occlusion. Returns the 16 objects.
    """
    half = thick / 2.0
    pieces = []
    for sides in range(16):
        boxes = [((-half, -half, 0.0), (half, half, height))]
        for bit, (x, y) in SIDES:
            if sides & bit:
                boxes.append(_arm(x, y, half, 0.5, (-half, half), (0.0, height)))
        pieces.append(_baked(f"{name}_{sides:02}", boxes, [stone], size, samples))
    return pieces


def deck(name, wood, height=0.2, thick=0.08, rail=0.45, size=64, samples=16):
    """A bridge deck's 16 pieces, `name_00` to `name_15`: planks a tile square, their top `height`
    over the ground, with a rail along each side that faces open water.

    A side gets a rail when neither it nor the side across from it joins, so a deck's ends stay
    open where they meet the land. Each is baked at `size` with occlusion. Returns the 16
    objects.
    """
    post, top = 0.05, height + rail
    pieces = []
    for sides in range(16):
        boxes = [((-0.5, -0.5, height - thick), (0.5, 0.5, height))]
        for (bit, (x, y)), (across, _) in zip(SIDES, SIDES[2:] + SIDES[:2]):
            if sides & (bit | across):
                continue
            # A post at each end of the side and a bar along it.
            edge = 0.5 - post
            for along in (-edge, edge):
                at = (x * edge + y * along, y * edge - x * along)
                boxes.append(_post(at, post, height, top))
            boxes.append(_arm(x, y, edge, 0.5, (-0.5, 0.5), (top - post, top)))
        pieces.append(_baked(f"{name}_{sides:02}", boxes, [wood], size, samples))
    return pieces


def _arm(x, y, near, far, across, up):
    """A box reaching from `near` to `far` toward side `(x, y)`, `across` it, between `up`."""
    if x:
        low, high = sorted((x * near, x * far))
        return ((low, across[0], up[0]), (high, across[1], up[1]))
    low, high = sorted((y * near, y * far))
    return ((across[0], low, up[0]), (across[1], high, up[1]))


def _post(at, half, low, high):
    return ((at[0] - half, at[1] - half, low), (at[0] + half, at[1] + half, high))


def _baked(name, boxes, materials, size, samples):
    """An object of axis-aligned `boxes`, each `(least, most)`, unwrapped and baked."""
    mesh = bpy.data.meshes.new(name)
    ob = bpy.data.objects.new(name, mesh)
    for material in materials:
        mesh.materials.append(material)
    bm = bmesh.new()
    try:
        for least, most in boxes:
            middle = [(a + b) / 2.0 for a, b in zip(least, most)]
            scale = [b - a for a, b in zip(least, most)]
            matrix = Matrix.Translation(middle) @ Matrix.Diagonal((*scale, 1.0))
            bmesh.ops.create_cube(bm, size=1.0, matrix=matrix)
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
