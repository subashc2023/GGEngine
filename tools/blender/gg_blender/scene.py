# SPDX-License-Identifier: GPL-3.0-or-later
"""The file, Cycles, mesh edits, geometry nodes' inputs and UV maps."""

import contextlib

import bmesh
import bpy


def empty():
    """Empties the file: no objects, materials, images or worlds, as a worker starts."""
    bpy.ops.wm.read_homefile(use_empty=True, use_factory_startup=True)
    # Background Blender leaves the view layer's objects empty after reading a file until updated.
    bpy.context.view_layer.update()


def cycles(scene=None, samples=16):
    """Renders `scene` (the current one) with Cycles, on the GPU where the worker found one."""
    scene = scene or bpy.context.scene
    scene.render.engine = "CYCLES"
    prefs = bpy.context.preferences.addons["cycles"].preferences
    scene.cycles.device = "CPU" if prefs.compute_device_type == "NONE" else "GPU"
    scene.cycles.samples = samples
    # Adaptive sampling stops early where noise looks low, which differs between bakes of one map.
    scene.cycles.use_adaptive_sampling = False
    return scene


@contextlib.contextmanager
def edit(ob):
    """Yields `ob`'s mesh as a bmesh, written back on leaving.

    It edits the mesh's data directly, so it works on objects outside the current scene and never
    needs Edit Mode, whose `mode_set` crashes Blender for an object in a scene that isn't active.
    """
    mesh = ob.data
    bm = bmesh.new()
    try:
        bm.from_mesh(mesh)
        yield bm
        bm.to_mesh(mesh)
        mesh.update()
    finally:
        bm.free()


def gn(modifier, **inputs):
    """Sets a geometry nodes modifier's inputs by the names its group's interface shows.

    A menu input takes its item's name. Indexing a modifier by an identifier such as `Socket_2`
    raises TypeError in Blender 5, and identifiers change as a group's inputs do, so names are the
    stable way in.
    """
    group = modifier.node_group
    sockets = {
        item.name: item
        for item in group.interface.items_tree
        if item.item_type == "SOCKET" and item.in_out == "INPUT"
    }
    for name, value in inputs.items():
        socket = sockets.get(name)
        if socket is None:
            raise KeyError(f"{group.name!r} has no input {name!r}; it has {sorted(sockets)}")
        if socket.socket_type == "NodeSocketMenu":
            value = _menu_item(group, socket, value)
        modifier[socket.identifier] = value
    # The object, which re-evaluates its modifiers once tagged.
    modifier.id_data.update_tag()


def _menu_item(group, socket, name):
    """Finds `name`'s index in the Menu Switch fed by `group`'s input `socket`."""
    queue = []
    for node in group.nodes:
        if node.bl_idname == "NodeGroupInput":
            for output in node.outputs:
                if output.identifier == socket.identifier:
                    queue.append((group, output))
    visited = set()
    options = []
    while queue:
        tree, out_socket = queue.pop(0)
        owner = getattr(out_socket, "node", None)
        key = (tree.name, owner.name if owner is not None else id(out_socket), out_socket.identifier)
        if key in visited:
            continue
        visited.add(key)
        for link in out_socket.links:
            target = link.to_node
            target_socket = link.to_socket
            if target.bl_idname == "GeometryNodeMenuSwitch":
                is_menu_input = target_socket.identifier == "Menu" or (
                    len(target.inputs) > 0 and target_socket == target.inputs[0]
                )
                if is_menu_input:
                    for index, item in enumerate(target.enum_items):
                        if item.name == name:
                            return index
                        if item.name not in options:
                            options.append(item.name)
            elif target.bl_idname == "NodeReroute":
                if target.outputs:
                    queue.append((tree, target.outputs[0]))
            elif target.bl_idname == "GeometryNodeGroup" and target.node_tree is not None:
                sub = target.node_tree
                for node in sub.nodes:
                    if node.bl_idname == "NodeGroupInput":
                        for output in node.outputs:
                            if output.identifier == target_socket.identifier:
                                queue.append((sub, output))
    if options:
        raise KeyError(
            f"{group.name!r}'s menu {socket.name!r} has no item {name!r}; it has {options}"
        )
    raise KeyError(f"{group.name!r}'s menu {socket.name!r} has no item {name!r}")


def unwrap(ob, margin=0.01, angle=66.0, size=None):
    """Gives `ob` one UV map by Smart UV Project, its islands apart by `margin` of the map.

    For a map baked at `size` pixels, islands are at least 2 texels apart: bilinear sampling
    reaches one texel past an island's edge, which the bake's margin must have filled from that
    island and not a neighbour. `angle` is the largest angle in degrees between faces of one
    island. Returns the share of the map the islands cover.
    """
    if size:
        margin = max(margin, 2.0 / size)
    mesh = ob.data
    while mesh.uv_layers:
        mesh.uv_layers.remove(mesh.uv_layers[0])
    mesh.uv_layers.new(name="UVMap")
    with _only_selected(ob):
        bpy.ops.object.mode_set(mode="EDIT")
        try:
            bpy.ops.mesh.select_all(action="SELECT")
            bpy.ops.uv.smart_project(
                angle_limit=angle * 3.141592653589793 / 180.0,
                island_margin=margin,
                area_weight=0.0,
                correct_aspect=True,
                scale_to_bounds=False,
            )
        finally:
            bpy.ops.object.mode_set(mode="OBJECT")
    with edit(ob) as bm:
        uv = bm.loops.layers.uv.active
        covered = 0.0
        for face in bm.faces:
            points = [loop[uv].uv for loop in face.loops]
            for i in range(1, len(points) - 1):
                a, b, c = points[0], points[i], points[i + 1]
                covered += abs((b - a).cross(c - a)) / 2.0
    return covered


@contextlib.contextmanager
def _only_selected(ob):
    """`ob` alone selected and active in a view layer it's linked to, restored after."""
    layer = bpy.context.view_layer
    if bpy.context.scene.objects.get(ob.name) is not ob:
        bpy.context.scene.collection.objects.link(ob)
    # A view layer's objects lag links until it's updated.
    layer.update()
    selected = [o for o in layer.objects if o.select_get()]
    active = layer.objects.active
    for o in selected:
        o.select_set(False)
    ob.select_set(True)
    layer.objects.active = ob
    try:
        yield
    finally:
        ob.select_set(False)
        for o in selected:
            o.select_set(True)
        layer.objects.active = active
