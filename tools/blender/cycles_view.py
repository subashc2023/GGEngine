# SPDX-License-Identifier: GPL-3.0-or-later
"""Renders a view of the render lab's scene with Cycles: a still its traced light is held to.

Run it in Blender 5.3 or later, without a window or the user's settings::

    blender --background --factory-startup --python-exit-code 1 \\
        --python tools/blender/cycles_view.py -- '{"game": "games/showcase", "scene": "render_lab",
        "views": ["Skin", "Foliage"], "samples": 16384}'

For each view it writes GAME/cycles/SCENE-VIEW.pfm, or into `out`, the names in lower case with dashes.
It's linear Rec. 709 RGB times the view's exposure: the light of each square of 8 pixels of the view
at 1280x720, the blocks `gg render-lab` scores by. `views` left out renders every view it can.

The paths go through what the game's own files hold, read here apart from the engine, so a fault in
how the engine reads or shades them shows even where its raster and its paths share it:

- the scene's cameras and environments, and each view's prefab, of RON;
- the prefabs' models by Blender's glTF importer. This adds what that leaves out:
  KHR_materials_diffuse_transmission, as cycles_reference.py mixes it, the thin wall of glass without
  a volume, and back faces that show nothing unless a material is double-sided;
- the lights, as cycles_reference.py sets them, and an image sky, whose sun takes the place of the
  scene's directional light, as in the engine.

A view under an atmosphere is refused, because Cycles' own differs from the engine's. Cycles layers a
coat over its base by the view alone, where the engine's layers reflect alike either way. So matte
surfaces that light grazes show up to a fifth brighter here, as at the edge of a shadow round a
head (ARCHITECTURE.md's Reference path tracer).
"""

import json
import math
import os
import re
import struct
import sys
import tempfile

import bpy
import numpy as np
from mathutils import Matrix, Quaternion, Vector

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from cycles_reference import GEOMETRY_OFFSET, UP, use_gpu, write_pfm  # noqa: E402

# The view's pixels, and how many a square of the still stands for along a side.
SIZE = (1280, 720)
SQUARE = 8
# The engine's `TRACED_BOUNCES`.
BOUNCES = 16

WORD = re.compile(r'\s*("(?:[^"\\]|\\.)*"|[-+\w.]+|[(){}\[\]:,])')


def read_ron(path):
    """What the RON file at `path` holds: structs and maps as dicts, tuples and lists as lists, and
    `Name(...)` as a pair of the name and a list."""
    with open(path, encoding='utf-8') as file:
        words = WORD.findall(re.sub(r'(?m)^\s*//.*$', '', file.read()))
    words.reverse()

    def value():
        word = words.pop()
        if word in '([{':
            keys, values = [], []
            while words[-1] not in ')]}':
                values.append(value())
                if words[-1] == ':':
                    words.pop()
                    keys.append(values.pop())
                    values.append(value())
                if words[-1] == ',':
                    words.pop()
            words.pop()
            return dict(zip(keys, values)) if keys else values
        if word[0] == '"':
            return word[1:-1]
        if words and words[-1] == '(':
            return (word, value())
        try:
            return float(word)
        except ValueError:
            return {'true': True, 'false': False, 'None': None}.get(word, word)

    return value()


def assets_of(game):
    """The files of the game at `game` by their asset IDs."""
    found = {}
    for folder, _, files in os.walk(game):
        for name in files:
            if name.endswith('.meta'):
                path = os.path.join(folder, name)
                with open(path, encoding='utf-8') as file:
                    named = re.search(r'"([0-9a-f]{16})"', file.read())
                if named:
                    found[named.group(1)] = path[: -len('.meta')]
    return found


def placed(transform):
    """The matrix of a `Transform` component."""
    x, y, z, w = transform['rotation']
    return Matrix.LocRotScale(transform['translation'], Quaternion((w, x, y, z)), transform['scale'])


def world_placed(entities, entity):
    """The matrix of `entity` in the world, by its parents'."""
    matrix = placed(entity['Transform'])
    if 'Parent' in entity:
        matrix = world_placed(entities, entities[entity['Parent'][0]]) @ matrix
    return matrix


def materials_of(path):
    """The materials of the `.glb` at `path`, by name, as its JSON gives them."""
    with open(path, 'rb') as file:
        head = file.read(20)
        read = json.loads(file.read(struct.unpack('<I', head[12:16])[0]))
    return {made['name']: made for made in read.get('materials', [])}


def finish(material, given):
    """Has `material`, which Blender's importer made of `given`, shade as the engine reads `given`."""
    material.cycles.use_bump_map_correction = False
    nodes, links = material.node_tree.nodes, material.node_tree.links
    principled = next(node for node in nodes if node.type == 'BSDF_PRINCIPLED')
    output = next(node for node in nodes if node.type == 'OUTPUT_MATERIAL')
    principled.distribution = 'MULTI_GGX'
    extensions = given.get('extensions', {})
    glass = 'KHR_materials_transmission' in extensions
    solid = extensions.get('KHR_materials_volume', {}).get('thicknessFactor', 0.0) > 0.0
    if glass and not solid:
        principled.inputs['Thin Wall'].default_value = True
    absorbs = extensions.get('KHR_materials_volume', {})
    if solid and 'attenuationDistance' in absorbs:
        # Volume Absorption absorbs its density times 1 less its color. The importer gives it the
        # color itself, where glTF has light fall to the color over the distance.
        distance = absorbs['attenuationDistance']
        color = absorbs.get('attenuationColor', (1.0, 1.0, 1.0))
        absorbed = [-math.log(max(channel, 1e-30)) / distance for channel in color]
        density = max(max(absorbed), 1e-30)
        volume = nodes.new('ShaderNodeVolumeAbsorption')
        volume.inputs['Density'].default_value = density
        left = [1.0 - channel / density for channel in absorbed]
        volume.inputs['Color'].default_value = (*left, 1.0)
        links.new(volume.outputs['Volume'], output.inputs['Volume'])
    shader = output.inputs['Surface'].links[0].from_socket
    through = extensions.get('KHR_materials_diffuse_transmission')
    if through:
        # The same surface, but whose base is a Translucent BSDF alone, by the share let through.
        beside = nodes.new('ShaderNodeBsdfPrincipled')
        beside.distribution = 'MULTI_GGX'
        for socket in principled.inputs:
            other = beside.inputs.get(socket.name)
            if other is None:
                continue
            other.default_value = socket.default_value
            if socket.is_linked:
                links.new(socket.links[0].from_socket, other)
        beside.inputs['Thin Wall'].default_value = True
        beside.inputs['Subsurface Weight'].default_value = 1.0
        beside.inputs['Subsurface Anisotropy'].default_value = 1.0
        color = nodes.new('ShaderNodeMix')
        color.data_type, color.blend_type = 'RGBA', 'MULTIPLY'
        color.inputs[0].default_value = 1.0
        color.inputs[6].default_value = (1.0, 1.0, 1.0, 1.0)
        tint = through.get('diffuseTransmissionColorFactor', (1.0, 1.0, 1.0))
        color.inputs[7].default_value = (*tint, 1.0)
        if 'diffuseTransmissionColorTexture' in through:
            base = given['pbrMetallicRoughness'].get('baseColorTexture')
            if base != through['diffuseTransmissionColorTexture']:
                raise ValueError(f'{material.name}: what it lets through has a texture of its own')
            image = next(node for node in nodes if node.type == 'TEX_IMAGE')
            links.new(image.outputs['Color'], color.inputs[6])
        links.new(color.outputs[2], beside.inputs['Base Color'])
        mixed = nodes.new('ShaderNodeMixShader')
        mixed.inputs['Factor'].default_value = through['diffuseTransmissionFactor']
        # The importer mixes its alpha outside, so what it feeds takes the mix.
        fed = [link.to_socket for link in principled.outputs['BSDF'].links]
        links.new(principled.outputs['BSDF'], mixed.inputs[1])
        links.new(beside.outputs['BSDF'], mixed.inputs[2])
        for socket in fed:
            links.new(mixed.outputs['Shader'], socket)
        shader = output.inputs['Surface'].links[0].from_socket
    if not given.get('doubleSided') and not (glass and solid):
        back = nodes.new('ShaderNodeNewGeometry')
        nothing = nodes.new('ShaderNodeBsdfTransparent')
        culled = nodes.new('ShaderNodeMixShader')
        links.new(back.outputs['Backfacing'], culled.inputs['Factor'])
        links.new(shader, culled.inputs[1])
        links.new(nothing.outputs['BSDF'], culled.inputs[2])
        links.new(culled.outputs['Shader'], output.inputs['Surface'])


def add_model(scene, path, matrix):
    """Adds the model at `path` to `scene`, placed by `matrix` in the engine's world."""
    before = set(bpy.data.objects), set(bpy.data.materials)
    bpy.ops.import_scene.gltf(filepath=path)
    given = materials_of(path)
    for material in set(bpy.data.materials) - before[1]:
        finish(material, given[re.sub(r'\.\d{3}$', '', material.name)])
    for thing in set(bpy.data.objects) - before[0]:
        if thing.parent is None:
            thing.matrix_world = UP @ matrix @ UP.inverted() @ thing.matrix_world
        thing.shadow_terminator_geometry_offset = GEOMETRY_OFFSET
        thing.shadow_terminator_shading_offset = 0.0


def add_light(scene, light, matrix, exposure):
    """Adds `light`, a `Light` component placed by `matrix`, its light times `exposure`."""
    color = [channel * light['intensity'] * exposure for channel in light['color']]
    strongest = max(color)
    if strongest <= 0.0:
        return
    if light['range'] is not None:
        raise ValueError('a light with a range fades as none of Cycles\' does')
    sun = light['kind'] == 'Directional'
    made = bpy.data.lights.new('light', 'SUN' if sun else 'POINT')
    made.color = [channel / strongest for channel in color]
    if sun:
        made.energy = strongest
        made.angle = light['angle']
    else:
        made.energy = 4.0 * math.pi * strongest
        made.shadow_soft_size = light['radius']
        made.use_soft_falloff = False
    if light['kind'] == 'Spot':
        # A point's light by the square of how far a way is inside the cone, as
        # KHR_lights_punctual has it.
        made.use_nodes = True
        nodes, links = made.node_tree.nodes, made.node_tree.links
        shines = (UP @ matrix).to_3x3() @ Vector((0.0, 0.0, -1.0))
        toward = nodes.new('ShaderNodeNewGeometry')
        cosine = nodes.new('ShaderNodeVectorMath')
        cosine.operation = 'DOT_PRODUCT'
        cosine.inputs[1].default_value = shines.normalized()
        links.new(toward.outputs['Incoming'], cosine.inputs[0])
        across = nodes.new('ShaderNodeMapRange')
        across.clamp = True
        across.inputs['From Min'].default_value = math.cos(light['outer_cone'])
        across.inputs['From Max'].default_value = math.cos(light['inner_cone'])
        links.new(cosine.outputs['Value'], across.inputs['Value'])
        squared = nodes.new('ShaderNodeMath')
        squared.operation = 'MULTIPLY'
        links.new(across.outputs['Result'], squared.inputs[0])
        links.new(across.outputs['Result'], squared.inputs[1])
        glow = next(node for node in nodes if node.type == 'EMISSION')
        links.new(squared.outputs['Value'], glow.inputs['Strength'])
    held = bpy.data.objects.new('light', made)
    held.matrix_world = UP @ matrix
    scene.collection.objects.link(held)


def add_sky(scene, path, turn, strength):
    """Has `scene`'s world be the image at `path`, turned by `turn` radians, times `strength`, or black
    without one."""
    world = bpy.data.worlds.new('sky')
    if hasattr(world, 'use_nodes'):
        world.use_nodes = True
    nodes, links = world.node_tree.nodes, world.node_tree.links
    background = next(node for node in nodes if node.type == 'BACKGROUND')
    background.inputs['Color'].default_value = (0.0, 0.0, 0.0, 1.0)
    background.inputs['Strength'].default_value = strength
    scene.world = world
    if path is None:
        return
    image = bpy.data.images.load(path)
    image.colorspace_settings.name = 'Linear Rec.709'
    # As cycles_reference.py's `world_of` turns its sky.
    coordinates = nodes.new('ShaderNodeTexCoord')
    turned = nodes.new('ShaderNodeMapping')
    turned.vector_type = 'VECTOR'
    turned.inputs['Rotation'].default_value = (0.0, 0.0, -turn)
    texture = nodes.new('ShaderNodeTexEnvironment')
    texture.image = image
    links.new(coordinates.outputs['Object'], turned.inputs['Vector'])
    links.new(turned.outputs['Vector'], texture.inputs['Vector'])
    links.new(texture.outputs['Color'], background.inputs['Color'])
    world.cycles.sampling_method = 'MANUAL'
    world.cycles.sample_map_resolution = 2 * image.size[0]


def render(game, assets, view, samples):
    """The light of `view`, an entity of the scene's: rows of RGB from the bottom."""
    bpy.ops.wm.read_factory_settings(use_empty=True)
    scene = bpy.context.scene
    environment = view['Environment']
    exposure = 1.0 / (1.2 * 2.0 ** environment['exposure'])
    sky = environment['sky']
    if sky == 'ClearColor':
        add_sky(scene, None, 0.0, 0.0)
    elif sky[0] == 'Image':
        path = assets[sky[1][0]]
        add_sky(scene, path, environment['sky_rotation'], environment['sky_luminance'] * exposure)
    else:
        raise ValueError(f'its sky is {sky[0]}, which Cycles has otherwise')
    entities = read_ron(assets[view['Scenery']['prefab'][1][0]])['entities']
    for entity in entities.values():
        if 'ModelRoot' in entity:
            add_model(scene, assets[entity['ModelRoot'][0]], world_placed(entities, entity))
        if 'Light' in entity and (entity['Light']['kind'] != 'Directional' or sky[0] != 'Image'):
            add_light(scene, entity['Light'], world_placed(entities, entity), exposure)

    _, projection = view['Camera']['projection']
    camera = bpy.data.cameras.new('camera')
    camera.sensor_fit = 'VERTICAL'
    camera.angle_y = projection['fov']
    camera.clip_start = projection['near']
    camera.clip_end = 1000.0
    seeing = bpy.data.objects.new('camera', camera)
    seeing.matrix_world = UP @ placed(view['Transform'])
    scene.collection.objects.link(seeing)
    scene.camera = seeing

    render = scene.render
    render.engine = 'CYCLES'
    render.resolution_x, render.resolution_y = (side // SQUARE for side in SIZE)
    render.resolution_percentage = 100
    if hasattr(render, 'use_texture_cache'):
        render.use_texture_cache = False
    render.image_settings.file_format = 'OPEN_EXR'
    render.image_settings.color_depth = '32'
    cycles = scene.cycles
    use_gpu(scene)
    cycles.samples = samples
    for bounces in ('max_bounces', 'diffuse_bounces', 'glossy_bounces', 'transmission_bounces'):
        setattr(cycles, bounces, BOUNCES)
    cycles.volume_bounces = 0
    cycles.transparent_max_bounces = 64
    cycles.sample_clamp_direct = 0.0
    cycles.sample_clamp_indirect = 0.0
    cycles.blur_glossy = 0.0
    cycles.light_sampling_threshold = 0.0
    cycles.use_adaptive_sampling = False
    cycles.use_denoising = False
    cycles.pixel_filter_type = 'BOX'
    cycles.filter_width = 1.0
    with tempfile.TemporaryDirectory(prefix='cycles_view_') as folder:
        scene.render.filepath = os.path.join(folder, 'view.exr')
        bpy.ops.render.render(write_still=True)
        image = bpy.data.images.load(scene.render.filepath)
        width, height = image.size
        pixels = np.empty(width * height * 4, dtype=np.float32)
        image.pixels.foreach_get(pixels)
    return pixels.reshape(height, width, 4)[:, :, :3]


def main(args):
    game = os.path.abspath(args['game'])
    assets = assets_of(game)
    scene = read_ron(os.path.join(game, 'scenes', args['scene'] + '.ron'))
    views = {entity['Name'][0]: entity for entity in scene['entities'].values() if 'View' in entity}
    folder = args.get('out', os.path.join(game, 'cycles'))
    os.makedirs(folder, exist_ok=True)
    for name in args.get('views', views):
        try:
            light = render(game, assets, views[name], int(args.get('samples', 16384)))
        except ValueError as why:
            if 'views' in args:
                raise
            print(f'{name}: left out, because {why}')
            continue
        slug = re.sub(r'[^a-z0-9]+', '-', f"{args['scene']} {name}".lower())
        write_pfm(os.path.join(folder, slug + '.pfm'), light)
        print(f'{name}: {[round(float(channel), 4) for channel in light.mean(axis=(0, 1))]}')


if __name__ == '__main__':
    # Blender leaves what follows `--` to the script.
    given = sys.argv[sys.argv.index('--') + 1:] if '--' in sys.argv else []
    if len(given) != 1:
        raise SystemExit('takes one JSON object after `--`, as its docstring shows')
    main(json.loads(given[0]))
