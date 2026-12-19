# SPDX-License-Identifier: GPL-3.0-or-later
"""The caves scene's Miner character (0.8 x 1.6 m) and atmospheric twilight sky backdrop.

Miner is exported turned 1 quarter clockwise (`gg.turned(part, 1)`) for Frame::Pivot row 0.
Directional top-left bevel shading & Cycles AO are baked directly into Base Color because
caves.ron has zero dynamic Light entities (`lit: false` on Miner).
Also writes `textures/caves_sky.png` (256 x 256 smooth twilight-to-zenith gradient + distant
mountain ridge silhouettes) deterministically via zlib/struct PNG encoding.
"""

import math
import os
import struct
import zlib

import bmesh
import bpy
from mathutils import Matrix, Vector

assets_dir = args["assets"]
out = os.path.join(assets_dir, "art", ".caves_actor")
gg.empty()
models = []


def srgb(r, g, b):
    def lin(c):
        return c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4
    return (lin(r), lin(g), lin(b))


def baked_lit_mat(
    name, dark_srgb, light_srgb,
    bump_scale=12.0, bump_str=0.25,
    ao_min=0.45, ao_dist=0.24,
    key_min=0.40, key_max=1.20,
    spec_strength=0.0, spec_color=(1.0, 0.96, 0.80), spec_power=12.0,
    seed=0, roughness=0.75, metallic=0.0,
):
    """Bakes directional key shading + Cycles AO directly into Base Color for lit:false rendering."""
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    tree = mat.node_tree
    surface = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")

    coords = tree.nodes.new("ShaderNodeTexCoord")
    shift = tree.nodes.new("ShaderNodeVectorMath")
    shift.operation = "ADD"
    shift.inputs[1].default_value = (seed * 9.7, seed * 4.3, seed * 6.1)
    tree.links.new(coords.outputs["Object"], shift.inputs[0])

    noise = tree.nodes.new("ShaderNodeTexNoise")
    noise.inputs["Scale"].default_value = bump_scale
    noise.inputs["Detail"].default_value = 3.0
    noise.inputs["Roughness"].default_value = 0.55
    tree.links.new(shift.outputs["Vector"], noise.inputs["Vector"])

    ramp = tree.nodes.new("ShaderNodeValToRGB")
    ramp.color_ramp.elements[0].position = 0.25
    ramp.color_ramp.elements[0].color = (*srgb(*dark_srgb), 1.0)
    ramp.color_ramp.elements[1].position = 0.78
    ramp.color_ramp.elements[1].color = (*srgb(*light_srgb), 1.0)
    tree.links.new(noise.outputs["Fac"], ramp.inputs["Fac"])

    bump = tree.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = bump_str
    bump.inputs["Distance"].default_value = 0.014
    tree.links.new(noise.outputs["Fac"], bump.inputs["Height"])
    tree.links.new(bump.outputs["Normal"], surface.inputs["Normal"])

    dot_key = tree.nodes.new("ShaderNodeVectorMath")
    dot_key.operation = "DOT_PRODUCT"
    dot_key.inputs[1].default_value = (-0.48, 0.70, 0.53)
    tree.links.new(bump.outputs["Normal"], dot_key.inputs[0])

    key_mr = tree.nodes.new("ShaderNodeMapRange")
    key_mr.inputs["From Min"].default_value = -0.35
    key_mr.inputs["From Max"].default_value = 1.0
    key_mr.inputs["To Min"].default_value = key_min
    key_mr.inputs["To Max"].default_value = key_max
    tree.links.new(dot_key.outputs["Value"], key_mr.inputs["Value"])

    ao = tree.nodes.new("ShaderNodeAmbientOcclusion")
    ao.samples = 16
    ao.only_local = True
    ao.inputs["Distance"].default_value = ao_dist
    ao_mr = tree.nodes.new("ShaderNodeMapRange")
    ao_mr.inputs["From Min"].default_value = 0.0
    ao_mr.inputs["From Max"].default_value = 1.0
    ao_mr.inputs["To Min"].default_value = ao_min
    ao_mr.inputs["To Max"].default_value = 1.0
    tree.links.new(ao.outputs["AO"], ao_mr.inputs["Value"])

    shade = tree.nodes.new("ShaderNodeMath")
    shade.operation = "MULTIPLY"
    tree.links.new(key_mr.outputs["Result"], shade.inputs[0])
    tree.links.new(ao_mr.outputs["Result"], shade.inputs[1])

    lit_col = tree.nodes.new("ShaderNodeVectorMath")
    lit_col.operation = "SCALE"
    tree.links.new(ramp.outputs["Color"], lit_col.inputs[0])
    tree.links.new(shade.outputs["Value"], lit_col.inputs["Scale"])

    out_socket = lit_col.outputs["Vector"]
    if spec_strength > 0.0:
        dot_h = tree.nodes.new("ShaderNodeVectorMath")
        dot_h.operation = "DOT_PRODUCT"
        dot_h.inputs[1].default_value = (-0.274, 0.400, 0.874)
        tree.links.new(bump.outputs["Normal"], dot_h.inputs[0])
        clamp_h = tree.nodes.new("ShaderNodeClamp")
        tree.links.new(dot_h.outputs["Value"], clamp_h.inputs["Value"])
        pow_h = tree.nodes.new("ShaderNodeMath")
        pow_h.operation = "POWER"
        pow_h.inputs[1].default_value = spec_power
        tree.links.new(clamp_h.outputs["Result"], pow_h.inputs[0])
        spec_mul = tree.nodes.new("ShaderNodeMath")
        spec_mul.operation = "MULTIPLY"
        spec_mul.inputs[1].default_value = spec_strength
        tree.links.new(pow_h.outputs["Value"], spec_mul.inputs[0])
        spec_vec = tree.nodes.new("ShaderNodeVectorMath")
        spec_vec.operation = "SCALE"
        spec_vec.inputs[0].default_value = spec_color
        tree.links.new(spec_mul.outputs["Value"], spec_vec.inputs["Scale"])
        add_spec = tree.nodes.new("ShaderNodeVectorMath")
        add_spec.operation = "ADD"
        tree.links.new(out_socket, add_spec.inputs[0])
        tree.links.new(spec_vec.outputs["Vector"], add_spec.inputs[1])
        out_socket = add_spec.outputs["Vector"]

    tree.links.new(out_socket, surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = roughness
    surface.inputs["Metallic"].default_value = metallic
    return mat


def plain_glow_mat(name, color_srgb):
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    surface = next(n for n in mat.node_tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    surface.inputs["Base Color"].default_value = (*srgb(*color_srgb), 1.0)
    surface.inputs["Roughness"].default_value = 0.2
    return mat


def add_ellipsoid(bm, center, radii, slot=0, rot_z=0.0, segs=12, rings=8):
    mat = Matrix.Translation(center) @ Matrix.Rotation(rot_z, 4, "Z") @ Matrix.Diagonal((*radii, 1.0))
    made = bmesh.ops.create_uvsphere(bm, u_segments=segs, v_segments=rings, radius=1.0, matrix=mat)
    for f in {f for v in made["verts"] for f in v.link_faces}:
        f.material_index = slot


def add_bevel_prism(bm, poly_xy, z0, z1, inset=0.02, bz=0.03, slot=0):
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


def add_box(bm, x0, y0, x1, y1, z0, z1, slot=0):
    cx, cy, cz = (x0 + x1) * 0.5, (y0 + y1) * 0.5, (z0 + z1) * 0.5
    sx, sy, sz = x1 - x0, y1 - y0, z1 - z0
    mat = Matrix.Translation((cx, cy, cz)) @ Matrix.Diagonal((sx, sy, sz, 1.0))
    made = bmesh.ops.create_cube(bm, size=1.0, matrix=mat)
    for f in {f for v in made["verts"] for f in v.link_faces}:
        f.material_index = slot


# ==============================================================================
# Miner (0.8 x 1.6 m in XY: x in [-0.40, 0.40], y in [-0.80, 0.80])
# ==============================================================================
m_helmet = baked_lit_mat("miner_helmet", (0.76, 0.54, 0.06), (1.0, 0.84, 0.22), bump_scale=10.0, bump_str=0.12, spec_strength=0.45, spec_power=16.0, seed=1)
m_brass = baked_lit_mat("miner_brass", (0.58, 0.38, 0.10), (0.94, 0.74, 0.28), bump_scale=16.0, bump_str=0.14, spec_strength=0.65, spec_power=14.0, seed=2, roughness=0.28, metallic=0.92)
m_lamp = plain_glow_mat("miner_lamp_lens", (1.0, 0.98, 0.82))
m_jacket = baked_lit_mat("miner_jacket", (0.64, 0.34, 0.10), (0.94, 0.60, 0.20), bump_scale=10.0, bump_str=0.30, seed=3)
m_shirt = baked_lit_mat("miner_shirt", (0.18, 0.22, 0.28), (0.34, 0.40, 0.48), bump_scale=14.0, bump_str=0.25, seed=4)
m_pants = baked_lit_mat("miner_pants", (0.15, 0.21, 0.34), (0.28, 0.38, 0.56), bump_scale=12.0, bump_str=0.28, seed=5)
m_leather = baked_lit_mat("miner_leather", (0.24, 0.13, 0.07), (0.44, 0.26, 0.14), bump_scale=14.0, bump_str=0.25, spec_strength=0.12, seed=6)
m_boot_sole = baked_lit_mat("miner_sole", (0.12, 0.10, 0.09), (0.24, 0.20, 0.18), bump_scale=18.0, bump_str=0.30, seed=7)
m_skin = baked_lit_mat("miner_skin", (0.74, 0.54, 0.42), (0.96, 0.78, 0.65), bump_scale=16.0, bump_str=0.08, seed=8)
m_beard = baked_lit_mat("miner_beard", (0.20, 0.11, 0.06), (0.40, 0.24, 0.13), bump_scale=18.0, bump_str=0.35, seed=9)
m_wood = baked_lit_mat("miner_wood", (0.32, 0.19, 0.09), (0.58, 0.38, 0.19), bump_scale=14.0, bump_str=0.35, seed=10)
m_steel = baked_lit_mat("miner_steel", (0.36, 0.42, 0.50), (0.76, 0.82, 0.90), bump_scale=18.0, bump_str=0.18, spec_strength=0.60, spec_color=(0.88, 0.94, 1.0), spec_power=16.0, seed=11, roughness=0.32, metallic=0.9)
m_eye = baked_lit_mat("miner_eye", (0.06, 0.06, 0.08), (0.14, 0.14, 0.18), bump_scale=20.0, bump_str=0.05, seed=12)

MINER_MATS = [
    m_helmet, m_brass, m_lamp, m_jacket, m_shirt, m_pants,
    m_leather, m_boot_sole, m_skin, m_beard, m_wood, m_steel, m_eye,
]
HELMET, BRASS, LAMP, JACKET, SHIRT, PANTS, LEATHER, SOLE, SKIN, BEARD, WOOD, STEEL, EYE = range(13)

bm = bmesh.new()

# Slung pickaxe diagonally across back (hickory butt past left hip -> steel head over right shoulder!)
add_cylinder(bm, (-0.38, -0.05, 0.080), (0.27, 0.56, 0.085), 0.040, 0.040, slot=WOOD, segs=8)
# Forged double-pointed curved steel pickaxe head clearly silhouetted behind right shoulder
add_bevel_prism(
    bm,
    [(0.06, 0.56), (0.24, 0.46), (0.33, 0.54), (0.21, 0.64)],
    0.04, 0.130, inset=0.015, bz=0.025, slot=STEEL,
)
# Upper-left and lower-right curved steel pick spikes
add_cylinder(bm, (0.22, 0.56, 0.085), (0.02, 0.67, 0.085), 0.044, 0.010, slot=STEEL, segs=6)
add_cylinder(bm, (0.26, 0.52, 0.085), (0.39, 0.34, 0.085), 0.046, 0.010, slot=STEEL, segs=6)

# Rugged denim trousers & heavy iron-toed mining boots flush at y = -0.80!
for side, lx in ((-1, -0.145), (1, 0.145)):
    # Upper leg & trouser cuff
    add_cylinder(bm, (lx * 0.90, -0.12, 0.16), (lx, -0.56, 0.16), 0.115, 0.095, slot=PANTS, segs=10)
    # Leather knee pad patch
    add_ellipsoid(bm, (lx, -0.38, 0.245), (0.068, 0.062, 0.036), slot=LEATHER, segs=8, rings=6)
    # Sturdy boot upper shaft
    add_cylinder(bm, (lx, -0.52, 0.165), (lx + side * 0.015, -0.73, 0.17), 0.098, 0.092, slot=LEATHER, segs=10)
    # Chunky boot toe box resting flush at y = -0.80
    add_bevel_prism(
        bm,
        [(lx - 0.095, -0.796), (lx + 0.115, -0.796), (lx + 0.110, -0.68), (lx - 0.090, -0.68)],
        0.06, 0.245, inset=0.022, bz=0.04, slot=LEATHER,
    )
    # Heavy rubber/iron lug sole flush at y = -0.80
    add_box(bm, lx - 0.098, -0.80, lx + 0.118, -0.752, 0.055, 0.252, slot=SOLE)
    # Steel toe cap glint
    add_ellipsoid(bm, (lx + 0.065, -0.735, 0.22), (0.055, 0.045, 0.045), slot=STEEL, segs=8, rings=6)

# Torso: warm amber-ochre canvas work jacket over dark miner shirt + tool belt!
add_bevel_prism(
    bm,
    [(-0.26, -0.16), (0.26, -0.16), (0.28, 0.34), (-0.28, 0.34)],
    0.07, 0.255, inset=0.042, bz=0.06, slot=JACKET,
)
# Under-shirt V-chest placket
add_bevel_prism(
    bm,
    [(-0.09, 0.06), (0.09, 0.06), (0.12, 0.33), (-0.12, 0.33)],
    0.16, 0.270, inset=0.015, bz=0.022, slot=SHIRT,
)
# Jacket lapel collars & heavy leather pack shoulder straps
for sx in (-1.0, 1.0):
    add_bevel_prism(
        bm,
        [(sx * 0.09, -0.08), (sx * 0.175, -0.08), (sx * 0.19, 0.34), (sx * 0.105, 0.34)][:: int(sx)],
        0.18, 0.282, inset=0.012, bz=0.02, slot=LEATHER,
    )
# Heavy leather tool belt + brass buckle + utility side pouches
add_bevel_prism(
    bm,
    [(-0.275, -0.175), (0.275, -0.175), (0.275, -0.065), (-0.275, -0.065)],
    0.09, 0.280, inset=0.014, bz=0.024, slot=LEATHER,
)
add_bevel_prism(
    bm,
    [(-0.062, -0.182), (0.062, -0.182), (0.062, -0.058), (-0.062, -0.058)],
    0.18, 0.305, inset=0.012, bz=0.020, slot=BRASS,
)
# Side tool pouch on left hip
add_bevel_prism(
    bm,
    [(-0.30, -0.25), (-0.16, -0.25), (-0.15, -0.10), (-0.29, -0.10)],
    0.12, 0.292, inset=0.016, bz=0.024, slot=LEATHER,
)

# Arms with smoothly rounded jacket shoulder caps + sturdy leather work gloves
for sx in (-1.0, 1.0):
    add_ellipsoid(bm, (sx * 0.245, 0.275, 0.185), (0.115, 0.095, 0.095), slot=JACKET, segs=10, rings=8)
    add_cylinder(bm, (sx * 0.275, 0.24, 0.18), (sx * 0.315, -0.04, 0.20), 0.092, 0.076, slot=JACKET, segs=10)
    add_ellipsoid(bm, (sx * 0.315, -0.095, 0.215), (0.078, 0.082, 0.068), slot=LEATHER, segs=10, rings=6)

# Head, warm face, rugged beard & expressive eyes
add_ellipsoid(bm, (0.0, 0.45, 0.21), (0.185, 0.175, 0.135), slot=SKIN, segs=12, rings=8)
# Full sculpted beard framing lower jaw
add_ellipsoid(bm, (0.0, 0.365, 0.245), (0.178, 0.112, 0.105), slot=BEARD, segs=12, rings=8)
# Nose & friendly eyebrows + eyes
add_ellipsoid(bm, (0.015, 0.445, 0.332), (0.036, 0.028, 0.028), slot=SKIN, segs=8, rings=6)
add_ellipsoid(bm, (-0.058, 0.485, 0.325), (0.028, 0.032, 0.020), slot=EYE, segs=8, rings=6)
add_ellipsoid(bm, (0.078, 0.485, 0.325), (0.028, 0.032, 0.020), slot=EYE, segs=8, rings=6)

# Bright canary-yellow domed mining helmet reaching y = +0.80!
# Wide sculpted helmet brim
add_ellipsoid(bm, (0.0, 0.565, 0.22), (0.285, 0.075, 0.155), slot=HELMET, segs=14, rings=8)
# Helmet dome
add_ellipsoid(bm, (0.0, 0.625, 0.20), (0.235, 0.165, 0.155), slot=HELMET, segs=14, rings=10)
# Top reinforcement center ridge crest reaching y = +0.80
add_bevel_prism(
    bm,
    [(-0.048, 0.58), (0.048, 0.58), (0.038, 0.80), (-0.038, 0.80)],
    0.12, 0.31, inset=0.015, bz=0.035, slot=HELMET,
)
# Dark leather headlamp strap around helmet crown
add_bevel_prism(
    bm,
    [(-0.24, 0.585), (0.24, 0.585), (0.235, 0.635), (-0.235, 0.635)],
    0.16, 0.312, inset=0.012, bz=0.018, slot=LEATHER,
)
# Gleaming front-mounted cylindrical brass headlamp + bright glowing warm-white lens!
add_cylinder(bm, (0.01, 0.625, 0.24), (0.01, 0.625, 0.375), 0.088, 0.098, slot=BRASS, segs=12)
add_ellipsoid(bm, (0.01, 0.625, 0.372), (0.070, 0.070, 0.034), slot=LAMP, segs=10, rings=6)

mesh = bpy.data.meshes.new("miner")
ob = bpy.data.objects.new("miner", mesh)
for m in MINER_MATS:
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
    for f in bm2.faces:
        if f.material_index in (HELMET, BRASS, LAMP, SKIN, BEARD, JACKET, PANTS):
            f.smooth = True

gg.finish(ob, "miner", size=256, ao=True, samples=16)
turned = gg.turned(ob, 1, "miner_turned")
models.append(gg.export_glb(turned, os.path.join(out, "miner.glb")))


# ==============================================================================
# Write textures/caves_sky.png (256 x 256 smooth twilight gradient + distant ridges)
# ==============================================================================
def write_png_rgba(path, width, height, rows_rgba):
    """Deterministic PNG writer (RGBA8, sRGB, zero external dependencies)."""
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    raw = bytearray()
    for row in rows_rgba:
        raw.append(0)  # Filter type 0 (None)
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


def sample_gradient(v, stops):
    for (v0, c0), (v1, c1) in zip(stops, stops[1:]):
        if v <= v1 or v1 == stops[-1][0]:
            t = max(0.0, min(1.0, (v - v0) / max(v1 - v0, 1e-6)))
            # Smoothstep for buttery banding-free sky transitions
            t = t * t * (3.0 - 2.0 * t)
            return lerp3(c0, c1, t)
    return stops[-1][1]


SKY_STOPS = [
    (0.00, (0.04, 0.07, 0.18)),  # Deep mountain twilight zenith
    (0.24, (0.09, 0.17, 0.36)),  # Sapphire upper sky
    (0.42, (0.19, 0.35, 0.56)),  # Clear alpine twilight cobalt
    (0.54, (0.42, 0.52, 0.64)),  # Cool misty dusk band
    (0.62, (0.76, 0.60, 0.46)),  # Soft warm peach-gold horizon glow
    (0.70, (0.28, 0.25, 0.34)),  # Shadowed valley haze
    (1.00, (0.05, 0.06, 0.11)),  # Deep subterranean shadow
]

W, H = 256, 256
# Organic deterministic pseudo-random starfield (zero column alignment!)
def hash01(n):
    return (math.sin(n * 127.1 + 311.7) * 43758.5453123) % 1.0

star_list = []
for s in range(64):
    sx = int(hash01(s * 3.1 + 1.7) * W)
    sy = int(hash01(s * 5.7 + 9.3) * (H * 0.44))
    bright = 0.35 + 0.65 * hash01(s * 7.3 + 4.1)
    big = hash01(s * 11.9 + 2.3) > 0.84
    star_list.append((sx, sy, bright, big))

star_glow = {}
for sx, sy, bright, big in star_list:
    star_glow[(sx, sy)] = max(star_glow.get((sx, sy), 0.0), bright)
    if big:
        for dx, dy in ((-1, 0), (1, 0), (0, -1), (0, 1)):
            nx, ny = (sx + dx) % W, max(0, min(H - 1, sy + dy))
            star_glow[(nx, ny)] = max(star_glow.get((nx, ny), 0.0), bright * 0.38)

def tri_wave(t):
    """Crisp alpine triangular mountain ridge wave in [0, 1]."""
    f = t % 1.0
    return 1.0 - abs(2.0 * f - 1.0)

rows_rgba = []
for y in range(H):
    v = (y + 0.5) / H
    base_rgb = sample_gradient(v, SKY_STOPS)
    row = bytearray(W * 4)
    for x in range(W):
        u = (x + 0.5) / W
        # Crisp faceted alpine peaks (layered triangle ridges, seamless periodic across u in [0,1]!)
        ridge_far = (
            0.615
            - 0.085 * tri_wave(u * 2.0 + 0.15)
            - 0.048 * tri_wave(u * 5.0 + 0.43)
            - 0.022 * tri_wave(u * 9.0 + 0.71)
            - 0.008 * tri_wave(u * 17.0 + 0.19)
        )
        ridge_near = (
            0.680
            - 0.062 * tri_wave(u * 3.0 + 0.62)
            - 0.036 * tri_wave(u * 7.0 + 0.11)
            - 0.014 * tri_wave(u * 13.0 + 0.37)
        )

        r, g, b = base_rgb
        # Add organic twinkling twilight stars above the ridges
        if (x, y) in star_glow and v < ridge_far - 0.03:
            st = star_glow[(x, y)] * max(0.0, 1.0 - v / 0.48)
            r = min(1.0, r + st * 0.78)
            g = min(1.0, g + st * 0.84)
            b = min(1.0, b + st * 0.96)

        # Far misty blue-indigo alpine peaks with subtle twilight rim glow along ridge crest
        if v > ridge_far:
            depth = min(1.0, (v - ridge_far) / 0.15)
            rim = max(0.0, 1.0 - (v - ridge_far) * H / 3.5) * 0.10
            far_col = lerp3((0.20 + rim, 0.25 + rim, 0.42 + rim), (0.10, 0.14, 0.25), depth)
            alpha_f = min(1.0, (v - ridge_far) * H * 0.85)
            r, g, b = lerp3((r, g, b), far_col, alpha_f)

        # Near darker pine-slate ridge fading smoothly into deep underground shadow
        if v > ridge_near:
            depth = min(1.0, (v - ridge_near) / 0.20)
            near_col = lerp3((0.09, 0.13, 0.22), (0.04, 0.05, 0.09), depth)
            alpha_n = min(1.0, (v - ridge_near) * H * 0.85)
            r, g, b = lerp3((r, g, b), near_col, alpha_n)

        # Subtle ordered dither (+/- 0.5/255) eliminates 8-bit sky gradient banding.
        dither = (((x * 3 + y * 5) & 7) - 3.5) / (255.0 * 7.0)
        idx = x * 4
        row[idx] = max(0, min(255, int(round((r + dither) * 255.0))))
        row[idx + 1] = max(0, min(255, int(round((g + dither) * 255.0))))
        row[idx + 2] = max(0, min(255, int(round((b + dither) * 255.0))))
        row[idx + 3] = 255
    rows_rgba.append(row)

sky_path = os.path.join(assets_dir, "textures", "caves_sky.png")
write_png_rgba(sky_path, W, H, rows_rgba)

result = [os.path.relpath(path, assets_dir) for path in models] + ["textures/caves_sky.png"]
