# SPDX-License-Identifier: GPL-3.0-or-later
"""The talk scene's characters, market stall variants and courtyard props, in `talk.art`'s order.

| Cell | Model | What |
|---|---|---|
| 0 | `hero` | Adventurer in cobalt travel cloak, tan scarf, leather pack and boots |
| 1 | `mira` | Market merchant in plum-and-gold dress, cream apron, braided hair and coin pouch |
| 2 | `oak` | Village elder in forest-green robe, silver beard and carved oak walking staff |
| 3 | `pip` | Compact seated ginger tabby cat with perked ears, white chest tuft and curled tail |
| 4 | `stall_0` | Market stall: glowing amber, ruby and emerald apothecary potion bottles |
| 5 | `stall_1` | Market stall: iron broadsword, bossed buckler shield and weapons rack |
| 6 | `stall_2` | Market stall: woven wicker baskets of fruit and colorful spices |
| 7 | `stall_3` | Market stall: rolled colorful cloth bolts and brass-bound gold coin chest |
| 8 | `bench` | Carved oak courtyard bench with scrolled wrought-iron armrests |
| 9 | `cypress` | Sculpted Mediterranean cypress tree in a molded terracotta planter |
| 10 | `goods` | Oak iron-hooped barrel, tilted produce crate and burlap sack cluster |
| 11 | `lantern` | Wrought-iron plaza lantern post on limestone base with warm glowing core |

Baked under `Frame::Tile(1.0)` in the oblique look: front faces `-Y`, `+Z` up. Characters and
props fit cleanly inside `x, y in [-0.46, 0.46]`; market stall tiles span `x in [-0.50, 0.50]` so
adjacent tiles join seamlessly into a continuous six-tile market stand.
"""

import math
import os
import random

import bmesh
import bpy
from mathutils import Matrix, Vector, noise as mnoise

out = os.path.join(args["assets"], "art", ".talk")
gg.empty()
models = []


def one(ob, stem):
    models.append(gg.export_glb(ob, os.path.join(out, f"{stem}.glb")))


def plain(name, color, roughness=0.75, metallic=0.0):
    material = bpy.data.materials.new(name)
    material.use_nodes = True
    surface = next(n for n in material.node_tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    surface.inputs["Base Color"].default_value = (*color, 1.0)
    surface.inputs["Roughness"].default_value = roughness
    surface.inputs["Metallic"].default_value = metallic
    return material


def fabric(name, color, roughness=0.90, bump_strength=0.38, scale=8.0, seed=0):
    material = bpy.data.materials.new(name)
    material.use_nodes = True
    tree = material.node_tree
    surface = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    coords = tree.nodes.new("ShaderNodeTexCoord")
    stretch = tree.nodes.new("ShaderNodeVectorMath")
    stretch.operation = "MULTIPLY"
    tree.links.new(coords.outputs["Object"], stretch.inputs[0])
    stretch.inputs[1].default_value = (0.7, 1.0, 0.55)
    shift = tree.nodes.new("ShaderNodeVectorMath")
    shift.operation = "ADD"
    tree.links.new(stretch.outputs["Vector"], shift.inputs[0])
    shift.inputs[1].default_value = (seed * 13.37, seed * 7.71, seed * 3.19)
    folds = tree.nodes.new("ShaderNodeTexNoise")
    tree.links.new(shift.outputs["Vector"], folds.inputs["Vector"])
    folds.inputs["Scale"].default_value = scale
    folds.inputs["Detail"].default_value = 3.0
    shade = tree.nodes.new("ShaderNodeValToRGB")
    shade.color_ramp.elements[0].position = 0.25
    shade.color_ramp.elements[0].color = (*(c * 0.78 for c in color), 1.0)
    shade.color_ramp.elements[1].position = 0.75
    shade.color_ramp.elements[1].color = (*(min(1.0, c * 1.12) for c in color), 1.0)
    tree.links.new(folds.outputs["Fac"], shade.inputs["Fac"])
    tree.links.new(shade.outputs["Color"], surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = roughness
    bump = tree.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = bump_strength
    bump.inputs["Distance"].default_value = 0.015
    tree.links.new(folds.outputs["Fac"], bump.inputs["Height"])
    tree.links.new(bump.outputs["Normal"], surface.inputs["Normal"])
    return material


def striped_awning(name, crimson=(0.60, 0.045, 0.05), cream=(0.86, 0.79, 0.64), stripes=4):
    """Crimson-and-cream striped canvas repeating cleanly across x in [-0.5, 0.5]."""
    material = bpy.data.materials.new(name)
    material.use_nodes = True
    tree = material.node_tree
    surface = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    coords = tree.nodes.new("ShaderNodeTexCoord")
    sep = tree.nodes.new("ShaderNodeSeparateXYZ")
    tree.links.new(coords.outputs["Object"], sep.inputs["Vector"])
    # Shift x by +0.5 so [0, 1] splits evenly into `stripes` pairs (2 pairs = 4 bands across tile)
    shifted = tree.nodes.new("ShaderNodeMath")
    shifted.operation = "ADD"
    tree.links.new(sep.outputs["X"], shifted.inputs[0])
    shifted.inputs[1].default_value = 0.5
    scaled = tree.nodes.new("ShaderNodeMath")
    scaled.operation = "MULTIPLY"
    tree.links.new(shifted.outputs["Value"], scaled.inputs[0])
    scaled.inputs[1].default_value = stripes / 2.0
    frac = tree.nodes.new("ShaderNodeMath")
    frac.operation = "FRACT"
    tree.links.new(scaled.outputs["Value"], frac.inputs[0])
    band = tree.nodes.new("ShaderNodeMath")
    band.operation = "LESS_THAN"
    tree.links.new(frac.outputs["Value"], band.inputs[0])
    band.inputs[1].default_value = 0.5
    # Subtle canvas weave noise
    weave = tree.nodes.new("ShaderNodeTexNoise")
    weave.inputs["Scale"].default_value = 28.0
    weave.inputs["Detail"].default_value = 3.0
    tree.links.new(coords.outputs["Object"], weave.inputs["Vector"])
    mix = tree.nodes.new("ShaderNodeMix")
    mix.data_type = "RGBA"
    inputs = [s for s in mix.inputs if s.type == "RGBA"]
    fac = next(s for s in mix.inputs if s.name == "Factor" and s.type == "VALUE")
    tree.links.new(band.outputs["Value"], fac)
    inputs[0].default_value = (*cream, 1.0)
    inputs[1].default_value = (*crimson, 1.0)
    stripe_col = next(s for s in mix.outputs if s.type == "RGBA")
    # Modulate slightly by canvas weave
    tint = tree.nodes.new("ShaderNodeMix")
    tint.data_type = "RGBA"
    tint.blend_type = "MULTIPLY"
    t_in = [s for s in tint.inputs if s.type == "RGBA"]
    t_fac = next(s for s in tint.inputs if s.name == "Factor" and s.type == "VALUE")
    t_fac.default_value = 0.22
    tree.links.new(stripe_col, t_in[0])
    w_ramp = tree.nodes.new("ShaderNodeValToRGB")
    w_ramp.color_ramp.elements[0].position = 0.2
    w_ramp.color_ramp.elements[0].color = (0.76, 0.76, 0.76, 1.0)
    w_ramp.color_ramp.elements[1].position = 0.8
    w_ramp.color_ramp.elements[1].color = (1.0, 1.0, 1.0, 1.0)
    tree.links.new(weave.outputs["Fac"], w_ramp.inputs["Fac"])
    tree.links.new(w_ramp.outputs["Color"], t_in[1])
    out_col = next(s for s in tint.outputs if s.type == "RGBA")
    tree.links.new(out_col, surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = 0.88
    bump = tree.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = 0.32
    bump.inputs["Distance"].default_value = 0.012
    tree.links.new(weave.outputs["Fac"], bump.inputs["Height"])
    tree.links.new(bump.outputs["Normal"], surface.inputs["Normal"])
    return material


def tabby_fur(name):
    """Warm ginger tabby cat fur with subtle darker tiger stripes."""
    material = bpy.data.materials.new(name)
    material.use_nodes = True
    tree = material.node_tree
    surface = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    coords = tree.nodes.new("ShaderNodeTexCoord")
    wave = tree.nodes.new("ShaderNodeTexWave")
    wave.wave_type = "BANDS"
    wave.bands_direction = "Z"
    wave.inputs["Scale"].default_value = 7.5
    wave.inputs["Distortion"].default_value = 3.2
    wave.inputs["Detail"].default_value = 3.0
    tree.links.new(coords.outputs["Object"], wave.inputs["Vector"])
    ramp = tree.nodes.new("ShaderNodeValToRGB")
    ramp.color_ramp.elements[0].position = 0.25
    ramp.color_ramp.elements[0].color = (0.42, 0.12, 0.02, 1.0)
    ramp.color_ramp.elements[1].position = 0.65
    ramp.color_ramp.elements[1].color = (0.82, 0.34, 0.06, 1.0)
    tree.links.new(wave.outputs["Fac"], ramp.inputs["Fac"])
    tree.links.new(ramp.outputs["Color"], surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = 0.88
    bump = tree.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = 0.35
    bump.inputs["Distance"].default_value = 0.01
    tree.links.new(wave.outputs["Fac"], bump.inputs["Height"])
    tree.links.new(bump.outputs["Normal"], surface.inputs["Normal"])
    return material


def wicker_mat(name):
    """Woven golden-brown wicker basket texture."""
    material = bpy.data.materials.new(name)
    material.use_nodes = True
    tree = material.node_tree
    surface = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    coords = tree.nodes.new("ShaderNodeTexCoord")
    brick = tree.nodes.new("ShaderNodeTexBrick")
    brick.inputs["Scale"].default_value = 18.0
    brick.inputs["Mortar Size"].default_value = 0.04
    brick.inputs["Color1"].default_value = (0.42, 0.25, 0.08, 1.0)
    brick.inputs["Color2"].default_value = (0.56, 0.36, 0.13, 1.0)
    brick.inputs["Mortar"].default_value = (0.14, 0.08, 0.025, 1.0)
    tree.links.new(coords.outputs["Object"], brick.inputs["Vector"])
    tree.links.new(brick.outputs["Color"], surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = 0.88
    bump = tree.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = 0.65
    bump.inputs["Distance"].default_value = 0.015
    tree.links.new(brick.outputs["Fac"], bump.inputs["Height"])
    tree.links.new(bump.outputs["Normal"], surface.inputs["Normal"])
    return material


def terracotta_mat(name):
    material = bpy.data.materials.new(name)
    material.use_nodes = True
    tree = material.node_tree
    surface = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    coords = tree.nodes.new("ShaderNodeTexCoord")
    noise = tree.nodes.new("ShaderNodeTexNoise")
    noise.inputs["Scale"].default_value = 14.0
    noise.inputs["Detail"].default_value = 4.0
    tree.links.new(coords.outputs["Object"], noise.inputs["Vector"])
    ramp = tree.nodes.new("ShaderNodeValToRGB")
    ramp.color_ramp.elements[0].position = 0.25
    ramp.color_ramp.elements[0].color = (0.38, 0.13, 0.055, 1.0)
    ramp.color_ramp.elements[1].position = 0.78
    ramp.color_ramp.elements[1].color = (0.62, 0.24, 0.10, 1.0)
    tree.links.new(noise.outputs["Fac"], ramp.inputs["Fac"])
    tree.links.new(ramp.outputs["Color"], surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = 0.76
    bump = tree.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = 0.35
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


def add_rounded_box(bm, least, most, bevel=0.02, segs=2, slot=0, smooth=True,
                    rot=Matrix.Identity(4), pivot=None):
    sub = bmesh.new()
    try:
        mid = Vector([(a + b) / 2.0 for a, b in zip(least, most)])
        sc = [b - a for a, b in zip(least, most)]
        bmesh.ops.create_cube(sub, size=1.0, matrix=Matrix.Diagonal((*sc, 1.0)))
        if bevel > 0.0:
            bmesh.ops.bevel(sub, geom=sub.edges[:], offset=bevel, segments=segs, affect="EDGES", clamp_overlap=True)
        if pivot is None:
            xform = Matrix.Translation(mid) @ rot
        else:
            pv = Vector(pivot)
            xform = Matrix.Translation(pv) @ rot @ Matrix.Translation(mid - pv)
        bmesh.ops.transform(sub, matrix=xform, verts=sub.verts[:])
        bmesh.ops.triangulate(sub, faces=sub.faces[:])
        vmap = [bm.verts.new(v.co) for v in sub.verts]
        sub.verts.index_update()
        for f in sub.faces:
            nf = bm.faces.new([vmap[v.index] for v in f.verts])
            nf.material_index = slot
            nf.smooth = smooth
    finally:
        sub.free()


def add_tube(bm, p0, p1, r0, r1=None, sides=10, slot=0, smooth=True, cap=True):
    r1 = r0 if r1 is None else r1
    a, b = Vector(p0), Vector(p1)
    axis = b - a
    if axis.length < 1e-6:
        return
    rot = (axis / axis.length).to_track_quat("Z", "Y").to_matrix().to_4x4()
    add_lathe(
        bm, [(r0, 0.0), (r1, axis.length)], center=a, sides=sides, slot=slot,
        smooth=smooth, cap_bottom=cap, cap_top=cap, rot=rot,
    )


def finalize_mesh(name, bm, materials, size=256, ao=True, ao_distance=0.18, samples=16):
    mesh = bpy.data.meshes.new(name)
    ob = bpy.data.objects.new(name, mesh)
    for m in materials:
        mesh.materials.append(m)
    bmesh.ops.remove_doubles(bm, verts=bm.verts[:], dist=1e-5)
    # Clamp any tilted vertex cleanly to z >= 0.0 so gg art lint reports zero `lint.below`.
    for v in bm.verts:
        if v.co.z < 0.0:
            v.co.z = 0.0
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces[:])
    bmesh.ops.triangulate(bm, faces=bm.faces[:])
    bm.to_mesh(mesh)
    bm.free()
    gg.unwrap(ob, size=size)
    gg.bake(ob, name, size=size, ao=ao, ao_distance=ao_distance, samples=samples)
    return ob


def solid_boxes(name, boxes, materials, size=256, ao_distance=0.22, samples=16):
    mesh = bpy.data.meshes.new(name)
    ob = bpy.data.objects.new(name, mesh)
    for m in materials:
        mesh.materials.append(m)
    bm = bmesh.new()
    try:
        for mat, slot in boxes:
            made = bmesh.ops.create_cube(bm, size=1.0, matrix=mat)
            for f in dict.fromkeys(f for v in made["verts"] for f in v.link_faces):
                f.material_index = slot
        bmesh.ops.recalc_face_normals(bm, faces=bm.faces[:])
        for v in bm.verts:
            v.co = [round(c, 4) for c in v.co]
        bm.to_mesh(mesh)
    finally:
        bm.free()
    gg.kit._merge(ob)
    gg.unwrap(ob, size=size)
    gg.bake(ob, name, size=size, ao=True, ao_distance=ao_distance, samples=samples)
    return ob


# Shared metallic & skin accents
m_iron = plain("talk_iron", (0.048, 0.052, 0.060), roughness=0.38, metallic=0.92)
m_steel = plain("talk_steel", (0.64, 0.67, 0.72), roughness=0.20, metallic=0.95)
m_brass = plain("talk_brass", (0.80, 0.56, 0.12), roughness=0.26, metallic=0.90)
m_leather = fabric("talk_leather", (0.19, 0.085, 0.032), roughness=0.62, bump_strength=0.35, scale=12.0, seed=1)
m_dark_leather = fabric("talk_dark_leather", (0.10, 0.048, 0.020), roughness=0.68, bump_strength=0.3, scale=14.0, seed=2)
m_eye = plain("talk_eye", (0.03, 0.03, 0.04), roughness=0.12)


# ---------------------------------------------------------------------------
# Cell 0: Hero — Adventurer in cobalt travel cloak, leather pack, tan scarf,
# chestnut windswept hair and sturdy brown boots (~1.18 m tall)
# ---------------------------------------------------------------------------
m_cobalt = fabric("hero_cobalt", (0.05, 0.17, 0.60), roughness=0.86, bump_strength=0.42, scale=8.0, seed=10)
m_tunic = fabric("hero_tunic", (0.12, 0.14, 0.22), roughness=0.85, bump_strength=0.30, scale=10.0, seed=11)
m_scarf = fabric("hero_scarf", (0.72, 0.46, 0.18), roughness=0.92, bump_strength=0.45, scale=12.0, seed=12)
m_hero_skin = plain("hero_skin", (0.78, 0.50, 0.34), roughness=0.72)
m_hero_hair = fabric("hero_hair", (0.17, 0.075, 0.03), roughness=0.72, bump_strength=0.4, scale=16.0, seed=13)
COBALT, TUNIC, SCARF, HSKIN, HHAIR, LEATHER, DLEATH, BRASS, EYE = range(9)

bm = bmesh.new()
# Boots & breeches
for sx in (-1.0, 1.0):
    x = sx * 0.105
    add_rounded_box(bm, (x - 0.065, -0.14, 0.0), (x + 0.065, 0.075, 0.12), bevel=0.026, slot=DLEATH)
    add_lathe(bm, [(0.062, 0.10), (0.068, 0.22)], center=(x, 0.0, 0.0), sides=12, slot=DLEATH)
    add_lathe(bm, [(0.068, 0.20), (0.078, 0.38)], center=(x, 0.0, 0.0), sides=12, slot=TUNIC)

# Tunic torso + leather belt & brass buckle
add_lathe(
    bm,
    [(0.16, 0.32), (0.155, 0.44), (0.185, 0.62), (0.19, 0.72), (0.12, 0.76)],
    sides=18, slot=TUNIC, scale_xy=(1.05, 0.72),
)
add_lathe(
    bm, [(0.168, 0.415), (0.174, 0.485)], sides=18, slot=LEATHER, scale_xy=(1.06, 0.74),
)
add_rounded_box(bm, (-0.048, -0.145, 0.42), (0.048, -0.105, 0.485), bevel=0.01, slot=BRASS)

# Cobalt travel cloak draping broadly over shoulders and flaring down back & sides!
add_lathe(
    bm,
    [(0.26, 0.22), (0.245, 0.42), (0.23, 0.60), (0.24, 0.71), (0.16, 0.78)],
    center=(0.0, 0.04, 0.0), sides=18, slot=COBALT, scale_xy=(1.05, 0.78),
)
# Cloak shoulder mantle + brass clasp
add_ellipsoid(bm, (0.0, 0.01, 0.71), (0.26, 0.175, 0.095), slot=COBALT, segs=18, rings=10)
add_ellipsoid(bm, (0.0, -0.145, 0.68), (0.038, 0.025, 0.038), slot=BRASS, segs=10, rings=8)

# Arms & gloved hands
for sx in (-1.0, 1.0):
    sh = Vector((sx * 0.21, -0.01, 0.67))
    el = Vector((sx * 0.25, -0.04, 0.53))
    wr = Vector((sx * 0.22, -0.11, 0.41))
    add_tube(bm, sh, el, 0.056, 0.048, sides=10, slot=COBALT)
    add_tube(bm, el, wr, 0.048, 0.040, sides=10, slot=TUNIC)
    add_ellipsoid(bm, wr + Vector((0, -0.02, -0.04)), (0.042, 0.044, 0.042), slot=LEATHER, segs=10, rings=6)

# Warm tan scarf wrapped around neck + trailing front tail
add_lathe(
    bm, [(0.135, 0.73), (0.155, 0.775), (0.148, 0.82), (0.115, 0.835)],
    center=(0.0, -0.01, 0.0), sides=18, slot=SCARF, scale_xy=(1.06, 0.96),
)
add_rounded_box(
    bm, (-0.11, -0.178, 0.53), (-0.02, -0.118, 0.755), bevel=0.018, slot=SCARF,
    rot=Matrix.Rotation(0.14, 4, "Z"),
)

# Leather adventurer backpack & rolled bedroll on top
add_rounded_box(bm, (-0.145, 0.13, 0.44), (0.145, 0.275, 0.76), bevel=0.032, slot=LEATHER)
add_lathe(
    bm, [(0.058, -0.155), (0.062, 0.0), (0.058, 0.155)],
    center=(0.0, 0.205, 0.795), sides=12, slot=SCARF, rot=Matrix.Rotation(math.pi / 2.0, 4, "Y"),
)

# Expressive head, bright eyes, windswept chestnut hair
add_ellipsoid(bm, (0.0, -0.015, 0.945), (0.145, 0.140, 0.152), slot=HSKIN, segs=18, rings=12)
for sx in (-1.0, 1.0):
    add_ellipsoid(bm, (sx * 0.055, -0.145, 0.945), (0.019, 0.014, 0.024), slot=EYE, segs=8, rings=6)
# Hair cap + tousled bangs (natural adventurer haircut, balanced height)
add_ellipsoid(bm, (0.0, 0.015, 0.992), (0.158, 0.152, 0.115), slot=HHAIR, segs=18, rings=10)
for fx, fz, rot_z in ((-0.088, 1.030, 0.35), (0.0, 1.042, 0.0), (0.092, 1.028, -0.32)):
    add_ellipsoid(
        bm, (fx, -0.115, fz), (0.060, 0.062, 0.044), slot=HHAIR, segs=10, rings=8,
        rot=Matrix.Rotation(rot_z, 4, "Z"),
    )
# Subtle windswept side hair tuft
add_ellipsoid(
    bm, (0.04, -0.01, 1.088), (0.095, 0.100, 0.042), slot=HHAIR, segs=12, rings=8,
    rot=Matrix.Rotation(0.22, 4, "Y"),
)

hero = finalize_mesh(
    "hero", bm, [m_cobalt, m_tunic, m_scarf, m_hero_skin, m_hero_hair, m_leather, m_dark_leather, m_brass, m_eye],
    size=256, ao=True, ao_distance=0.16,
)
one(hero, "hero")


# ---------------------------------------------------------------------------
# Cell 1: Mira — Market merchant in plum-and-gold dress, crisp cream apron,
# braided auburn hair and gleaming brass coin pouch (~1.16 m tall)
# ---------------------------------------------------------------------------
m_plum = fabric("mira_plum", (0.34, 0.055, 0.24), roughness=0.84, bump_strength=0.40, scale=9.0, seed=20)
m_apron = fabric("mira_apron", (0.87, 0.83, 0.73), roughness=0.88, bump_strength=0.30, scale=11.0, seed=21)
m_mira_skin = plain("mira_skin", (0.74, 0.48, 0.32), roughness=0.72)
m_auburn = fabric("mira_hair", (0.34, 0.09, 0.03), roughness=0.68, bump_strength=0.42, scale=14.0, seed=22)
PLUM, APRON, MSKIN, AUBURN, MBRASS, MLEATH, MEYE = range(7)

bm = bmesh.new()
# Small shoes peeking below hem
for sx in (-1.0, 1.0):
    add_rounded_box(bm, (sx * 0.09 - 0.05, -0.12, 0.0), (sx * 0.09 + 0.05, 0.05, 0.075), bevel=0.02, slot=MLEATH)
# Flared plum dress skirt + bodice
add_lathe(
    bm,
    [
        (0.255, 0.05),
        (0.235, 0.24),
        (0.190, 0.42),
        (0.145, 0.52),
        (0.168, 0.65),
        (0.172, 0.73),
        (0.105, 0.775),
    ],
    sides=20, slot=PLUM, scale_xy=(1.02, 0.82),
)
# Golden embroidered hem trim, waist sash & bodice neckline collar!
add_lathe(bm, [(0.260, 0.065), (0.254, 0.115)], sides=20, slot=MBRASS, scale_xy=(1.02, 0.82))
add_lathe(bm, [(0.155, 0.49), (0.155, 0.545)], sides=18, slot=MBRASS, scale_xy=(1.04, 0.84))
add_lathe(bm, [(0.135, 0.74), (0.155, 0.77), (0.115, 0.785)], sides=18, slot=MBRASS, scale_xy=(1.05, 0.85))

# Cream linen front apron + tied waist bow behind
add_rounded_box(
    bm, (-0.155, -0.215, 0.14), (0.155, -0.075, 0.51), bevel=0.032, slot=APRON,
    rot=Matrix.Rotation(-0.14, 4, "X"), pivot=(0.0, -0.14, 0.50),
)
add_rounded_box(bm, (-0.11, -0.165, 0.51), (0.11, -0.105, 0.68), bevel=0.022, slot=APRON)
# Brass coin pouch hanging at right hip
add_ellipsoid(bm, (0.185, -0.085, 0.415), (0.065, 0.055, 0.078), slot=MBRASS, segs=12, rings=8)
add_lathe(bm, [(0.035, 0.48), (0.042, 0.51)], center=(0.185, -0.085, 0.0), sides=10, slot=MLEATH)

# Puffed plum sleeves & welcoming open forearms/hands
for sx in (-1.0, 1.0):
    sh = Vector((sx * 0.185, 0.0, 0.695))
    el = Vector((sx * 0.235, -0.055, 0.56))
    wr = Vector((sx * 0.185, -0.145, 0.475))
    add_ellipsoid(bm, sh, (0.078, 0.072, 0.074), slot=PLUM, segs=12, rings=8)
    add_tube(bm, sh, el, 0.054, 0.042, sides=10, slot=PLUM)
    add_tube(bm, el, wr, 0.038, 0.032, sides=10, slot=MSKIN)
    add_ellipsoid(bm, wr + Vector((0, -0.02, -0.015)), (0.038, 0.040, 0.034), slot=MSKIN, segs=10, rings=6)

# Head, friendly face, gold hoop earrings & braided auburn hair!
add_lathe(bm, [(0.055, 0.76), (0.052, 0.83)], sides=12, slot=MSKIN)
add_ellipsoid(bm, (0.0, -0.015, 0.935), (0.140, 0.136, 0.146), slot=MSKIN, segs=18, rings=12)
for sx in (-1.0, 1.0):
    add_ellipsoid(bm, (sx * 0.052, -0.140, 0.938), (0.018, 0.013, 0.023), slot=MEYE, segs=8, rings=6)
    add_ellipsoid(bm, (sx * 0.145, -0.01, 0.895), (0.018, 0.022, 0.028), slot=MBRASS, segs=8, rings=6)
# Auburn hair dome + braided crown headband + thick braid cascading over left shoulder!
add_ellipsoid(bm, (0.0, 0.018, 0.99), (0.155, 0.152, 0.135), slot=AUBURN, segs=18, rings=10)
# Braided crown segments
for k in range(7):
    ang = math.radians(-70 + k * 23)
    add_ellipsoid(
        bm, (0.148 * math.sin(ang), -0.125 * math.cos(ang), 1.075),
        (0.042, 0.042, 0.038), slot=AUBURN, segs=8, rings=6,
    )
# Gold hair ribbon clasp
add_ellipsoid(bm, (-0.11, -0.08, 1.06), (0.036, 0.032, 0.028), slot=MBRASS, segs=8, rings=6)
# Hanging side braid beads over shoulder (-X)
for k, (bx, by, bz, br) in enumerate((
    (-0.145, -0.03, 0.88, 0.044),
    (-0.155, -0.07, 0.81, 0.042),
    (-0.145, -0.105, 0.74, 0.038),
    (-0.130, -0.125, 0.675, 0.033),
    (-0.120, -0.135, 0.62, 0.026),
)):
    add_ellipsoid(bm, (bx, by, bz), (br, br, br * 1.15), slot=AUBURN, segs=10, rings=6)

mira = finalize_mesh(
    "mira", bm, [m_plum, m_apron, m_mira_skin, m_auburn, m_brass, m_dark_leather, m_eye],
    size=256, ao=True, ao_distance=0.16,
)
one(mira, "mira")


# ---------------------------------------------------------------------------
# Cell 2: Elder Oak — Village elder in forest-green robe, silver beard and
# gnarled carved oak walking staff (~1.22 m tall)
# ---------------------------------------------------------------------------
m_forest = fabric("oak_forest", (0.042, 0.21, 0.072), roughness=0.88, bump_strength=0.45, scale=8.0, seed=30)
m_sage = fabric("oak_sage", (0.14, 0.34, 0.14), roughness=0.86, bump_strength=0.38, scale=10.0, seed=31)
m_silver = fabric("oak_silver", (0.84, 0.85, 0.88), roughness=0.78, bump_strength=0.35, scale=15.0, seed=32)
m_oak_skin = plain("oak_skin", (0.72, 0.49, 0.36), roughness=0.76)
m_staff = gg.materials.bark("oak_staff", color=(0.14, 0.075, 0.030), seed=33)
m_amber = plain("oak_amber", (0.95, 0.56, 0.08), roughness=0.16)
FOREST, SAGE, SILVER, OSKIN, STAFF, AMBER, OBRASS, OEYE = range(8)

bm = bmesh.new()
# Flowing forest-green elder robe
add_lathe(
    bm,
    [
        (0.245, 0.0),
        (0.235, 0.22),
        (0.205, 0.46),
        (0.215, 0.68),
        (0.185, 0.76),
        (0.115, 0.80),
    ],
    sides=20, slot=FOREST, scale_xy=(1.04, 0.82),
)
# Sage-green draped shoulder shawl + vertical front stole + gold sash
add_ellipsoid(bm, (0.0, 0.015, 0.725), (0.245, 0.185, 0.105), slot=SAGE, segs=18, rings=10)
add_rounded_box(bm, (-0.065, -0.195, 0.08), (0.065, -0.145, 0.68), bevel=0.016, slot=SAGE)
add_lathe(bm, [(0.212, 0.44), (0.215, 0.495)], sides=20, slot=OBRASS, scale_xy=(1.04, 0.83))

# Wide wizard/elder sleeves & hands (right hand gripping walking staff at x = -0.28)
# Right arm (-X) holding staff
add_tube(bm, (-0.195, 0.0, 0.69), (-0.275, -0.07, 0.52), 0.068, 0.078, sides=12, slot=FOREST)
add_ellipsoid(bm, (-0.285, -0.085, 0.50), (0.044, 0.044, 0.044), slot=OSKIN, segs=10, rings=6)
# Left arm (+X) tucked gently at waist
add_tube(bm, (0.195, 0.0, 0.69), (0.235, -0.06, 0.54), 0.065, 0.072, sides=12, slot=FOREST)
add_tube(bm, (0.235, -0.06, 0.54), (0.145, -0.15, 0.49), 0.060, 0.052, sides=10, slot=FOREST)
add_ellipsoid(bm, (0.125, -0.165, 0.485), (0.042, 0.042, 0.040), slot=OSKIN, segs=10, rings=6)

# Carved gnarled oak walking staff (-X side, z = 0.0..1.22 m, crooked top + glowing amber gem)
staff_pts = [
    (-0.295, -0.08, 0.0),
    (-0.290, -0.085, 0.36),
    (-0.285, -0.085, 0.72),
    (-0.295, -0.075, 1.02),
    (-0.265, -0.070, 1.15),
    (-0.215, -0.065, 1.21),
    (-0.185, -0.065, 1.17),
]
for p0, p1 in zip(staff_pts, staff_pts[1:]):
    add_tube(bm, p0, p1, 0.028, 0.026, sides=10, slot=STAFF)
add_ellipsoid(bm, (-0.225, -0.068, 1.125), (0.042, 0.042, 0.050), slot=AMBER, segs=12, rings=8)

# Elder head, kind eyes, bushy silver brows, flowing silver beard & swept silver hair!
add_ellipsoid(bm, (0.0, -0.015, 0.965), (0.142, 0.138, 0.148), slot=OSKIN, segs=18, rings=12)
for sx in (-1.0, 1.0):
    add_ellipsoid(bm, (sx * 0.050, -0.142, 0.975), (0.017, 0.012, 0.020), slot=OEYE, segs=8, rings=6)
    add_rounded_box(
        bm, (sx * 0.052 - 0.036, -0.160, 0.998), (sx * 0.052 + 0.036, -0.125, 1.022),
        bevel=0.008, slot=SILVER,
    )
# Long sculpted silver beard tapering down chest
add_lathe(
    bm,
    [(0.018, 0.56), (0.065, 0.65), (0.105, 0.76), (0.125, 0.87), (0.105, 0.92)],
    center=(0.0, -0.105, 0.0), sides=14, slot=SILVER, scale_xy=(1.15, 0.62),
)
# Mustache puffs
for sx in (-1.0, 1.0):
    add_ellipsoid(bm, (sx * 0.052, -0.148, 0.915), (0.052, 0.038, 0.032), slot=SILVER, segs=10, rings=6)
# Silver hair crowning sides & back (wispy elder hairline)
add_ellipsoid(bm, (0.0, 0.025, 1.015), (0.158, 0.152, 0.125), slot=SILVER, segs=18, rings=10)
for sx in (-1.0, 1.0):
    add_ellipsoid(bm, (sx * 0.135, 0.0, 0.92), (0.055, 0.075, 0.115), slot=SILVER, segs=10, rings=8)

oak = finalize_mesh(
    "oak", bm, [m_forest, m_sage, m_silver, m_oak_skin, m_staff, m_amber, m_brass, m_eye],
    size=256, ao=True, ao_distance=0.16,
)
one(oak, "oak")


# ---------------------------------------------------------------------------
# Cell 3: Pip — Compact seated ginger tabby cat with perked ears, fluffy
# white chest tuft, bright emerald eyes and curled tail (~0.48 m tall!)
# ---------------------------------------------------------------------------
m_ginger = tabby_fur("pip_ginger")
m_cream = fabric("pip_cream", (0.93, 0.89, 0.82), roughness=0.88, bump_strength=0.28, scale=14.0, seed=40)
m_pink = plain("pip_pink", (0.78, 0.36, 0.38), roughness=0.65)
m_cat_eye = plain("pip_eye", (0.12, 0.62, 0.18), roughness=0.12)
GINGER, CREAM, PINK, CEYE, PUPIL = range(5)

bm = bmesh.new()
# Plump seated cat body & haunches
add_lathe(
    bm,
    [(0.14, 0.0), (0.175, 0.06), (0.17, 0.14), (0.135, 0.24), (0.105, 0.30)],
    center=(0.0, 0.03, 0.0), sides=18, slot=GINGER, scale_xy=(0.95, 1.15),
)
# Rounded rear haunch thighs
for sx in (-1.0, 1.0):
    add_ellipsoid(bm, (sx * 0.115, 0.055, 0.105), (0.088, 0.115, 0.098), slot=GINGER, segs=12, rings=8)
# Fluffy white chest tuft + neat front legs & white mittens
add_ellipsoid(bm, (0.0, -0.095, 0.195), (0.095, 0.075, 0.105), slot=CREAM, segs=14, rings=10)
for sx in (-1.0, 1.0):
    add_tube(bm, (sx * 0.062, -0.10, 0.025), (sx * 0.068, -0.075, 0.20), 0.034, 0.040, sides=10, slot=GINGER)
    add_ellipsoid(bm, (sx * 0.062, -0.125, 0.028), (0.042, 0.052, 0.030), slot=CREAM, segs=10, rings=6)

# Cute rounded cat head + muzzle + pink nose + emerald eyes
add_ellipsoid(bm, (0.0, -0.055, 0.345), (0.128, 0.118, 0.112), slot=GINGER, segs=18, rings=12)
# White muzzle cheeks & chin
for sx in (-1.0, 1.0):
    add_ellipsoid(bm, (sx * 0.038, -0.155, 0.315), (0.042, 0.036, 0.032), slot=CREAM, segs=10, rings=6)
add_ellipsoid(bm, (0.0, -0.178, 0.335), (0.020, 0.016, 0.015), slot=PINK, segs=8, rings=6)
# Bright emerald cat eyes with dark pupils
for sx in (-1.0, 1.0):
    add_ellipsoid(bm, (sx * 0.052, -0.152, 0.365), (0.026, 0.018, 0.028), slot=CEYE, segs=10, rings=6)
    add_ellipsoid(bm, (sx * 0.052, -0.166, 0.365), (0.010, 0.010, 0.022), slot=PUPIL, segs=8, rings=6)

# Perked triangular ears with pink inner triangles (reaching z ~ 0.49 m)
for sx in (-1.0, 1.0):
    rot = Matrix.Rotation(sx * 0.22, 4, "Y") @ Matrix.Rotation(-0.12, 4, "X")
    add_lathe(
        bm, [(0.052, 0.0), (0.036, 0.055), (0.014, 0.105), (0.004, 0.118)],
        center=(sx * 0.082, -0.045, 0.395), sides=6, slot=GINGER, smooth=False, rot=rot,
    )
    add_lathe(
        bm, [(0.030, 0.0), (0.018, 0.05), (0.005, 0.085)],
        center=(sx * 0.082, -0.068, 0.405), sides=5, slot=PINK, smooth=False, rot=rot,
    )

# Gracefully curled ginger tail with white tip wrapping around right side
tail_pts = [
    (0.0, 0.18, 0.06),
    (0.11, 0.21, 0.065),
    (0.21, 0.15, 0.085),
    (0.24, 0.03, 0.12),
    (0.21, -0.08, 0.165),
    (0.16, -0.13, 0.205),
]
for idx, (p0, p1) in enumerate(zip(tail_pts, tail_pts[1:])):
    sl = CREAM if idx == len(tail_pts) - 2 else GINGER
    add_tube(bm, p0, p1, 0.034 - idx * 0.002, 0.032 - idx * 0.002, sides=10, slot=sl)
add_ellipsoid(bm, tail_pts[-1], (0.030, 0.030, 0.030), slot=CREAM, segs=10, rings=6)

pip = finalize_mesh(
    "pip", bm, [m_ginger, m_cream, m_pink, m_cat_eye, m_eye], size=256, ao=True, ao_distance=0.14
)
one(pip, "pip")


# ---------------------------------------------------------------------------
# Cells 4-7: Market Stall Variants (x in [-0.50, 0.50] seamless tileable width!)
# Counter front: y in [-0.42, 0.18], z in [0, 0.50] (open countertop!)
# Crimson-and-cream striped pitched canvas awning: y in [0.02, 0.44], z 0.80..0.89
# with scalloped front valance (z 0.72..0.80), so counter wares are 100% visible
# AND Mira standing behind at Row 3 is cleanly visible above the awning!
# ---------------------------------------------------------------------------
m_stall_wood = gg.materials.boards(
    "stall_wood", (0.19, 0.098, 0.040), width=0.125, length=1.0, along="X", across="Z", seed=50
)
m_stall_top = gg.materials.boards(
    "stall_top", (0.24, 0.13, 0.052), width=0.15, length=1.0, along="X", across="Y", seed=51
)
m_stall_trim = gg.materials.wood("stall_trim", color=(0.10, 0.050, 0.020), seed=52)
m_awning = striped_awning("stall_awning")
m_wicker = wicker_mat("stall_wicker")

# Build shared market stall architecture once, clone & pair with distinct wares per variant!
pitch = math.atan2(0.09, 0.42)
slope_len = math.hypot(0.42, 0.09)
awning_rot = Matrix.Rotation(pitch, 4, "X")
awning_mid = (0.0, 0.23, 0.845)

stall_boxes = [
    # Recessed carved counter front & back core (full tile width x in [-0.50, 0.50])
    box_part((-0.50, -0.39, 0.0), (0.50, 0.15, 0.46), 0),
    # Baseboard plinth & top framing molding along front
    box_part((-0.50, -0.43, 0.0), (0.50, 0.18, 0.08), 2),
    box_part((-0.50, -0.43, 0.39), (0.50, -0.37, 0.46), 2),
    # Vertical decorative stiles dividing each tile into 2 crisp carved bays
    box_part((-0.50, -0.425, 0.07), (-0.43, -0.37, 0.40), 2),
    box_part((-0.035, -0.425, 0.07), (0.035, -0.37, 0.40), 2),
    box_part((0.43, -0.425, 0.07), (0.50, -0.37, 0.40), 2),
    # Thick overhanging oak plank countertop
    box_part((-0.50, -0.45, 0.45), (0.50, 0.20, 0.515), 1),
    # Rear awning timber support posts, overhead beam & dark trim bar behind valance
    box_part((-0.49, 0.34, 0.0), (-0.42, 0.42, 0.87), 2),
    box_part((0.42, 0.34, 0.0), (0.49, 0.42, 0.87), 2),
    box_part((-0.50, 0.35, 0.78), (0.50, 0.42, 0.86), 2),
    box_part((-0.50, 0.18, 0.48), (0.50, 0.23, 0.56), 2),
    # Cantilever rafters holding awning forward
    box_part((-0.48, 0.04, 0.78), (-0.43, 0.38, 0.83), 2),
    box_part((0.43, 0.04, 0.78), (0.48, 0.38, 0.83), 2),
    # Pitched crimson-and-cream striped canvas canopy
    (
        Matrix.Translation(awning_mid)
        @ awning_rot
        @ Matrix.Diagonal((1.0, slope_len, 0.055, 1.0)),
        3,
    ),
    # Scalloped front hanging valance strip (4 crisp alternating scallops across tile)
    box_part((-0.50, 0.015, 0.755), (0.50, 0.065, 0.82), 3),
    *[box_part((-0.49 + k * 0.25, 0.015, 0.725), (-0.27 + k * 0.25, 0.065, 0.77), 3) for k in range(4)],
]
stall_base = solid_boxes(
    "stall_base", stall_boxes, [m_stall_wood, m_stall_top, m_stall_trim, m_awning],
    size=256, ao_distance=0.22,
)


def clone_stall(idx):
    copy = stall_base.copy()
    copy.data = stall_base.data.copy()
    copy.name = f"stall_base_{idx}"
    return copy


ZTOP = 0.518

# Variant 0 (Cell 4): Apothecary Potion Bottles & Brass Scale
m_ruby = plain("pot_ruby", (0.85, 0.06, 0.12), roughness=0.14)
m_amber_p = plain("pot_amber", (0.98, 0.52, 0.05), roughness=0.14)
m_emerald = plain("pot_emerald", (0.06, 0.72, 0.24), roughness=0.14)
m_sapphire = plain("pot_sapphire", (0.08, 0.36, 0.92), roughness=0.14)
m_cork = plain("pot_cork", (0.54, 0.36, 0.18), roughness=0.88)
m_tray = gg.materials.wood("pot_tray", color=(0.14, 0.072, 0.028), seed=54)
bm = bmesh.new()
# Wooden display tray on left
add_rounded_box(bm, (-0.42, -0.35, ZTOP), (0.10, 0.04, ZTOP + 0.028), bevel=0.008, slot=5)
# Cluster of glowing ruby, amber, emerald & sapphire potion flasks!
for px, py, r, h, sl in (
    (-0.30, -0.12, 0.068, 0.16, 0),   # big ruby flask
    (-0.14, -0.22, 0.062, 0.14, 1),   # glowing amber bulb
    (-0.02, -0.06, 0.058, 0.17, 2),   # tall emerald elixir
    (-0.24, -0.26, 0.048, 0.12, 3),   # sapphire vial
    (-0.10, -0.04, 0.050, 0.13, 0),   # small ruby
    (0.03, -0.24, 0.046, 0.11, 1),    # small amber
):
    add_lathe(
        bm,
        [(r * 0.65, 0.0), (r, h * 0.35), (r * 0.92, h * 0.62), (r * 0.36, h * 0.80), (r * 0.42, h)],
        center=(px, py, ZTOP + 0.026), sides=14, slot=sl, smooth=True,
    )
    add_lathe(
        bm, [(r * 0.28, h * 0.95), (r * 0.32, h + 0.03)],
        center=(px, py, ZTOP + 0.026), sides=10, slot=4, smooth=True,
    )
# Brass apothecary balance scale on right side of counter
add_lathe(bm, [(0.085, 0.0), (0.04, 0.03), (0.018, 0.21)], center=(0.27, -0.16, ZTOP), sides=12, slot=6)
add_tube(bm, (0.14, -0.16, ZTOP + 0.20), (0.40, -0.16, ZTOP + 0.20), 0.012, 0.012, sides=8, slot=6)
for sx in (0.15, 0.39):
    add_tube(bm, (sx, -0.16, ZTOP + 0.20), (sx, -0.16, ZTOP + 0.08), 0.006, 0.006, sides=6, slot=6)
    add_lathe(bm, [(0.055, 0.07), (0.072, 0.095)], center=(sx, -0.16, ZTOP), sides=12, slot=6)

wares_0 = finalize_mesh(
    "stall_wares_0", bm, [m_ruby, m_amber_p, m_emerald, m_sapphire, m_cork, m_tray, m_brass],
    size=256, ao=True, ao_distance=0.14,
)
one([clone_stall(0), wares_0], "stall_0")


# Variant 1 (Cell 5): Iron Sword & Bossed Buckler Shield Rack
m_shield_wood = gg.materials.boards(
    "shield_wood", (0.28, 0.14, 0.055), width=0.07, length=0.6, along="Y", across="X", seed=55
)
m_crimson = fabric("shield_crimson", (0.58, 0.05, 0.06), roughness=0.78, bump_strength=0.3, scale=10.0, seed=56)
bm = bmesh.new()
# Wooden angled display cradle for broadsword
for cx in (-0.28, 0.14):
    add_rounded_box(bm, (cx - 0.028, -0.34, ZTOP), (cx + 0.028, -0.16, ZTOP + 0.085), bevel=0.008, slot=4)
# Gleaming steel broadsword resting across cradle
add_rounded_box(
    bm, (-0.24, -0.275, ZTOP + 0.078), (0.34, -0.215, ZTOP + 0.105), bevel=0.008, slot=0,
    rot=Matrix.Rotation(0.08, 4, "Z"),
)
# Tapered sword point
add_lathe(
    bm, [(0.032, 0.0), (0.004, 0.10)], center=(0.33, -0.22, ZTOP + 0.092), sides=4, slot=0, smooth=False,
    rot=Matrix.Rotation(math.pi / 2.0, 4, "Y"),
)
# Brass crossguard, leather grip & pommel
add_rounded_box(bm, (-0.26, -0.345, ZTOP + 0.065), (-0.22, -0.165, ZTOP + 0.125), bevel=0.010, slot=1)
add_tube(bm, (-0.25, -0.255, ZTOP + 0.095), (-0.40, -0.268, ZTOP + 0.095), 0.022, 0.020, sides=10, slot=3)
add_ellipsoid(bm, (-0.42, -0.27, ZTOP + 0.095), (0.030, 0.030, 0.026), slot=1, segs=10, rings=6)

# Round iron-rimmed crimson buckler shield leaning upright behind sword!
sh_rot = Matrix.Rotation(math.radians(-62.0), 4, "X")
add_lathe(
    bm, [(0.19, 0.0), (0.20, 0.028), (0.18, 0.048)],
    center=(-0.12, -0.02, ZTOP + 0.125), sides=18, slot=5, smooth=True, rot=sh_rot,
)
# Steel rim & central boss dome
add_lathe(
    bm, [(0.196, 0.005), (0.208, 0.018), (0.205, 0.034), (0.188, 0.042)],
    center=(-0.12, -0.02, ZTOP + 0.125), sides=18, slot=2, smooth=True,
    cap_bottom=False, cap_top=False, rot=sh_rot,
)
add_ellipsoid(bm, (-0.12, -0.055, ZTOP + 0.145), (0.068, 0.052, 0.068), slot=0, segs=12, rings=8)

# Steel dagger in leather sheath on right side
add_rounded_box(
    bm, (0.18, -0.10, ZTOP + 0.01), (0.40, -0.04, ZTOP + 0.045), bevel=0.010, slot=3,
    rot=Matrix.Rotation(-0.35, 4, "Z"),
)
add_rounded_box(
    bm, (0.14, -0.09, ZTOP + 0.008), (0.20, -0.01, ZTOP + 0.050), bevel=0.008, slot=1,
    rot=Matrix.Rotation(-0.35, 4, "Z"),
)

wares_1 = finalize_mesh(
    "stall_wares_1", bm, [m_steel, m_brass, m_iron, m_leather, m_shield_wood, m_crimson],
    size=256, ao=True, ao_distance=0.14,
)
one([clone_stall(1), wares_1], "stall_1")


# Variant 2 (Cell 6): Woven Wicker Baskets of Apples, Citrus & Colorful Spices
m_apple_r = plain("fr_apple", (0.68, 0.05, 0.04), roughness=0.22)
m_lemon = plain("fr_lemon", (0.94, 0.72, 0.06), roughness=0.38)
m_lime = plain("fr_lime", (0.22, 0.56, 0.06), roughness=0.40)
m_paprika = fabric("sp_paprika", (0.72, 0.14, 0.03), roughness=0.92, bump_strength=0.6, scale=22.0, seed=57)
m_saffron = fabric("sp_saffron", (0.92, 0.54, 0.04), roughness=0.92, bump_strength=0.6, scale=22.0, seed=58)
bm = bmesh.new()
# Basket 1 (left): crimson apples
add_lathe(
    bm, [(0.125, 0.0), (0.155, 0.085), (0.165, 0.105), (0.140, 0.105), (0.115, 0.03)],
    center=(-0.27, -0.18, ZTOP), sides=16, slot=0, smooth=True,
)
for ax, ay, az in (
    (-0.32, -0.20, ZTOP + 0.11), (-0.22, -0.22, ZTOP + 0.11), (-0.27, -0.12, ZTOP + 0.11),
    (-0.27, -0.19, ZTOP + 0.155), (-0.21, -0.14, ZTOP + 0.135), (-0.33, -0.14, ZTOP + 0.13),
):
    add_ellipsoid(bm, (ax, ay, az), (0.048, 0.048, 0.044), slot=1, segs=10, rings=8)

# Basket 2 (center): golden lemons & green limes
add_lathe(
    bm, [(0.115, 0.0), (0.142, 0.08), (0.152, 0.10), (0.130, 0.10), (0.105, 0.03)],
    center=(0.03, -0.24, ZTOP), sides=16, slot=0, smooth=True,
)
for lx, ly, lz, sl in (
    (-0.02, -0.26, ZTOP + 0.105, 2), (0.08, -0.26, ZTOP + 0.105, 2),
    (0.03, -0.19, ZTOP + 0.105, 3), (0.03, -0.25, ZTOP + 0.148, 2),
    (-0.02, -0.21, ZTOP + 0.132, 3),
):
    add_ellipsoid(bm, (lx, ly, lz), (0.046, 0.038, 0.038), slot=sl, segs=10, rings=8)

# Basket 3 & 4 (right): piled cones of red paprika and golden saffron spices!
for bx, by, sl in ((0.30, -0.25, 4), (0.28, -0.02, 5)):
    add_lathe(
        bm, [(0.105, 0.0), (0.132, 0.075), (0.140, 0.092), (0.120, 0.092), (0.095, 0.03)],
        center=(bx, by, ZTOP), sides=14, slot=0, smooth=True,
    )
    add_lathe(
        bm, [(0.118, 0.075), (0.085, 0.135), (0.035, 0.175), (0.008, 0.19)],
        center=(bx, by, ZTOP), sides=14, slot=sl, smooth=True,
    )

wares_2 = finalize_mesh(
    "stall_wares_2", bm, [m_wicker, m_apple_r, m_lemon, m_lime, m_paprika, m_saffron],
    size=256, ao=True, ao_distance=0.14,
)
one([clone_stall(2), wares_2], "stall_2")


# Variant 3 (Cell 7): Rolled Fine Cloth Bolts & Open Gold Coin Chest
m_teal = fabric("bolt_teal", (0.04, 0.36, 0.42), roughness=0.86, bump_strength=0.35, scale=12.0, seed=59)
m_burg = fabric("bolt_burg", (0.48, 0.06, 0.14), roughness=0.86, bump_strength=0.35, scale=12.0, seed=60)
m_ochre = fabric("bolt_ochre", (0.76, 0.50, 0.08), roughness=0.86, bump_strength=0.35, scale=12.0, seed=61)
m_chest_w = gg.materials.wood("chest_w", color=(0.14, 0.065, 0.025), seed=62)
m_gold = plain("chest_gold", (0.95, 0.72, 0.12), roughness=0.18, metallic=0.95)
bm = bmesh.new()
# Fan of 3 rolled fabric bolts on left side of counter (all 3 colors clearly visible!)
roll_rot = Matrix.Rotation(math.pi / 2.0, 4, "Y") @ Matrix.Rotation(0.14, 4, "Z")
for rx, ry, rz, sl in (
    (-0.24, -0.29, ZTOP + 0.056, 0),   # teal front
    (-0.23, -0.15, ZTOP + 0.056, 1),   # burgundy middle
    (-0.22, -0.02, ZTOP + 0.095, 2),   # ochre elevated back
):
    add_lathe(
        bm, [(0.056, -0.175), (0.058, 0.0), (0.056, 0.175)],
        center=(rx, ry, rz), sides=14, slot=sl, smooth=True, rot=roll_rot,
    )
# Open brass-bound strongbox brimming with gold coins on right side!
add_rounded_box(bm, (0.07, -0.34, ZTOP), (0.42, -0.09, ZTOP + 0.14), bevel=0.012, slot=3, smooth=False)
# Brass straps & dark iron front lockplate on chest
for sx in (0.12, 0.37):
    add_rounded_box(bm, (sx - 0.016, -0.348, ZTOP), (sx + 0.016, -0.082, ZTOP + 0.145), bevel=0.005, slot=4, smooth=False)
add_rounded_box(bm, (0.215, -0.354, ZTOP + 0.055), (0.275, -0.330, ZTOP + 0.115), bevel=0.005, slot=5, smooth=False)
# Raised open chest lid tilted backward
add_rounded_box(
    bm, (0.07, -0.11, ZTOP + 0.13), (0.42, -0.05, ZTOP + 0.29), bevel=0.012, slot=3, smooth=False,
    rot=Matrix.Rotation(-0.35, 4, "X"), pivot=(0.245, -0.09, ZTOP + 0.14),
)
# Heaping mound of gleaming gold coins inside chest
add_ellipsoid(bm, (0.245, -0.215, ZTOP + 0.145), (0.145, 0.095, 0.055), slot=4, segs=12, rings=8, smooth=False)
for cx, cy, cz in (
    (0.18, -0.23, ZTOP + 0.175), (0.25, -0.20, ZTOP + 0.185),
    (0.31, -0.24, ZTOP + 0.172), (0.22, -0.18, ZTOP + 0.178),
):
    add_lathe(bm, [(0.028, 0.0), (0.028, 0.014)], center=(cx, cy, cz), sides=10, slot=4, smooth=False)

wares_3 = finalize_mesh(
    "stall_wares_3", bm, [m_teal, m_burg, m_ochre, m_chest_w, m_gold, m_iron],
    size=256, ao=True, ao_distance=0.14,
)
one([clone_stall(3), wares_3], "stall_3")


# ---------------------------------------------------------------------------
# Cell 8: Timber Courtyard Bench (carved oak planks + wrought-iron legs/arms)
# ---------------------------------------------------------------------------
m_bench_w = gg.materials.boards(
    "bench_wood", (0.20, 0.105, 0.042), width=0.12, length=1.0, along="X", across="Y", seed=70
)
bm = bmesh.new()
# Two seat planks + beveled front lip
add_rounded_box(bm, (-0.43, -0.24, 0.32), (0.43, -0.06, 0.375), bevel=0.012, slot=0)
add_rounded_box(bm, (-0.43, -0.04, 0.32), (0.43, 0.14, 0.375), bevel=0.012, slot=0)
# Slightly reclined slatted backrest planks
back_rot = Matrix.Rotation(-0.18, 4, "X")
add_rounded_box(bm, (-0.43, 0.15, 0.44), (0.43, 0.205, 0.56), bevel=0.012, slot=0, rot=back_rot, pivot=(0.0, 0.16, 0.36))
add_rounded_box(bm, (-0.43, 0.15, 0.59), (0.43, 0.205, 0.71), bevel=0.012, slot=0, rot=back_rot, pivot=(0.0, 0.16, 0.36))
# Wrought-iron end frames, legs & curved armrests
for sx in (-1.0, 1.0):
    x = sx * 0.37
    add_tube(bm, (x, -0.22, 0.0), (x, -0.20, 0.48), 0.024, 0.022, sides=8, slot=1)
    add_tube(bm, (x, 0.16, 0.0), (x, 0.19, 0.71), 0.024, 0.020, sides=8, slot=1)
    add_tube(bm, (x, -0.21, 0.16), (x, 0.17, 0.16), 0.018, 0.018, sides=8, slot=1)
    add_tube(bm, (x, -0.21, 0.33), (x, 0.17, 0.33), 0.022, 0.022, sides=8, slot=1)
    # Curved armrest bar
    add_tube(bm, (x, -0.21, 0.48), (x, 0.17, 0.50), 0.022, 0.022, sides=8, slot=1)
    add_ellipsoid(bm, (x, -0.22, 0.485), (0.028, 0.032, 0.028), slot=1, segs=8, rings=6)

bench = finalize_mesh("bench", bm, [m_bench_w, m_iron], size=256, ao=True, ao_distance=0.22)
one(bench, "bench")


# ---------------------------------------------------------------------------
# Cell 9: Potted Terracotta Cypress Tree (flared molded terracotta planter +
# rich sculpted tapering evergreen cypress conifer, ~1.24 m tall)
# ---------------------------------------------------------------------------
m_terra = terracotta_mat("cypress_terra")
m_soil = gg.materials.ground("cypress_soil", "dirt", seed=75)
m_cypress_trunk = gg.materials.bark("cypress_bark", color=(0.11, 0.06, 0.025), seed=76)
m_cypress_leaf = gg.materials.leaves("cypress_leaf", color=(0.032, 0.155, 0.048), seed=77)

bm = bmesh.new()
# Flared molded terracotta pot with thick collar rim
add_lathe(
    bm,
    [
        (0.18, 0.0),
        (0.20, 0.04),
        (0.245, 0.24),
        (0.27, 0.32),
        (0.29, 0.34),
        (0.29, 0.40),
        (0.245, 0.40),
        (0.235, 0.34),
    ],
    sides=20, slot=0, smooth=True, cap_bottom=True, cap_top=False,
)
# Dark soil mound inside pot
add_lathe(bm, [(0.24, 0.34), (0.24, 0.365)], sides=18, slot=1, smooth=False, cap_bottom=False, cap_top=True)
# Short woody stem emerging from soil
add_lathe(bm, [(0.055, 0.34), (0.042, 0.54)], sides=10, slot=2, smooth=True)

# Sculpted layered tapering cypress foliage crown (z = 0.44..1.24 m)
rng = random.Random(79)
offset = Vector((7.3, 4.1, 2.9))
tiers = [
    (0.56, 0.23, 5, 0.075),
    (0.72, 0.21, 5, 0.065),
    (0.88, 0.175, 4, 0.052),
    (1.03, 0.135, 4, 0.036),
    (1.16, 0.095, 1, 0.0),
]
for zc, rad, count, spread in tiers:
    for k in range(count):
        ang = 2.0 * math.pi * k / max(count, 1) + zc * 2.1
        at = Vector((spread * math.cos(ang), spread * math.sin(ang), zc))
        r = rad * (1.0 if count == 1 else rng.uniform(0.68, 0.84))
        made = bmesh.ops.create_icosphere(
            bm, subdivisions=2, radius=1.0,
            matrix=Matrix.Translation(at) @ Matrix.Diagonal((r, r, r * 1.45, 1.0)),
        )
        for v in made["verts"]:
            out_v = v.co - at
            v.co = at + out_v * (1.0 + 0.18 * mnoise.noise(v.co * 4.5 + offset))
        for f in dict.fromkeys(f for v in made["verts"] for f in v.link_faces):
            f.material_index = 3
            f.smooth = True

cypress = finalize_mesh(
    "cypress", bm, [m_terra, m_soil, m_cypress_trunk, m_cypress_leaf], size=256, ao=True, ao_distance=0.20
)
one(cypress, "cypress")


# ---------------------------------------------------------------------------
# Cell 10: Oak Barrel & Goods Crate Cluster (barrel + angled produce crate +
# tied burlap grain sack leaning beside them)
# ---------------------------------------------------------------------------
m_g_stave = gg.materials.boards(
    "goods_stave", (0.18, 0.092, 0.036), width=0.075, length=1.0, along="Z", across="X", seed=81
)
m_g_crate = gg.materials.boards(
    "goods_crate", (0.25, 0.145, 0.058), width=0.09, length=0.8, along="X", across="Z", seed=82
)
m_burlap = fabric("goods_burlap", (0.56, 0.44, 0.24), roughness=0.95, bump_strength=0.55, scale=14.0, seed=83)

bm = bmesh.new()
# Oak barrel tucked back-left (-0.17, +0.11)
add_lathe(
    bm,
    [(0.185, 0.0), (0.215, 0.16), (0.228, 0.34), (0.215, 0.52), (0.188, 0.68)],
    center=(-0.17, 0.11, 0.0), sides=16, slot=0, smooth=True,
)
for hz, hr in ((0.08, 0.208), (0.34, 0.236), (0.58, 0.208)):
    add_lathe(
        bm, [(hr - 0.01, hz - 0.025), (hr, hz - 0.02), (hr, hz + 0.02), (hr - 0.01, hz + 0.025)],
        center=(-0.17, 0.11, 0.0), sides=16, slot=2, smooth=True, cap_bottom=False, cap_top=False,
    )
# Angled wooden goods crate front-right (+0.17, -0.10)
crot = Matrix.Rotation(-0.24, 4, "Z")
add_rounded_box(bm, (-0.02, -0.34, 0.0), (0.38, 0.06, 0.38), bevel=0.015, slot=1, smooth=False, rot=crot)
# Plump tied burlap grain sack leaning front-left (-0.18, -0.22)
add_lathe(
    bm,
    [(0.14, 0.0), (0.175, 0.10), (0.165, 0.24), (0.095, 0.34), (0.055, 0.39), (0.095, 0.46)],
    center=(-0.19, -0.20, 0.0), sides=14, slot=3, smooth=True,
    rot=Matrix.Rotation(0.12, 4, "Y"),
)
# Rope cinch around sack neck
add_lathe(
    bm, [(0.062, 0.375), (0.066, 0.405)],
    center=(-0.19, -0.20, 0.0), sides=12, slot=1, smooth=True,
    rot=Matrix.Rotation(0.12, 4, "Y"),
)

goods = finalize_mesh(
    "goods", bm, [m_g_stave, m_g_crate, m_iron, m_burlap], size=256, ao=True, ao_distance=0.20
)
one(goods, "goods")


# ---------------------------------------------------------------------------
# Cell 11: Wrought-Iron Plaza Lantern Post (stepped octagonal limestone base,
# fluted iron post, wide bright luminous amber-gold glass chamber baked with
# ao=False so ribs never darken it, pagoda cap & spire, ~1.32 m tall)
# ---------------------------------------------------------------------------
m_post_stone = gg.materials.stone("lantern_stone", color=(0.40, 0.38, 0.34), seed=90)
m_lamp_glow = plain("lantern_glass", (1.0, 0.88, 0.42), roughness=0.14)

bm = bmesh.new()
# Stepped octagonal limestone plinth base
add_lathe(
    bm, [(0.21, 0.0), (0.21, 0.10), (0.16, 0.14), (0.15, 0.24), (0.11, 0.27)],
    sides=8, slot=0, smooth=False,
)
# Fluted tapering wrought-iron lamp post with decorative brass & iron collars
add_lathe(
    bm,
    [
        (0.085, 0.25), (0.065, 0.32), (0.048, 0.46),
        (0.062, 0.49), (0.042, 0.52), (0.036, 0.86),
        (0.058, 0.89), (0.034, 0.92),
    ],
    sides=12, slot=1, smooth=True,
)
# Ornamental cross-bar resting pins just under the lantern head
add_tube(bm, (-0.14, 0.0, 0.86), (0.14, 0.0, 0.86), 0.015, 0.013, sides=8, slot=1)
for sx in (-1.0, 1.0):
    add_ellipsoid(bm, (sx * 0.15, 0.0, 0.86), (0.022, 0.022, 0.022), slot=2, segs=8, rings=6)
    add_tube(bm, (0.0, 0.0, 0.74), (sx * 0.11, 0.0, 0.86), 0.011, 0.011, sides=6, slot=1)

# Slim wrought-iron lantern base, slender corner ribs & compact pagoda cap
add_lathe(bm, [(0.065, 0.89), (0.115, 0.92), (0.105, 0.935)], sides=6, slot=2, smooth=False)
for k in range(6):
    a = 2.0 * math.pi * k / 6.0
    add_tube(
        bm,
        (0.112 * math.cos(a), 0.112 * math.sin(a), 0.92),
        (0.150 * math.cos(a), 0.150 * math.sin(a), 1.18),
        0.009, 0.009, sides=6, slot=1, smooth=False,
    )
# Compact hexagonal roof cap + brass finial spire (leaves wide glowing glass brightly visible!)
add_lathe(
    bm, [(0.175, 1.17), (0.162, 1.20), (0.088, 1.26), (0.028, 1.29), (0.010, 1.33)],
    sides=6, slot=1, smooth=False,
)
lantern_post = finalize_mesh(
    "lantern_post", bm, [m_post_stone, m_iron, m_brass], size=256, ao=True, ao_distance=0.22
)

# Separate bright golden-cream glass lantern chamber baked with ao=False so it glows warmly!
bm_g = bmesh.new()
add_lathe(
    bm_g, [(0.105, 0.925), (0.142, 1.165), (0.132, 1.185)],
    sides=6, slot=0, smooth=False,
)
lantern_glass = finalize_mesh("lantern_glass", bm_g, [m_lamp_glow], size=128, ao=False)
one([lantern_post, lantern_glass], "lantern")


# ---------------------------------------------------------------------------
# Cells 12-13: Side-facing Courtyard Benches (facing inward toward Fountain!)
# bench_east faces +X (placed on west side); bench_west faces -X (east side).
# ---------------------------------------------------------------------------
one(gg.turned(bench, 3, "bench_east"), "bench_east")
one(gg.turned(bench, 1, "bench_west"), "bench_west")


# ---------------------------------------------------------------------------
# Cell 14: Flowering Courtyard Shrub (lush evergreen shrub with warm blossoms)
# ---------------------------------------------------------------------------
m_shrub_leaf = gg.materials.leaves("shrub_leaf", color=(0.045, 0.19, 0.055), seed=94)
m_bloom_gold = plain("shrub_gold", (0.95, 0.72, 0.16), roughness=0.55)
m_bloom_coral = plain("shrub_coral", (0.88, 0.34, 0.24), roughness=0.55)

bm = bmesh.new()
rng_s = random.Random(95)
off_s = Vector((3.7, 9.2, 1.5))
for cx, cy, cz, r in (
    (0.0, 0.0, 0.26, 0.26),
    (-0.18, -0.10, 0.20, 0.19),
    (0.19, -0.08, 0.21, 0.20),
    (-0.12, 0.16, 0.22, 0.20),
    (0.15, 0.15, 0.20, 0.19),
    (0.0, -0.02, 0.42, 0.18),
):
    at = Vector((cx, cy, cz))
    made = bmesh.ops.create_icosphere(
        bm, subdivisions=2, radius=1.0,
        matrix=Matrix.Translation(at) @ Matrix.Diagonal((r, r, r * 0.92, 1.0)),
    )
    for v in made["verts"]:
        v.co = at + (v.co - at) * (1.0 + 0.18 * mnoise.noise(v.co * 4.5 + off_s))
    for f in dict.fromkeys(f for v in made["verts"] for f in v.link_faces):
        f.material_index = 0
        f.smooth = True
# Warm golden & coral flower clusters dotted over sunlit crown
for fx, fy, fz, sl in (
    (-0.14, -0.18, 0.32, 1), (0.12, -0.16, 0.34, 2), (0.02, -0.12, 0.48, 1),
    (-0.22, 0.04, 0.30, 2), (0.21, 0.06, 0.31, 1), (0.08, 0.16, 0.38, 2),
    (-0.07, 0.12, 0.44, 1),
):
    add_ellipsoid(bm, (fx, fy, fz), (0.042, 0.042, 0.036), slot=sl, segs=8, rings=6)

shrub = finalize_mesh(
    "shrub", bm, [m_shrub_leaf, m_bloom_gold, m_bloom_coral], size=256, ao=True, ao_distance=0.18
)
one(shrub, "shrub")

# Cell 15: Clear padding for crisp 4x4 grid
one(gg.blank("clear"), "clear")

result = [os.path.relpath(path, args["assets"]) for path in models]
