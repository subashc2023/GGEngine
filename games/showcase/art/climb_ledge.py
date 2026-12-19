# SPDX-License-Identifier: GPL-3.0-or-later
"""The climb scene's riveted iron-bound oak one-way bridge ledge (4.0 x 0.3 m), baked under ortho.

Exported turned 1 quarter clockwise (`gg.turned(part, 1)`) for Frame::Pivot row 0.
"""

import math
import os

import bmesh
import bpy
from mathutils import Matrix

out = os.path.join(args["assets"], "art", ".climb_ledge")
gg.empty()
models = []


def srgb(r, g, b):
    def lin(c):
        return c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4
    return (lin(r), lin(g), lin(b))


def make_iron_mat(name, base_srgb=(0.24, 0.26, 0.30), roughness=0.36, metallic=0.92):
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    tree = mat.node_tree
    surface = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    coords = tree.nodes.new("ShaderNodeTexCoord")
    noise = tree.nodes.new("ShaderNodeTexNoise")
    noise.inputs["Scale"].default_value = 32.0
    noise.inputs["Detail"].default_value = 4.0
    tree.links.new(coords.outputs["Object"], noise.inputs["Vector"])
    base = srgb(*base_srgb)
    ramp = tree.nodes.new("ShaderNodeValToRGB")
    ramp.color_ramp.elements[0].position = 0.25
    ramp.color_ramp.elements[0].color = (*(c * 0.65 for c in base), 1.0)
    ramp.color_ramp.elements[1].position = 0.75
    ramp.color_ramp.elements[1].color = (*(min(1.0, c * 1.45) for c in base), 1.0)
    tree.links.new(noise.outputs["Fac"], ramp.inputs["Fac"])
    tree.links.new(ramp.outputs["Color"], surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = roughness
    surface.inputs["Metallic"].default_value = metallic
    bump = tree.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = 0.35
    bump.inputs["Distance"].default_value = 0.012
    tree.links.new(noise.outputs["Fac"], bump.inputs["Height"])
    tree.links.new(bump.outputs["Normal"], surface.inputs["Normal"])
    return mat


def add_bevel_box(bm, x0, y0, x1, y1, z0, z1, slot=0, bx=0.018, by=0.018, bz=0.032):
    w, h = x1 - x0, y1 - y0
    bx = min(bx, w * 0.35)
    by = min(by, h * 0.35)
    zm = max(z0 + 0.004, z1 - min(bz, (z1 - z0) * 0.65))
    b0 = bm.verts.new((x0, y0, z0))
    b1 = bm.verts.new((x1, y0, z0))
    b2 = bm.verts.new((x1, y1, z0))
    b3 = bm.verts.new((x0, y1, z0))
    m0 = bm.verts.new((x0, y0, zm))
    m1 = bm.verts.new((x1, y0, zm))
    m2 = bm.verts.new((x1, y1, zm))
    m3 = bm.verts.new((x0, y1, zm))
    t0 = bm.verts.new((x0 + bx, y0 + by, z1))
    t1 = bm.verts.new((x1 - bx, y0 + by, z1))
    t2 = bm.verts.new((x1 - bx, y1 - by, z1))
    t3 = bm.verts.new((x0 + bx, y1 - by, z1))
    faces = [
        bm.faces.new((b3, b2, b1, b0)),
        bm.faces.new((b0, b1, m1, m0)),
        bm.faces.new((b1, b2, m2, m1)),
        bm.faces.new((b2, b3, m3, m2)),
        bm.faces.new((b3, b0, m0, m3)),
        bm.faces.new((m0, m1, t1, t0)),
        bm.faces.new((m1, m2, t2, t1)),
        bm.faces.new((m2, m3, t3, t2)),
        bm.faces.new((m3, m0, t0, t3)),
        bm.faces.new((t0, t1, t2, t3)),
    ]
    for f in faces:
        f.material_index = slot


def add_rivet(bm, cx, cy, z0, r=0.022, h=0.028, slot=0, segs=6):
    r0, r1 = [], []
    for k in range(segs):
        a = 2.0 * math.pi * k / segs
        r0.append(bm.verts.new((cx + math.cos(a) * r, cy + math.sin(a) * r, z0)))
        r1.append(bm.verts.new((cx + math.cos(a) * r * 0.6, cy + math.sin(a) * r * 0.6, z0 + h * 0.72)))
    top_v = bm.verts.new((cx, cy, z0 + h))
    bm.faces.new(list(reversed(r0))).material_index = slot
    for k in range(segs):
        j = (k + 1) % segs
        bm.faces.new((r0[k], r0[j], r1[j], r1[k])).material_index = slot
        bm.faces.new((r1[k], r1[j], top_v)).material_index = slot


# Materials: warm honey-oak top planks, darker structural oak stringer, wrought iron & brass rivets.
mat_oak_top = gg.materials.boards(
    "ledge_oak_top", srgb(0.62, 0.42, 0.24), width=0.14, length=1.6, along="X", across="Y", repeat=3, seed=51, roughness=0.72, bump=0.7
)
mat_oak_bot = gg.materials.boards(
    "ledge_oak_bot", srgb(0.42, 0.27, 0.15), width=0.14, length=1.6, along="X", across="Y", repeat=3, seed=52, roughness=0.78, bump=0.75
)
mat_iron = make_iron_mat("ledge_iron", (0.25, 0.27, 0.32), roughness=0.36, metallic=0.92)
mat_rivet = make_iron_mat("ledge_rivet", (0.44, 0.46, 0.50), roughness=0.30, metallic=0.95)

MATS = [mat_oak_top, mat_oak_bot, mat_iron, mat_rivet]
OAK_TOP, OAK_BOT, IRON, RIVET = range(4)

bm = bmesh.new()

# Recessed continuous dark timber core preventing any transparent notches at plank joints.
add_bevel_box(bm, -1.97, -0.145, 1.97, 0.148, 0.0, 0.115, slot=OAK_BOT, bx=0.012, by=0.012, bz=0.02)

# Top deck oak planks (y in [0.00, 0.15]) segmented with crisp beveled plank butt joints.
plank_xs = [-1.96, -1.04, -0.02, 1.02, 1.96]
for i in range(len(plank_xs) - 1):
    x0 = plank_xs[i] + (0.014 if i > 0 else 0.0)
    x1 = plank_xs[i + 1] - (0.014 if i < len(plank_xs) - 2 else 0.0)
    add_bevel_box(bm, x0, -0.005, x1, 0.150, 0.05, 0.225, slot=OAK_TOP, bx=0.022, by=0.024, bz=0.042)

# Lower oak bridge stringer beam (y in [-0.14, 0.01]) staggered butt joints.
stringer_xs = [-1.94, -0.58, 0.62, 1.94]
for i in range(len(stringer_xs) - 1):
    x0 = stringer_xs[i] + (0.014 if i > 0 else 0.0)
    x1 = stringer_xs[i + 1] - (0.014 if i < len(stringer_xs) - 2 else 0.0)
    add_bevel_box(bm, x0, -0.145, x1, 0.010, 0.04, 0.195, slot=OAK_BOT, bx=0.020, by=0.024, bz=0.038)

# Wrought-iron end brackets clasping both beam ends cleanly within x in [-2.00, 2.00], y in [-0.15, 0.15].
for side in (-1.0, 1.0):
    ex0, ex1 = sorted((side * 2.00, side * 1.72))
    add_bevel_box(bm, ex0, -0.150, ex1, 0.150, 0.03, 0.252, slot=IRON, bx=0.020, by=0.022, bz=0.040)
    # Inner decorative notched iron flange
    fx0, fx1 = sorted((side * 1.74, side * 1.62))
    add_bevel_box(bm, fx0, -0.115, fx1, 0.115, 0.07, 0.242, slot=IRON, bx=0.015, by=0.018, bz=0.032)
    # Raised forged iron rivets on end bracket
    for ry in (-0.075, 0.075):
        add_rivet(bm, side * 1.86, ry, 0.242, r=0.024, h=0.032, slot=RIVET)
    add_rivet(bm, side * 1.68, 0.0, 0.232, r=0.022, h=0.028, slot=RIVET)

# Three heavy riveted iron binding straps along the span.
for sx in (-1.03, 0.0, 1.02):
    add_bevel_box(bm, sx - 0.065, -0.150, sx + 0.065, 0.150, 0.04, 0.248, slot=IRON, bx=0.014, by=0.018, bz=0.034)
    add_rivet(bm, sx, 0.075, 0.238, r=0.022, h=0.028, slot=RIVET)
    add_rivet(bm, sx, -0.075, 0.238, r=0.022, h=0.028, slot=RIVET)

mesh = bpy.data.meshes.new("ledge")
ob = bpy.data.objects.new("ledge", mesh)
for m in MATS:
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

gg.finish(ob, "ledge", size=512, ao=True, samples=16)
turned = gg.turned(ob, 1, "ledge_turned")
models.append(gg.export_glb(turned, os.path.join(out, "ledge.glb")))

result = [os.path.relpath(path, args["assets"]) for path in models]
