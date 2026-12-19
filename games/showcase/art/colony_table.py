# SPDX-License-Identifier: GPL-3.0-or-later
"""The colony scene's dining table, baked in `colony_table.art` round its pivot.

A heavy oak plank trestle table (2.8 x 0.9 x 0.78 m, centered at the origin) set with a linen
runner, four glazed stoneware plates, a central steaming stew pot with ladle, crusty artisan bread
loaf on a cutting board, cheddar cheese wheel, fruit bowl and four brass-banded wooden mugs.

Baked under `Frame::Pivot` with `directions: Some(1)`, so parts are turned one quarter clockwise
(`gg.turned(part, 1, ...)`) before export to face `-Y` (down the screen) as modeled.
"""

import math
import os

import bmesh
import bpy
from mathutils import Matrix, Vector

out = os.path.join(args["assets"], "art", ".colony_table")
gg.empty()
models = []


def save(parts, stem):
    turned = [gg.turned(part, 1, f"{part.name}_turned") for part in parts]
    models.append(gg.export_glb(turned, os.path.join(out, f"{stem}.glb")))


def plain(name, color, roughness=0.5, metallic=0.0):
    material = bpy.data.materials.new(name)
    material.use_nodes = True
    surface = next(n for n in material.node_tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    surface.inputs["Base Color"].default_value = (*color, 1.0)
    surface.inputs["Roughness"].default_value = roughness
    surface.inputs["Metallic"].default_value = metallic
    return material


def runner_mat(name):
    """Natural oatmeal linen table runner with subtle woven bump and burgundy edge stripes."""
    material = bpy.data.materials.new(name)
    material.use_nodes = True
    tree = material.node_tree
    surface = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    coords = tree.nodes.new("ShaderNodeTexCoord")
    sep = tree.nodes.new("ShaderNodeSeparateXYZ")
    tree.links.new(coords.outputs["Object"], sep.inputs["Vector"])
    abs_y = tree.nodes.new("ShaderNodeMath")
    abs_y.operation = "ABSOLUTE"
    tree.links.new(sep.outputs["Y"], abs_y.inputs[0])
    # Burgundy border stripe at |y| in [0.13, 0.165]
    gt = tree.nodes.new("ShaderNodeMath")
    gt.operation = "GREATER_THAN"
    tree.links.new(abs_y.outputs["Value"], gt.inputs[0])
    gt.inputs[1].default_value = 0.125
    lt = tree.nodes.new("ShaderNodeMath")
    lt.operation = "LESS_THAN"
    tree.links.new(abs_y.outputs["Value"], lt.inputs[0])
    lt.inputs[1].default_value = 0.165
    stripe = tree.nodes.new("ShaderNodeMath")
    stripe.operation = "MULTIPLY"
    tree.links.new(gt.outputs["Value"], stripe.inputs[0])
    tree.links.new(lt.outputs["Value"], stripe.inputs[1])
    noise = tree.nodes.new("ShaderNodeTexNoise")
    noise.inputs["Scale"].default_value = 32.0
    noise.inputs["Detail"].default_value = 3.0
    tree.links.new(coords.outputs["Object"], noise.inputs["Vector"])
    weave = tree.nodes.new("ShaderNodeValToRGB")
    weave.color_ramp.elements[0].position = 0.3
    weave.color_ramp.elements[0].color = (0.64, 0.59, 0.49, 1.0)
    weave.color_ramp.elements[1].position = 0.7
    weave.color_ramp.elements[1].color = (0.78, 0.73, 0.62, 1.0)
    tree.links.new(noise.outputs["Fac"], weave.inputs["Fac"])
    mix = tree.nodes.new("ShaderNodeMix")
    mix.data_type = "RGBA"
    inputs = [s for s in mix.inputs if s.type == "RGBA"]
    fac = next(s for s in mix.inputs if s.name == "Factor" and s.type == "VALUE")
    tree.links.new(stripe.outputs["Value"], fac)
    tree.links.new(weave.outputs["Color"], inputs[0])
    inputs[1].default_value = (0.42, 0.06, 0.07, 1.0)
    out_rgba = next(s for s in mix.outputs if s.type == "RGBA")
    tree.links.new(out_rgba, surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = 0.90
    bump = tree.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = 0.3
    bump.inputs["Distance"].default_value = 0.01
    tree.links.new(noise.outputs["Fac"], bump.inputs["Height"])
    tree.links.new(bump.outputs["Normal"], surface.inputs["Normal"])
    return material


def crust_mat(name):
    """Golden baked artisan bread crust."""
    material = bpy.data.materials.new(name)
    material.use_nodes = True
    tree = material.node_tree
    surface = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    coords = tree.nodes.new("ShaderNodeTexCoord")
    noise = tree.nodes.new("ShaderNodeTexNoise")
    noise.inputs["Scale"].default_value = 18.0
    noise.inputs["Detail"].default_value = 4.0
    tree.links.new(coords.outputs["Object"], noise.inputs["Vector"])
    ramp = tree.nodes.new("ShaderNodeValToRGB")
    ramp.color_ramp.elements[0].position = 0.25
    ramp.color_ramp.elements[0].color = (0.42, 0.19, 0.045, 1.0)
    ramp.color_ramp.elements[1].position = 0.75
    ramp.color_ramp.elements[1].color = (0.72, 0.42, 0.14, 1.0)
    tree.links.new(noise.outputs["Fac"], ramp.inputs["Fac"])
    tree.links.new(ramp.outputs["Color"], surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = 0.85
    bump = tree.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = 0.45
    bump.inputs["Distance"].default_value = 0.012
    tree.links.new(noise.outputs["Fac"], bump.inputs["Height"])
    tree.links.new(bump.outputs["Normal"], surface.inputs["Normal"])
    return material


def box_part(least, most, slot=0):
    mid = [(a + b) / 2.0 for a, b in zip(least, most)]
    sc = [b - a for a, b in zip(least, most)]
    return Matrix.Translation(mid) @ Matrix.Diagonal((*sc, 1.0)), slot


def add_lathe(bm, profile, center=(0.0, 0.0, 0.0), sides=18, slot=0, smooth=True,
              cap_bottom=True, cap_top=True, scale_xy=(1.0, 1.0), rot=Matrix.Identity(4)):
    cx, cy, cz = center
    sx, sy = scale_xy
    rings = []
    for r, z in profile:
        ring = []
        for k in range(sides):
            a = 2.0 * math.pi * k / sides
            p = rot @ Vector((r * sx * math.cos(a), r * sy * math.sin(a), z)) + Vector((cx, cy, cz))
            ring.append(bm.verts.new(p))
        rings.append(ring)
    for low, high in zip(rings, rings[1:]):
        for k in range(sides):
            j = (k + 1) % sides
            f = bm.faces.new((low[k], low[j], high[j], high[k]))
            f.material_index = slot
            f.smooth = smooth
    if cap_bottom and profile[0][0] > 1e-5:
        f = bm.faces.new(list(reversed(rings[0])))
        f.material_index = slot
        f.smooth = False
    if cap_top and profile[-1][0] > 1e-5:
        f = bm.faces.new(rings[-1])
        f.material_index = slot
        f.smooth = False


def add_ellipsoid(bm, center, radii, slot=0, segs=16, rings=10, smooth=True, rot=Matrix.Identity(4)):
    mat = Matrix.Translation(center) @ rot @ Matrix.Diagonal((*radii, 1.0))
    made = bmesh.ops.create_uvsphere(bm, u_segments=segs, v_segments=rings, radius=1.0, matrix=mat)
    for f in dict.fromkeys(f for v in made["verts"] for f in v.link_faces):
        f.material_index = slot
        f.smooth = smooth


def add_rounded_box(bm, least, most, bevel=0.015, segs=2, slot=0, smooth=True, rot=Matrix.Identity(4)):
    sub = bmesh.new()
    try:
        mid = Vector([(a + b) / 2.0 for a, b in zip(least, most)])
        sc = [b - a for a, b in zip(least, most)]
        bmesh.ops.create_cube(sub, size=1.0, matrix=Matrix.Diagonal((*sc, 1.0)))
        if bevel > 0.0:
            bmesh.ops.bevel(sub, geom=sub.edges[:], offset=bevel, segments=segs, affect="EDGES", clamp_overlap=True)
        bmesh.ops.transform(sub, matrix=Matrix.Translation(mid) @ rot, verts=sub.verts[:])
        bmesh.ops.triangulate(sub, faces=sub.faces[:])
        vmap = [bm.verts.new(v.co) for v in sub.verts]
        sub.verts.index_update()
        for f in sub.faces:
            nf = bm.faces.new([vmap[v.index] for v in f.verts])
            nf.material_index = slot
            nf.smooth = smooth
    finally:
        sub.free()


def add_tube(bm, p0, p1, r0, r1=None, sides=10, slot=0, smooth=True):
    r1 = r0 if r1 is None else r1
    a, b = Vector(p0), Vector(p1)
    axis = b - a
    if axis.length < 1e-6:
        return
    rot = (axis / axis.length).to_track_quat("Z", "Y").to_matrix().to_4x4()
    add_lathe(bm, [(r0, 0.0), (r1, axis.length)], center=a, sides=sides, slot=slot, smooth=smooth, rot=rot)


# Part 1: Heavy oak plank trestle table (2.80 x 0.90 x 0.78 m)
oak_top = gg.materials.boards(
    "tbl_top", (0.21, 0.105, 0.042), width=0.18, length=2.8, along="X", across="Y", repeat=5, seed=61
)
walnut_base = gg.materials.wood("tbl_base", color=(0.11, 0.052, 0.022), seed=62)
iron_bolts = plain("tbl_iron", (0.05, 0.052, 0.06), roughness=0.42, metallic=0.90)
TOP, BASE, IRON = 0, 1, 2

table_boxes = [
    # Main thick plank tabletop (2.80 x 0.90 m, z = 0.69..0.78) + breadboard end cleats
    box_part((-1.26, -0.45, 0.69), (1.26, 0.45, 0.78), TOP),
    box_part((-1.40, -0.45, 0.685), (-1.25, 0.45, 0.78), BASE),
    box_part((1.25, -0.45, 0.685), (1.40, 0.45, 0.78), BASE),
    # Under-apron rail beams
    box_part((-1.24, -0.35, 0.60), (1.24, -0.27, 0.70), BASE),
    box_part((-1.24, 0.27, 0.60), (1.24, 0.35, 0.70), BASE),
    # Two heavy trestle pedestals at x = +/- 1.00
    *[part for sx in (-1.0, 1.0) for part in (
        # Wide stepped floor foot
        box_part((sx * 1.0 - 0.11, -0.41, 0.0), (sx * 1.0 + 0.11, 0.41, 0.09), BASE),
        box_part((sx * 1.0 - 0.09, -0.34, 0.08), (sx * 1.0 + 0.09, 0.34, 0.16), BASE),
        # Twin sturdy vertical trestle columns per side
        box_part((sx * 1.0 - 0.075, -0.27, 0.14), (sx * 1.0 + 0.075, -0.11, 0.68), BASE),
        box_part((sx * 1.0 - 0.075, 0.11, 0.14), (sx * 1.0 + 0.075, 0.27, 0.68), BASE),
        # Cross-bolster under tabletop
        box_part((sx * 1.0 - 0.095, -0.38, 0.59), (sx * 1.0 + 0.095, 0.38, 0.70), BASE),
        # Decorative iron brace straps on trestle feet
        box_part((sx * 1.0 - 0.12, -0.06, 0.19), (sx * 1.0 + 0.12, 0.06, 0.29), IRON),
    )],
    # Heavy central floor-level stretcher beam + protruding mortise wedges
    box_part((-1.22, -0.065, 0.20), (1.22, 0.065, 0.29), BASE),
    box_part((-1.20, -0.085, 0.17), (-1.14, 0.085, 0.33), IRON),
    box_part((1.14, -0.085, 0.17), (1.20, 0.085, 0.33), IRON),
]

mesh = bpy.data.meshes.new("dining_table")
tbl_ob = bpy.data.objects.new("dining_table", mesh)
for m in (oak_top, walnut_base, iron_bolts):
    mesh.materials.append(m)
bm = bmesh.new()
try:
    for mat, slot in table_boxes:
        made = bmesh.ops.create_cube(bm, size=1.0, matrix=mat)
        for f in dict.fromkeys(f for v in made["verts"] for f in v.link_faces):
            f.material_index = slot
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces[:])
    for v in bm.verts:
        v.co = [round(c, 4) for c in v.co]
    bm.to_mesh(mesh)
finally:
    bm.free()
gg.kit._merge(tbl_ob)
gg.unwrap(tbl_ob, size=512)
gg.bake(tbl_ob, "dining_table", size=512, ao=True, ao_distance=0.30, samples=16)


# Part 2: Feast tableware set cleanly on top of the table (z >= 0.782)
m_runner = runner_mat("tbl_runner")
m_ceramic = plain("tbl_ceramic", (0.85, 0.82, 0.75), roughness=0.22)
m_pot = plain("tbl_pot", (0.14, 0.055, 0.032), roughness=0.42)
m_stew = plain("tbl_stew", (0.58, 0.22, 0.045), roughness=0.14)
m_herb = plain("tbl_herb", (0.12, 0.38, 0.08), roughness=0.65)
m_bread = crust_mat("tbl_bread")
m_crumb = plain("tbl_crumb", (0.82, 0.68, 0.44), roughness=0.88)
m_cheese = plain("tbl_cheese", (0.76, 0.44, 0.07), roughness=0.58)
m_mug_wood = gg.materials.wood("tbl_mug_wood", color=(0.18, 0.09, 0.035), seed=63)
m_brass = plain("tbl_brass", (0.76, 0.54, 0.14), roughness=0.26, metallic=0.90)
m_foam = plain("tbl_foam", (0.88, 0.76, 0.46), roughness=0.45)
m_apple = plain("tbl_apple", (0.62, 0.07, 0.05), roughness=0.24)
RUNNER, CERAMIC, POT, STEW, HERB, BREAD, CRUMB, CHEESE, MUG, BRASS, FOAM, APPLE = range(12)

bm = bmesh.new()
Z0 = 0.782

# Woven linen runner down the center of the table
add_rounded_box(bm, (-1.18, -0.185, Z0), (1.18, 0.185, Z0 + 0.016), bevel=0.006, segs=1, slot=RUNNER, smooth=False)

# 4 Glazed stoneware dinner plates at the 4 seats (all 100% unobstructed from oblique view!)
for px, py in ((-1.04, -0.01), (1.04, -0.01), (-0.06, 0.29), (-0.02, -0.29)):
    add_lathe(
        bm,
        [(0.115, 0.0), (0.162, 0.022), (0.165, 0.032), (0.148, 0.032), (0.105, 0.012)],
        center=(px, py, Z0 + 0.008), sides=20, slot=CERAMIC, smooth=True, cap_bottom=True, cap_top=True,
    )

# Glazed earthenware stew tureen with hearty orange-gold stew, herbs & ladle (slightly right of center
# so the north plate sits completely unobstructed beside it!)
POT_X, POT_Y = 0.30, 0.01
add_lathe(
    bm,
    [
        (0.140, 0.0),
        (0.188, 0.052),
        (0.205, 0.118),
        (0.195, 0.165),
        (0.212, 0.185),
        (0.182, 0.185),
        (0.174, 0.140),
    ],
    center=(POT_X, POT_Y, Z0 + 0.015), sides=22, slot=POT, smooth=True, cap_bottom=True, cap_top=False,
)
# Side lug handles on pot
for sx in (-1.0, 1.0):
    add_rounded_box(
        bm, (POT_X + sx * 0.195 - 0.024, POT_Y - 0.042, Z0 + 0.128),
        (POT_X + sx * 0.195 + 0.024, POT_Y + 0.042, Z0 + 0.168),
        bevel=0.012, slot=POT,
    )
# Simmering stew surface + chunky carrot/herb garnishes
add_lathe(
    bm, [(0.178, 0.148), (0.178, 0.158)], center=(POT_X, POT_Y, Z0 + 0.015),
    sides=20, slot=STEW, smooth=True, cap_bottom=False, cap_top=True,
)
for gx, gy, gr, sl in (
    (-0.055, 0.035, 0.026, HERB),
    (0.065, -0.028, 0.024, HERB),
    (0.01, 0.065, 0.023, CHEESE),
    (-0.038, -0.055, 0.025, BREAD),
    (0.055, 0.055, 0.021, HERB),
):
    add_ellipsoid(bm, (POT_X + gx, POT_Y + gy, Z0 + 0.172), (gr, gr * 0.85, gr * 0.55), slot=sl, segs=8, rings=6)
# Wooden serving ladle resting diagonally out of the stew pot
add_tube(bm, (POT_X - 0.03, POT_Y + 0.01, Z0 + 0.152), (POT_X + 0.22, POT_Y + 0.13, Z0 + 0.285), 0.014, 0.012, sides=8, slot=MUG)

# Artisan crusty bread loaf on compact oak cutting board (-0.42, +0.02) + 2 cut slices
# Compact board lets the crimson-bordered linen runner show cleanly beneath it!
add_rounded_box(bm, (-0.64, -0.105, Z0 + 0.015), (-0.24, 0.115, Z0 + 0.035), bevel=0.008, slot=MUG, smooth=False)
add_ellipsoid(
    bm, (-0.49, 0.01, Z0 + 0.084), (0.140, 0.090, 0.064), slot=BREAD, segs=16, rings=10,
    rot=Matrix.Rotation(0.10, 4, "Z"),
)
# Two leaning bread slices with pale golden crumb
for dx in (-0.33, -0.29):
    add_rounded_box(
        bm, (dx - 0.015, -0.048, Z0 + 0.036), (dx + 0.015, 0.072, Z0 + 0.118),
        bevel=0.008, slot=CRUMB, rot=Matrix.Rotation(-0.22, 4, "Y"),
    )

# Aged cheddar cheese wheel (-0.06, -0.02) & wooden fruit bowl with glossy apples (+0.68, +0.10)
add_lathe(
    bm, [(0.095, 0.0), (0.102, 0.012), (0.102, 0.065), (0.092, 0.074)],
    center=(-0.05, -0.01, Z0 + 0.016), sides=16, slot=CHEESE, smooth=True,
)
# Wooden fruit bowl filled with red apples
add_lathe(
    bm, [(0.082, 0.0), (0.130, 0.042), (0.138, 0.072), (0.120, 0.072), (0.085, 0.024)],
    center=(0.69, 0.10, Z0 + 0.015), sides=16, slot=MUG, smooth=True,
)
for ax, ay, az in (
    (0.65, 0.09, Z0 + 0.084),
    (0.73, 0.11, Z0 + 0.084),
    (0.69, 0.14, Z0 + 0.082),
    (0.69, 0.07, Z0 + 0.112),
):
    add_ellipsoid(bm, (ax, ay, az), (0.042, 0.042, 0.038), slot=APPLE, segs=10, rings=8)

# 4 Brass-banded wooden tankard mugs beside each place setting
for mx, my, ang in (
    (-0.84, -0.23, 0.4),
    (0.84, -0.23, -0.5),
    (-0.28, 0.27, 1.2),
    (0.24, -0.27, -1.8),
):
    add_lathe(
        bm, [(0.048, 0.0), (0.054, 0.06), (0.046, 0.125)],
        center=(mx, my, Z0 + 0.008), sides=12, slot=MUG, smooth=True,
    )
    # Brass bands
    for bz in (0.028, 0.095):
        add_lathe(
            bm, [(0.052, bz), (0.056, bz + 0.014)],
            center=(mx, my, Z0 + 0.008), sides=12, slot=BRASS, smooth=True,
            cap_bottom=False, cap_top=False,
        )
    # Cider foam crown
    add_ellipsoid(bm, (mx, my, Z0 + 0.132), (0.042, 0.042, 0.018), slot=FOAM, segs=10, rings=6)
    # Mug handle loop
    hx, hy = math.cos(ang), math.sin(ang)
    add_tube(
        bm,
        (mx + hx * 0.045, my + hy * 0.045, Z0 + 0.038),
        (mx + hx * 0.078, my + hy * 0.078, Z0 + 0.072),
        0.010, 0.010, sides=6, slot=MUG,
    )
    add_tube(
        bm,
        (mx + hx * 0.078, my + hy * 0.078, Z0 + 0.072),
        (mx + hx * 0.045, my + hy * 0.045, Z0 + 0.106),
        0.010, 0.010, sides=6, slot=MUG,
    )

feast_mesh = bpy.data.meshes.new("dining_feast")
feast_ob = bpy.data.objects.new("dining_feast", feast_mesh)
for m in (
    m_runner, m_ceramic, m_pot, m_stew, m_herb, m_bread,
    m_crumb, m_cheese, m_mug_wood, m_brass, m_foam, m_apple,
):
    feast_mesh.materials.append(m)
bmesh.ops.remove_doubles(bm, verts=bm.verts[:], dist=1e-5)
bmesh.ops.recalc_face_normals(bm, faces=bm.faces[:])
bmesh.ops.triangulate(bm, faces=bm.faces[:])
bm.to_mesh(feast_mesh)
bm.free()
gg.unwrap(feast_ob, size=512)
gg.bake(feast_ob, "dining_feast", size=512, ao=True, ao_distance=0.18, samples=16)

save([tbl_ob, feast_ob], "table")

result = [os.path.relpath(path, args["assets"]) for path in models]
