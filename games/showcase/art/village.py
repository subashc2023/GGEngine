# SPDX-License-Identifier: GPL-3.0-or-later
"""The village scene's crops, villagers and non-solid props (`village.art`).

Cells in `village.art`'s order (4 columns x 3 rows, oblique 64 px/m, Frame::Tile(1.0)):
  0: Golden wheat sheaves on furrowed garden soil
  1: Crisp layered green cabbages in rows
  2: Staked ripe red tomatoes on trellised vines
  3: Blooming purple lavender & herb rows
  4: Ada  — warm amber-gold hooded cloak & courier satchel
  5: Bram — cobalt craftsman's tunic, tool belt & flat cap
  6: Cleo — coral-red dress, cream apron & auburn hair bun
  7: Dov  — emerald gardener's tunic & wide straw sunhat
  8: Eli  — plum shopkeeper's coat, ivory collar & gold ledger sash
  9: Stone village well with timber canopy, windlass & bucket
  10: Market stall fruit & goods stand with striped awning
  11: Wrought-iron village street lantern post with glowing amber globe
  12: Cozy cottage wooden bed with warm quilt & linen pillow
  13: Cottage oak dining table with runner, bread loaf, blue pitcher & stools
  14: Wooden merchant shop counter with brass balance scale & cloth bolt
  15: Clear padding cell (`clear.glb`)
"""

import math
import os
import random

import bmesh
import bpy
from mathutils import Matrix, Vector

out = os.path.join(args["assets"], "art", ".village")
gg.empty()
models = []


def save(ob, stem):
    models.append(gg.export_glb(ob, os.path.join(out, f"{stem}.glb")))


def mat_cloth(name, color, roughness=0.86, seed=1):
    """Soft woven fabric with subtle organic folds and color depth."""
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    tree = mat.node_tree
    bsdf = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    coords = tree.nodes.new("ShaderNodeTexCoord")
    shift = tree.nodes.new("ShaderNodeVectorMath")
    shift.operation = "ADD"
    tree.links.new(coords.outputs["Object"], shift.inputs[0])
    shift.inputs[1].default_value = (seed * 9.7, seed * 4.3, seed * 2.1)
    n = tree.nodes.new("ShaderNodeTexNoise")
    tree.links.new(shift.outputs["Vector"], n.inputs["Vector"])
    n.inputs["Scale"].default_value = 9.0
    n.inputs["Detail"].default_value = 3.0
    ramp = tree.nodes.new("ShaderNodeValToRGB")
    ramp.color_ramp.elements[0].position = 0.28
    ramp.color_ramp.elements[0].color = (*(c * 0.76 for c in color), 1.0)
    ramp.color_ramp.elements[1].position = 0.74
    ramp.color_ramp.elements[1].color = (*(min(1.0, c * 1.14) for c in color), 1.0)
    tree.links.new(n.outputs["Fac"], ramp.inputs["Fac"])
    tree.links.new(ramp.outputs["Color"], bsdf.inputs["Base Color"])
    bsdf.inputs["Roughness"].default_value = roughness
    bsdf.inputs["Metallic"].default_value = 0.0
    bump = tree.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = 0.35
    bump.inputs["Distance"].default_value = 0.012
    tree.links.new(n.outputs["Fac"], bump.inputs["Height"])
    tree.links.new(bump.outputs["Normal"], bsdf.inputs["Normal"])
    return mat


def mat_organic(name, color, roughness=0.72, bump_strength=0.45, scale=14.0, seed=1):
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    tree = mat.node_tree
    bsdf = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    coords = tree.nodes.new("ShaderNodeTexCoord")
    shift = tree.nodes.new("ShaderNodeVectorMath")
    shift.operation = "ADD"
    tree.links.new(coords.outputs["Object"], shift.inputs[0])
    shift.inputs[1].default_value = (seed * 13.1, seed * 7.9, seed * 3.7)
    n = tree.nodes.new("ShaderNodeTexNoise")
    tree.links.new(shift.outputs["Vector"], n.inputs["Vector"])
    n.inputs["Scale"].default_value = scale
    n.inputs["Detail"].default_value = 4.0
    ramp = tree.nodes.new("ShaderNodeValToRGB")
    ramp.color_ramp.elements[0].position = 0.25
    ramp.color_ramp.elements[0].color = (*(c * 0.68 for c in color), 1.0)
    ramp.color_ramp.elements[1].position = 0.78
    ramp.color_ramp.elements[1].color = (*(min(1.0, c * 1.24) for c in color), 1.0)
    tree.links.new(n.outputs["Fac"], ramp.inputs["Fac"])
    tree.links.new(ramp.outputs["Color"], bsdf.inputs["Base Color"])
    bsdf.inputs["Roughness"].default_value = roughness
    bump = tree.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = bump_strength
    bump.inputs["Distance"].default_value = 0.015
    tree.links.new(n.outputs["Fac"], bump.inputs["Height"])
    tree.links.new(bump.outputs["Normal"], bsdf.inputs["Normal"])
    return mat


def mat_plain(name, color, roughness=0.45, metallic=0.0):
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


def add_cyl(bm, x, y, z0, z1, r1, r2, slot, segs=12, smooth=True, tilt=(0.0, 0.0)):
    mat = (
        Matrix.Translation((x, y, (z0 + z1) * 0.5))
        @ Matrix.Rotation(tilt[0], 4, "X")
        @ Matrix.Rotation(tilt[1], 4, "Y")
    )
    made = bmesh.ops.create_cone(
        bm,
        cap_ends=True,
        cap_tris=False,
        segments=segs,
        radius1=r1,
        radius2=r2,
        depth=z1 - z0,
        matrix=mat,
    )
    for f in {f for v in made["verts"] for f in v.link_faces}:
        f.material_index = slot
        f.smooth = smooth


def add_sphere(bm, cx, cy, cz, rx, ry, rz, slot, sub=2, smooth=True):
    mat = Matrix.Translation((cx, cy, cz)) @ Matrix.Diagonal((rx, ry, rz, 1.0))
    made = bmesh.ops.create_icosphere(bm, subdivisions=sub, radius=1.0, matrix=mat)
    for f in {f for v in made["verts"] for f in v.link_faces}:
        f.material_index = slot
        f.smooth = smooth


def add_furrowed_soil(bm, slot):
    """Rich tilled garden bed spanning the full 1x1 m tile with 3 soil mounds along X."""
    add_box(bm, -0.5, -0.5, 0.0, 0.5, 0.5, 0.045, slot)
    for yc in (-0.31, 0.0, 0.31):
        pts = [
            (yc - 0.145, 0.035),
            (yc + 0.145, 0.035),
            (yc + 0.095, 0.095),
            (yc - 0.095, 0.095),
        ]
        near = [bm.verts.new((-0.5, y, z)) for y, z in pts]
        far = [bm.verts.new((0.5, y, z)) for y, z in pts]
        faces = [bm.faces.new(list(reversed(near))), bm.faces.new(far)]
        for k in range(4):
            j = (k + 1) % 4
            faces.append(bm.faces.new((near[k], near[j], far[j], far[k])))
        for f in faces:
            f.material_index = slot


def build_prop(name, materials, builder, size=256, merge=False, ao=True):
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
        bmesh.ops.triangulate(bm, faces=bm.faces[:])
        bm.to_mesh(mesh)
    finally:
        bm.free()
    if merge:
        gg.kit._merge(ob)
    gg.finish(ob, name, size=size, ao=ao, samples=16)
    return ob


# Shared organic / structural materials.
soil_mat = mat_organic("v_soil", (0.12, 0.072, 0.036), roughness=0.95, bump_strength=0.65, scale=18.0, seed=1)
wood_stake = gg.materials.wood("v_stake_wood", color=(0.20, 0.11, 0.045), seed=2)
wood_dark = gg.materials.wood("v_dark_wood", color=(0.085, 0.045, 0.018), seed=3)
stone_well = gg.materials.stone("v_well_stone", color=(0.30, 0.29, 0.26), moss=(0.08, 0.15, 0.04), seed=4)
roof_shingle = gg.materials.ground("v_roof_shingle", "roof", seed=5)
wrought_iron = mat_plain("v_wrought_iron", (0.09, 0.095, 0.11), roughness=0.40, metallic=0.55)
brass_mat = mat_plain("v_brass", (0.78, 0.56, 0.14), roughness=0.28, metallic=0.62)
lantern_glow = mat_plain("v_lantern_glow", (1.0, 0.86, 0.36), roughness=0.14, metallic=0.02)

# ---------------------------------------------------------------------------
# Cell 0: Golden Wheat Sheaves
# ---------------------------------------------------------------------------
wheat_stalk = mat_organic("v_wheat_stalk", (0.58, 0.42, 0.09), roughness=0.78, bump_strength=0.35, seed=11)
wheat_ear = mat_organic("v_wheat_ear", (0.86, 0.64, 0.14), roughness=0.68, bump_strength=0.55, scale=28.0, seed=12)


def make_wheat(bm):
    add_furrowed_soil(bm, 0)
    rng = random.Random(101)
    # 3 dense sheaves per row across 2 staggered rows = lush sunlit golden crop!
    spots = [
        (-0.34, -0.26), (-0.02, -0.28), (0.31, -0.25),
        (-0.30, 0.04), (0.04, 0.02), (0.34, 0.05),
        (-0.28, 0.30), (0.06, 0.28), (0.32, 0.29),
    ]
    for cx, cy in spots:
        for _ in range(4):
            ox = cx + rng.uniform(-0.09, 0.09)
            oy = cy + rng.uniform(-0.08, 0.08)
            ox = max(-0.44, min(0.44, ox))
            oy = max(-0.44, min(0.44, oy))
            h = rng.uniform(0.36, 0.56)
            tx = rng.uniform(-0.28, 0.28)
            ty = rng.uniform(-0.28, 0.28)
            add_cyl(bm, ox, oy, 0.06, 0.06 + h * 0.72, 0.020, 0.013, 1, segs=6, tilt=(tx, ty))
            # Plump golden wheat head nodding at top of stalk.
            ex = ox + math.sin(ty) * (h * 0.45)
            ey = oy - math.sin(tx) * (h * 0.45)
            ez = 0.06 + h * 0.78
            add_sphere(bm, max(-0.44, min(0.44, ex)), max(-0.44, min(0.44, ey)), ez, 0.042, 0.036, 0.105, 2, sub=1)


save(build_prop("crop_wheat", [soil_mat, wheat_stalk, wheat_ear], make_wheat, size=256), "crop_wheat")

# ---------------------------------------------------------------------------
# Cell 1: Crisp Green Cabbages in Rows
# ---------------------------------------------------------------------------
cab_outer = mat_organic("v_cab_outer", (0.07, 0.30, 0.065), roughness=0.62, bump_strength=0.45, seed=21)
cab_inner = mat_organic("v_cab_inner", (0.28, 0.58, 0.16), roughness=0.52, bump_strength=0.40, seed=22)


def make_cabbage(bm):
    add_furrowed_soil(bm, 0)
    rng = random.Random(202)
    centers = [
        (-0.31, -0.25), (0.01, -0.24), (0.31, -0.26),
        (-0.30, 0.23), (0.02, 0.25), (0.32, 0.24),
    ]
    for cx, cy in centers:
        # 5 ruffled dark outer rosette leaves radiating from base.
        phase = rng.uniform(0, 6.28)
        for k in range(5):
            a = phase + k * 2.0 * math.pi / 5.0
            lx = max(-0.46, min(0.46, cx + 0.095 * math.cos(a)))
            ly = max(-0.46, min(0.46, cy + 0.095 * math.sin(a)))
            add_sphere(bm, lx, ly, 0.145, 0.095, 0.095, 0.055, 1, sub=1)
        # Bright crisp layered lime-green cabbage heart.
        add_sphere(bm, cx, cy, 0.20, 0.105, 0.105, 0.095, 2, sub=2)
        add_sphere(bm, cx + 0.015, cy - 0.015, 0.255, 0.072, 0.070, 0.055, 2, sub=1)


save(build_prop("crop_cabbage", [soil_mat, cab_outer, cab_inner], make_cabbage, size=256), "crop_cabbage")

# ---------------------------------------------------------------------------
# Cell 2: Staked Ripe Red Tomatoes
# ---------------------------------------------------------------------------
vine_leaf = mat_organic("v_vine_leaf", (0.055, 0.24, 0.05), roughness=0.68, bump_strength=0.5, seed=31)
tomato_red = mat_plain("v_tomato_red", (0.86, 0.055, 0.035), roughness=0.22, metallic=0.0)


def make_tomato(bm):
    add_furrowed_soil(bm, 0)
    # Three upright timber garden stakes + twine rail.
    for sx in (-0.30, 0.0, 0.30):
        add_cyl(bm, sx, 0.04, 0.05, 0.72, 0.028, 0.022, 1, segs=6, smooth=False)
    add_box(bm, -0.34, 0.02, 0.42, 0.34, 0.06, 0.46, 1)
    # Bushy green leafy tomato foliage clusters climbing the stakes.
    foliage = [
        (-0.28, -0.04, 0.26, 0.16, 0.15, 0.15),
        (-0.26, 0.06, 0.48, 0.14, 0.13, 0.14),
        (0.0, -0.05, 0.30, 0.18, 0.16, 0.17),
        (0.02, 0.05, 0.54, 0.15, 0.14, 0.14),
        (0.29, -0.04, 0.27, 0.16, 0.15, 0.15),
        (0.27, 0.06, 0.49, 0.14, 0.13, 0.14),
        (-0.14, -0.14, 0.20, 0.13, 0.13, 0.11),
        (0.16, -0.14, 0.21, 0.13, 0.13, 0.11),
    ]
    for cx, cy, cz, rx, ry, rz in foliage:
        add_sphere(bm, cx, cy, cz, rx, ry, rz, 2, sub=2)
    # 11 plump glossy ripe red tomatoes popping out in front (-Y) and top!
    tomatoes = [
        (-0.34, -0.15, 0.26, 0.058), (-0.21, -0.17, 0.38, 0.062), (-0.30, -0.06, 0.55, 0.055),
        (-0.07, -0.18, 0.24, 0.062), (0.04, -0.18, 0.42, 0.065), (-0.03, -0.08, 0.60, 0.055),
        (0.14, -0.16, 0.30, 0.058), (0.28, -0.17, 0.25, 0.060), (0.35, -0.12, 0.44, 0.062),
        (0.24, -0.05, 0.56, 0.056), (0.09, -0.02, 0.54, 0.054),
    ]
    for tx, ty, tz, r in tomatoes:
        add_sphere(bm, tx, ty, tz, r, r, r * 0.88, 3, sub=2)


save(build_prop("crop_tomato", [soil_mat, wood_stake, vine_leaf, tomato_red], make_tomato, size=256), "crop_tomato")

# ---------------------------------------------------------------------------
# Cell 3: Blooming Purple Lavender & Herb Rows
# ---------------------------------------------------------------------------
lav_leaf = mat_organic("v_lav_leaf", (0.11, 0.25, 0.15), roughness=0.78, bump_strength=0.45, seed=41)
lav_bloom = mat_organic("v_lav_bloom", (0.44, 0.16, 0.78), roughness=0.60, bump_strength=0.50, scale=22.0, seed=42)
lav_tip = mat_organic("v_lav_tip", (0.62, 0.30, 0.94), roughness=0.55, bump_strength=0.40, scale=24.0, seed=43)


def make_lavender(bm):
    add_furrowed_soil(bm, 0)
    rng = random.Random(303)
    tufts = [
        (-0.30, -0.23), (0.0, -0.24), (0.30, -0.23),
        (-0.29, 0.21), (0.01, 0.22), (0.30, 0.21),
    ]
    for cx, cy in tufts:
        # Silvery-sage herb cushion at base.
        add_sphere(bm, cx, cy, 0.16, 0.15, 0.14, 0.11, 1, sub=2)
        # 6 upright blooming purple lavender flower spikes per tuft.
        for k in range(6):
            a = k * math.pi / 3.0 + rng.uniform(-0.3, 0.3)
            r = rng.uniform(0.03, 0.10)
            sx = max(-0.45, min(0.45, cx + r * math.cos(a)))
            sy = max(-0.45, min(0.45, cy + r * math.sin(a)))
            h = rng.uniform(0.32, 0.46)
            add_cyl(bm, sx, sy, 0.14, h, 0.018, 0.014, 1, segs=5)
            slot = 2 if k % 2 == 0 else 3
            add_sphere(bm, sx, sy, h + 0.05, 0.038, 0.036, 0.095, slot, sub=1)


save(build_prop("crop_lavender", [soil_mat, lav_leaf, lav_bloom, lav_tip], make_lavender, size=256), "crop_lavender")

# ---------------------------------------------------------------------------
# Cells 4..8: 5 Distinct Oblique Villagers (Ada, Bram, Cleo, Dov, Eli)
# ---------------------------------------------------------------------------
skin_warm = mat_plain("v_skin_warm", (0.76, 0.50, 0.36), roughness=0.65)
skin_tan = mat_plain("v_skin_tan", (0.66, 0.41, 0.27), roughness=0.65)
skin_fair = mat_plain("v_skin_fair", (0.82, 0.58, 0.44), roughness=0.65)
eye_dark = mat_plain("v_eye_dark", (0.025, 0.022, 0.028), roughness=0.25)
boot_brown = mat_cloth("v_boot_brown", (0.14, 0.07, 0.03), roughness=0.72, seed=51)
boot_dark = mat_cloth("v_boot_dark", (0.06, 0.055, 0.06), roughness=0.68, seed=52)
leather_bag = mat_cloth("v_leather", (0.28, 0.13, 0.05), roughness=0.64, seed=53)
cream_cloth = mat_cloth("v_cream", (0.88, 0.84, 0.74), roughness=0.84, seed=54)


def add_villager_base(bm, skin_slot, boot_slot, pants_slot, torso_slot, head_z=0.86, skirt=False):
    """Builds charming stylized oblique villager anatomy facing -Y (front)."""
    # Boots.
    add_sphere(bm, -0.10, -0.02, 0.08, 0.075, 0.10, 0.08, boot_slot, sub=2)
    add_sphere(bm, 0.10, -0.02, 0.08, 0.075, 0.10, 0.08, boot_slot, sub=2)
    if skirt:
        # Flared dress skirt.
        add_cyl(bm, 0.0, 0.0, 0.12, 0.50, 0.27, 0.17, pants_slot, segs=14)
    else:
        # Trousers legs.
        add_cyl(bm, -0.10, 0.0, 0.12, 0.42, 0.072, 0.085, pants_slot, segs=10)
        add_cyl(bm, 0.10, 0.0, 0.12, 0.42, 0.072, 0.085, pants_slot, segs=10)
        add_sphere(bm, 0.0, 0.0, 0.40, 0.18, 0.14, 0.10, pants_slot, sub=2)
    # Torso.
    add_cyl(bm, 0.0, 0.0, 0.42, 0.75, 0.185, 0.175, torso_slot, segs=14)
    add_sphere(bm, 0.0, 0.0, 0.72, 0.195, 0.145, 0.095, torso_slot, sub=2)
    # Arms + hands.
    for sign in (-1.0, 1.0):
        add_cyl(bm, sign * 0.22, -0.01, 0.46, 0.70, 0.055, 0.065, torso_slot, segs=10, tilt=(0.0, sign * 0.22))
        add_sphere(bm, sign * 0.24, -0.03, 0.44, 0.055, 0.055, 0.055, skin_slot, sub=1)
    # Neck & head.
    add_cyl(bm, 0.0, 0.0, 0.74, 0.82, 0.065, 0.065, skin_slot, segs=10)
    add_sphere(bm, 0.0, 0.0, head_z + 0.07, 0.165, 0.155, 0.165, skin_slot, sub=2)
    # Crisp dark expressive eyes facing -Y so faces read even zoomed out!
    add_sphere(bm, -0.058, -0.142, head_z + 0.075, 0.024, 0.018, 0.028, 1, sub=1)
    add_sphere(bm, 0.058, -0.142, head_z + 0.075, 0.024, 0.018, 0.028, 1, sub=1)


# Cell 4: Ada — warm amber-gold cloak & courier satchel
ada_cloak = mat_cloth("v_ada_cloak", (0.86, 0.48, 0.06), roughness=0.80, seed=61)
ada_pants = mat_cloth("v_ada_pants", (0.16, 0.13, 0.11), roughness=0.88, seed=62)
ada_hair = mat_cloth("v_ada_hair", (0.24, 0.11, 0.045), roughness=0.76, seed=63)


def make_ada(bm):
    # Slots: 0 skin, 1 eye, 2 boot, 3 pants, 4 cream tunic, 5 cloak, 6 satchel, 7 hair, 8 brass
    add_villager_base(bm, 0, 2, 3, 4)
    # Draped amber-gold traveler's cloak framing shoulders & sides, parted down the front so her
    # crisp cream tunic & leather courier strap read clearly!
    add_cyl(bm, 0.0, 0.08, 0.22, 0.74, 0.27, 0.20, 5, segs=14)
    for sign in (-1.0, 1.0):
        add_cyl(bm, sign * 0.15, -0.02, 0.26, 0.73, 0.13, 0.11, 5, segs=10)
    add_sphere(bm, 0.0, 0.03, 0.75, 0.24, 0.18, 0.10, 5, sub=2)
    # Golden cloak clasp at collarbone.
    add_sphere(bm, 0.0, -0.175, 0.71, 0.038, 0.028, 0.038, 8, sub=1)
    # Chestnut hair cap & side braid.
    add_sphere(bm, 0.0, 0.02, 0.99, 0.178, 0.170, 0.125, 7, sub=2)
    add_sphere(bm, -0.13, -0.02, 0.84, 0.055, 0.055, 0.10, 7, sub=1)
    # Rich dark chestnut leather courier satchel slung at right hip (+X) with brass buckle.
    add_box(bm, 0.19, -0.11, 0.32, 0.35, 0.08, 0.54, 6)
    add_box(bm, 0.23, -0.125, 0.42, 0.31, -0.09, 0.48, 8)
    add_cyl(bm, 0.04, -0.15, 0.46, 0.74, 0.028, 0.028, 6, segs=6, tilt=(0.0, -0.58))


save(
    build_prop("ada", [skin_warm, eye_dark, boot_brown, ada_pants, cream_cloth, ada_cloak, leather_bag, ada_hair, brass_mat], make_ada),
    "ada",
)

# Cell 5: Bram — cobalt tunic & craftsman's cap
bram_tunic = mat_cloth("v_bram_tunic", (0.09, 0.30, 0.80), roughness=0.82, seed=71)
bram_pants = mat_cloth("v_bram_pants", (0.13, 0.14, 0.17), roughness=0.88, seed=72)
bram_cap = mat_cloth("v_bram_cap", (0.16, 0.22, 0.34), roughness=0.80, seed=73)
bram_hair = mat_cloth("v_bram_hair", (0.18, 0.12, 0.06), roughness=0.80, seed=74)


def make_bram(bm):
    # Slots: 0 skin, 1 eye, 2 boot, 3 pants, 4 tunic, 5 cap, 6 belt/leather, 7 hair, 8 brass, 9 wood
    add_villager_base(bm, 0, 2, 3, 4)
    # Sturdy leather tool belt + brass buckle.
    add_cyl(bm, 0.0, 0.0, 0.41, 0.49, 0.205, 0.205, 6, segs=14)
    add_box(bm, -0.055, -0.215, 0.415, 0.055, -0.175, 0.495, 8)
    # Rolled apron/work sash & craftsman's wooden mallet at right side.
    add_cyl(bm, 0.25, -0.04, 0.28, 0.48, 0.022, 0.022, 9, segs=8)
    add_box(bm, 0.19, -0.09, 0.24, 0.31, 0.01, 0.33, 9)
    # Short hair + jaunty flat craftsman's cap raised cleanly above his eyes!
    add_sphere(bm, 0.0, 0.04, 0.98, 0.168, 0.160, 0.10, 7, sub=2)
    add_sphere(bm, 0.0, 0.03, 1.08, 0.20, 0.19, 0.085, 5, sub=2)
    add_sphere(bm, 0.0, -0.12, 1.05, 0.145, 0.085, 0.024, 5, sub=1)


save(
    build_prop("bram", [skin_tan, eye_dark, boot_dark, bram_pants, bram_tunic, bram_cap, leather_bag, bram_hair, brass_mat, wood_stake], make_bram),
    "bram",
)

# Cell 6: Cleo — coral-red dress & cream apron
cleo_dress = mat_cloth("v_cleo_dress", (0.86, 0.16, 0.16), roughness=0.80, seed=81)
cleo_hair = mat_cloth("v_cleo_hair", (0.40, 0.13, 0.045), roughness=0.72, seed=82)


def make_cleo(bm):
    # Slots: 0 skin, 1 eye, 2 boot, 3 dress, 4 cream apron, 5 hair
    add_villager_base(bm, 0, 2, 3, 3, skirt=True)
    # Puffed coral shoulders.
    add_sphere(bm, -0.19, 0.0, 0.70, 0.085, 0.085, 0.085, 3, sub=1)
    add_sphere(bm, 0.19, 0.0, 0.70, 0.085, 0.085, 0.085, 3, sub=1)
    # Crisp cream bib apron covering front of dress + waist tie!
    add_box(bm, -0.13, -0.20, 0.44, 0.13, -0.12, 0.67, 4)
    add_cyl(bm, 0.0, -0.04, 0.17, 0.48, 0.25, 0.175, 4, segs=12)
    add_cyl(bm, 0.0, 0.0, 0.45, 0.51, 0.195, 0.195, 4, segs=14)
    # Auburn hair + high bun & coral ribbon bow!
    add_sphere(bm, 0.0, 0.02, 0.98, 0.178, 0.170, 0.13, 5, sub=2)
    add_sphere(bm, 0.0, 0.06, 1.11, 0.105, 0.095, 0.095, 5, sub=2)
    add_sphere(bm, 0.0, -0.02, 1.07, 0.09, 0.045, 0.045, 3, sub=1)


save(
    build_prop("cleo", [skin_fair, eye_dark, boot_brown, cleo_dress, cream_cloth, cleo_hair], make_cleo),
    "cleo",
)

# Cell 7: Dov — emerald gardener's tunic & wide straw sunhat
dov_tunic = mat_cloth("v_dov_tunic", (0.06, 0.50, 0.18), roughness=0.82, seed=91)
dov_pants = mat_cloth("v_dov_pants", (0.26, 0.17, 0.09), roughness=0.88, seed=92)
dov_hat = mat_organic("v_straw_hat", (0.82, 0.64, 0.20), roughness=0.84, bump_strength=0.55, scale=26.0, seed=93)
dov_band = mat_cloth("v_hat_band", (0.04, 0.24, 0.09), roughness=0.80, seed=94)


def make_dov(bm):
    # Slots: 0 skin, 1 eye, 2 boot, 3 pants, 4 tunic, 5 straw hat, 6 hat band, 7 brass
    add_villager_base(bm, 0, 2, 3, 4)
    # Brown gardening overalls straps & bib pocket.
    add_box(bm, -0.12, -0.19, 0.44, 0.12, -0.14, 0.62, 3)
    add_box(bm, -0.11, -0.185, 0.58, -0.06, -0.13, 0.74, 3)
    add_box(bm, 0.06, -0.185, 0.58, 0.11, -0.13, 0.74, 3)
    add_sphere(bm, -0.085, -0.195, 0.61, 0.022, 0.018, 0.022, 7, sub=1)
    add_sphere(bm, 0.085, -0.195, 0.61, 0.022, 0.018, 0.022, 7, sub=1)
    # Unmistakable wide golden woven straw sunhat!
    add_cyl(bm, 0.0, 0.0, 0.99, 1.035, 0.36, 0.34, 5, segs=16)
    add_cyl(bm, 0.0, 0.0, 1.03, 1.08, 0.195, 0.185, 6, segs=14)
    add_cyl(bm, 0.0, 0.0, 1.07, 1.18, 0.18, 0.13, 5, segs=14)


save(
    build_prop("dov", [skin_warm, eye_dark, boot_brown, dov_pants, dov_tunic, dov_hat, dov_band, brass_mat], make_dov),
    "dov",
)

# Cell 8: Eli — plum shopkeeper's coat & ledger sash
eli_coat = mat_cloth("v_eli_coat", (0.42, 0.10, 0.48), roughness=0.78, seed=101)
eli_pants = mat_cloth("v_eli_pants", (0.14, 0.11, 0.16), roughness=0.88, seed=102)
eli_sash = mat_cloth("v_eli_sash", (0.86, 0.66, 0.14), roughness=0.60, seed=103)
eli_hair = mat_cloth("v_eli_hair", (0.68, 0.70, 0.74), roughness=0.76, seed=104)
eli_ledger = mat_cloth("v_eli_ledger", (0.48, 0.08, 0.10), roughness=0.65, seed=105)


def make_eli(bm):
    # Slots: 0 skin, 1 eye, 2 boot, 3 pants, 4 coat, 5 cream collar, 6 gold sash, 7 hair, 8 ledger
    add_villager_base(bm, 0, 2, 3, 4)
    # Long tailored plum coat hem flaring around thighs.
    add_cyl(bm, 0.0, 0.01, 0.24, 0.46, 0.225, 0.19, 4, segs=14)
    # Crisp ivory shopkeeper's shirt collar V.
    add_box(bm, -0.075, -0.19, 0.62, 0.075, -0.13, 0.76, 5)
    # Diagonal gold-trimmed ledger sash across torso!
    add_cyl(bm, 0.0, -0.14, 0.44, 0.74, 0.042, 0.042, 6, segs=8, tilt=(0.0, 0.56))
    add_cyl(bm, 0.0, 0.0, 0.43, 0.49, 0.205, 0.205, 6, segs=14)
    # Burgundy leather ledger book tucked under left arm (-X).
    add_box(bm, -0.33, -0.11, 0.40, -0.19, 0.08, 0.60, 8)
    add_box(bm, -0.31, -0.12, 0.42, -0.21, 0.07, 0.58, 5)
    # Neat swept silver-grey hair.
    add_sphere(bm, 0.0, 0.02, 0.99, 0.175, 0.168, 0.125, 7, sub=2)
    add_sphere(bm, 0.0, -0.05, 1.05, 0.14, 0.12, 0.065, 7, sub=1)


save(
    build_prop("eli", [skin_fair, eye_dark, boot_dark, eli_pants, eli_coat, cream_cloth, eli_sash, eli_hair, eli_ledger], make_eli),
    "eli",
)

# ---------------------------------------------------------------------------
# Cell 9: Stone Village Well with Timber Canopy & Bucket
# ---------------------------------------------------------------------------
well_water = mat_plain("v_well_water", (0.04, 0.22, 0.34), roughness=0.14, metallic=0.08)
rope_mat = mat_organic("v_rope", (0.48, 0.36, 0.18), roughness=0.92, bump_strength=0.6, seed=111)
bucket_wood = gg.materials.wood("v_bucket_wood", color=(0.24, 0.13, 0.05), seed=112)


def make_well(bm):
    # Slots: 0 stone_well, 1 well_water, 2 wood_stake, 3 wood_dark, 4 roof_shingle, 5 rope, 6 bucket, 7 iron
    # Circular fieldstone well wall + thicker top stone coping rim.
    add_cyl(bm, 0.0, 0.0, 0.0, 0.36, 0.40, 0.38, 0, segs=14, smooth=False)
    add_cyl(bm, 0.0, 0.0, 0.34, 0.44, 0.43, 0.43, 0, segs=14, smooth=False)
    # Shimmering blue water disk nestled inside rim.
    add_cyl(bm, 0.0, 0.0, 0.41, 0.455, 0.30, 0.30, 1, segs=14, smooth=True)
    # Twin stout timber canopy posts standing on opposite sides.
    for sx in (-0.36, 0.36):
        add_box(bm, sx - 0.045, -0.045, 0.40, sx + 0.045, 0.045, 0.94, 3)
    # Windlass axle bar, iron crank handle, wound rope & hanging wooden bucket visible over water!
    add_box(bm, -0.38, -0.06, 0.74, 0.38, 0.00, 0.80, 2)
    add_box(bm, -0.14, -0.085, 0.72, 0.14, 0.025, 0.82, 5)
    add_box(bm, 0.38, -0.05, 0.75, 0.46, -0.01, 0.79, 7)
    add_box(bm, 0.43, -0.05, 0.75, 0.47, -0.01, 0.89, 7)
    add_cyl(bm, 0.0, -0.04, 0.56, 0.74, 0.018, 0.018, 5, segs=6)
    add_cyl(bm, 0.0, -0.06, 0.45, 0.62, 0.095, 0.115, 6, segs=10, smooth=False)
    add_cyl(bm, 0.0, -0.06, 0.58, 0.62, 0.120, 0.120, 7, segs=10, smooth=False)
    # Pitched gabled shingle canopy roof lifted cleanly so the bucket & water peek underneath!
    ridge_z, eaves_z = 1.24, 0.95
    pitch = math.atan2(ridge_z - eaves_z, 0.32)
    slope = math.hypot(0.32, ridge_z - eaves_z) + 0.04
    for sign in (-1.0, 1.0):
        turn = Matrix.Rotation(-sign * pitch, 4, "X")
        mid = (0.0, 0.04 + sign * slope * 0.5 * math.cos(pitch), ridge_z - slope * 0.5 * math.sin(pitch))
        mat = Matrix.Translation(mid) @ turn @ Matrix.Diagonal((0.92, slope, 0.065, 1.0))
        made = bmesh.ops.create_cube(bm, size=1.0, matrix=mat)
        for f in {f for v in made["verts"] for f in v.link_faces}:
            f.material_index = 4
    # Dark timber roof ridge beam.
    add_box(bm, -0.47, -0.01, ridge_z - 0.02, 0.47, 0.09, ridge_z + 0.06, 3)


save(
    build_prop(
        "well",
        [stone_well, well_water, wood_stake, wood_dark, roof_shingle, rope_mat, bucket_wood, wrought_iron],
        make_well,
        size=512,
        merge=True,
    ),
    "well",
)

# ---------------------------------------------------------------------------
# Cell 10: Market Stall Goods Crate & Fruit Stand
# ---------------------------------------------------------------------------
awning_red = mat_cloth("v_awning_red", (0.78, 0.12, 0.10), roughness=0.80, seed=121)
apple_red = mat_plain("v_apple_red", (0.82, 0.06, 0.04), roughness=0.26)
orange_fruit = mat_plain("v_orange_fruit", (0.94, 0.44, 0.04), roughness=0.34)
melon_green = mat_organic("v_melon_green", (0.14, 0.48, 0.12), roughness=0.40, seed=122)
crate_wood = gg.materials.boards("v_crate_wood", (0.24, 0.13, 0.055), width=0.09, length=1.0, along="X", across="Z", seed=123)


def make_market_stall(bm):
    # Slots: 0 crate_wood, 1 wood_dark, 2 awning_red, 3 cream_cloth, 4 apple, 5 orange, 6 melon
    # Timber stall base counter & corner frame posts (pulled forward so produce shines!).
    add_box(bm, -0.46, -0.42, 0.0, 0.46, 0.24, 0.42, 0)
    add_box(bm, -0.48, -0.44, 0.40, 0.48, 0.26, 0.46, 1)
    for sx in (-0.43, 0.43):
        add_box(bm, sx - 0.03, -0.40, 0.44, sx + 0.03, -0.34, 0.94, 1)
        add_box(bm, sx - 0.03, 0.20, 0.44, sx + 0.03, 0.26, 1.12, 1)
    # Three display produce bins pulled to the front edge, overflowing with vibrant fruits!
    bins = [(-0.30, 4), (0.0, 5), (0.30, 6)]
    for bx, fslot in bins:
        add_box(bm, bx - 0.135, -0.40, 0.45, bx + 0.135, -0.02, 0.55, 1)
        for ox, oy, oz in (
            (-0.065, -0.31, 0.57), (0.055, -0.30, 0.57), (0.0, -0.18, 0.58),
            (-0.06, -0.10, 0.58), (0.065, -0.11, 0.57), (0.0, -0.24, 0.65),
            (-0.05, -0.22, 0.63), (0.05, -0.20, 0.63),
        ):
            r = 0.062 if fslot == 6 else 0.054
            add_sphere(bm, bx + ox, oy, oz, r, r, r * 0.92, fslot, sub=1)
    # Festive striped red-and-cream sloped awning set back & high so fruits stay 100% visible!
    pitch = 0.28
    for i in range(5):
        x0 = -0.47 + i * (0.94 / 5.0)
        x1 = x0 + (0.94 / 5.0) + 0.002
        mid = ((x0 + x1) * 0.5, 0.12, 1.07)
        mat = Matrix.Translation(mid) @ Matrix.Rotation(pitch, 4, "X") @ Matrix.Diagonal((x1 - x0, 0.48, 0.05, 1.0))
        made = bmesh.ops.create_cube(bm, size=1.0, matrix=mat)
        for f in {f for v in made["verts"] for f in v.link_faces}:
            f.material_index = 2 if i % 2 == 0 else 3


save(
    build_prop(
        "market_stall",
        [crate_wood, wood_dark, awning_red, cream_cloth, apple_red, orange_fruit, melon_green],
        make_market_stall,
        size=512,
    ),
    "market_stall",
)

# ---------------------------------------------------------------------------
# Cell 11: Warm Wrought-Iron Village Street Lantern Post
# ---------------------------------------------------------------------------
def make_lantern(bm):
    # Slots: 0 stone_well, 1 wrought_iron, 2 brass_mat, 3 lantern_glow
    # Cut-stone octagonal pedestal base.
    add_cyl(bm, -0.08, 0.0, 0.0, 0.16, 0.22, 0.18, 0, segs=8, smooth=False)
    add_cyl(bm, -0.08, 0.0, 0.15, 0.22, 0.15, 0.11, 1, segs=8, smooth=False)
    # Tapered wrought-iron pole + decorative collar rings.
    add_cyl(bm, -0.08, 0.0, 0.20, 1.12, 0.055, 0.036, 1, segs=10)
    add_cyl(bm, -0.08, 0.0, 0.55, 0.61, 0.072, 0.072, 1, segs=10)
    add_cyl(bm, -0.08, 0.0, 1.10, 1.24, 0.055, 0.012, 1, segs=8)
    # Curved scroll bracket arm extending +X.
    add_box(bm, -0.08, -0.025, 1.02, 0.24, 0.025, 1.07, 1)
    add_box(bm, -0.06, -0.02, 0.88, 0.10, 0.02, 0.93, 1)
    add_cyl(bm, 0.06, 0.0, 0.88, 1.05, 0.022, 0.022, 1, segs=6, tilt=(0.0, 0.55))
    # Hanging hexagonal brass-and-iron warm amber lantern!
    lx = 0.20
    add_cyl(bm, lx, 0.0, 0.96, 1.05, 0.018, 0.018, 1, segs=6)
    add_cyl(bm, lx, 0.0, 0.90, 0.99, 0.155, 0.050, 1, segs=6, smooth=False)
    add_cyl(bm, lx, 0.0, 0.64, 0.91, 0.115, 0.135, 3, segs=6, smooth=False)
    add_cyl(bm, lx, 0.0, 0.59, 0.65, 0.088, 0.125, 2, segs=6, smooth=False)
    add_cyl(bm, lx, 0.0, 0.52, 0.60, 0.016, 0.052, 1, segs=6, smooth=False)
    # Corner brass ribs around lantern glass so it reads clearly as a framed lamp.
    for k in range(4):
        a = k * math.pi * 0.5 + math.pi * 0.25
        add_cyl(bm, lx + 0.124 * math.cos(a), 0.124 * math.sin(a), 0.63, 0.91, 0.015, 0.017, 2, segs=5)


save(
    build_prop("lantern_post", [stone_well, wrought_iron, brass_mat, lantern_glow], make_lantern, size=256, merge=True),
    "lantern_post",
)

# ---------------------------------------------------------------------------
# Cell 12: Cozy Cottage Bed (house_bed)
# ---------------------------------------------------------------------------
quilt_red = mat_cloth("v_quilt_red", (0.72, 0.22, 0.16), roughness=0.88, seed=131)
quilt_trim = mat_cloth("v_quilt_trim", (0.86, 0.62, 0.18), roughness=0.84, seed=132)
bed_oak = gg.materials.boards("v_bed_oak", (0.18, 0.095, 0.04), width=0.10, length=1.0, along="X", across="Z", seed=133)


def make_house_bed(bm):
    # Slots: 0 bed_oak, 1 wood_dark, 2 cream_cloth, 3 quilt_red, 4 quilt_trim
    # Four sturdy corner bedposts & side rails (x in [-0.42, 0.42], y in [-0.46, 0.46]).
    for sx in (-0.39, 0.39):
        add_box(bm, sx - 0.04, 0.38, 0.0, sx + 0.04, 0.46, 0.66, 1)
        add_box(bm, sx - 0.04, -0.46, 0.0, sx + 0.04, -0.38, 0.42, 1)
    add_box(bm, -0.39, 0.39, 0.14, 0.39, 0.45, 0.58, 0)
    add_box(bm, -0.39, -0.45, 0.14, 0.39, -0.39, 0.36, 0)
    add_box(bm, -0.41, -0.40, 0.12, 0.41, 0.40, 0.28, 0)
    # Crisp linen mattress, plump pillow & folded warm quilt blanket with golden border!
    add_box(bm, -0.36, -0.38, 0.24, 0.36, 0.38, 0.38, 2)
    add_box(bm, -0.38, -0.40, 0.26, 0.38, 0.10, 0.42, 3)
    add_box(bm, -0.385, 0.02, 0.27, 0.385, 0.12, 0.43, 4)
    add_box(bm, -0.385, -0.405, 0.27, 0.385, -0.31, 0.43, 4)
    add_sphere(bm, 0.0, 0.24, 0.42, 0.27, 0.12, 0.08, 2, sub=2)


save(
    build_prop("house_bed", [bed_oak, wood_dark, cream_cloth, quilt_red, quilt_trim], make_house_bed, size=256),
    "house_bed",
)

# ---------------------------------------------------------------------------
# Cell 13: Cottage Oak Dining Table & Twin Stools (house_table)
# ---------------------------------------------------------------------------
table_wood = gg.materials.boards("v_table_wood", (0.24, 0.13, 0.055), width=0.14, length=1.0, along="X", across="Y", seed=141)
pitcher_blue = mat_plain("v_pitcher_blue", (0.16, 0.42, 0.72), roughness=0.26, metallic=0.05)
bread_gold = mat_organic("v_bread_gold", (0.76, 0.44, 0.12), roughness=0.78, bump_strength=0.45, seed=142)


def make_house_table(bm):
    # Slots: 0 table_wood, 1 wood_dark, 2 cream_cloth, 3 pitcher_blue, 4 bread_gold
    # Twin wooden stools flanking table on -Y and +Y.
    for sy in (-0.36, 0.36):
        add_cyl(bm, -0.18, sy, 0.0, 0.24, 0.08, 0.09, 1, segs=8, smooth=False)
        add_cyl(bm, 0.18, sy, 0.0, 0.24, 0.08, 0.09, 1, segs=8, smooth=False)
        add_cyl(bm, -0.18, sy, 0.23, 0.28, 0.115, 0.115, 0, segs=10, smooth=False)
        add_cyl(bm, 0.18, sy, 0.23, 0.28, 0.115, 0.115, 0, segs=10, smooth=False)
    # Four sturdy oak legs + bevelled plank tabletop (x in [-0.46, 0.46], y in [-0.28, 0.28]).
    for sx in (-0.38, 0.38):
        for sy in (-0.21, 0.21):
            add_box(bm, sx - 0.04, sy - 0.04, 0.0, sx + 0.04, sy + 0.04, 0.42, 1)
    add_box(bm, -0.46, -0.28, 0.40, 0.46, 0.28, 0.48, 0)
    # Woven cream linen table runner across center.
    add_box(bm, -0.18, -0.29, 0.47, 0.18, 0.29, 0.495, 2)
    # Ceramic blue water pitcher + fresh golden loaf of bread on the table!
    add_cyl(bm, -0.24, 0.04, 0.48, 0.68, 0.075, 0.055, 3, segs=10)
    add_cyl(bm, -0.24, 0.04, 0.66, 0.72, 0.068, 0.078, 3, segs=10)
    add_sphere(bm, 0.14, -0.02, 0.54, 0.14, 0.095, 0.075, 4, sub=2)


save(
    build_prop("house_table", [table_wood, wood_dark, cream_cloth, pitcher_blue, bread_gold], make_house_table, size=256),
    "house_table",
)

# ---------------------------------------------------------------------------
# Cell 14: Wooden Merchant Shop Counter (shop_counter)
# ---------------------------------------------------------------------------
counter_top = gg.materials.boards("v_counter_top", (0.28, 0.15, 0.06), width=0.14, length=1.0, along="X", across="Y", seed=151)
counter_front = gg.materials.boards("v_counter_front", (0.14, 0.075, 0.03), width=0.12, length=1.0, along="Z", across="X", seed=152)
cloth_bolt = mat_cloth("v_cloth_bolt", (0.78, 0.16, 0.18), roughness=0.80, seed=153)


def make_shop_counter(bm):
    # Slots: 0 counter_top, 1 counter_front, 2 wood_dark, 3 brass_mat, 4 cloth_bolt, 5 cream_cloth
    # Continuous solid panelled oak counter spanning full tile width x in [-0.5, 0.5] so tiles link!
    add_box(bm, -0.5, -0.28, 0.0, 0.5, 0.26, 0.54, 1)
    # Decorative vertical trim stiles & base kickplate.
    add_box(bm, -0.5, -0.30, 0.0, 0.5, -0.27, 0.10, 2)
    for sx in (-0.44, 0.0, 0.44):
        add_box(bm, sx - 0.04, -0.30, 0.08, sx + 0.04, -0.26, 0.54, 2)
    # Overhanging polished timber countertop slab.
    add_box(bm, -0.5, -0.34, 0.52, 0.5, 0.30, 0.60, 0)
    # Merchant brass balance scale on right side + rolled crimson cloth bolt & ledger parchment!
    add_cyl(bm, 0.24, -0.02, 0.60, 0.64, 0.085, 0.070, 3, segs=10)
    add_cyl(bm, 0.24, -0.02, 0.64, 0.86, 0.020, 0.016, 3, segs=8)
    add_box(bm, 0.09, -0.04, 0.82, 0.39, 0.00, 0.85, 3)
    add_cyl(bm, 0.10, -0.02, 0.68, 0.72, 0.065, 0.075, 3, segs=10)
    add_cyl(bm, 0.38, -0.02, 0.68, 0.72, 0.065, 0.075, 3, segs=10)
    # Rolled crimson merchant cloth bolt & cream parcel on left side.
    add_cyl(bm, -0.26, 0.02, 0.60, 0.72, 0.085, 0.085, 4, segs=12, tilt=(0.0, math.pi * 0.5))
    add_box(bm, -0.10, -0.18, 0.60, 0.06, 0.04, 0.65, 5)


save(
    build_prop(
        "shop_counter",
        [counter_top, counter_front, wood_dark, brass_mat, cloth_bolt, cream_cloth],
        make_shop_counter,
        size=256,
    ),
    "shop_counter",
)

# ---------------------------------------------------------------------------
# Cell 15: Clear padding cell (`clear.glb`)
# ---------------------------------------------------------------------------
save(gg.blank("clear"), "clear")

result = [os.path.relpath(path, args["assets"]) for path in models]
