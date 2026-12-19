# SPDX-License-Identifier: GPL-3.0-or-later
"""The factory scene's seamless repeating conveyor track tile (`factory_belt.art`).

Covers x, y in [-0.5, 0.5] and z in [0, 0.22], pointing +X so `Sampler::LinearRepeat` tiles
seamlessly along any belt length with zero gutter.
"""

import math
import os

import bmesh
import bpy
from mathutils import Matrix

out = os.path.join(args["assets"], "art", ".factory_belt")
gg.empty()
models = []


def brushed_metal(name, color, roughness=0.36, metallic=0.55, seed=1, period=1.0):
    """Periodic brushed metal along X, with fine directional grain and subtle bump."""
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    tree = mat.node_tree
    bsdf = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    vec, w = gg.field.torus(tree, period)
    shift = tree.nodes.new("ShaderNodeVectorMath")
    shift.operation = "ADD"
    tree.links.new(vec, shift.inputs[0])
    shift.inputs[1].default_value = (seed * 7.13, seed * 3.71, seed * 5.29)
    noise = tree.nodes.new("ShaderNodeTexNoise")
    noise.noise_dimensions = "4D"
    tree.links.new(shift.outputs["Vector"], noise.inputs["Vector"])
    tree.links.new(w, noise.inputs["W"])
    noise.inputs["Scale"].default_value = 10.0
    noise.inputs["Detail"].default_value = 4.0
    noise.inputs["Roughness"].default_value = 0.55
    ramp = tree.nodes.new("ShaderNodeValToRGB")
    ramp.color_ramp.elements[0].position = 0.25
    ramp.color_ramp.elements[0].color = (*(c * 0.78 for c in color), 1.0)
    ramp.color_ramp.elements[1].position = 0.78
    ramp.color_ramp.elements[1].color = (*(min(1.0, c * 1.18) for c in color), 1.0)
    tree.links.new(noise.outputs["Fac"], ramp.inputs["Fac"])
    tree.links.new(ramp.outputs["Color"], bsdf.inputs["Base Color"])
    bsdf.inputs["Roughness"].default_value = roughness
    bsdf.inputs["Metallic"].default_value = metallic
    bump = tree.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = 0.25
    bump.inputs["Distance"].default_value = 0.008
    tree.links.new(noise.outputs["Fac"], bump.inputs["Height"])
    tree.links.new(bump.outputs["Normal"], bsdf.inputs["Normal"])
    return mat


def rubber_mat(name, color, seed=2, period=1.0):
    """Periodic ribbed industrial rubber with fine matte pebble grain."""
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    tree = mat.node_tree
    bsdf = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    vec, w = gg.field.torus(tree, period)
    noise = tree.nodes.new("ShaderNodeTexNoise")
    noise.noise_dimensions = "4D"
    tree.links.new(vec, noise.inputs["Vector"])
    tree.links.new(w, noise.inputs["W"])
    noise.inputs["Scale"].default_value = 28.0
    noise.inputs["Detail"].default_value = 5.0
    noise.inputs["Roughness"].default_value = 0.65
    ramp = tree.nodes.new("ShaderNodeValToRGB")
    ramp.color_ramp.elements[0].position = 0.3
    ramp.color_ramp.elements[0].color = (*(c * 0.75 for c in color), 1.0)
    ramp.color_ramp.elements[1].position = 0.75
    ramp.color_ramp.elements[1].color = (*(min(1.0, c * 1.25) for c in color), 1.0)
    tree.links.new(noise.outputs["Fac"], ramp.inputs["Fac"])
    tree.links.new(ramp.outputs["Color"], bsdf.inputs["Base Color"])
    bsdf.inputs["Roughness"].default_value = 0.76
    bsdf.inputs["Metallic"].default_value = 0.05
    bump = tree.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = 0.35
    bump.inputs["Distance"].default_value = 0.01
    tree.links.new(noise.outputs["Fac"], bump.inputs["Height"])
    tree.links.new(bump.outputs["Normal"], bsdf.inputs["Normal"])
    return mat


def add_box(bm, x0, y0, z0, x1, y1, z1, slot):
    mid = ((x0 + x1) * 0.5, (y0 + y1) * 0.5, (z0 + z1) * 0.5)
    sz = (x1 - x0, y1 - y0, z1 - z0)
    made = bmesh.ops.create_cube(
        bm, size=1.0, matrix=Matrix.Translation(mid) @ Matrix.Diagonal((*sz, 1.0))
    )
    for f in {f for v in made["verts"] for f in v.link_faces}:
        f.material_index = slot


def add_trapezoid_x(bm, xc, half_bot, half_top, y0, y1, z0, z1, slot):
    """Bevelled slat running along Y, cross-section trapezoidal in X-Z."""
    pts = [
        (xc - half_bot, z0),
        (xc + half_bot, z0),
        (xc + half_top, z1),
        (xc - half_top, z1),
    ]
    near = [bm.verts.new((x, y0, z)) for x, z in pts]
    far = [bm.verts.new((x, y1, z)) for x, z in pts]
    faces = [bm.faces.new(near), bm.faces.new(list(reversed(far)))]
    for k in range(4):
        j = (k + 1) % 4
        faces.append(bm.faces.new((near[k], far[k], far[j], near[j])))
    for f in faces:
        f.material_index = slot


def add_trapezoid_y(bm, x0, x1, yc, half_bot, half_top, z0, z1, slot):
    """Bevelled rail running along X, cross-section trapezoidal in Y-Z."""
    pts = [
        (yc - half_bot, z0),
        (yc + half_bot, z0),
        (yc + half_top, z1),
        (yc - half_top, z1),
    ]
    near = [bm.verts.new((x0, y, z)) for y, z in pts]
    far = [bm.verts.new((x1, y, z)) for y, z in pts]
    faces = [bm.faces.new(list(reversed(near))), bm.faces.new(far)]
    for k in range(4):
        j = (k + 1) % 4
        faces.append(bm.faces.new((near[k], near[j], far[j], far[k])))
    for f in faces:
        f.material_index = slot


def add_prism_xy(bm, poly_bot, poly_top, z0, z1, slot):
    """Extruded bevelled 2D polygon from z0 (poly_bot) to z1 (poly_top)."""
    n = len(poly_bot)
    bot = [bm.verts.new((x, y, z0)) for x, y in poly_bot]
    top = [bm.verts.new((x, y, z1)) for x, y in poly_top]
    faces = [bm.faces.new(list(reversed(bot))), bm.faces.new(top)]
    for k in range(n):
        j = (k + 1) % n
        faces.append(bm.faces.new((bot[k], bot[j], top[j], top[k])))
    for f in faces:
        f.material_index = slot


def add_chevron(bm, xc, z0, z1, slot):
    """Crisp bevelled directional chevron pointing +X, built from two CCW wing prisms."""
    tip_x = xc + 0.145
    back_x = xc - 0.105
    arm = 0.088
    inset = 0.012
    # Upper wing (y >= 0) and lower wing (y <= 0), meeting cleanly along y = 0 with CCW winding.
    wings = [
        [(back_x, 0.22), (tip_x - arm, 0.0), (tip_x, 0.0), (back_x + arm, 0.22)],
        [(back_x, -0.22), (back_x + arm, -0.22), (tip_x, 0.0), (tip_x - arm, 0.0)],
    ]
    for p_bot in wings:
        cx = sum(x for x, _ in p_bot) / 4.0
        cy = sum(y for _, y in p_bot) / 4.0
        p_top = []
        for x, y in p_bot:
            # Keep y = 0 vertices flush along the centerline so the two halves fuse with no seam.
            if abs(y) < 1e-6:
                p_top.append((x + (-inset if x > cx else inset), 0.0))
            else:
                dx, dy = x - cx, y - cy
                d = math.hypot(dx, dy) or 1.0
                s = max(0.25, (d - inset) / d)
                p_top.append((cx + dx * s, cy + dy * s))
        add_prism_xy(bm, p_bot, p_top, z0, z1, slot)


def add_rivet(bm, x, y, z0, z1, r, slot):
    made = bmesh.ops.create_cone(
        bm,
        cap_ends=True,
        cap_tris=False,
        segments=8,
        radius1=r,
        radius2=r * 0.65,
        depth=z1 - z0,
        matrix=Matrix.Translation((x, y, (z0 + z1) * 0.5)),
    )
    for f in {f for v in made["verts"] for f in v.link_faces}:
        f.material_index = slot


mat_frame = brushed_metal("belt_frame", (0.14, 0.155, 0.18), roughness=0.45, metallic=0.48, seed=1)
mat_rail = brushed_metal("belt_rail", (0.44, 0.47, 0.52), roughness=0.32, metallic=0.58, seed=2)
mat_roller = brushed_metal("belt_roller", (0.56, 0.58, 0.62), roughness=0.28, metallic=0.62, seed=3)
mat_rubber = rubber_mat("belt_rubber", (0.075, 0.082, 0.095), seed=4)
mat_slat = rubber_mat("belt_slat", (0.125, 0.135, 0.155), seed=5)
mat_chevron = brushed_metal("belt_chevron", (0.94, 0.58, 0.05), roughness=0.38, metallic=0.22, seed=6)
mat_rivet = brushed_metal("belt_rivet", (0.62, 0.65, 0.70), roughness=0.26, metallic=0.62, seed=7)

FRAME, RAIL, ROLLER, RUBBER, SLAT, CHEVRON, RIVET = range(7)
materials = [mat_frame, mat_rail, mat_roller, mat_rubber, mat_slat, mat_chevron, mat_rivet]

mesh = bpy.data.meshes.new("belt")
ob = bpy.data.objects.new("belt", mesh)
for m in materials:
    mesh.materials.append(m)

bm = bmesh.new()
try:
    # Solid steel sub-frame spanning the exact 1x1 m tile.
    add_box(bm, -0.5, -0.5, 0.0, 0.5, 0.5, 0.05, FRAME)
    # Recessed dark belt tread base.
    add_box(bm, -0.5, -0.37, 0.04, 0.5, 0.37, 0.09, RUBBER)

    # Metallic roller shafts glimpsed in the inner channel between tread and rails.
    for xc in (-0.375, -0.125, 0.125, 0.375):
        for y0, y1 in ((-0.405, -0.345), (0.345, 0.405)):
            add_trapezoid_x(bm, xc, 0.042, 0.028, y0, y1, 0.045, 0.115, ROLLER)

    # Four raised bevelled rubber conveyor slats per metre (periodic every 0.25 m).
    for xc in (-0.375, -0.125, 0.125, 0.375):
        add_trapezoid_x(bm, xc, 0.095, 0.072, -0.355, 0.355, 0.08, 0.125, SLAT)

    # Two crisp industrial amber directional chevrons pointing +X, rooted into the belt bed so
    # Boolean union leaves no floating underside faces over the slat grooves.
    for xc in (-0.25, 0.25):
        add_chevron(bm, xc, 0.05, 0.155, CHEVRON)

    # Brushed-steel side rails along y = +/- 0.44 with bevelled shoulders and rivets.
    for sign in (-1.0, 1.0):
        yc = sign * 0.445
        add_trapezoid_y(bm, -0.5, 0.5, yc, 0.055, 0.040, 0.04, 0.195, RAIL)
        # Inner dark safety trim lip under rail edge.
        inner_y = sign * 0.382
        add_box(bm, -0.5, inner_y - 0.015, 0.04, 0.5, inner_y + 0.015, 0.145, FRAME)
        for xc in (-0.375, -0.125, 0.125, 0.375):
            add_rivet(bm, xc, yc, 0.185, 0.220, 0.024, RIVET)

    bmesh.ops.recalc_face_normals(bm, faces=bm.faces[:])
    for v in bm.verts:
        v.co = [round(c, 4) for c in v.co]
    bm.to_mesh(mesh)
finally:
    bm.free()

gg.kit._merge(ob)
gg.finish(ob, "belt", size=256, ao=True, samples=16)
models.append(gg.export_glb(ob, os.path.join(out, "belt.glb")))

result = [os.path.relpath(path, args["assets"]) for path in models]
