# SPDX-License-Identifier: GPL-3.0-or-later
"""The talk scene's central courtyard fountain, baked in `talk_fountain.art` round its pivot.

A 2.4 x 2.4 x 1.8 m octagonal carved limestone basin with corner pilasters, tiered central stone
urn spout, rippling turquoise water surface, arcing cascade jets and foamy white splash crown.

Baked under `Frame::Pivot` with `directions: Some(1)`, so parts are turned one quarter clockwise
(`gg.turned(part, 1, ...)`) before export to face `-Y` (down the screen) as modeled.
"""

import math
import os

import bmesh
import bpy
from mathutils import Matrix, Vector

out = os.path.join(args["assets"], "art", ".talk_fountain")
gg.empty()
models = []


def save(parts, stem):
    turned = [gg.turned(part, 1, f"{part.name}_turned") for part in parts]
    models.append(gg.export_glb(turned, os.path.join(out, f"{stem}.glb")))


def water_mat(name):
    """Sparkling turquoise basin water with concentric ripple rings and glossy sheen."""
    material = bpy.data.materials.new(name)
    material.use_nodes = True
    tree = material.node_tree
    surface = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    coords = tree.nodes.new("ShaderNodeTexCoord")
    sep = tree.nodes.new("ShaderNodeSeparateXYZ")
    tree.links.new(coords.outputs["Object"], sep.inputs["Vector"])
    comb = tree.nodes.new("ShaderNodeCombineXYZ")
    tree.links.new(sep.outputs["X"], comb.inputs["X"])
    tree.links.new(sep.outputs["Y"], comb.inputs["Y"])
    comb.inputs["Z"].default_value = 0.0
    dist = tree.nodes.new("ShaderNodeVectorMath")
    dist.operation = "LENGTH"
    tree.links.new(comb.outputs["Vector"], dist.inputs[0])
    # Concentric wave ripples radiating from central spout
    wave = tree.nodes.new("ShaderNodeTexWave")
    wave.wave_type = "RINGS"
    wave.rings_direction = "Z"
    wave.inputs["Scale"].default_value = 4.2
    wave.inputs["Distortion"].default_value = 1.6
    wave.inputs["Detail"].default_value = 3.0
    tree.links.new(coords.outputs["Object"], wave.inputs["Vector"])
    # Blend deep rich turquoise near rim/center with bright cyan sunlit ripples
    caustics = tree.nodes.new("ShaderNodeTexVoronoi")
    caustics.feature = "DISTANCE_TO_EDGE"
    caustics.inputs["Scale"].default_value = 5.5
    tree.links.new(coords.outputs["Object"], caustics.inputs["Vector"])
    sparkle = tree.nodes.new("ShaderNodeMath")
    sparkle.operation = "MULTIPLY_ADD"
    tree.links.new(wave.outputs["Fac"], sparkle.inputs[0])
    sparkle.inputs[1].default_value = 0.55
    tree.links.new(caustics.outputs["Distance"], sparkle.inputs[2])
    ramp = tree.nodes.new("ShaderNodeValToRGB")
    el = ramp.color_ramp.elements
    el[0].position = 0.25
    el[0].color = (0.04, 0.36, 0.48, 1.0)
    el[1].position = 0.72
    el[1].color = (0.14, 0.68, 0.76, 1.0)
    e2 = el.new(0.95)
    e2.color = (0.62, 0.92, 0.96, 1.0)
    tree.links.new(sparkle.outputs["Value"], ramp.inputs["Fac"])
    tree.links.new(ramp.outputs["Color"], surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = 0.12
    bump = tree.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = 0.45
    bump.inputs["Distance"].default_value = 0.02
    tree.links.new(wave.outputs["Fac"], bump.inputs["Height"])
    tree.links.new(bump.outputs["Normal"], surface.inputs["Normal"])
    return material


def foam_mat(name):
    """Bright sparkling white-aqua spray foam and water splash crests."""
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
    ramp.color_ramp.elements[0].color = (0.42, 0.84, 0.90, 1.0)
    ramp.color_ramp.elements[1].position = 0.68
    ramp.color_ramp.elements[1].color = (0.92, 0.98, 1.0, 1.0)
    tree.links.new(noise.outputs["Fac"], ramp.inputs["Fac"])
    tree.links.new(ramp.outputs["Color"], surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = 0.20
    bump = tree.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = 0.40
    bump.inputs["Distance"].default_value = 0.015
    tree.links.new(noise.outputs["Fac"], bump.inputs["Height"])
    tree.links.new(bump.outputs["Normal"], surface.inputs["Normal"])
    return material


def add_lathe(bm, profile, center=(0.0, 0.0, 0.0), sides=8, slot=0, smooth=False,
              cap_bottom=True, cap_top=True, phase=0.0):
    cx, cy, cz = center
    rings = []
    for r, z in profile:
        ring = []
        for k in range(sides):
            a = phase + 2.0 * math.pi * k / sides
            ring.append(bm.verts.new((cx + r * math.cos(a), cy + r * math.sin(a), cz + z)))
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


def add_ellipsoid(bm, center, radii, slot=0, segs=12, rings=8, smooth=True, rot=Matrix.Identity(4)):
    mat = Matrix.Translation(center) @ rot @ Matrix.Diagonal((*radii, 1.0))
    made = bmesh.ops.create_uvsphere(bm, u_segments=segs, v_segments=rings, radius=1.0, matrix=mat)
    for f in dict.fromkeys(f for v in made["verts"] for f in v.link_faces):
        f.material_index = slot
        f.smooth = smooth


def add_arc_stream(bm, pts, radii, sides=8, slot=0, smooth=True):
    """Sweeps a tapered water stream ribbon along 3D curve `pts` with per-point `radii`."""
    rings = []
    for i, (p, r) in enumerate(zip(pts, radii)):
        p = Vector(p)
        if i == 0:
            tan = (Vector(pts[1]) - p).normalized()
        elif i == len(pts) - 1:
            tan = (p - Vector(pts[i - 1])).normalized()
        else:
            tan = (Vector(pts[i + 1]) - Vector(pts[i - 1])).normalized()
        rot = tan.to_track_quat("Z", "Y").to_matrix().to_4x4()
        ring = []
        for k in range(sides):
            a = 2.0 * math.pi * k / sides
            ring.append(bm.verts.new(p + rot @ Vector((r * math.cos(a), r * math.sin(a), 0.0))))
        rings.append(ring)
    for low, high in zip(rings, rings[1:]):
        for k in range(sides):
            j = (k + 1) % sides
            f = bm.faces.new((low[k], low[j], high[j], high[k]))
            f.material_index = slot
            f.smooth = smooth
    bm.faces.new(list(reversed(rings[0]))).material_index = slot
    bm.faces.new(rings[-1]).material_index = slot


# Part 1: Carved Octagonal Limestone Basin & Tiered Central Stone Urn
m_limestone = gg.materials.stone("fnt_limestone", color=(0.50, 0.46, 0.40), seed=101, scale=0.8)
m_trim_stone = gg.materials.stone("fnt_trim", color=(0.60, 0.56, 0.49), seed=102, scale=0.9)
m_base_moss = gg.materials.stone(
    "fnt_base", color=(0.36, 0.34, 0.30), moss=(0.10, 0.22, 0.08), seed=103, scale=1.0
)
LIME, TRIM, BASE = 0, 1, 2
OCT_PHASE = math.pi / 8.0

bm = bmesh.new()
# Outer octagonal stepped plinth & carved basin wall + wide molded coping rim (outer r = 1.20 m)
add_lathe(
    bm,
    [
        (1.22, 0.0),
        (1.22, 0.11),
        (1.13, 0.14),
        (1.11, 0.44),
        (1.18, 0.47),
        (1.18, 0.56),
        (0.95, 0.56),
        (0.94, 0.16),
    ],
    sides=8, slot=LIME, smooth=False, cap_bottom=True, cap_top=True, phase=OCT_PHASE,
)
# Decorative molded bright coping cap bevel on top rim
add_lathe(
    bm,
    [(1.17, 0.555), (1.14, 0.585), (0.98, 0.585), (0.95, 0.555)],
    sides=8, slot=TRIM, smooth=False, cap_bottom=False, cap_top=False, phase=OCT_PHASE,
)
# 8 Carved corner stone pilasters accenting each octagon vertex (clean sunlit limestone caps!)
for k in range(8):
    a = OCT_PHASE + 2.0 * math.pi * k / 8.0
    px, py = 1.13 * math.cos(a), 1.13 * math.sin(a)
    add_lathe(
        bm,
        [(0.115, 0.0), (0.115, 0.13), (0.095, 0.15), (0.095, 0.46), (0.112, 0.48), (0.112, 0.575)],
        center=(px, py, 0.0), sides=6, slot=TRIM, smooth=False, phase=a,
    )

# Central fluted octagonal pedestal rising out of main basin
add_lathe(
    bm,
    [
        (0.42, 0.16),
        (0.40, 0.28),
        (0.32, 0.36),
        (0.28, 0.68),
        (0.34, 0.74),
    ],
    sides=8, slot=BASE, smooth=False, cap_bottom=False, cap_top=False, phase=OCT_PHASE,
)
# Wide sculpted lower catch-bowl (r = 0.62 m, z = 0.72..0.96 m)
add_lathe(
    bm,
    [
        (0.26, 0.70),
        (0.46, 0.78),
        (0.60, 0.87),
        (0.64, 0.92),
        (0.64, 0.97),
        (0.54, 0.97),
        (0.48, 0.87),
        (0.22, 0.84),
    ],
    sides=16, slot=TRIM, smooth=True, cap_bottom=False, cap_top=True,
)
# Graceful central baluster stem + upper carved lotus urn bowl (z = 0.84..1.60 m)
add_lathe(
    bm,
    [
        (0.22, 0.84),
        (0.18, 0.94),
        (0.21, 1.08),
        (0.15, 1.24),
        (0.20, 1.32),
        (0.34, 1.41),
        (0.37, 1.46),
        (0.36, 1.51),
        (0.28, 1.51),
        (0.22, 1.42),
    ],
    sides=16, slot=TRIM, smooth=True, cap_bottom=False, cap_top=True,
)
# Carved stone spout finial crown at very top of urn (z = 1.42..1.64 m)
add_lathe(
    bm,
    [(0.14, 1.42), (0.11, 1.52), (0.08, 1.59), (0.10, 1.63), (0.055, 1.65)],
    sides=12, slot=LIME, smooth=True, cap_bottom=False, cap_top=True,
)

stone_mesh = bpy.data.meshes.new("fountain_stone")
stone_ob = bpy.data.objects.new("fountain_stone", stone_mesh)
for m in (m_limestone, m_trim_stone, m_base_moss):
    stone_mesh.materials.append(m)
bmesh.ops.remove_doubles(bm, verts=bm.verts[:], dist=1e-5)
bmesh.ops.recalc_face_normals(bm, faces=bm.faces[:])
bmesh.ops.triangulate(bm, faces=bm.faces[:])
bm.to_mesh(stone_mesh)
bm.free()
gg.unwrap(stone_ob, size=512)
gg.bake(stone_ob, "fountain_stone", size=512, ao=True, ao_distance=0.35, samples=16)


# Part 2: Sparkling Turquoise Water Surface, Arcing Cascades & White Splash Crown
m_water = water_mat("fnt_water")
m_foam = foam_mat("fnt_foam")
WATER, FOAM = 0, 1

bm = bmesh.new()
# Main basin sparkling turquoise water disk (z = 0.45 m)
add_lathe(
    bm, [(0.97, 0.41), (0.97, 0.455)], sides=16, slot=WATER, smooth=True,
    cap_bottom=False, cap_top=True, phase=OCT_PHASE,
)
# Upper & lower catch-bowl turquoise water pools
add_lathe(bm, [(0.55, 0.90), (0.55, 0.93)], sides=16, slot=WATER, smooth=True, cap_bottom=False, cap_top=True)
add_lathe(bm, [(0.29, 1.46), (0.29, 1.485)], sides=14, slot=WATER, smooth=True, cap_bottom=False, cap_top=True)

# Central upright fountain plume rising from finial to z = 1.82 m + white frothy splash crown!
add_lathe(
    bm,
    [(0.048, 1.62), (0.056, 1.72), (0.075, 1.79), (0.045, 1.83), (0.015, 1.85)],
    sides=12, slot=FOAM, smooth=True, cap_bottom=False, cap_top=True,
)
for k in range(6):
    a = 2.0 * math.pi * k / 6.0
    add_ellipsoid(
        bm, (0.085 * math.cos(a), 0.085 * math.sin(a), 1.76),
        (0.055, 0.055, 0.042), slot=FOAM, segs=8, rings=6,
    )

# 4 Graceful arcing turquoise-and-foam streams from upper urn (z=1.48) into lower bowl (z=0.92)
for k in range(4):
    a = math.pi / 4.0 + 2.0 * math.pi * k / 4.0
    ca, sa = math.cos(a), math.sin(a)
    pts = [
        (0.32 * ca, 0.32 * sa, 1.49),
        (0.41 * ca, 0.41 * sa, 1.42),
        (0.46 * ca, 0.46 * sa, 1.24),
        (0.47 * ca, 0.47 * sa, 1.04),
        (0.46 * ca, 0.46 * sa, 0.91),
    ]
    add_arc_stream(bm, pts, [0.028, 0.032, 0.026, 0.028, 0.036], sides=8, slot=FOAM)
    add_ellipsoid(bm, (0.46 * ca, 0.46 * sa, 0.930), (0.068, 0.068, 0.018), slot=FOAM, segs=10, rings=6)

# 8 Shimmering cascade ribbons spilling from lower bowl (z=0.95) into main basin (z=0.45) + splash rings!
for k in range(8):
    a = 2.0 * math.pi * k / 8.0
    ca, sa = math.cos(a), math.sin(a)
    pts = [
        (0.60 * ca, 0.60 * sa, 0.95),
        (0.69 * ca, 0.69 * sa, 0.88),
        (0.74 * ca, 0.74 * sa, 0.70),
        (0.76 * ca, 0.76 * sa, 0.52),
        (0.76 * ca, 0.76 * sa, 0.44),
    ]
    add_arc_stream(bm, pts, [0.028, 0.030, 0.025, 0.028, 0.036], sides=8, slot=FOAM)
    # Frothy white splash ring where each stream strikes the turquoise basin water!
    add_ellipsoid(bm, (0.76 * ca, 0.76 * sa, 0.460), (0.088, 0.088, 0.016), slot=FOAM, segs=10, rings=6)

water_mesh = bpy.data.meshes.new("fountain_water")
water_ob = bpy.data.objects.new("fountain_water", water_mesh)
for m in (m_water, m_foam):
    water_mesh.materials.append(m)
bmesh.ops.remove_doubles(bm, verts=bm.verts[:], dist=1e-5)
bmesh.ops.recalc_face_normals(bm, faces=bm.faces[:])
bmesh.ops.triangulate(bm, faces=bm.faces[:])
bm.to_mesh(water_mesh)
bm.free()
gg.unwrap(water_ob, size=512)
gg.bake(water_ob, "fountain_water", size=512, ao=False, samples=16)

save([stone_ob, water_ob], "fountain")

result = [os.path.relpath(path, args["assets"]) for path in models]
