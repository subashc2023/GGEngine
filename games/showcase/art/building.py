# SPDX-License-Identifier: GPL-3.0-or-later
"""The building scene's furniture and buildings, as models in `building.art`'s order, a cell each.

Cells 0 to 2 are the buildings as made. Cells 3 to 11 are the same three turned clockwise, seen
from above, for a player who turns one before placing it.

| Cell | Model | Tiles across × back | What |
|---|---|---|---|
| 0 | `bed` | 1 × 2 | A bed, its pillow at the back |
| 1 | `furnace` | 2 × 2 | A stone furnace, its firebox glowing in front, its chimney at the back |
| 2 | `storehouse` | 3 × 3 | Plank walls, a door in front, a shingled roof ridged along x |
| 3 | `bed_1` | 2 × 1 | Turned a quarter: pillow at the right |
| 4 | `furnace_1` | 2 × 2 | Turned a quarter: firebox to the left, chimney at the right |
| 5 | `storehouse_1` | 3 × 3 | Turned a quarter: door to the left, ridge along y |
| 6 | `bed_2` | 1 × 2 | Turned a half: pillow in front |
| 7 | `furnace_2` | 2 × 2 | Turned a half: firebox to the back, chimney in front |
| 8 | `storehouse_2` | 3 × 3 | Turned a half: door to the back |
| 9 | `bed_3` | 2 × 1 | Turned three quarters: pillow at the left |
| 10 | `furnace_3` | 2 × 2 | Turned three quarters: firebox to the right, chimney at the left |
| 11 | `storehouse_3` | 3 × 3 | Turned three quarters: door to the right, ridge along y |

Each model's origin is the middle of its front-left tile, the one of least x and y, on the ground.
It reaches +X across its columns and +Y back over its rows. A model as made faces -Y. A turned one
is the model as made turned about its origin, then moved to put its new front-left tile's middle
there: by (0, C - 1) metres turned a quarter, (C - 1, R - 1) a half and (R - 1, 0) three quarters,
for C columns and R rows as made. Turned an odd number of quarters, it has R columns and C rows.

The bake frames cells round that origin, and draws a sprite's row 0 turned a quarter
counter-clockwise, to face +X. So each model is exported turned a quarter clockwise more, and its
sprite shows it turned as the table says: as made, its front faces down the screen.
"""

import math
import os

import bmesh
import bpy
from mathutils import Matrix, Vector

out = os.path.join(args["assets"], "art", ".building")
gg.empty()
models = []


def save(parts, stem):
    """Exports the objects `parts`, turned a quarter clockwise for the bake, as `stem.glb`."""
    turned = [gg.turned(part, 1, f"{part.name}_turned") for part in parts]
    models.append(gg.export_glb(turned, os.path.join(out, f"{stem}.glb")))


def plain(name, color, roughness=0.8, metallic=0.0):
    """A material of one color, linear RGB."""
    material = bpy.data.materials.new(name)
    material.use_nodes = True
    surface = next(
        n for n in material.node_tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled"
    )
    surface.inputs["Base Color"].default_value = (*color, 1.0)
    surface.inputs["Roughness"].default_value = roughness
    surface.inputs["Metallic"].default_value = metallic
    return material


def cloth(name, color, seed=0):
    """Cloth: soft folds from noise stretched along x, a little lighter on their crests."""
    material = bpy.data.materials.new(name)
    material.use_nodes = True
    tree = material.node_tree
    surface = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    coords = tree.nodes.new("ShaderNodeTexCoord")
    stretch = tree.nodes.new("ShaderNodeVectorMath")
    stretch.operation = "MULTIPLY"
    tree.links.new(coords.outputs["Object"], stretch.inputs[0])
    stretch.inputs[1].default_value = (0.35, 1.0, 1.0)
    shift = tree.nodes.new("ShaderNodeVectorMath")
    shift.operation = "ADD"
    tree.links.new(stretch.outputs["Vector"], shift.inputs[0])
    shift.inputs[1].default_value = (seed * 13.37, seed * 7.71, seed * 3.19)
    folds = tree.nodes.new("ShaderNodeTexNoise")
    tree.links.new(shift.outputs["Vector"], folds.inputs["Vector"])
    folds.inputs["Scale"].default_value = 6.0
    folds.inputs["Detail"].default_value = 2.0
    shade = tree.nodes.new("ShaderNodeValToRGB")
    shade.color_ramp.elements[0].position = 0.3
    shade.color_ramp.elements[0].color = (*(c * 0.8 for c in color), 1.0)
    shade.color_ramp.elements[1].position = 0.7
    shade.color_ramp.elements[1].color = (*color, 1.0)
    tree.links.new(folds.outputs["Fac"], shade.inputs["Fac"])
    tree.links.new(shade.outputs["Color"], surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = 0.95
    bump = tree.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = 0.5
    bump.inputs["Distance"].default_value = 0.02
    tree.links.new(folds.outputs["Fac"], bump.inputs["Height"])
    tree.links.new(bump.outputs["Normal"], surface.inputs["Normal"])
    return material


def mirrored(material):
    """`material` reading its object's coordinates with y turned over, in place: shingles laid by
    `gg.materials.ground` run down -Y, and a roof's back slope runs down +Y."""
    tree = material.node_tree
    for coords in [n for n in tree.nodes if n.bl_idname == "ShaderNodeTexCoord"]:
        flip = tree.nodes.new("ShaderNodeVectorMath")
        flip.operation = "MULTIPLY"
        flip.inputs[1].default_value = (1.0, -1.0, 1.0)
        for link in list(coords.outputs["Object"].links):
            tree.links.new(flip.outputs["Vector"], link.to_socket)
        tree.links.new(coords.outputs["Object"], flip.inputs[0])
    return material


def box(least, most, slot=0):
    """An axis-aligned box from `least` to `most`, of material `slot`: a part for `solid`."""
    middle = [(a + b) / 2.0 for a, b in zip(least, most)]
    scale = [b - a for a, b in zip(least, most)]
    return Matrix.Translation(middle) @ Matrix.Diagonal((*scale, 1.0)), slot, None


def solid(name, parts, materials, size, prisms=()):
    """One object of `parts`, merged into one surface, unwrapped and baked at `size`.

    A part is `(matrix, slot, top)`: a unit cube moved by `matrix`, its faces of material `slot`,
    except those facing within 45° of the direction `top`, if given, which take slot `top[1]`.
    `prisms` are `(points, x0, x1, slot)`: a polygon in y and z, `points`, run along x.
    """
    mesh = bpy.data.meshes.new(name)
    ob = bpy.data.objects.new(name, mesh)
    for material in materials:
        mesh.materials.append(material)
    bm = bmesh.new()
    try:
        for matrix, slot, top in parts:
            made = bmesh.ops.create_cube(bm, size=1.0, matrix=matrix)
            faces = {face for vert in made["verts"] for face in vert.link_faces}
            for face in faces:
                face.normal_update()
                face.material_index = slot
                if top is not None and face.normal.dot(top[0]) > math.cos(math.pi / 4.0):
                    face.material_index = top[1]
        for points, x0, x1, slot in prisms:
            near = [bm.verts.new((x0, y, z)) for y, z in points]
            far = [bm.verts.new((x1, y, z)) for y, z in points]
            faces = [bm.faces.new(list(reversed(near))), bm.faces.new(far)]
            for k in range(len(points)):
                j = (k + 1) % len(points)
                faces.append(bm.faces.new((near[k], near[j], far[j], far[k])))
            for face in faces:
                face.material_index = slot
        bmesh.ops.recalc_face_normals(bm, faces=bm.faces[:])
        # Corners meant to meet can miss by a rounding error, which the exact union keeps as
        # twin vertices and slivers of no area: snapped to a tenth of a millimetre, they meet.
        for vert in bm.verts:
            vert.co = [round(c, 4) for c in vert.co]
        bm.to_mesh(mesh)
    finally:
        bm.free()
    gg.kit._merge(ob)
    gg.unwrap(ob, size=size)
    gg.bake(ob, name, size=size, ao=True, samples=16)
    return ob


# Cell 0: a bed, a tile across and two back, centred on x = 0 and y = 0.5.
bed_wood = gg.materials.boards(
    "bed_wood", (0.13, 0.065, 0.028), width=0.1, length=2.0, along="Y", across="Z", seed=21
)
blanket = cloth("bed_blanket", (0.42, 0.5, 0.6), seed=22)
linen = cloth("bed_linen", (0.72, 0.7, 0.64), seed=23)
WOOD, BLANKET, LINEN = 0, 1, 2
bed_parts = [
    # Legs, the back two posts of the headboard.
    *[box((x, -0.44, 0.0), (x + 0.08, -0.36, 0.36)) for x in (-0.44, 0.36)],
    *[box((x, 1.36, 0.0), (x + 0.08, 1.44, 0.58)) for x in (-0.44, 0.36)],
    # Rails, headboard and footboard.
    *[box((x, -0.36, 0.1), (x + 0.06, 1.36, 0.28)) for x in (-0.43, 0.37)],
    box((-0.36, 1.37, 0.1), (0.36, 1.43, 0.52)),
    box((-0.36, -0.43, 0.1), (0.36, -0.37, 0.32)),
    # The mattress in linen, the blanket over its front, the sheet turned down over the blanket's
    # top edge, and the pillow.
    box((-0.37, -0.37, 0.2), (0.37, 1.37, 0.34), LINEN),
    box((-0.41, -0.39, 0.24), (0.41, 0.98, 0.38), BLANKET),
    box((-0.415, 0.9, 0.25), (0.415, 1.0, 0.39), LINEN),
    box((-0.28, 1.06, 0.34), (0.28, 1.33, 0.45), LINEN),
]
bed = solid("bed", bed_parts, [bed_wood, blanket, linen], 256)
save([bed], "bed")


def gradient(name, stops, rows=32):
    """An image 4 pixels across whose color runs up its rows through `stops`, `(v, color)` in
    linear RGB, sRGB-encoded and packed."""
    image = bpy.data.images.new(name, 4, rows, alpha=False)
    image.colorspace_settings.name = "sRGB"
    pixels = []
    for row in range(rows):
        v = (row + 0.5) / rows
        for (v0, c0), (v1, c1) in zip(stops, stops[1:]):
            if v <= v1 or (v1, c1) == stops[-1]:
                t = min(1.0, max(0.0, (v - v0) / (v1 - v0)))
                color = [a + (b - a) * t for a, b in zip(c0, c1)]
                break
        encoded = [c * 12.92 if c <= 0.0031308 else 1.055 * c ** (1 / 2.4) - 0.055 for c in color]
        pixels.extend([*encoded, 1.0] * 4)
    image.pixels.foreach_set(pixels)
    image.update()
    image.pack()
    return image


def fire(name, quads, strength=6.0):
    """Quads that glow: `quads` as four corners and the v of their first and last two, read up a
    gradient from embers' yellow at v = 0 to a dull red at v = 1, emitted at `strength`."""
    image = gradient(
        f"{name}_glow",
        [(0.0, (1.0, 0.55, 0.12)), (0.4, (0.9, 0.22, 0.02)), (1.0, (0.25, 0.03, 0.0))],
    )
    material = bpy.data.materials.new(name)
    material.use_nodes = True
    tree = material.node_tree
    surface = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    texture = tree.nodes.new("ShaderNodeTexImage")
    texture.image = image
    tree.links.new(texture.outputs["Color"], surface.inputs["Base Color"])
    tree.links.new(texture.outputs["Color"], surface.inputs["Emission Color"])
    surface.inputs["Emission Strength"].default_value = strength
    surface.inputs["Roughness"].default_value = 1.0
    mesh = bpy.data.meshes.new(name)
    ob = bpy.data.objects.new(name, mesh)
    mesh.materials.append(material)
    bm = bmesh.new()
    try:
        uv = bm.loops.layers.uv.new("UVMap")
        for corners, (low, high) in quads:
            face = bm.faces.new([bm.verts.new(c) for c in corners])
            for loop, (u, v) in zip(face.loops, [(0, low), (1, low), (1, high), (0, high)]):
                loop[uv].uv = (u, v)
        bm.to_mesh(mesh)
    finally:
        bm.free()
    return ob


# Cell 1: a furnace, two tiles across and two back, centred on x = 0.5 and y = 0.5.
furnace_stone = gg.materials.stone("furnace_stone", color=(0.24, 0.21, 0.18), seed=31)
footing = gg.materials.stone("furnace_footing", color=(0.12, 0.11, 0.1), seed=32)
iron = plain("furnace_iron", (0.035, 0.033, 0.035), roughness=0.5, metallic=1.0)
STONE, FOOTING, IRON = 0, 1, 2
# The firebox: an opening in the front, FRONT, from X0 to X1 and Z0 to Z1, its back at BACK.
X0, X1, Z0, Z1, FRONT, BACK = 0.15, 0.85, 0.24, 0.7, -0.35, -0.08
furnace_parts = [
    box((-0.44, -0.44, 0.0), (1.44, 1.3, 0.12), FOOTING),
    # The body round the firebox: behind it, beside it, under and over it.
    box((-0.35, BACK, 0.12), (1.35, 1.2, 1.0)),
    box((-0.35, FRONT, 0.12), (X0, BACK, 1.0)),
    box((X1, FRONT, 0.12), (1.35, BACK, 1.0)),
    box((X0, FRONT, 0.12), (X1, BACK, Z0)),
    box((X0, FRONT, Z1), (X1, BACK, 1.0)),
    # An iron lintel over the mouth, the cap, and the chimney with a lip round its top.
    box((X0 - 0.06, FRONT - 0.03, Z1), (X1 + 0.06, FRONT + 0.02, Z1 + 0.09), IRON),
    box((-0.27, -0.27, 1.0), (1.27, 1.12, 1.2)),
    box((0.3, 0.7, 1.2), (0.7, 1.1, 2.1)),
    box((0.25, 0.65, 2.05), (0.75, 0.72, 2.2)),
    box((0.25, 1.08, 2.05), (0.75, 1.15, 2.2)),
    box((0.25, 0.72, 2.05), (0.32, 1.08, 2.2)),
    box((0.68, 0.72, 2.05), (0.75, 1.08, 2.2)),
]
furnace = solid("furnace", furnace_parts, [furnace_stone, footing, iron], 512)
# Embers on the firebox's floor and the fire's glow up its back, a hair in front of the stone.
glow = fire(
    "furnace_fire",
    [
        (((X0, FRONT + 0.02, Z0 + 0.002), (X1, FRONT + 0.02, Z0 + 0.002),
          (X1, BACK - 0.002, Z0 + 0.002), (X0, BACK - 0.002, Z0 + 0.002)), (0.0, 0.3)),
        (((X0, BACK - 0.002, Z0 + 0.002), (X1, BACK - 0.002, Z0 + 0.002),
          (X1, BACK - 0.002, Z1), (X0, BACK - 0.002, Z1)), (0.3, 1.0)),
    ],
)
save([furnace, glow], "furnace")

# Cell 2: a storehouse, three tiles across and three back, centred on x = 1 and y = 1.
siding = gg.materials.boards(
    "store_siding", (0.17, 0.09, 0.04), width=0.16, length=2.0, along="X", across="Z", seed=41
)
door_wood = gg.materials.boards(
    "store_door", (0.11, 0.055, 0.024), width=0.2, length=8.0, along="Z", across="X", repeat=4,
    seed=42,
)
trim = gg.materials.wood("store_trim", color=(0.06, 0.03, 0.012), seed=43)
base = gg.materials.stone("store_base", color=(0.22, 0.21, 0.19), seed=44)
front_roof = gg.materials.ground("store_roof_front", "roof", seed=45)
back_roof = mirrored(gg.materials.ground("store_roof_back", "roof", seed=45))
glass = plain("store_glass", (0.02, 0.03, 0.04), roughness=0.15)
SIDING, DOOR, TRIM, BASE, FRONT_ROOF, BACK_ROOF, GLASS = range(7)
# Walls from x W0 to W1 and y D0 to D1, up to EAVES; the ridge along x at y = 1 and RIDGE high.
W0, W1, D0, D1, FLOOR, EAVES, RIDGE = -0.38, 2.38, -0.28, 2.28, 0.15, 1.45, 2.55
OVER, THICK = 0.2, 0.08
run, rise = (D1 - D0) / 2.0, RIDGE - EAVES
pitch = math.atan2(rise, run)
slope = math.hypot(run, rise) + OVER


def roof_slab(sign, slot):
    """One slope of the roof: a slab from the ridge down past the wall by OVER, toward -Y for
    `sign` -1 and +Y for +1, shingled on top and trimmed on its edges and underside."""
    turn = Matrix.Rotation(-sign * pitch, 4, "X")
    up = turn.to_3x3() @ Vector((0.0, 0.0, 1.0))
    middle = (1.0, 1.0 + sign * slope / 2.0 * math.cos(pitch), RIDGE - slope / 2.0 * math.sin(pitch))
    matrix = (
        Matrix.Translation(middle)
        @ turn
        @ Matrix.Translation((0.0, 0.0, THICK / 2.0))
        @ Matrix.Diagonal((W1 - W0 + 0.3, slope, THICK, 1.0))
    )
    return matrix, TRIM, (up, slot)


store_parts = [
    # The footing and a step before the door.
    box((W0 - 0.05, D0 - 0.05, 0.0), (W1 + 0.05, D1 + 0.05, FLOOR), BASE),
    box((0.52, D0 - 0.2, 0.0), (1.48, D0 - 0.05, 0.1), BASE),
    # Walls, corner posts and the door in its frame, which stand proud of the front.
    box((W0, D0, FLOOR), (W1, D1, EAVES), SIDING),
    *[
        box((x - 0.06, y - 0.06, FLOOR), (x + 0.06, y + 0.06, EAVES), TRIM)
        for x in (W0, W1) for y in (D0, D1)
    ],
    box((0.6, D0 - 0.03, FLOOR), (1.4, D0, 1.25), DOOR),
    box((0.54, D0 - 0.05, FLOOR), (0.6, D0, 1.31), TRIM),
    box((1.4, D0 - 0.05, FLOOR), (1.46, D0, 1.31), TRIM),
    box((0.54, D0 - 0.05, 1.25), (1.46, D0, 1.31), TRIM),
    box((0.68, D0 - 0.05, 0.38), (1.32, D0 - 0.03, 0.45), TRIM),
    box((0.68, D0 - 0.05, 0.95), (1.32, D0 - 0.03, 1.02), TRIM),
    # A window either side of the door: glass in a frame, a bar across.
    *[
        part
        for x in (0.0, 1.66)
        for part in (
            box((x, D0 - 0.02, 0.62), (x + 0.34, D0, 1.0), GLASS),
            box((x - 0.04, D0 - 0.04, 0.58), (x + 0.38, D0, 0.62), TRIM),
            box((x - 0.04, D0 - 0.04, 1.0), (x + 0.38, D0, 1.04), TRIM),
            box((x - 0.04, D0 - 0.04, 0.62), (x, D0, 1.0), TRIM),
            box((x + 0.34, D0 - 0.04, 0.62), (x + 0.38, D0, 1.0), TRIM),
            box((x + 0.155, D0 - 0.03, 0.62), (x + 0.185, D0, 1.0), TRIM),
        )
    ],
    # The roof's two slopes and a ridge board along their top.
    roof_slab(-1.0, FRONT_ROOF),
    roof_slab(1.0, BACK_ROOF),
    box((W0 - 0.17, 0.93, RIDGE - 0.02), (W1 + 0.17, 1.07, RIDGE + 0.1), TRIM),
]
# The gables: the walls' ends up under the roof, run along x. Their sloped edges stand 3 cm into
# the roof and their foot 1 cm into the walls, so the merge finds no faces merely touching.
SINK = 0.03
gable = (
    [(D0, EAVES - 0.01), (D1, EAVES - 0.01), (D1, EAVES + SINK), (1.0, RIDGE + SINK),
     (D0, EAVES + SINK)],
    W0, W1, SIDING,
)
materials = [siding, door_wood, trim, base, front_roof, back_roof, glass]
store = solid("storehouse", store_parts, materials, 1024, prisms=[gable])
save([store], "storehouse")


def placed(parts, quarters, columns, rows):
    """Copies of `parts` turned `quarters` quarter turns clockwise about the origin, then moved so
    the middle of their new front-left tile is the origin: `columns` and `rows` are as made."""
    shift = [(0, 0), (0, columns - 1), (columns - 1, rows - 1), (rows - 1, 0)][quarters]
    copies = []
    for part in parts:
        copy = gg.turned(part, quarters, f"{part.name}_{quarters}")
        copy.data.transform(Matrix.Translation((*shift, 0.0)))
        copies.append(copy)
    return copies


# Cells 3 to 11: every model turned a quarter, then a half, then three quarters. The copies share
# the baked materials, so turning bakes nothing.
made = [([bed], "bed", 1, 2), ([furnace, glow], "furnace", 2, 2), ([store], "storehouse", 3, 3)]
for quarters in (1, 2, 3):
    for parts, stem, columns, rows in made:
        save(placed(parts, quarters, columns, rows), f"{stem}_{quarters}")

result =[os.path.relpath(path, args["assets"]) for path in models]
