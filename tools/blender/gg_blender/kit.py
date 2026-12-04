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


def deck(name, wood, trim=None, height=0.5, thick=0.08, rail=0.4, size=64, samples=16):
    """A bridge deck's 16 pieces, `name_00` to `name_15`: planks a tile square that slope up from
    the bridge's ends to a run `height` metres over the ground, with a rail along each side that
    faces open water. Their 16 fronts, `name_front_00` to `name_front_15`, hold what of the rails
    stands in front of the tile's middle row, -Y.

    - A piece joined on one side only is an end. It slopes from `thick` at its open side to
      `height` at the side it joins, so a bridge climbs from the land and comes down to it.
    - A piece joined on two sides or more is the run, `height` up. Two or more ends in a row
      peak between them.
    - A piece joined on none lies `thick` over the ground.
    - A side gets a rail when neither it nor the side across from it joins, so ends stay open.
      A pier holds up the middle of each railed side where the planks are off the ground.

    A front draws over what crosses the deck, which stands on the tile's middle row: a rail in
    front of a walker hides its lower half, and one behind it doesn't. A front with no rail is
    clear. Each piece is baked whole, then split, so the rails keep the planks' occlusion.

    Rails and piers are of `trim`, else of `wood`: a darker trim keeps the rail in front from
    melting into the planks behind it. Each is baked at `size` with occlusion. Returns the 16
    pieces and the 16 fronts, as two lists.
    """
    post, pier = 0.05, 0.06
    materials, slot = ([wood, trim], 1) if trim else ([wood], 0)
    pieces, fronts = [], []
    for sides in range(16):
        joins = [(x, y) for bit, (x, y) in SIDES if sides & bit]
        # An end climbs `height - thick` toward the side it joins; the rest lie flat.
        climb = (*joins[0], height - thick) if len(joins) == 1 else (0, 0, 0.0)
        low = height if len(joins) > 1 else thick

        def lift(x, y):
            return climb[2] * (climb[0] * x + climb[1] * y + 0.5)

        # Sheared up toward the joined side, a box's vertical edges stay vertical.
        shear = Matrix.Identity(4)
        shear[2][0], shear[2][1], shear[2][3] = climb[0] * climb[2], climb[1] * climb[2], climb[2] / 2
        boxes = [((-0.5, -0.5, low - thick), (0.5, 0.5, low))]
        piers = []
        for (bit, (x, y)), (across, _) in zip(SIDES, SIDES[2:] + SIDES[:2]):
            if sides & (bit | across):
                continue
            # A post at each end of the side and a bar along it.
            edge = 0.5 - post
            for along in (-edge, edge):
                at = (x * edge + y * along, y * edge - x * along)
                boxes.append((*_post(at, post, low, low + rail), slot))
            # A bar along Y splits at the middle row, so its front half can draw in front.
            for across in [(-0.5, 0.0), (0.0, 0.5)] if x else [(-0.5, 0.5)]:
                bar = _arm(x, y, edge, 0.5, across, (low + rail - post, low + rail))
                boxes.append((*bar, slot))
            at = (x * (0.5 - pier), y * (0.5 - pier))
            under = low - thick + lift(*at)
            if under > 0.1:
                piers.append((*_post(at, pier, 0.0, under), slot))
        piece = _baked(f"{name}_{sides:02}", boxes, materials, size, samples, shear, piers)

        def in_front(at):
            """Whether a face centred `at` is a rail's, in front of the middle row."""
            return at.y < -1e-4 and at.z > low + lift(at.x, at.y) + 1e-4

        front = _split(piece, in_front, f"{name}_front_{sides:02}")
        pieces.append(piece)
        fronts.append(front or blank(f"{name}_front_{sides:02}"))
    return pieces, fronts


def _split(ob, taken, name):
    """Moves the faces of `ob` whose centres `taken` holds to a copy named `name`, sharing its
    materials and UVs, and returns the copy; None when `taken` holds for no face.
    """
    taking = [taken(polygon.center) for polygon in ob.data.polygons]
    if not any(taking):
        return None
    copy = ob.copy()
    copy.data = ob.data.copy()
    copy.name = name
    for target, keeps in ((ob, False), (copy, True)):
        bm = bmesh.new()
        try:
            bm.from_mesh(target.data)
            bm.faces.ensure_lookup_table()
            gone = [face for face, took in zip(bm.faces, taking) if took != keeps]
            bmesh.ops.delete(bm, geom=gone, context="FACES")
            bm.to_mesh(target.data)
        finally:
            bm.free()
    return copy


def _arm(x, y, near, far, across, up):
    """A box reaching from `near` to `far` toward side `(x, y)`, `across` it, between `up`."""
    if x:
        low, high = sorted((x * near, x * far))
        return ((low, across[0], up[0]), (high, across[1], up[1]))
    low, high = sorted((y * near, y * far))
    return ((across[0], low, up[0]), (across[1], high, up[1]))


def _post(at, half, low, high):
    return ((at[0] - half, at[1] - half, low), (at[0] + half, at[1] + half, high))


def _baked(name, boxes, materials, size, samples, shear=None, upright=()):
    """An object of axis-aligned `boxes`, each `(least, most)` or `(least, most, slot)` for a
    material's slot other than 0, unwrapped and baked.

    `shear`, a matrix, applies to `boxes` only; `upright` boxes stand as they are.
    """
    mesh = bpy.data.meshes.new(name)
    ob = bpy.data.objects.new(name, mesh)
    for material in materials:
        mesh.materials.append(material)
    bm = bmesh.new()
    try:
        shear = shear or Matrix.Identity(4)
        for box, sheared in [(box, True) for box in boxes] + [(box, False) for box in upright]:
            least, most, slot = (*box, 0) if len(box) == 2 else box
            middle = [(a + b) / 2.0 for a, b in zip(least, most)]
            scale = [b - a for a, b in zip(least, most)]
            matrix = Matrix.Translation(middle) @ Matrix.Diagonal((*scale, 1.0))
            if sheared:
                matrix = shear @ matrix
            made = bmesh.ops.create_cube(bm, size=1.0, matrix=matrix)
            for face in {face for vert in made["verts"] for face in vert.link_faces}:
                face.material_index = slot
        bm.to_mesh(mesh)
    finally:
        bm.free()
    _merge(ob)
    unwrap(ob, size=size)
    bake(ob, name, size=size, ao=True, samples=samples)
    return ob


def _merge(ob):
    """Makes `ob`'s overlapping boxes one surface, triangulated, by Blender's exact Boolean.

    Faces inside another box, or flush against one, go. Occlusion's rays from such a face hit its
    twin at once, so the CPU bakes it black, and its texels bleed into faces beside it.
    """
    scene = bpy.context.scene
    scene.collection.objects.link(ob)
    try:
        merge = ob.modifiers.new("merge", "BOOLEAN")
        merge.operation = "UNION"
        merge.operand_type = "COLLECTION"
        merge.solver = "EXACT"
        merge.use_self = True
        bpy.context.view_layer.update()
        evaluated = ob.evaluated_get(bpy.context.evaluated_depsgraph_get())
        merged = bpy.data.meshes.new_from_object(evaluated)
        ob.modifiers.remove(merge)
    finally:
        scene.collection.objects.unlink(ob)
    old, ob.data = ob.data, merged
    bpy.data.meshes.remove(old)
    bm = bmesh.new()
    try:
        bm.from_mesh(merged)
        # The union cuts faces where boxes met; flat pieces of one material join again, except
        # across the middle row, y = 0, where a deck splits.
        def on_middle(vert):
            return abs(vert.co.y) < 1e-4

        verts = [v for v in bm.verts if not on_middle(v)]
        edges = [e for e in bm.edges if not all(on_middle(v) for v in e.verts)]
        bmesh.ops.dissolve_limit(
            bm, angle_limit=0.02, verts=verts, edges=edges, delimit={"MATERIAL"}
        )
        bmesh.ops.triangulate(bm, faces=bm.faces[:])
        bm.to_mesh(merged)
    finally:
        bm.free()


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
