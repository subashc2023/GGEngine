# SPDX-License-Identifier: GPL-3.0-or-later
"""The factory scene's floor tiles, fluid pipe, power pole and belt items (`factory_tiles.art`).

Cells in `factory_tiles.art`'s order (4 columns x 3 rows, ortho 64 px/m):
  0-3: Brushed industrial concrete slabs (4 variants)
  4:   Steel diamond-plate / floor grating panel
  5:   Concrete slab with yellow-black safety corner markings
  6:   Horizontal flanged steel pipe with bright neutral white-silver sight-glass channel
  7:   Top-down galvanized steel substation power pylon with 4 copper/porcelain insulator coils
  8:   Item 0 — Faceted raw copper-iron ore chunk
  9:   Item 1 — Warm brushed silver-gold forged plate
  10:  90-degree Conveyor Belt Corner Turn (-X entry -> -Y exit)
  11:  Conveyor Belt T-Merge Junction (+X/-X main flow left, -Y side feeder merging in)
"""

import math
import os
import random

import bmesh
import bpy
from mathutils import Matrix, Vector, noise

out = os.path.join(args["assets"], "art", ".factory_tiles")
gg.empty()
models = []


def save(ob, stem):
    models.append(gg.export_glb(ob, os.path.join(out, f"{stem}.glb")))


def mat_concrete(name, color=(0.155, 0.165, 0.18), seed=101):
    """Troweled industrial concrete with broad stains and fine aggregate speckle."""
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    tree = mat.node_tree
    bsdf = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    coords = tree.nodes.new("ShaderNodeTexCoord")
    shift = tree.nodes.new("ShaderNodeVectorMath")
    shift.operation = "ADD"
    tree.links.new(coords.outputs["Object"], shift.inputs[0])
    shift.inputs[1].default_value = (seed * 11.3, seed * 5.7, seed * 2.9)

    broad = tree.nodes.new("ShaderNodeTexNoise")
    tree.links.new(shift.outputs["Vector"], broad.inputs["Vector"])
    broad.inputs["Scale"].default_value = 3.8
    broad.inputs["Detail"].default_value = 5.0
    broad.inputs["Roughness"].default_value = 0.6

    fine = tree.nodes.new("ShaderNodeTexNoise")
    tree.links.new(shift.outputs["Vector"], fine.inputs["Vector"])
    fine.inputs["Scale"].default_value = 26.0
    fine.inputs["Detail"].default_value = 4.0
    fine.inputs["Roughness"].default_value = 0.65

    mix_fac = tree.nodes.new("ShaderNodeMath")
    mix_fac.operation = "MULTIPLY_ADD"
    tree.links.new(fine.outputs["Fac"], mix_fac.inputs[0])
    mix_fac.inputs[1].default_value = 0.35
    tree.links.new(broad.outputs["Fac"], mix_fac.inputs[2])

    ramp = tree.nodes.new("ShaderNodeValToRGB")
    ramp.color_ramp.elements[0].position = 0.32
    ramp.color_ramp.elements[0].color = (*(c * 0.72 for c in color), 1.0)
    ramp.color_ramp.elements[1].position = 0.98
    ramp.color_ramp.elements[1].color = (*(min(1.0, c * 1.24) for c in color), 1.0)
    tree.links.new(mix_fac.outputs["Value"], ramp.inputs["Fac"])
    tree.links.new(ramp.outputs["Color"], bsdf.inputs["Base Color"])
    bsdf.inputs["Roughness"].default_value = 0.84
    bsdf.inputs["Metallic"].default_value = 0.04

    bump = tree.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = 0.35
    bump.inputs["Distance"].default_value = 0.012
    tree.links.new(mix_fac.outputs["Value"], bump.inputs["Height"])
    tree.links.new(bump.outputs["Normal"], bsdf.inputs["Normal"])
    return mat


def mat_metal(name, color, roughness=0.36, metallic=0.52, bump_strength=0.25, seed=1):
    """Brushed or cast industrial metal tuned for direct + point PBR lights."""
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    tree = mat.node_tree
    bsdf = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    coords = tree.nodes.new("ShaderNodeTexCoord")
    shift = tree.nodes.new("ShaderNodeVectorMath")
    shift.operation = "ADD"
    tree.links.new(coords.outputs["Object"], shift.inputs[0])
    shift.inputs[1].default_value = (seed * 9.1, seed * 4.3, seed * 7.7)

    grain = tree.nodes.new("ShaderNodeTexNoise")
    tree.links.new(shift.outputs["Vector"], grain.inputs["Vector"])
    grain.inputs["Scale"].default_value = 14.0
    grain.inputs["Detail"].default_value = 4.0
    grain.inputs["Roughness"].default_value = 0.55

    ramp = tree.nodes.new("ShaderNodeValToRGB")
    ramp.color_ramp.elements[0].position = 0.25
    ramp.color_ramp.elements[0].color = (*(c * 0.82 for c in color), 1.0)
    ramp.color_ramp.elements[1].position = 0.8
    ramp.color_ramp.elements[1].color = (*(min(1.0, c * 1.15) for c in color), 1.0)
    tree.links.new(grain.outputs["Fac"], ramp.inputs["Fac"])
    tree.links.new(ramp.outputs["Color"], bsdf.inputs["Base Color"])
    bsdf.inputs["Roughness"].default_value = roughness
    bsdf.inputs["Metallic"].default_value = metallic

    if bump_strength > 0.0:
        bump = tree.nodes.new("ShaderNodeBump")
        bump.inputs["Strength"].default_value = bump_strength
        bump.inputs["Distance"].default_value = 0.008
        tree.links.new(grain.outputs["Fac"], bump.inputs["Height"])
        tree.links.new(bump.outputs["Normal"], bsdf.inputs["Normal"])
    return mat


def mat_plain(name, color, roughness=0.45, metallic=0.1):
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    bsdf = next(n for n in mat.node_tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    bsdf.inputs["Base Color"].default_value = (*color, 1.0)
    bsdf.inputs["Roughness"].default_value = roughness
    bsdf.inputs["Metallic"].default_value = metallic
    return mat


def add_box(bm, x0, y0, z0, x1, y1, z1, slot):
    mid = ((x0 + x1) * 0.5, (y0 + y1) * 0.5, (z0 + z1) * 0.5)
    sz = (x1 - x0, y1 - y0, z1 - z0)
    made = bmesh.ops.create_cube(
        bm, size=1.0, matrix=Matrix.Translation(mid) @ Matrix.Diagonal((*sz, 1.0))
    )
    for f in {f for v in made["verts"] for f in v.link_faces}:
        f.material_index = slot


def add_bevel_slab(bm, x0, y0, x1, y1, z0, z1, bevel, slot):
    """Axis-aligned box with chamfered top perimeter edge for crisp top-down normal pop."""
    bot = [
        bm.verts.new((x0, y0, z0)),
        bm.verts.new((x1, y0, z0)),
        bm.verts.new((x1, y1, z0)),
        bm.verts.new((x0, y1, z0)),
    ]
    mid_z = max(z0 + 0.005, z1 - bevel)
    mid = [
        bm.verts.new((x0, y0, mid_z)),
        bm.verts.new((x1, y0, mid_z)),
        bm.verts.new((x1, y1, mid_z)),
        bm.verts.new((x0, y1, mid_z)),
    ]
    top = [
        bm.verts.new((x0 + bevel, y0 + bevel, z1)),
        bm.verts.new((x1 - bevel, y0 + bevel, z1)),
        bm.verts.new((x1 - bevel, y1 - bevel, z1)),
        bm.verts.new((x0 + bevel, y1 - bevel, z1)),
    ]
    faces = [bm.faces.new(list(reversed(bot))), bm.faces.new(top)]
    for k in range(4):
        j = (k + 1) % 4
        faces.append(bm.faces.new((bot[k], bot[j], mid[j], mid[k])))
        faces.append(bm.faces.new((mid[k], mid[j], top[j], top[k])))
    for f in faces:
        f.material_index = slot


def add_cyl(bm, x, y, z0, z1, r1, r2, slot, segs=12, axis="Z"):
    if axis == "Z":
        mat = Matrix.Translation((x, y, (z0 + z1) * 0.5))
        depth = z1 - z0
    elif axis == "X":
        # z0..z1 used as x0..x1, x used as yc, y used as zc
        mat = Matrix.Translation(((z0 + z1) * 0.5, x, y)) @ Matrix.Rotation(math.pi * 0.5, 4, "Y")
        depth = z1 - z0
    else:
        mat = Matrix.Translation((x, (z0 + z1) * 0.5, y)) @ Matrix.Rotation(math.pi * 0.5, 4, "X")
        depth = z1 - z0
    made = bmesh.ops.create_cone(
        bm,
        cap_ends=True,
        cap_tris=False,
        segments=segs,
        radius1=r1,
        radius2=r2,
        depth=depth,
        matrix=mat,
    )
    for f in {f for v in made["verts"] for f in v.link_faces}:
        f.material_index = slot


def build_merged(name, materials, builder, size=128, merge=True, ao=True):
    mesh = bpy.data.meshes.new(name)
    ob = bpy.data.objects.new(name, mesh)
    for m in materials:
        mesh.materials.append(m)
    bm = bmesh.new()
    try:
        builder(bm)
        bmesh.ops.recalc_face_normals(bm, faces=bm.faces[:])
        for v in bm.verts:
            v.co = [round(c, 4) for c in v.co]
        bm.to_mesh(mesh)
    finally:
        bm.free()
    if merge:
        gg.kit._merge(ob)
    gg.finish(ob, name, size=size, ao=ao, samples=16)
    return ob


# Shared metallic & accent materials.
steel_dark = mat_metal("ft_steel_dark", (0.14, 0.155, 0.175), roughness=0.44, metallic=0.48, seed=11)
steel_mid = mat_metal("ft_steel_mid", (0.34, 0.37, 0.41), roughness=0.36, metallic=0.55, seed=12)
steel_bright = mat_metal("ft_steel_bright", (0.64, 0.68, 0.74), roughness=0.28, metallic=0.60, seed=13)
hazard_yellow = mat_metal("ft_hazard_yellow", (0.86, 0.60, 0.05), roughness=0.42, metallic=0.18, seed=14)
hazard_black = mat_metal("ft_hazard_black", (0.045, 0.05, 0.058), roughness=0.58, metallic=0.15, seed=15)
copper_mat = mat_metal("ft_copper", (0.80, 0.36, 0.14), roughness=0.30, metallic=0.62, seed=16)
ceramic_mat = mat_plain("ft_ceramic", (0.76, 0.78, 0.82), roughness=0.25, metallic=0.05)
amber_lamp = mat_plain("ft_amber_lamp", (1.0, 0.72, 0.14), roughness=0.16, metallic=0.02)

# ---------------------------------------------------------------------------
# Cells 0..3: Brushed industrial concrete slabs (4 subtle variants)
# ---------------------------------------------------------------------------
SLAB_TINTS = [
    (0.165, 0.175, 0.19),
    (0.155, 0.165, 0.182),
    (0.172, 0.178, 0.19),
    (0.150, 0.162, 0.178),
]
for idx, tint in enumerate(SLAB_TINTS):
    c_mat = mat_concrete(f"concrete_{idx}", color=tint, seed=101 + idx)
    joint_mat = mat_concrete(f"concrete_joint_{idx}", color=(0.075, 0.08, 0.09), seed=201 + idx)

    def make_concrete(bm, idx=idx):
        # Dark recessed expansion-joint backing fills entire tile.
        add_box(bm, -0.5, -0.5, 0.0, 0.5, 0.5, 0.03, 1)
        # Main bevelled concrete slab slightly inset for crisp grout line.
        add_bevel_slab(bm, -0.482, -0.482, 0.482, 0.482, 0.02, 0.07, 0.025, 0)
        # Corner tie-down anchor bolts.
        for sx in (-0.39, 0.39):
            for sy in (-0.39, 0.39):
                add_cyl(bm, sx, sy, 0.06, 0.085, 0.024, 0.018, 2, segs=6)
        # Per-variant architectural accents.
        if idx == 1:
            # Cross-cut subtle expansion groove bar.
            add_box(bm, -0.45, -0.012, 0.064, 0.45, 0.012, 0.073, 1)
        elif idx == 2:
            # Recessed square bolted floor utility plate.
            add_bevel_slab(bm, -0.17, -0.17, 0.17, 0.17, 0.06, 0.088, 0.015, 2)
            for sx in (-0.12, 0.12):
                for sy in (-0.12, 0.12):
                    add_cyl(bm, sx, sy, 0.082, 0.098, 0.014, 0.011, 3, segs=6)
        elif idx == 3:
            # Dual floor anchor channels.
            add_box(bm, -0.34, -0.22, 0.062, 0.34, -0.17, 0.078, 2)
            add_box(bm, -0.34, 0.17, 0.062, 0.34, 0.22, 0.078, 2)

    ob = build_merged(
        f"concrete_{idx}", [c_mat, joint_mat, steel_dark, steel_mid], make_concrete, size=128
    )
    save(ob, f"concrete_{idx}")

# ---------------------------------------------------------------------------
# Cell 4: Steel diamond-plate / floor grating panel
# ---------------------------------------------------------------------------
pit_dark = mat_plain("grating_pit", (0.032, 0.036, 0.045), roughness=0.85, metallic=0.1)


def make_grating(bm):
    # Dark recessed sub-floor pit.
    add_box(bm, -0.5, -0.5, 0.0, 0.5, 0.5, 0.03, 0)
    # Outer bolted steel frame border.
    add_bevel_slab(bm, -0.495, -0.495, 0.495, -0.405, 0.02, 0.095, 0.018, 1)
    add_bevel_slab(bm, -0.495, 0.405, 0.495, 0.495, 0.02, 0.095, 0.018, 1)
    add_bevel_slab(bm, -0.495, -0.42, -0.405, 0.42, 0.02, 0.095, 0.018, 1)
    add_bevel_slab(bm, 0.405, -0.42, 0.495, 0.42, 0.02, 0.095, 0.018, 1)
    # Crisscrossing industrial steel grate ribs.
    for pos in (-0.30, -0.15, 0.0, 0.15, 0.30):
        add_bevel_slab(bm, -0.42, pos - 0.026, 0.42, pos + 0.026, 0.025, 0.088, 0.010, 2)
        add_bevel_slab(bm, pos - 0.022, -0.42, pos + 0.022, 0.42, 0.025, 0.082, 0.008, 1)
    # Corner hex bolts on outer steel frame.
    for sx in (-0.445, 0.445):
        for sy in (-0.445, 0.445):
            add_cyl(bm, sx, sy, 0.088, 0.112, 0.024, 0.018, 2, segs=6)


save(build_merged("grating", [pit_dark, steel_dark, steel_mid], make_grating, size=128), "grating")

# ---------------------------------------------------------------------------
# Cell 5: Concrete slab with yellow-black safety corner markings
# ---------------------------------------------------------------------------
haz_concrete = mat_concrete("haz_concrete", color=(0.16, 0.17, 0.185), seed=105)
haz_joint = mat_concrete("haz_joint", color=(0.07, 0.075, 0.085), seed=205)


def make_hazard(bm):
    add_box(bm, -0.5, -0.5, 0.0, 0.5, 0.5, 0.03, 1)
    add_bevel_slab(bm, -0.482, -0.482, 0.482, 0.482, 0.02, 0.07, 0.024, 0)
    # Yellow & charcoal corner hazard brackets in all 4 corners.
    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            # Outer L-arm along X (yellow + charcoal stripe)
            x_out = sx * 0.455
            x_mid = sx * 0.305
            x_in = sx * 0.175
            y_out = sy * 0.455
            y_in = sy * 0.355
            xa0, xa1 = sorted((x_out, x_mid))
            xb0, xb1 = sorted((x_mid, x_in))
            ya0, ya1 = sorted((y_out, y_in))
            add_bevel_slab(bm, xa0, ya0, xa1, ya1, 0.062, 0.084, 0.008, 2)
            add_bevel_slab(bm, xb0, ya0, xb1, ya1, 0.062, 0.084, 0.008, 3)
            # Outer L-arm along Y
            x_in2 = sx * 0.355
            y_mid = sy * 0.305
            y_in2 = sy * 0.175
            xc0, xc1 = sorted((x_out, x_in2))
            yc0, yc1 = sorted((y_in, y_mid))
            yd0, yd1 = sorted((y_mid, y_in2))
            add_bevel_slab(bm, xc0, yc0, xc1, yc1, 0.062, 0.084, 0.008, 3)
            add_bevel_slab(bm, xc0, yd0, xc1, yd1, 0.062, 0.084, 0.008, 2)


save(
    build_merged(
        "hazard_concrete", [haz_concrete, haz_joint, hazard_yellow, hazard_black], make_hazard, size=128
    ),
    "hazard_concrete",
)

# ---------------------------------------------------------------------------
# Cell 6: Horizontal flanged steel pipe — NEUTRAL ALBEDO TARGET for shade_pipes!
# ---------------------------------------------------------------------------
pipe_steel = mat_metal("pipe_steel", (0.40, 0.42, 0.46), roughness=0.36, metallic=0.45, seed=31)
pipe_flange = mat_metal("pipe_flange", (0.28, 0.30, 0.34), roughness=0.40, metallic=0.48, seed=32)
pipe_bezel = mat_metal("pipe_bezel", (0.17, 0.18, 0.21), roughness=0.44, metallic=0.46, seed=34)
pipe_glass = mat_plain("pipe_sight_glass", (0.98, 0.99, 1.0), roughness=0.12, metallic=0.02)
pipe_bolt = mat_metal("pipe_bolt", (0.74, 0.76, 0.80), roughness=0.28, metallic=0.48, seed=33)


def make_pipe(bm):
    # Main cylindrical barrel along X (x in [-0.5, 0.5], y in [-0.26, 0.26], z in [0, 0.50],
    # resting strictly on z = 0 so lint.below stays clear).
    add_cyl(bm, 0.0, 0.25, -0.5, 0.5, 0.25, 0.25, 0, segs=16, axis="X")
    # Flat mounting saddle feet underneath so bottom is grounded cleanly.
    add_box(bm, -0.46, -0.24, 0.0, 0.46, 0.24, 0.18, 1)
    # Heavy bolted coupling flanges at both ends (x in [-0.5, -0.40] and [0.40, 0.5], y in [-0.34, 0.34]).
    for x0, x1 in ((-0.5, -0.40), (0.40, 0.5)):
        add_bevel_slab(bm, x0, -0.34, x1, 0.34, 0.0, 0.50, 0.026, 1)
        xc = (x0 + x1) * 0.5
        for sy in (-0.26, -0.10, 0.10, 0.26):
            add_cyl(bm, xc, sy, 0.48, 0.54, 0.026, 0.018, 4, segs=6)
    # Dark steel bezel framing a wide bright neutral white sight-glass channel for vivid fluid fill!
    add_bevel_slab(bm, -0.39, -0.22, 0.39, 0.22, 0.34, 0.505, 0.018, 2)
    add_cyl(bm, 0.0, 0.415, -0.36, 0.36, 0.175, 0.175, 3, segs=16, axis="X")
    # Two slim protective steel guard straps so maximum bright fluid area reads from afar.
    for xc in (-0.14, 0.14):
        add_bevel_slab(bm, xc - 0.018, -0.22, xc + 0.018, 0.22, 0.44, 0.605, 0.006, 2)


save(
    build_merged(
        "pipe", [pipe_steel, pipe_flange, pipe_bezel, pipe_glass, pipe_bolt], make_pipe, size=256
    ),
    "pipe",
)

# ---------------------------------------------------------------------------
# Cell 7: Top-down galvanized steel substation power pylon
# ---------------------------------------------------------------------------
pylon_concrete = mat_concrete("pylon_concrete", color=(0.30, 0.31, 0.33), seed=41)
pylon_galv = mat_metal("pylon_galv", (0.58, 0.62, 0.66), roughness=0.34, metallic=0.52, seed=42)


def make_pole(bm):
    # Octagonal concrete foundation pad.
    add_cyl(bm, 0.0, 0.0, 0.0, 0.09, 0.40, 0.37, 0, segs=8)
    # Diagonal steel cross-braced X-truss arms & outer square collar.
    add_bevel_slab(bm, -0.31, -0.055, 0.31, 0.055, 0.08, 0.23, 0.015, 1)
    add_bevel_slab(bm, -0.055, -0.31, 0.055, 0.31, 0.08, 0.23, 0.015, 1)
    add_bevel_slab(bm, -0.26, -0.26, 0.26, -0.19, 0.08, 0.19, 0.012, 2)
    add_bevel_slab(bm, -0.26, 0.19, 0.26, 0.26, 0.08, 0.19, 0.012, 2)
    add_bevel_slab(bm, -0.26, -0.21, -0.19, 0.21, 0.08, 0.19, 0.012, 2)
    add_bevel_slab(bm, 0.19, -0.21, 0.26, 0.21, 0.08, 0.19, 0.012, 2)
    # 4 corner ceramic-and-copper insulator coils.
    for sx in (-0.23, 0.23):
        for sy in (-0.23, 0.23):
            add_cyl(bm, sx, sy, 0.16, 0.26, 0.095, 0.085, 3, segs=10)
            add_cyl(bm, sx, sy, 0.25, 0.33, 0.068, 0.055, 4, segs=10)
            add_cyl(bm, sx, sy, 0.32, 0.37, 0.032, 0.025, 1, segs=8)
    # Central steel transformer hub + glowing amber status beacon.
    add_cyl(bm, 0.0, 0.0, 0.18, 0.32, 0.14, 0.11, 2, segs=8)
    add_cyl(bm, 0.0, 0.0, 0.31, 0.39, 0.062, 0.045, 5, segs=10)


save(
    build_merged(
        "pole",
        [pylon_concrete, pylon_galv, steel_dark, ceramic_mat, copper_mat, amber_lamp],
        make_pole,
        size=256,
    ),
    "pole",
)

# ---------------------------------------------------------------------------
# Cell 8: Item 0 — Faceted raw copper-iron ore chunk
# ---------------------------------------------------------------------------
ore_rock = mat_metal("ore_rock", (0.16, 0.12, 0.10), roughness=0.76, metallic=0.26, bump_strength=0.55, seed=51)
ore_vein = mat_metal("ore_vein", (0.90, 0.42, 0.10), roughness=0.26, metallic=0.60, bump_strength=0.25, seed=52)
ore_nugget = mat_metal("ore_nugget", (0.98, 0.66, 0.18), roughness=0.20, metallic=0.64, bump_strength=0.18, seed=53)


def make_ore(bm):
    rng = random.Random(77)
    # Main angular dark-ironstone ore boulder (low dome so metallic veins sit proudly on top!).
    made = bmesh.ops.create_icosphere(bm, subdivisions=2, radius=0.35)
    offset = Vector((3.1, 7.4, 1.9))
    for v in made["verts"]:
        p = v.co * 2.2 + offset
        n = noise.noise(p) + 0.45 * noise.noise(p * 2.2)
        v.co *= 1.0 + 0.28 * n
        v.co.z = max(v.co.z * 0.42 + 0.11, 0.0)
    for f in {f for v in made["verts"] for f in v.link_faces}:
        f.material_index = 0
        f.smooth = False
    # Bold protruding faceted copper-bronze & golden mineral crystal seams above the rock!
    veins = [
        ((0.14, 0.11, 0.24), (0.16, 0.13, 0.15), 1),
        ((-0.15, 0.08, 0.23), (0.15, 0.12, 0.14), 1),
        ((0.03, -0.15, 0.24), (0.16, 0.13, 0.15), 2),
        ((-0.02, 0.02, 0.29), (0.14, 0.11, 0.14), 2),
        ((0.18, -0.06, 0.19), (0.11, 0.10, 0.12), 1),
    ]
    for pos, (rx, ry, rz), slot in veins:
        m = (
            Matrix.Translation(pos)
            @ Matrix.Rotation(rng.uniform(0, 6.28), 4, "Z")
            @ Matrix.Diagonal((rx, ry, rz, 1.0))
        )
        sub = bmesh.ops.create_icosphere(bm, subdivisions=1, radius=1.0, matrix=m)
        for v in sub["verts"]:
            v.co.z = max(0.02, v.co.z)
        for f in {f for v in sub["verts"] for f in v.link_faces}:
            f.material_index = slot
            f.smooth = False


save(
    build_merged("item_ore", [ore_rock, ore_vein, ore_nugget], make_ore, size=128, merge=True),
    "item_ore",
)

# ---------------------------------------------------------------------------
# Cell 9: Item 1 — Warm bright silver-gold brushed metallic forged plate
# ---------------------------------------------------------------------------
plate_face = mat_metal("plate_face", (0.94, 0.88, 0.72), roughness=0.24, metallic=0.52, seed=61)
plate_rib = mat_metal("plate_rib", (0.64, 0.54, 0.34), roughness=0.34, metallic=0.55, seed=62)
plate_stamp = mat_metal("plate_stamp", (1.0, 0.96, 0.84), roughness=0.18, metallic=0.58, seed=63)


def make_plate(bm):
    # Main chamfered rectangular forged plate (x in [-0.41, 0.41], y in [-0.32, 0.32]).
    add_bevel_slab(bm, -0.41, -0.32, 0.41, 0.32, 0.0, 0.17, 0.050, 0)
    # Two crisp raised bright silver-gold stiffening ribs stamped along X.
    for sy in (-0.12, 0.12):
        add_bevel_slab(bm, -0.29, sy - 0.048, 0.29, sy + 0.048, 0.155, 0.22, 0.018, 2)
    # Warm bronze-gold center groove & 4 corner punch rivets for high silhouette contrast!
    add_bevel_slab(bm, -0.24, -0.026, 0.24, 0.026, 0.155, 0.19, 0.008, 1)
    for sx in (-0.31, 0.31):
        for sy in (-0.22, 0.22):
            add_cyl(bm, sx, sy, 0.16, 0.205, 0.028, 0.020, 1, segs=8)


save(
    build_merged("item_plate", [plate_face, plate_rib, plate_stamp], make_plate, size=128),
    "item_plate",
)

# ---------------------------------------------------------------------------
# Cells 10..11: Seamless Conveyor 90-degree Corner Turn & T-Merge Junction
# Rail width matches `factory_belt.py` (outer rail in [0.39, 0.50], tread in [-0.37, 0.37]).
# ---------------------------------------------------------------------------
belt_frame = mat_metal("ft_belt_frame", (0.14, 0.155, 0.18), roughness=0.45, metallic=0.48, seed=71)
belt_rail = mat_metal("ft_belt_rail", (0.44, 0.47, 0.52), roughness=0.32, metallic=0.58, seed=72)
belt_rubber = mat_metal("ft_belt_rubber", (0.075, 0.082, 0.095), roughness=0.76, metallic=0.05, seed=73)
belt_slat = mat_metal("ft_belt_slat", (0.125, 0.135, 0.155), roughness=0.72, metallic=0.08, seed=74)
belt_chevron = mat_metal("ft_belt_chevron", (0.94, 0.58, 0.05), roughness=0.38, metallic=0.22, seed=75)
belt_rivet = mat_metal("ft_belt_rivet", (0.62, 0.65, 0.70), roughness=0.26, metallic=0.62, seed=76)


def add_rot_box(bm, cx, cy, z0, z1, sx, sy, angle_z, slot):
    mat = (
        Matrix.Translation((cx, cy, (z0 + z1) * 0.5))
        @ Matrix.Rotation(angle_z, 4, "Z")
        @ Matrix.Diagonal((sx, sy, z1 - z0, 1.0))
    )
    made = bmesh.ops.create_cube(bm, size=1.0, matrix=mat)
    for f in {f for v in made["verts"] for f in v.link_faces}:
        f.material_index = slot


# Cell 10: 90-degree Belt Corner Turn (-X entry -> -Y exit, rotates -90 deg for +Y -> -X!)
# Slots: 0 frame, 1 rail, 2 rubber, 3 slat, 4 chevron, 5 rivet
def make_belt_corner(bm):
    # Full 1x1 m sub-frame + dark recessed tread deck open on -X and -Y!
    add_box(bm, -0.5, -0.5, 0.0, 0.5, 0.5, 0.05, 0)
    add_box(bm, -0.5, -0.5, 0.04, 0.38, 0.38, 0.095, 2)
    # Radial bevelled rubber turn slats fanning around the inner corner (-0.44, -0.44).
    for deg in (15, 37, 60, 80):
        ang = math.radians(deg)
        cx = -0.44 + 0.44 * math.cos(ang)
        cy = -0.44 + 0.44 * math.sin(ang)
        add_rot_box(bm, cx, cy, 0.05, 0.122, 0.72, 0.11, ang, 3)
    # Crisp amber 90-degree turn chevron sweeping from -X around into -Y!
    add_bevel_slab(bm, -0.34, -0.05, 0.12, 0.12, 0.05, 0.155, 0.015, 4)
    add_bevel_slab(bm, -0.05, -0.30, 0.12, 0.12, 0.05, 0.155, 0.015, 4)
    # Downward arrowhead pointing -Y at (0.035, -0.34).
    add_rot_box(bm, -0.04, -0.26, 0.05, 0.155, 0.18, 0.075, math.radians(-45), 4)
    add_rot_box(bm, 0.11, -0.26, 0.05, 0.155, 0.18, 0.075, math.radians(45), 4)
    # Outer brushed-steel L-shaped guard rails along +Y (top) and +X (right) with diagonal corner plate.
    add_bevel_slab(bm, -0.5, 0.39, 0.5, 0.5, 0.04, 0.195, 0.015, 1)
    add_bevel_slab(bm, 0.39, -0.5, 0.5, 0.5, 0.04, 0.195, 0.015, 1)
    add_rot_box(bm, 0.33, 0.33, 0.04, 0.195, 0.32, 0.14, math.radians(-45), 1)
    # Inner corner steel pivot bollard at (-0.5..-0.39, -0.5..-0.39).
    add_bevel_slab(bm, -0.5, -0.5, -0.38, -0.38, 0.04, 0.20, 0.014, 1)
    add_cyl(bm, -0.44, -0.44, 0.18, 0.225, 0.030, 0.022, 5, segs=8)
    # Matching rail rivets along top and right outer rails.
    for p in (-0.375, -0.125, 0.125, 0.375):
        add_cyl(bm, p, 0.445, 0.185, 0.220, 0.024, 0.017, 5, segs=8)
        add_cyl(bm, 0.445, p, 0.185, 0.220, 0.024, 0.017, 5, segs=8)


save(
    build_merged(
        "belt_corner",
        [belt_frame, belt_rail, belt_rubber, belt_slat, belt_chevron, belt_rivet],
        make_belt_corner,
        size=256,
    ),
    "belt_corner",
)


# Cell 11: Belt T-Merge Junction (main line runs right-to-left -X; side belt merges from -Y!)
def make_belt_tmerge(bm):
    # Full 1x1 m sub-frame + continuous dark rubber tread open on +X, -X, and -Y!
    add_box(bm, -0.5, -0.5, 0.0, 0.5, 0.5, 0.05, 0)
    add_box(bm, -0.5, -0.5, 0.04, 0.5, 0.38, 0.095, 2)
    # Crosswise bevelled rubber slats matching main belt rhythm + merge deck plate.
    for xc in (-0.375, -0.125, 0.125, 0.375):
        add_bevel_slab(bm, xc - 0.085, -0.36, xc + 0.085, 0.36, 0.05, 0.122, 0.014, 3)
    add_bevel_slab(bm, -0.34, -0.48, 0.34, -0.30, 0.05, 0.122, 0.014, 3)
    # Main left-pointing (<) amber chevron along upper-left + curved merge arrow from -Y -> -X!
    add_rot_box(bm, -0.18, 0.15, 0.05, 0.155, 0.22, 0.072, math.radians(42), 4)
    add_rot_box(bm, -0.18, 0.01, 0.05, 0.155, 0.22, 0.072, math.radians(-42), 4)
    # Side-feeder merge stem sweeping up from -Y and bending left (-X) into main line.
    add_bevel_slab(bm, 0.05, -0.40, 0.17, 0.04, 0.05, 0.155, 0.014, 4)
    add_bevel_slab(bm, -0.06, -0.04, 0.17, 0.08, 0.05, 0.155, 0.014, 4)
    add_rot_box(bm, -0.05, 0.08, 0.05, 0.155, 0.14, 0.065, math.radians(42), 4)
    add_rot_box(bm, -0.05, -0.04, 0.05, 0.155, 0.14, 0.065, math.radians(-42), 4)
    # Continuous top brushed-steel rail along +Y (y in [0.39, 0.50]).
    add_bevel_slab(bm, -0.5, 0.39, 0.5, 0.5, 0.04, 0.195, 0.015, 1)
    for xc in (-0.375, -0.125, 0.125, 0.375):
        add_cyl(bm, xc, 0.445, 0.185, 0.220, 0.024, 0.017, 5, segs=8)
    # Two short corner steel guard bumpers flanking the open -Y feeder mouth (ZERO blocking rail!).
    for x0, x1, rx in ((-0.5, -0.38, -0.44), (0.38, 0.5, 0.44)):
        add_bevel_slab(bm, x0, -0.5, x1, -0.38, 0.04, 0.20, 0.014, 1)
        add_cyl(bm, rx, -0.44, 0.18, 0.225, 0.028, 0.020, 5, segs=8)


save(
    build_merged(
        "belt_tmerge",
        [belt_frame, belt_rail, belt_rubber, belt_slat, belt_chevron, belt_rivet],
        make_belt_tmerge,
        size=256,
    ),
    "belt_tmerge",
)

result = [os.path.relpath(path, args["assets"]) for path in models]
