# SPDX-License-Identifier: GPL-3.0-or-later
"""Cycles' bakes of a model's materials into images that glTF carries.

Procedural materials (noise, Voronoi, attributes) mean nothing outside Blender, so a model is
baked before it's exported: each Principled BSDF input that nodes drive becomes texels of an
image on the model's UV map, and the model gets one plain material reading those images.
"""

import contextlib

import bmesh
import bpy
import numpy as np

from .scene import _only_selected, cycles, edit, unwrap

# The importer and exporter find glTF's occlusion through a group of this name. The importer
# reuses any group so named, so it carries every socket the importer gives it.
GLTF_GROUP = "glTF Material Output"
GLTF_SOCKETS = (
    ("Occlusion", 1.0),
    ("Thickness", 0.0),
    ("Dispersion", 0.0),
    ("Iridescence Factor", 0.0),
    ("Iridescence Thickness Minimum", 100.0),
)


def bake(ob, name, size=1024, ao=True, ao_distance=None, samples=16, ao_samples=128, margin=16):
    """Bakes `ob`'s materials into images named `name` and gives it one material reading them.

    `ob` needs a UV map whose islands don't overlap (`gg.unwrap`). The images are

    - `<name>_color`: base color in sRGB, with alpha where a material's Alpha is driven or below 1;
    - `<name>_orm`: R occlusion (1 without `ao`), G roughness, B metallic, linear;
    - `<name>_normal`: a tangent-space normal map, green up as glTF's, where a material's Normal
      is driven, by Bump or Normal Map nodes; flat elsewhere.

    `ao_distance` is how far occlusion's rays reach, in metres: a fifth of `ob`'s largest side
    unless given. Texels bleed `margin` pixels past their islands, so mipmaps don't pull in the
    background. Returns `{"color": Image, "orm": Image, "normal": Image | None, "material": Material}`.
    """
    if not ob.data.uv_layers:
        raise ValueError(f"{ob.name!r} has no UV map: call gg.unwrap first")
    materials = [slot.material for slot in ob.material_slots if slot.material is not None]
    if not materials:
        raise ValueError(f"{ob.name!r} has no material to bake")
    surfaces = [(m, _principled(m)) for m in materials]
    if ao_distance is None:
        ao_distance = max(ob.dimensions) / 5.0
    wants_alpha = any(_driven(s, "Alpha") or s.inputs["Alpha"].default_value < 1.0 for _, s in surfaces)
    wants_normal = any(_driven(s, "Normal") for _, s in surfaces)

    created = []
    try:
        color = _image(f"{name}_color", size, srgb=True, alpha=wants_alpha)
        created.append(color)
        orm = _image(f"{name}_orm", size, srgb=False)
        created.append(orm)
        normal = _image(f"{name}_normal", size, srgb=False) if wants_normal else None
        if normal is not None:
            created.append(normal)
        scratch = _image(f"{name}_scratch", size, srgb=False, float_buffer=True)
        try:
            with _setup(ob, margin, ao_distance):
                _emit(surfaces, "Base Color", color, samples)
                alpha = _channel(surfaces, "Alpha", scratch, samples) if wants_alpha else None
                roughness = _channel(surfaces, "Roughness", scratch, samples)
                metallic = _channel(surfaces, "Metallic", scratch, samples)
                occlusion = _ao(surfaces, scratch, ao_samples) if ao else np.ones_like(roughness)
                if normal is not None:
                    _normal(surfaces, normal, samples)
        finally:
            bpy.data.images.remove(scratch)
        pixels = _pixels(color)
        if alpha is not None:
            pixels[:, 3] = alpha
        _store(color, pixels)
        _store(orm, np.stack([occlusion, roughness, metallic, np.ones_like(roughness)], axis=1))
        if normal is not None:
            # Packed, so the glTF exporter embeds the bake rather than looking for a file.
            normal.pack()
        material = _material(name, color, orm, normal, wants_alpha)
    except BaseException:
        for image in created:
            bpy.data.images.remove(image)
        raise
    ob.data.materials.clear()
    ob.data.materials.append(material)
    return {"color": color, "orm": orm, "normal": normal, "material": material}


def finish(ob, name, size=256, ao=True, samples=16):
    """`ob` unwrapped (`gg.unwrap`) and baked (`gg.bake`) at `size`: a prop ready to export.

    Its n-gons are triangulated first: the exporter can't give them tangents. Returns what
    `gg.bake` does.
    """
    with edit(ob) as bm:
        bmesh.ops.triangulate(bm, faces=[f for f in bm.faces if len(f.verts) > 4])
    unwrap(ob, size=size)
    return bake(ob, name, size=size, ao=ao, samples=samples)


def _principled(material):
    if not material.use_nodes:
        raise ValueError(f"material {material.name!r} doesn't use nodes")
    out = material.node_tree.get_output_node("CYCLES")
    link = out.inputs["Surface"].links[0] if out and out.inputs["Surface"].is_linked else None
    node = link.from_node if link else None
    if node is None or node.bl_idname != "ShaderNodeBsdfPrincipled":
        raise ValueError(
            f"material {material.name!r}'s output isn't a Principled BSDF, which glTF's materials are"
        )
    return node


def _driven(surface, name):
    return surface.inputs[name].is_linked


def _image(name, size, srgb, alpha=False, float_buffer=False):
    image = bpy.data.images.new(name, size, size, alpha=alpha, float_buffer=float_buffer)
    if image.name != name:
        bpy.data.images.remove(image)
        raise ValueError(f"an image named {name!r} exists already: give the bake another name")
    image.colorspace_settings.name = "sRGB" if srgb else "Non-Color"
    return image


@contextlib.contextmanager
def _setup(ob, margin, ao_distance):
    """Cycles bakes `ob` alone, with a world for occlusion's reach; restores what it changed."""
    scene = bpy.context.scene
    saved = (
        scene.render.engine,
        scene.cycles.device,
        scene.cycles.samples,
        scene.world,
        scene.render.bake.margin,
        scene.render.bake.margin_type,
    )
    hidden = [o for o in scene.objects if o is not ob and not o.hide_render]
    world = bpy.data.worlds.new(f"{ob.name}_bake_world")
    try:
        world.light_settings.distance = ao_distance
        cycles(scene)
        # On the CPU, a bake is the same to the bit each run, so a rebuild rewrites only what changed.
        # Metal's differs in a few texels each run; at a game's sizes it is also slower to start.
        scene.cycles.device = "CPU"
        scene.world = world
        scene.render.bake.margin = margin
        scene.render.bake.margin_type = "EXTEND"
        for o in hidden:
            o.hide_render = True
        with _only_selected(ob):
            yield
    finally:
        for o in hidden:
            o.hide_render = False
        (
            scene.render.engine,
            scene.cycles.device,
            scene.cycles.samples,
            scene.world,
            scene.render.bake.margin,
            scene.render.bake.margin_type,
        ) = saved
        bpy.data.worlds.remove(world)


@contextlib.contextmanager
def _target(surfaces, image):
    """Each material's active image node set to `image`, the bake's target; removed after."""
    made = []
    for material, _ in surfaces:
        node = material.node_tree.nodes.new("ShaderNodeTexImage")
        node.image = image
        material.node_tree.nodes.active = node
        made.append((material, node))
    try:
        yield
    finally:
        for material, node in made:
            material.node_tree.nodes.remove(node)


@contextlib.contextmanager
def _emitting(surfaces, name):
    """Each material's output fed by an Emission of what feeds its BSDF's input `name`."""
    swapped = []
    for material, surface in surfaces:
        tree = material.node_tree
        out = tree.get_output_node("CYCLES")
        old = out.inputs["Surface"].links[0].from_socket
        emission = tree.nodes.new("ShaderNodeEmission")
        emission.inputs["Strength"].default_value = 1.0
        socket = surface.inputs[name]
        if socket.is_linked:
            tree.links.new(socket.links[0].from_socket, emission.inputs["Color"])
        else:
            value = socket.default_value
            emission.inputs["Color"].default_value = (
                tuple(value)[:3] + (1.0,) if hasattr(value, "__len__") else (value, value, value, 1.0)
            )
        tree.links.new(emission.outputs["Emission"], out.inputs["Surface"])
        swapped.append((tree, out, old, emission))
    try:
        yield
    finally:
        for tree, out, old, emission in swapped:
            tree.links.new(old, out.inputs["Surface"])
            tree.nodes.remove(emission)


def _emit(surfaces, name, image, samples):
    bpy.context.scene.cycles.samples = samples
    with _target(surfaces, image), _emitting(surfaces, name):
        bpy.ops.object.bake(type="EMIT", use_clear=True, target="IMAGE_TEXTURES")


def _channel(surfaces, name, scratch, samples):
    """Input `name` baked, one value a texel: the scratch image's red."""
    _emit(surfaces, name, scratch, samples)
    return _pixels(scratch)[:, 0].copy()


def _ao(surfaces, scratch, samples):
    bpy.context.scene.cycles.samples = samples
    with _target(surfaces, scratch):
        bpy.ops.object.bake(type="AO", use_clear=True, target="IMAGE_TEXTURES")
    return _pixels(scratch)[:, 0].copy()


def _normal(surfaces, image, samples):
    bpy.context.scene.cycles.samples = samples
    with _target(surfaces, image):
        bpy.ops.object.bake(
            type="NORMAL",
            normal_space="TANGENT",
            normal_r="POS_X",
            normal_g="POS_Y",
            normal_b="POS_Z",
            use_clear=True,
            target="IMAGE_TEXTURES",
        )


def _pixels(image):
    pixels = np.empty(len(image.pixels), dtype=np.float32)
    image.pixels.foreach_get(pixels)
    return pixels.reshape(-1, 4)


def _store(image, pixels):
    image.pixels.foreach_set(np.ascontiguousarray(pixels, dtype=np.float32).ravel())
    image.update()
    # Packed, so the glTF exporter embeds the bake rather than looking for a file.
    image.pack()


def _material(name, color, orm, normal, alpha):
    material = bpy.data.materials.new(name)
    material.use_nodes = True
    tree = material.node_tree
    surface = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    color_node = tree.nodes.new("ShaderNodeTexImage")
    color_node.image = color
    tree.links.new(color_node.outputs["Color"], surface.inputs["Base Color"])
    if alpha:
        # glTF's MASK at 0.5, which the exporter reads from alpha rounded: a texel is in or out.
        clip = tree.nodes.new("ShaderNodeMath")
        clip.operation = "ROUND"
        tree.links.new(color_node.outputs["Alpha"], clip.inputs[0])
        tree.links.new(clip.outputs["Value"], surface.inputs["Alpha"])
    orm_node = tree.nodes.new("ShaderNodeTexImage")
    orm_node.image = orm
    split = tree.nodes.new("ShaderNodeSeparateColor")
    tree.links.new(orm_node.outputs["Color"], split.inputs["Color"])
    tree.links.new(split.outputs["Green"], surface.inputs["Roughness"])
    tree.links.new(split.outputs["Blue"], surface.inputs["Metallic"])
    group = tree.nodes.new("ShaderNodeGroup")
    group.node_tree = _gltf_group()
    tree.links.new(split.outputs["Red"], group.inputs["Occlusion"])
    if normal is not None:
        normal_node = tree.nodes.new("ShaderNodeTexImage")
        normal_node.image = normal
        normal_map = tree.nodes.new("ShaderNodeNormalMap")
        tree.links.new(normal_node.outputs["Color"], normal_map.inputs["Color"])
        tree.links.new(normal_map.outputs["Normal"], surface.inputs["Normal"])
    return material


def _gltf_group():
    for group in bpy.data.node_groups:
        if group.bl_idname == "ShaderNodeTree" and group.name.startswith(GLTF_GROUP):
            break
    else:
        group = bpy.data.node_groups.new(GLTF_GROUP, "ShaderNodeTree")
    have = {
        item.name
        for item in group.interface.items_tree
        if item.item_type == "SOCKET" and item.in_out == "INPUT"
    }
    for name, default in GLTF_SOCKETS:
        if name not in have:
            socket = group.interface.new_socket(name, in_out="INPUT", socket_type="NodeSocketFloat")
            socket.default_value = default
    if not any(n.bl_idname == "NodeGroupInput" for n in group.nodes):
        group.nodes.new("NodeGroupInput")
    if not any(n.bl_idname == "NodeGroupOutput" for n in group.nodes):
        group.nodes.new("NodeGroupOutput")
    return group
