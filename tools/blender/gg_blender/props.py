# SPDX-License-Identifier: GPL-3.0-or-later
"""Props for terrain: rocks, trees and grass, each one object standing on its pivot.

Each is made from a seed, so a seed makes the same prop every time. Rocks and trees carry
procedural materials for `gg.bake`; grass carries a small gradient image and needs no bake.
"""

import math
import random

import bmesh
import bpy
import numpy as np
from mathutils import Matrix, Vector, noise

from . import materials
from .bake import _store


def rock(name, seed=0, size=0.4, roughness=0.4, squash=0.6, detail=3, color=None, moss=None):
    """A rock about `size` metres across, resting flat on the ground, flat shaded.

    An icosphere of `detail` subdivisions (3 gives 320 triangles) is pushed in and out by
    noise as strong as `roughness`, flattened to `squash` of its height, and cut flat a little
    above its lowest point. Its material is `gg.materials.stone` in `color`, with `moss` on top.
    """
    mesh = bpy.data.meshes.new(name)
    ob = bpy.data.objects.new(name, mesh)
    offset = Vector((seed * 13.37, seed * 7.71, seed * 3.19))
    bm = bmesh.new()
    try:
        bmesh.ops.create_icosphere(bm, subdivisions=detail, radius=1.0)
        for vert in bm.verts:
            at = vert.co * 1.3 + offset
            bumps = noise.noise(at) + 0.5 * noise.noise(at * 2.0)
            vert.co *= 1.0 + roughness * bumps
        floor = -0.55
        for vert in bm.verts:
            vert.co.z = max(vert.co.z, floor)
        _rest(bm, size / 2.0, squash)
        for face in bm.faces:
            face.smooth = False
        bm.to_mesh(mesh)
    finally:
        bm.free()
    stone = materials.stone(f"{name}_stone", color or (0.2, 0.19, 0.17), moss=moss, seed=seed)
    mesh.materials.append(stone)
    return ob


def tree(name, seed=0, height=2.0, crown=1.4, trunk=0.1, clumps=5, lean=0.06, leaf=None):
    """A tree `height` metres tall: a tapering trunk under a crown of `clumps` leafy masses.

    The crown is `crown` metres across. The trunk reaches 0.1 m below the ground, so it meets
    ground that isn't flat, and leans by `lean` of its height. Materials: `gg.materials.bark` and
    `gg.materials.leaves`, in `leaf`'s color if given.
    """
    rng = random.Random(seed)
    mesh = bpy.data.meshes.new(name)
    ob = bpy.data.objects.new(name, mesh)
    mesh.materials.append(materials.bark(f"{name}_bark", seed=seed))
    leaves = {"color": leaf} if leaf else {}
    mesh.materials.append(materials.leaves(f"{name}_leaves", seed=seed, **leaves))
    heading = rng.uniform(0.0, 2.0 * math.pi)
    tilt = Vector((math.cos(heading), math.sin(heading), 0.0)) * lean * height
    top = height - crown * 0.5
    bm = bmesh.new()
    try:
        _trunk(bm, -0.1, top, trunk, tilt, 6, 5)
        centre = Vector((0.0, 0.0, top)) + tilt
        offset = Vector((seed * 13.37, seed * 7.71, seed * 3.19))
        for index in range(clumps):
            radius = crown * rng.uniform(0.22, 0.3)
            if index == 0:
                at = centre + Vector((0.0, 0.0, crown * 0.12))
            else:
                angle = 2.0 * math.pi * index / (clumps - 1) + rng.uniform(-0.4, 0.4)
                reach = crown * rng.uniform(0.15, 0.22)
                at = centre + Vector(
                    (reach * math.cos(angle), reach * math.sin(angle), rng.uniform(-0.1, 0.15))
                )
            made = bmesh.ops.create_icosphere(
                bm, subdivisions=2, radius=radius, matrix=Matrix.Translation(at)
            )
            for vert in made["verts"]:
                out = vert.co - at
                vert.co = at + out * (1.0 + 0.25 * noise.noise(vert.co * 2.5 + offset))
            for face in {f for v in made["verts"] for f in v.link_faces}:
                face.material_index = 1
                face.smooth = True
        # The trunk's cap is an n-gon, which the exporter can't give tangents.
        bmesh.ops.triangulate(bm, faces=bm.faces[:])
        bm.to_mesh(mesh)
    finally:
        bm.free()
    return ob


def grass(name, seed=0, blades=8, height=0.3, spread=0.12, width=0.03, root=None, tip=None):
    """A tuft of `blades` grass blades about `height` metres tall, within `spread` of its pivot.

    Each blade is three segments that bend outward and narrow to a point, made twice back to
    back 1.5 mm apart, so it shows from both sides with normals that face the viewer. Eight blades
    are 80 triangles. Its color runs from `root` to `tip`, linear RGB, through a gradient image
    on the blades' UV map.
    """
    rng = random.Random(seed)
    mesh = bpy.data.meshes.new(name)
    ob = bpy.data.objects.new(name, mesh)
    mesh.materials.append(
        _gradient(name, root or (0.02, 0.06, 0.01), tip or (0.16, 0.32, 0.05))
    )
    bm = bmesh.new()
    try:
        uv = bm.loops.layers.uv.new("UVMap")
        for _ in range(blades):
            angle = rng.uniform(0.0, 2.0 * math.pi)
            out = Vector((math.cos(angle), math.sin(angle), 0.0))
            base = out * spread * math.sqrt(rng.random())
            tall = height * rng.uniform(0.6, 1.0)
            bend = rng.uniform(0.15, 0.45) * tall
            facing = rng.uniform(0.0, 2.0 * math.pi)
            side = Vector((math.cos(facing), math.sin(facing), 0.0))
            _blade(bm, uv, base, out, side, tall, bend, width)
        bm.to_mesh(mesh)
    finally:
        bm.free()
    return ob


def _rest(bm, radius, squash):
    """Scales a unit shape to `radius` across and `squash` of that high, its base at z = 0 and
    its footprint centred on the origin."""
    for vert in bm.verts:
        vert.co.x *= radius
        vert.co.y *= radius
        vert.co.z *= radius * squash
    xs = [v.co.x for v in bm.verts]
    ys = [v.co.y for v in bm.verts]
    low = min(v.co.z for v in bm.verts)
    shift = Vector(((min(xs) + max(xs)) / 2.0, (min(ys) + max(ys)) / 2.0, low))
    for vert in bm.verts:
        vert.co -= shift


def _trunk(bm, bottom, top, radius, tilt, sides, rings):
    """A tube from `bottom` to `top`, narrowing to 0.6 of `radius`, bent by `tilt` at its top."""
    loops = []
    for ring in range(rings):
        t = ring / (rings - 1)
        centre = Vector((0.0, 0.0, bottom + (top - bottom) * t)) + tilt * (t * t)
        r = radius * (1.0 - 0.4 * t)
        angles = [2.0 * math.pi * k / sides for k in range(sides)]
        loops.append(
            [bm.verts.new(centre + Vector((r * math.cos(a), r * math.sin(a), 0.0))) for a in angles]
        )
    for low, high in zip(loops, loops[1:]):
        for k in range(sides):
            face = bm.faces.new((low[k], low[(k + 1) % sides], high[(k + 1) % sides], high[k]))
            face.material_index = 0
            face.smooth = True
    cap = bm.faces.new(loops[-1])
    cap.material_index = 0


def _blade(bm, uv, base, out, side, tall, bend, width):
    """One blade, twice: its front, then its back 1.5 mm behind with its winding turned."""
    normal = side.cross(Vector((0.0, 0.0, 1.0))).normalized()
    for sign in (1.0, -1.0):
        shift = normal * 0.0015 * (0.0 if sign > 0 else 1.0)
        rows = []
        for step in range(4):
            t = step / 3
            centre = base + out * bend * t * t + Vector((0.0, 0.0, tall * t)) + shift
            half = width / 2.0 * (1.0 - t)
            if step == 3:
                rows.append([(bm.verts.new(centre), 0.5, t)])
            else:
                rows.append(
                    [
                        (bm.verts.new(centre - side * half), 0.0, t),
                        (bm.verts.new(centre + side * half), 1.0, t),
                    ]
                )
        for low, high in zip(rows, rows[1:]):
            ring = [low[0], low[1]] + ([high[1], high[0]] if len(high) == 2 else [high[0]])
            if sign < 0:
                ring.reverse()
            face = bm.faces.new([v for v, _, _ in ring])
            for loop, (_, u, v) in zip(face.loops, ring):
                loop[uv].uv = (u, v)
    bmesh.ops.triangulate(bm, faces=[f for f in bm.faces if len(f.verts) > 3])


def _gradient(name, root, tip):
    """A material whose color runs from `root` at v = 0 to `tip` at v = 1, linear RGB."""
    # Packages compress in blocks of 4 pixels: 4 across keeps it whole.
    rows, columns = 32, 4
    image = bpy.data.images.new(f"{name}_gradient", columns, rows, alpha=False)
    image.colorspace_settings.name = "sRGB"
    t = (np.arange(rows) + 0.5) / rows
    linear = np.outer(1.0 - t, root) + np.outer(t, tip)
    encoded = np.where(
        linear <= 0.0031308, linear * 12.92, 1.055 * np.power(linear, 1.0 / 2.4) - 0.055
    )
    pixels = np.ones((rows, columns, 4), dtype=np.float32)
    pixels[:, :, :3] = encoded[:, None, :]
    _store(image, pixels.reshape(-1, 4))
    material = bpy.data.materials.new(name)
    material.use_nodes = True
    tree = material.node_tree
    surface = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    texture = tree.nodes.new("ShaderNodeTexImage")
    texture.image = image
    tree.links.new(texture.outputs["Color"], surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = 0.8
    return material
