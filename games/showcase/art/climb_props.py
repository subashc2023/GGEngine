# SPDX-License-Identifier: GPL-3.0-or-later
"""The climb scene's hero climber and summit beacon shrine, baked under ortho (Frame::Pivot).

Cell 0: Climber (0.75 x 1.0 m in XY, centered at (0, 0), boots flush at y = -0.50).
Cell 1: Goal Shrine / Beacon (0.96 x 1.20 m in XY, centered at (0, 0), plinth flush at y = -0.60).

Both models are exported turned 1 quarter clockwise (`gg.turned(part, 1)`) for Frame::Pivot row 0.
"""

import math
import os
import struct
import zlib

import bmesh
import bpy
from mathutils import Matrix, Vector

assets_dir = args["assets"]
out = os.path.join(assets_dir, "art", ".climb_props")
gg.empty()
models = []


def srgb(r, g, b):
    def lin(c):
        return c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4
    return (lin(r), lin(g), lin(b))


def save_pivot(ob, stem):
    turned = gg.turned(ob, 1, f"{ob.name}_turned")
    models.append(gg.export_glb(turned, os.path.join(out, f"{stem}.glb")))


def cloth_mat(name, base_srgb, roughness=0.88, metallic=0.0, bump_str=0.35, scale=9.0, seed=0):
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    tree = mat.node_tree
    surface = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    coords = tree.nodes.new("ShaderNodeTexCoord")
    shift = tree.nodes.new("ShaderNodeVectorMath")
    shift.operation = "ADD"
    shift.inputs[1].default_value = (seed * 7.3, seed * 3.1, seed * 5.7)
    tree.links.new(coords.outputs["Object"], shift.inputs[0])
    noise = tree.nodes.new("ShaderNodeTexNoise")
    noise.inputs["Scale"].default_value = scale
    noise.inputs["Detail"].default_value = 3.0
    noise.inputs["Roughness"].default_value = 0.55
    tree.links.new(shift.outputs["Vector"], noise.inputs["Vector"])
    base = srgb(*base_srgb)
    dark = tuple(c * 0.72 for c in base)
    light = tuple(min(1.0, c * 1.18) for c in base)
    ramp = tree.nodes.new("ShaderNodeValToRGB")
    ramp.color_ramp.elements[0].position = 0.25
    ramp.color_ramp.elements[0].color = (*dark, 1.0)
    ramp.color_ramp.elements[1].position = 0.75
    ramp.color_ramp.elements[1].color = (*light, 1.0)
    tree.links.new(noise.outputs["Fac"], ramp.inputs["Fac"])
    tree.links.new(ramp.outputs["Color"], surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = roughness
    surface.inputs["Metallic"].default_value = metallic
    bump = tree.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = bump_str
    bump.inputs["Distance"].default_value = 0.015
    tree.links.new(noise.outputs["Fac"], bump.inputs["Height"])
    tree.links.new(bump.outputs["Normal"], surface.inputs["Normal"])
    return mat


def baked_lit_mat(name, base_srgb, dark_srgb=None, spec_strength=0.0, ao_dist=0.22, bump_scale=12.0, seed=0):
    """Unlit-ready material with directional bevel shading & Cycles AO baked into Base Color."""
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    tree = mat.node_tree
    surface = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")

    coords = tree.nodes.new("ShaderNodeTexCoord")
    noise = tree.nodes.new("ShaderNodeTexNoise")
    noise.inputs["Scale"].default_value = bump_scale
    noise.inputs["Detail"].default_value = 4.0
    noise.inputs["Roughness"].default_value = 0.55
    tree.links.new(coords.outputs["Object"], noise.inputs["Vector"])

    base = srgb(*base_srgb)
    dark = srgb(*dark_srgb) if dark_srgb else tuple(c * 0.65 for c in base)
    ramp = tree.nodes.new("ShaderNodeValToRGB")
    ramp.color_ramp.elements[0].position = 0.25
    ramp.color_ramp.elements[0].color = (*dark, 1.0)
    ramp.color_ramp.elements[1].position = 0.78
    ramp.color_ramp.elements[1].color = (*base, 1.0)
    tree.links.new(noise.outputs["Fac"], ramp.inputs["Fac"])

    bump = tree.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = 0.28
    bump.inputs["Distance"].default_value = 0.012
    tree.links.new(noise.outputs["Fac"], bump.inputs["Height"])
    tree.links.new(bump.outputs["Normal"], surface.inputs["Normal"])

    # Top-left directional key light (-0.48, 0.70, 0.53) + cool fill.
    dot_key = tree.nodes.new("ShaderNodeVectorMath")
    dot_key.operation = "DOT_PRODUCT"
    dot_key.inputs[1].default_value = (-0.48, 0.70, 0.53)
    tree.links.new(bump.outputs["Normal"], dot_key.inputs[0])

    mr = tree.nodes.new("ShaderNodeMapRange")
    mr.inputs["From Min"].default_value = -0.35
    mr.inputs["From Max"].default_value = 1.0
    mr.inputs["To Min"].default_value = 0.36
    mr.inputs["To Max"].default_value = 1.20
    tree.links.new(dot_key.outputs["Value"], mr.inputs["Value"])

    ao = tree.nodes.new("ShaderNodeAmbientOcclusion")
    ao.samples = 16
    ao.only_local = True
    ao.inputs["Distance"].default_value = ao_dist
    ao_mr = tree.nodes.new("ShaderNodeMapRange")
    ao_mr.inputs["From Min"].default_value = 0.0
    ao_mr.inputs["From Max"].default_value = 1.0
    ao_mr.inputs["To Min"].default_value = 0.45
    ao_mr.inputs["To Max"].default_value = 1.0
    tree.links.new(ao.outputs["AO"], ao_mr.inputs["Value"])

    shade = tree.nodes.new("ShaderNodeMath")
    shade.operation = "MULTIPLY"
    tree.links.new(mr.outputs["Result"], shade.inputs[0])
    tree.links.new(ao_mr.outputs["Result"], shade.inputs[1])

    lit_col = tree.nodes.new("ShaderNodeVectorMath")
    lit_col.operation = "SCALE"
    tree.links.new(ramp.outputs["Color"], lit_col.inputs[0])
    tree.links.new(shade.outputs["Value"], lit_col.inputs["Scale"])

    out_socket = lit_col.outputs["Vector"]
    if spec_strength > 0.0:
        # Half-vector between L=(-0.48,0.70,0.53) and V=(0,0,1) -> normalize(-0.48, 0.70, 1.53).
        dot_h = tree.nodes.new("ShaderNodeVectorMath")
        dot_h.operation = "DOT_PRODUCT"
        dot_h.inputs[1].default_value = (-0.274, 0.400, 0.874)
        tree.links.new(bump.outputs["Normal"], dot_h.inputs[0])
        clamp_h = tree.nodes.new("ShaderNodeClamp")
        tree.links.new(dot_h.outputs["Value"], clamp_h.inputs["Value"])
        pow_h = tree.nodes.new("ShaderNodeMath")
        pow_h.operation = "POWER"
        pow_h.inputs[1].default_value = 12.0
        tree.links.new(clamp_h.outputs["Result"], pow_h.inputs[0])
        spec_mul = tree.nodes.new("ShaderNodeMath")
        spec_mul.operation = "MULTIPLY"
        spec_mul.inputs[1].default_value = spec_strength
        tree.links.new(pow_h.outputs["Value"], spec_mul.inputs[0])
        spec_vec = tree.nodes.new("ShaderNodeVectorMath")
        spec_vec.operation = "SCALE"
        spec_vec.inputs[0].default_value = (1.0, 0.94, 0.75)
        tree.links.new(spec_mul.outputs["Value"], spec_vec.inputs["Scale"])
        add_spec = tree.nodes.new("ShaderNodeVectorMath")
        add_spec.operation = "ADD"
        tree.links.new(out_socket, add_spec.inputs[0])
        tree.links.new(spec_vec.outputs["Vector"], add_spec.inputs[1])
        out_socket = add_spec.outputs["Vector"]

    tree.links.new(out_socket, surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = 0.55
    return mat


def add_ellipsoid(bm, center, radii, slot=0, rot_z=0.0, rot_x=0.0, segs=12, rings=8):
    """Adds a clean sculpted ellipsoid/capsule primitive."""
    rot = Matrix.Rotation(rot_z, 4, "Z") @ Matrix.Rotation(rot_x, 4, "X")
    mat = Matrix.Translation(center) @ rot @ Matrix.Diagonal((*radii, 1.0))
    made = bmesh.ops.create_uvsphere(bm, u_segments=segs, v_segments=rings, radius=1.0, matrix=mat)
    for f in {f for v in made["verts"] for f in v.link_faces}:
        f.material_index = slot


def add_bevel_prism(bm, poly_xy, z0, z1, inset=0.02, bz=0.03, slot=0):
    """Extrudes a convex 2D polygon in XY with a beveled front face at z1."""
    cx = sum(p[0] for p in poly_xy) / len(poly_xy)
    cy = sum(p[1] for p in poly_xy) / len(poly_xy)
    zm = max(z0 + 0.005, z1 - bz)
    bot = [bm.verts.new((x, y, z0)) for x, y in poly_xy]
    mid = [bm.verts.new((x, y, zm)) for x, y in poly_xy]
    top = []
    for x, y in poly_xy:
        dx, dy = x - cx, y - cy
        d = math.hypot(dx, dy)
        s = max(0.25, (d - inset) / max(d, 1e-5))
        top.append(bm.verts.new((cx + dx * s, cy + dy * s, z1)))
    n = len(poly_xy)
    faces = [bm.faces.new(list(reversed(bot))), bm.faces.new(top)]
    for k in range(n):
        j = (k + 1) % n
        faces.append(bm.faces.new((bot[k], bot[j], mid[j], mid[k])))
        faces.append(bm.faces.new((mid[k], mid[j], top[j], top[k])))
    for f in faces:
        f.material_index = slot


def add_cylinder(bm, p0, p1, r0, r1, slot=0, segs=10):
    """Closed tapered cylinder from 3D point p0 to p1."""
    v0, v1 = Vector(p0), Vector(p1)
    delta = v1 - v0
    length = delta.length
    if length < 1e-4:
        return
    z_axis = delta.normalized()
    up = Vector((0.0, 0.0, 1.0)) if abs(z_axis.z) < 0.9 else Vector((1.0, 0.0, 0.0))
    x_axis = up.cross(z_axis).normalized()
    y_axis = z_axis.cross(x_axis).normalized()
    rot = Matrix((
        (x_axis.x, y_axis.x, z_axis.x, 0.0),
        (x_axis.y, y_axis.y, z_axis.y, 0.0),
        (x_axis.z, y_axis.z, z_axis.z, 0.0),
        (0.0, 0.0, 0.0, 1.0),
    ))
    mat = Matrix.Translation((v0 + v1) * 0.5) @ rot
    made = bmesh.ops.create_cone(
        bm, cap_ends=True, cap_tris=False, segments=segs, radius1=r0, radius2=r1, depth=length, matrix=mat
    )
    for f in {f for v in made["verts"] for f in v.link_faces}:
        f.material_index = slot


def add_box(bm, x0, y0, x1, y1, z0, z1, slot=0, rot_z=0.0):
    cx, cy, cz = (x0 + x1) * 0.5, (y0 + y1) * 0.5, (z0 + z1) * 0.5
    sx, sy, sz = x1 - x0, y1 - y0, z1 - z0
    mat = Matrix.Translation((cx, cy, cz)) @ Matrix.Rotation(rot_z, 4, "Z") @ Matrix.Diagonal((sx, sy, sz, 1.0))
    made = bmesh.ops.create_cube(bm, size=1.0, matrix=mat)
    for f in {f for v in made["verts"] for f in v.link_faces}:
        f.material_index = slot


def finish_prop(name, bm, materials, size=256, ao=True, samples=16, smooth_slots=()):
    mesh = bpy.data.meshes.new(name)
    ob = bpy.data.objects.new(name, mesh)
    for m in materials:
        mesh.materials.append(m)
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces[:])
    for v in bm.verts:
        v.co = (round(v.co.x, 4), round(v.co.y, 4), round(v.co.z, 4))
    bm.to_mesh(mesh)
    bm.free()
    gg.kit._merge(ob)
    with gg.edit(ob) as bm2:
        bmesh.ops.dissolve_degenerate(bm2, dist=1e-4, edges=bm2.edges[:])
        bmesh.ops.triangulate(bm2, faces=bm2.faces[:])
        if smooth_slots:
            for f in bm2.faces:
                if f.material_index in smooth_slots:
                    f.smooth = True
    gg.finish(ob, name, size=size, ao=ao, samples=samples)
    return ob


# ==============================================================================
# Cell 0: Climber (0.75 x 1.0 m in XY, x in [-0.375, 0.375], y in [-0.50, 0.50])
# ==============================================================================
c_cloak = cloth_mat("climber_cloak", (0.94, 0.34, 0.22), roughness=0.82, bump_str=0.38, scale=8.0, seed=1)
c_cloak_trim = cloth_mat("climber_cloak_trim", (0.76, 0.22, 0.16), roughness=0.86, bump_str=0.32, scale=10.0, seed=2)
c_scarf = cloth_mat("climber_scarf", (0.96, 0.87, 0.62), roughness=0.88, bump_str=0.40, scale=12.0, seed=3)
c_tunic = cloth_mat("climber_tunic", (0.28, 0.32, 0.42), roughness=0.88, bump_str=0.30, scale=12.0, seed=4)
c_leather = cloth_mat("climber_leather", (0.34, 0.20, 0.12), roughness=0.68, bump_str=0.32, scale=14.0, seed=5)
c_boot_sole = cloth_mat("climber_sole", (0.20, 0.14, 0.10), roughness=0.82, bump_str=0.35, scale=16.0, seed=6)
c_brass = cloth_mat("climber_brass", (0.90, 0.72, 0.26), roughness=0.28, metallic=0.92, bump_str=0.15, scale=18.0, seed=7)
c_skin = cloth_mat("climber_skin", (0.94, 0.76, 0.64), roughness=0.68, bump_str=0.08, scale=16.0, seed=8)
c_hair = cloth_mat("climber_hair", (0.18, 0.14, 0.15), roughness=0.80, bump_str=0.20, scale=16.0, seed=9)
c_chalk = cloth_mat("climber_chalk", (0.90, 0.88, 0.84), roughness=0.94, bump_str=0.45, scale=20.0, seed=10)
c_rope = cloth_mat("climber_rope", (0.78, 0.66, 0.44), roughness=0.90, bump_str=0.55, scale=22.0, seed=11)
c_hood_dark = cloth_mat("climber_hood_dark", (0.34, 0.12, 0.10), roughness=0.92, bump_str=0.20, scale=10.0, seed=12)

CLIMBER_MATS = [
    c_cloak, c_cloak_trim, c_scarf, c_tunic, c_leather, c_boot_sole,
    c_brass, c_skin, c_hair, c_chalk, c_rope, c_hood_dark,
]
CLOAK, TRIM, SCARF, TUNIC, LEATHER, SOLE, BRASS, SKIN, HAIR, CHALK, ROPE, HOOD_DARK = range(12)

bm = bmesh.new()

# Expedition backpack & sculpted coiled climbing rope loop peeking cleanly behind right shoulder.
add_bevel_prism(
    bm, [(0.08, -0.02), (0.28, -0.01), (0.29, 0.23), (0.10, 0.25)], 0.02, 0.145, inset=0.028, bz=0.038, slot=LEATHER
)
# Continuous braided rope loop (segmented torus arc) slung neatly on the expedition pack!
n_rope = 14
for k in range(n_rope):
    a0 = 2.0 * math.pi * k / n_rope
    a1 = 2.0 * math.pi * ((k + 1) % n_rope) / n_rope
    p0 = (0.23 + math.cos(a0) * 0.085, 0.12 + math.sin(a0) * 0.115, 0.145)
    p1 = (0.23 + math.cos(a1) * 0.085, 0.12 + math.sin(a1) * 0.115, 0.145)
    add_cylinder(bm, p0, p1, 0.032, 0.032, slot=ROPE, segs=6)

# Legs (dark slate climbing trousers) & cuffed chestnut leather boots flush at y = -0.50.
for side, lx in ((-1, -0.125), (1, 0.115)):
    # Thigh / trouser leg
    add_cylinder(bm, (lx * 0.92, -0.06, 0.14), (lx, -0.34, 0.145), 0.082, 0.068, slot=TUNIC, segs=10)
    # Boot cuff & ankle
    add_cylinder(bm, (lx, -0.30, 0.155), (lx + side * 0.01, -0.45, 0.155), 0.075, 0.072, slot=LEATHER, segs=10)
    # Boot toe & chunky sole resting exactly at y = -0.50
    add_bevel_prism(
        bm,
        [(lx - 0.072, -0.498), (lx + 0.095, -0.498), (lx + 0.092, -0.42), (lx - 0.068, -0.42)],
        0.06, 0.22, inset=0.018, bz=0.035, slot=LEATHER,
    )
    add_box(bm, lx - 0.074, -0.50, lx + 0.096, -0.468, 0.05, 0.225, slot=SOLE)

# Belted tunic torso + wide leather utility belt + brass buckle + white-dusted chalk bag!
add_bevel_prism(
    bm,
    [(-0.20, -0.16), (0.19, -0.16), (0.17, 0.12), (-0.18, 0.12)],
    0.06, 0.22, inset=0.025, bz=0.04, slot=TUNIC,
)
# Leather utility belt
add_bevel_prism(
    bm,
    [(-0.215, -0.12), (0.205, -0.12), (0.205, -0.035), (-0.215, -0.035)],
    0.08, 0.245, inset=0.012, bz=0.022, slot=LEATHER,
)
# Gleaming brass belt buckle
add_bevel_prism(
    bm,
    [(-0.042, -0.125), (0.052, -0.125), (0.052, -0.03), (-0.042, -0.03)],
    0.16, 0.268, inset=0.01, bz=0.018, slot=BRASS,
)
# Chalk bag slung at left hip (canvas pouch + bright chalk rim!)
add_ellipsoid(bm, (-0.22, -0.145, 0.19), (0.068, 0.078, 0.062), slot=CHALK, segs=10, rings=6)
add_cylinder(bm, (-0.22, -0.09, 0.19), (-0.21, -0.04, 0.20), 0.042, 0.048, slot=LEATHER, segs=8)

# Layered hooded coral-orange alpine cloak/poncho with crisp dramatic folds!
# Rear cloak hem flaring slightly outward for iconic platformer silhouette.
add_bevel_prism(
    bm,
    [(-0.29, -0.07), (0.24, -0.05), (0.21, 0.24), (-0.23, 0.24)],
    0.04, 0.185, inset=0.03, bz=0.045, slot=TRIM,
)
# Main draped front mantle with layered folds
add_bevel_prism(
    bm,
    [(-0.25, -0.03), (0.22, -0.02), (0.19, 0.23), (-0.20, 0.23)],
    0.10, 0.255, inset=0.035, bz=0.055, slot=CLOAK,
)
# Sculpted vertical cloak fold ridges catching key/fill light
for fx, fw, fz in ((-0.11, 0.055, 0.272), (0.02, 0.062, 0.282), (0.12, 0.052, 0.268)):
    add_cylinder(bm, (fx, -0.02, fz - 0.05), (fx * 0.72, 0.21, fz - 0.04), fw, fw * 0.75, slot=CLOAK, segs=8)

# Gloved climbing hands poised at sides
add_ellipsoid(bm, (-0.255, -0.01, 0.215), (0.056, 0.058, 0.050), slot=LEATHER, segs=8, rings=6)
add_ellipsoid(bm, (0.235, 0.01, 0.225), (0.056, 0.058, 0.050), slot=LEATHER, segs=8, rings=6)

# Billowing warm cream-gold scarf around neck + flowing tail sweeping left!
add_ellipsoid(bm, (0.0, 0.21, 0.255), (0.175, 0.068, 0.065), slot=SCARF, segs=12, rings=8)
# Flowing scarf tail sweeping dynamically out to x = -0.365
add_bevel_prism(
    bm,
    [(-0.365, 0.105), (-0.22, 0.075), (-0.11, 0.165), (-0.15, 0.245), (-0.31, 0.215)],
    0.13, 0.265, inset=0.02, bz=0.032, slot=SCARF,
)
add_bevel_prism(
    bm,
    [(-0.37, 0.115), (-0.26, 0.125), (-0.23, 0.195), (-0.35, 0.195)],
    0.15, 0.275, inset=0.015, bz=0.025, slot=SCARF,
)

# Raised pointed alpine hood framing head (reaching y = +0.50!)
add_ellipsoid(bm, (-0.01, 0.335, 0.16), (0.205, 0.155, 0.145), slot=CLOAK, segs=12, rings=8)
# Sleek tapered hood peak crest reaching y = +0.50
add_bevel_prism(
    bm,
    [(-0.16, 0.35), (0.15, 0.35), (0.06, 0.47), (-0.04, 0.50), (-0.13, 0.46)],
    0.08, 0.245, inset=0.032, bz=0.052, slot=CLOAK,
)
# Dark shadowed hood recess cavity
add_ellipsoid(bm, (0.015, 0.31, 0.225), (0.142, 0.112, 0.075), slot=HOOD_DARK, segs=10, rings=6)
# Warm face peeking eagerly out of hood (slightly 3/4 toward +X)
add_ellipsoid(bm, (0.03, 0.30, 0.255), (0.112, 0.092, 0.072), slot=SKIN, segs=10, rings=8)
# Soft swept dark hair locks under hood brow (rounded organic fringe!)
add_ellipsoid(bm, (-0.01, 0.375, 0.295), (0.078, 0.036, 0.034), slot=HAIR, rot_z=0.18, segs=10, rings=6)
add_ellipsoid(bm, (0.075, 0.370, 0.295), (0.065, 0.032, 0.032), slot=HAIR, rot_z=-0.22, segs=10, rings=6)
# Crisp expressive eyes (2 dark beads so face reads unmistakably at 48x64 px!)
add_ellipsoid(bm, (0.005, 0.315, 0.318), (0.021, 0.026, 0.018), slot=HAIR, segs=8, rings=6)
add_ellipsoid(bm, (0.090, 0.315, 0.318), (0.021, 0.026, 0.018), slot=HAIR, segs=8, rings=6)

climber = finish_prop(
    "climber", bm, CLIMBER_MATS, size=256, ao=True, samples=16,
    smooth_slots=(CLOAK, SCARF, SKIN, ROPE, CHALK),
)
save_pivot(climber, "climber")


# ==============================================================================
# Cell 1: Goal Shrine / Beacon (0.96 x 1.20 m, y in [-0.60, 0.60], lit: false in scene)
# ==============================================================================
# Because Goal uses `lit: false` with color (1.5, 1.25, 0.65, 1.0) in climb.ron,
# we bake directional bevel shading + AO directly into Base Color!
g_stone = baked_lit_mat("goal_stone", (0.42, 0.44, 0.50), (0.24, 0.26, 0.32), spec_strength=0.08, ao_dist=0.25, bump_scale=10.0)
g_stone_dark = baked_lit_mat("goal_stone_dark", (0.28, 0.30, 0.36), (0.16, 0.18, 0.24), spec_strength=0.05, ao_dist=0.25, bump_scale=12.0)
g_gold = baked_lit_mat("goal_gold", (0.86, 0.66, 0.24), (0.48, 0.32, 0.09), spec_strength=0.45, ao_dist=0.22, bump_scale=18.0)
g_crystal_mid = baked_lit_mat("goal_crystal_mid", (0.98, 0.72, 0.24), (0.78, 0.44, 0.08), spec_strength=0.65, ao_dist=0.14, bump_scale=8.0)
g_crystal_core = baked_lit_mat("goal_crystal_core", (1.0, 0.96, 0.76), (0.98, 0.84, 0.42), spec_strength=0.80, ao_dist=0.08, bump_scale=6.0)

GOAL_MATS = [g_stone, g_stone_dark, g_gold, g_crystal_mid, g_crystal_core]
G_STONE, G_DARK, G_GOLD, G_CRYSTAL, G_CORE = range(5)

bm2 = bmesh.new()

# Stepped carved summit plinth resting flush at y = -0.60
add_bevel_prism(bm2, [(-0.46, -0.60), (0.46, -0.60), (0.43, -0.46), (-0.43, -0.46)], 0.02, 0.24, inset=0.032, bz=0.048, slot=G_DARK)
add_bevel_prism(bm2, [(-0.37, -0.48), (0.37, -0.48), (0.34, -0.35), (-0.34, -0.35)], 0.03, 0.26, inset=0.028, bz=0.044, slot=G_STONE)
# Gilded trim molding around plinth
add_bevel_prism(bm2, [(-0.40, -0.49), (0.40, -0.49), (0.39, -0.43), (-0.39, -0.43)], 0.14, 0.285, inset=0.015, bz=0.026, slot=G_GOLD)

# Fluted stone altar pedestal column
add_bevel_prism(bm2, [(-0.24, -0.37), (0.24, -0.37), (0.27, -0.06), (-0.27, -0.06)], 0.04, 0.25, inset=0.028, bz=0.045, slot=G_STONE)
# Decorative recessed panel & gold sun emblem on pedestal
add_bevel_prism(bm2, [(-0.14, -0.32), (0.14, -0.32), (0.14, -0.12), (-0.14, -0.12)], 0.18, 0.272, inset=0.018, bz=0.022, slot=G_DARK)
add_bevel_prism(bm2, [(0.0, -0.29), (0.09, -0.22), (0.0, -0.15), (-0.09, -0.22)], 0.22, 0.30, inset=0.018, bz=0.025, slot=G_GOLD)

# Ornate gilded upper altar cap & sweeping cradle prongs embracing the amber crystal!
add_bevel_prism(bm2, [(-0.36, -0.09), (0.36, -0.09), (0.33, 0.01), (-0.33, 0.01)], 0.06, 0.285, inset=0.024, bz=0.038, slot=G_GOLD)
# Sweeping left & right gilded cradle arms (split into clean convex segments)
for sx in (-1.0, 1.0):
    lower = [(sx * 0.19, -0.05), (sx * 0.34, -0.05), (sx * 0.43, 0.16), (sx * 0.30, 0.16)]
    upper = [(sx * 0.30, 0.13), (sx * 0.43, 0.15), (sx * 0.36, 0.34), (sx * 0.27, 0.28)]
    if sx < 0:
        lower.reverse()
        upper.reverse()
    add_bevel_prism(bm2, lower, 0.08, 0.26, inset=0.018, bz=0.036, slot=G_GOLD)
    add_bevel_prism(bm2, upper, 0.08, 0.26, inset=0.018, bz=0.036, slot=G_GOLD)

# Faceted glowing amber summit crystal (tall hexagonal bipyramid reaching y = +0.60!)
# Built as explicit crisp 3D diamond facets so top-left light creates dramatic sparkling facet planes!
c_top = bm2.verts.new((0.0, 0.60, 0.19))
c_bot = bm2.verts.new((0.0, -0.02, 0.19))
c_front = bm2.verts.new((0.0, 0.29, 0.36))
c_back = bm2.verts.new((0.0, 0.29, 0.05))
ring_pts = [
    (0.24, 0.22, 0.19),
    (0.16, 0.38, 0.25),
    (0.0, 0.44, 0.30),
    (-0.16, 0.38, 0.25),
    (-0.24, 0.22, 0.19),
    (-0.14, 0.08, 0.24),
    (0.0, 0.04, 0.28),
    (0.14, 0.08, 0.24),
]
# Clean crisp faceted bipyramid with bright inner core facets on upper-front faces!
mid_ring = [
    bm2.verts.new((-0.24, 0.26, 0.18)),
    bm2.verts.new((-0.11, 0.26, 0.34)),
    bm2.verts.new((0.11, 0.26, 0.34)),
    bm2.verts.new((0.24, 0.26, 0.18)),
    bm2.verts.new((0.11, 0.26, 0.05)),
    bm2.verts.new((-0.11, 0.26, 0.05)),
]
# Remove unused helper verts
bmesh.ops.delete(bm2, geom=[c_front, c_back], context="VERTS")
for k in range(6):
    j = (k + 1) % 6
    f_up = bm2.faces.new((mid_ring[k], mid_ring[j], c_top))
    f_dn = bm2.faces.new((mid_ring[j], mid_ring[k], c_bot))
    # Bright luminous inner facets on front-facing center planes!
    f_up.material_index = G_CORE if k in (0, 1) else G_CRYSTAL
    f_dn.material_index = G_CORE if k == 1 else G_CRYSTAL

# Small flanking crystal shards for extra beacon magic
for sx in (-1.0, 1.0):
    add_bevel_prism(
        bm2,
        [(sx * 0.27, 0.42), (sx * 0.35, 0.49), (sx * 0.28, 0.56), (sx * 0.22, 0.49)][:: int(sx)],
        0.14, 0.26, inset=0.025, bz=0.045, slot=G_CORE,
    )

goal = finish_prop("goal", bm2, GOAL_MATS, size=256, ao=True, samples=16)
save_pivot(goal, "goal")


# ==============================================================================
# Write textures/climb_bg.png (512 x 288 16:9 alpine twilight night sky & mountain peaks)
# ==============================================================================
def write_png_rgba(path, width, height, rows_rgba):
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    raw = bytearray()
    for row in rows_rgba:
        raw.append(0)
        raw.extend(row)

    def chunk(tag, data):
        crc = zlib.crc32(tag + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    png = (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"sRGB", b"\x00")
        + chunk(b"IDAT", zlib.compress(bytes(raw), level=9))
        + chunk(b"IEND", b"")
    )
    with open(path, "wb") as f:
        f.write(png)


def lerp3(a, b, t):
    return (a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t)


def sample_grad(v, stops):
    for (v0, c0), (v1, c1) in zip(stops, stops[1:]):
        if v <= v1 or v1 == stops[-1][0]:
            t = max(0.0, min(1.0, (v - v0) / max(v1 - v0, 1e-6)))
            t = t * t * (3.0 - 2.0 * t)
            return lerp3(c0, c1, t)
    return stops[-1][1]


def hash01(n):
    return (math.sin(n * 127.1 + 311.7) * 43758.5453123) % 1.0


def tri_wave(t):
    f = t % 1.0
    return 1.0 - abs(2.0 * f - 1.0)


SKY_STOPS = [
    (0.00, (0.04, 0.06, 0.16)),  # Deep alpine midnight indigo
    (0.26, (0.08, 0.14, 0.30)),  # Twilight starry navy
    (0.50, (0.16, 0.26, 0.46)),  # Cool moonlit mountain blue
    (0.66, (0.28, 0.36, 0.52)),  # Misty valley horizon glow
    (0.76, (0.44, 0.38, 0.46)),  # Faint dusk mauve-amber band
    (1.00, (0.06, 0.08, 0.14)),  # Deep alpine gorge base
]

W, H = 512, 288
stars = {}
for s in range(130):
    sx = int(hash01(s * 3.7 + 2.1) * W)
    sy = int(hash01(s * 6.1 + 8.3) * (H * 0.56))
    bright = 0.30 + 0.70 * hash01(s * 9.3 + 1.9)
    big = hash01(s * 13.7 + 4.3) > 0.85
    stars[(sx, sy)] = max(stars.get((sx, sy), 0.0), bright)
    if big:
        for dx, dy in ((-1, 0), (1, 0), (0, -1), (0, 1)):
            stars[((sx + dx) % W, max(0, min(H - 1, sy + dy)))] = max(
                stars.get(((sx + dx) % W, max(0, min(H - 1, sy + dy))), 0.0), bright * 0.38
            )

# Crescent moon positioned in golden-ratio center of the open sky left of the tower
# (visible viewport at scale 42x24 maps to u in [0.204, 0.429], v in [0.208, 0.625])!
MOON_U, MOON_V = 0.325, 0.335
ASPECT = W / float(H)

rows_rgba = []
for y in range(H):
    v = (y + 0.5) / H
    sky_rgb = sample_grad(v, SKY_STOPS)
    row = bytearray(W * 4)
    for x in range(W):
        u = (x + 0.5) / W
        r, g, b = sky_rgb

        # Soft atmospheric moonlight halo & crescent disc in upper-left sky
        du = (u - MOON_U) * ASPECT
        dv = v - MOON_V
        mdist = math.hypot(du, dv)
        halo = math.exp(-mdist * 5.8) * 0.34 + math.exp(-mdist * 18.0) * 0.30
        r = min(1.0, r + halo * 0.72)
        g = min(1.0, g + halo * 0.80)
        b = min(1.0, b + halo * 0.96)

        # Crescent moon: lit disc minus offset shadow disc
        m_rad = 0.048
        if mdist < m_rad + 0.004:
            in_moon = max(0.0, min(1.0, (m_rad - mdist) / 0.004))
            sdist = math.hypot(du - 0.022, dv + 0.010)
            in_cut = max(0.0, min(1.0, (m_rad * 0.92 - sdist) / 0.004))
            cres = in_moon * (1.0 - in_cut * 0.88)
            r, g, b = lerp3((r, g, b), (0.98, 0.95, 0.84), cres)

        # Subtle drifting moonlit cirrus cloud wisps across mid-upper sky
        cloud_y = (v - 0.36 - 0.03 * math.sin(u * 9.0 + 0.5)) / 0.10
        if abs(cloud_y) < 1.5:
            cw = (
                0.5
                + 0.3 * math.sin(u * 14.0 + v * 10.0)
                + 0.2 * math.cos(u * 27.0 - v * 16.0 + 1.2)
            )
            c_alpha = max(0.0, (cw - 0.52) * 1.1) * math.exp(-cloud_y * cloud_y * 2.2) * 0.28
            r, g, b = lerp3((r, g, b), (0.52, 0.62, 0.82), c_alpha)

        # Three layered majestic alpine mountain ranges framing the tower!
        ridge_far = (
            0.61
            - 0.16 * tri_wave(u * 1.5 + 0.08)
            - 0.07 * tri_wave(u * 3.5 + 0.52)
            - 0.03 * tri_wave(u * 7.5 + 0.21)
        )
        ridge_mid = (
            0.72
            - 0.12 * tri_wave(u * 2.2 + 0.65)
            - 0.055 * tri_wave(u * 5.0 + 0.18)
            - 0.020 * tri_wave(u * 11.0 + 0.44)
        )
        ridge_near = (
            0.84
            - 0.085 * tri_wave(u * 2.8 + 0.28)
            - 0.040 * tri_wave(u * 6.5 + 0.77)
            - 0.014 * tri_wave(u * 15.0 + 0.11)
        )

        # Twinkling stars above the far peaks
        if (x, y) in stars and v < ridge_far - 0.02:
            st = stars[(x, y)] * max(0.0, 1.0 - v / 0.60)
            r = min(1.0, r + st * 0.82)
            g = min(1.0, g + st * 0.86)
            b = min(1.0, b + st * 0.98)

        # Far snow-dusted twilight peaks with pale silver-blue moonlit snow rim!
        if v > ridge_far:
            depth = min(1.0, (v - ridge_far) / 0.22)
            snow_rim = max(0.0, 1.0 - (v - ridge_far) / 0.028)
            # Moonlit left slopes brighter than shadowed right slopes
            slope_light = 0.5 + 0.5 * math.cos(u * 18.0 + 0.6)
            col_far = lerp3((0.20, 0.27, 0.44), (0.12, 0.16, 0.29), depth)
            col_far = lerp3(col_far, (0.58, 0.68, 0.86), snow_rim * (0.45 + 0.45 * slope_light))
            aa = min(1.0, (v - ridge_far) * H * 0.75)
            r, g, b = lerp3((r, g, b), col_far, aa)

        # Valley mist veil between far and mid ridges
        if ridge_far < v < ridge_mid + 0.06:
            mist = max(0.0, 1.0 - abs(v - (ridge_mid - 0.02)) / 0.09) * 0.24
            r, g, b = lerp3((r, g, b), (0.34, 0.42, 0.58), mist)

        # Mid dark alpine slate crags
        if v > ridge_mid:
            depth = min(1.0, (v - ridge_mid) / 0.20)
            rim_m = max(0.0, 1.0 - (v - ridge_mid) / 0.016) * 0.14
            col_mid = lerp3((0.12 + rim_m, 0.16 + rim_m, 0.28 + rim_m), (0.07, 0.10, 0.18), depth)
            aa = min(1.0, (v - ridge_mid) * H * 0.8)
            r, g, b = lerp3((r, g, b), col_mid, aa)

        # Near steep pine-rock gorge silhouette grounding the bottom of the screen
        if v > ridge_near:
            depth = min(1.0, (v - ridge_near) / 0.18)
            col_near = lerp3((0.08, 0.11, 0.19), (0.04, 0.06, 0.11), depth)
            aa = min(1.0, (v - ridge_near) * H * 0.85)
            r, g, b = lerp3((r, g, b), col_near, aa)

        dither = (((x * 3 + y * 5) & 7) - 3.5) / (255.0 * 7.0)
        idx = x * 4
        row[idx] = max(0, min(255, int(round((r + dither) * 255.0))))
        row[idx + 1] = max(0, min(255, int(round((g + dither) * 255.0))))
        row[idx + 2] = max(0, min(255, int(round((b + dither) * 255.0))))
        row[idx + 3] = 255
    rows_rgba.append(row)

bg_path = os.path.join(assets_dir, "textures", "climb_bg.png")
write_png_rgba(bg_path, W, H, rows_rgba)

result = [os.path.relpath(path, assets_dir) for path in models] + ["textures/climb_bg.png"]
