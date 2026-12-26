# SPDX-License-Identifier: GPL-3.0-or-later
"""Renders a scene file with Cycles, as a reference the engine's paths and raster are held to.

Run it in Blender 5.3 or later, without a window or the user's settings::

    blender --background --factory-startup --python-exit-code 1 \\
        --python tools/blender/cycles_reference.py -- '{"scene": SCENE, "out": OUT,
        "bounces": 8, "batches": 16, "samples": 16384, "shadows": true, "filter": "box"}'

`scene` is a file of the format crates/gg-renderer/tests/references/cornell_box.txt describes, with
the lights cornell_box_lights.txt adds, the metals cornell_box_metal.txt adds, the plastics
cornell_box_plastic.txt adds, the layered materials cornell_box_coat.txt adds, the sheens and the
light let through that cornell_box_cloth.txt adds to them, the textures
cornell_box_textured.txt adds, the spheres cornell_box_smooth.txt adds, the glass
cornell_box_glass.txt adds, the thin walls cornell_box_thin_glass.txt adds, the lights of a size
cornell_box_sized_lights.txt adds, the fog cornell_box_fog.txt adds and the sky open_sky.txt adds.
`bounces` is the most a path
bounces, as Cycles' Max Bounces counts them: 0 lights each point only straight from the lights.
`shadows` false turns every object's shadow-ray visibility off, so nothing casts a shadow. `filter`
is `box`, a box filter a pixel wide, as the engine's paths jitter within their pixels, or `point`, a
sample at each pixel's middle, as the raster takes one. `out` is the path the images go to, without
an extension:

- OUT.pfm: each pixel's light, the mean of the batches, linear Rec. 709 RGB.
- OUT_error.pfm: the standard error of that mean, each channel's, from the batches' spread.

A PFM (Portable Float Map) holds three little-endian 32-bit floats a pixel, its bottom row first.

Each batch renders `samples` paths a pixel with a seed of its own, so the batches are
independent. The settings make Cycles a plain path tracer: no clamping, glossy filter, light
threshold, adaptive sampling or denoising, and every kind of bounce up to `bounces`. Its materials
are a Diffuse BSDF of roughness 0, Lambertian, and an Emission, or a Principled BSDF by
Multiscatter GGX, Blender's default, its Specular Tint white unless it's layered, and its diffuse
Lambertian:

- for a metal, of Metallic 1: Schlick's Fresnel of its base color;
- for a plastic, of Metallic 0, IOR 1.5 and Specular IOR Level 0.5: the dielectric Blender's glTF
  importer makes of glTF's default IOR and a specular factor of 1;
- for a layered material, of its own Metallic and IOR, a Specular IOR Level half its specular
  factor, its specular color as the Specular Tint, a Coat of IOR 1.5 and a white tint, and a Sheen
  of weight 1 tinted by its color, if it has one, as Blender's glTF importer makes
  KHR_materials_sheen. One that lets diffuse light through is a Mix Shader, by the share it lets
  through, of that and of the same but Thin Wall, of Subsurface Weight and Anisotropy 1 and the
  light's color, whose base is a Translucent BSDF alone: KHR_materials_diffuse_transmission's own
  mix, which Blender's glTF importer doesn't read;
- for glass, of Metallic 0, Transmission Weight 1, its IOR and no thin wall: a solid's glass, with
  a Volume Absorption of each channel's ln(1 / color) / distance where it absorbs, as glTF's
  KHR_materials_volume has a color take on that share each distance;
- for a pane, the same but Thin Wall: a thin wall's glass, as glTF's transmission without
  KHR_materials_volume is. Blender's glTF importer never sets Thin Wall, so it makes every glass
  a solid's.

Both faces of every triangle are shaded, in a black world unless the scene has a sky. A sky is an
image of the texels its line makes, read through an Environment Texture, linear, turned by a
Mapping node: the world, of strength 1, that Cycles draws ways toward by its importance map.

Fog fills a cube 6 across about the scene, with a Volume Scatter of its color and a Volume Absorption
that takes the rest, both of its density. It's alike at every height: Cycles would track density that
changes by trial, a hundred times slower. A scattering is a bounce like any other. In fog, each light
is found one way alone: a lamp by next-event estimation, and what gives off light by paths that hit it.
Where Cycles 5.3 weighs the two in a volume, it loses up to 5% of the light: paths traced without
either, by brute force, find what it finds here within 0.1%.

Quads are flat. A sphere is smooth, of custom normals out from its middle, its corners shared so
that MikkTSpace's tangents are the ones its file's format gives. Every object keeps Cycles' default
Geometry Offset of 0.1, which lifts shadow rays off a smooth triangle that turns from the light,
and no Shading Offset. A light without a size in its file is a delta: a point or a spot of no
radius, or a sun of no angle. One with a size is a sphere, with soft falloff off, or a disk of the
sky.

Textures are images made from the scene's texels, sampled at the nearest texel (Closest) at their
full size, with the texture cache off, as the engine's paths sample them. Maps hook up as Blender's
glTF importer hooks them: a color map times the base color or reflectance, a metallic-roughness
map's green times the roughness and blue times the metallic, a normal map through a Normal Map node
in tangent space, its Strength the map's scale, and an emission map times the emission. Normal maps
take MikkTSpace's tangents along the quads' texture coordinates. Bump Map Correction is off, so a
mapped normal shades as it is: on, it bends normals toward the view and softens Lambertian light at
grazing angles, which the textbook paths don't.

It prints a line of JSON saying what it rendered: Blender's version, the device, the seconds each
batch took, and each channel's mean over the image.
"""

import json
import math
import os
import sys
import tempfile
import time

import bpy
import numpy as np
from mathutils import Matrix, Vector

# What a texture's wrap is called in the scene file, and the Image Texture node's extension.
EXTENSIONS = {'repeat': 'REPEAT', 'extend': 'EXTEND', 'mirror': 'MIRROR'}

# The UV map every mesh's texture coordinates go in, which normal maps take tangents along.
UV_MAP = 'UVMap'

# Cycles' default Geometry Offset, which paths traced take: below this cosine to a light, shadow
# rays from a smooth triangle start lifted off it.
GEOMETRY_OFFSET = 0.1


def read_scene(path):
    """The scene in the file at `path`, as a dict."""
    scene = {'materials': {}, 'quads': [], 'spheres': [], 'lights': [], 'textures': {}}
    texture = None
    with open(path, encoding='utf-8') as file:
        for number, line in enumerate(file, 1):
            words = line.split('#', 1)[0].split()
            if not words:
                continue
            kind, rest = words[0], words[1:]
            where = f'{path}:{number}'
            if kind == 'size':
                scene['size'] = (int(rest[0]), int(rest[1]))
            elif kind == 'camera':
                values = [float(word) for word in rest]
                scene['camera'] = (Vector(values[0:3]), Vector(values[3:6]), values[6])
            elif kind == 'material':
                values = [float(word) for word in rest[1:]]
                scene['materials'][rest[0]] = {
                    'reflectance': values[0:3],
                    'emission': values[3:6],
                    'maps': {},
                }
            elif kind == 'metal':
                values = [float(word) for word in rest[1:]]
                scene['materials'][rest[0]] = {
                    'metal': values[0:3],
                    'roughness': values[3],
                    'maps': {},
                }
            elif kind == 'plastic':
                values = [float(word) for word in rest[1:]]
                scene['materials'][rest[0]] = {
                    'plastic': values[0:3],
                    'roughness': values[3],
                    'maps': {},
                }
            elif kind == 'layered':
                values = [float(word) for word in rest[1:]]
                if len(values) not in (12, 16, 20):
                    raise ValueError(f'{where}: a layered material takes 12 numbers, 16 with a '
                                     'sheen, or 20 that lets light through too')
                scene['materials'][rest[0]] = {
                    'layered': values[0:3],
                    'metallic': values[3],
                    'roughness': values[4],
                    'ior': values[5],
                    'specular': values[6],
                    'tint': values[7:10],
                    'coat': values[10:12],
                    'sheen': values[12:16] or None,
                    'through': (values[16], values[17:20]) if len(values) == 20 else None,
                    'maps': {},
                }
            elif kind == 'glass':
                values = [float(word) for word in rest[1:]]
                if len(values) not in (5, 9):
                    raise ValueError(f'{where}: glass takes 5 numbers, or 9 with what it absorbs')
                scene['materials'][rest[0]] = {
                    'glass': values[0:3],
                    'roughness': values[3],
                    'ior': values[4],
                    'absorbs': (values[5:8], values[8]) if len(values) == 9 else None,
                    'thin': False,
                    'maps': {},
                }
            elif kind == 'pane':
                values = [float(word) for word in rest[1:]]
                if len(values) != 5:
                    raise ValueError(f'{where}: a pane takes 5 numbers')
                scene['materials'][rest[0]] = {
                    'glass': values[0:3],
                    'roughness': values[3],
                    'ior': values[4],
                    'absorbs': None,
                    'thin': True,
                    'maps': {},
                }
            elif kind == 'texture':
                if rest[3] not in ('srgb', 'data', 'normal') or rest[4] not in EXTENSIONS:
                    raise ValueError(f'{where}: no texture {rest[3]!r} wrapping {rest[4]!r}')
                texture = {
                    'size': (int(rest[1]), int(rest[2])),
                    'kind': rest[3],
                    'wrap': rest[4],
                    'texels': [],
                }
                scene['textures'][rest[0]] = texture
            elif kind == 'texels':
                if texture is None:
                    raise ValueError(f'{where}: texels before any texture')
                texture['texels'] += [float(word) for word in rest]
            elif kind == 'map':
                made_of = scene['materials'][rest[0]]
                scale = float(rest[3]) if len(rest) > 3 else 1.0
                made_of['maps'][rest[1]] = (rest[2], scale)
            elif kind == 'quad':
                values = [float(word) for word in rest[1:]]
                if len(values) == 12:
                    corners = [Vector(values[i:i + 3]) for i in range(0, 12, 3)]
                    uvs = None
                elif len(values) == 20:
                    corners = [Vector(values[i:i + 3]) for i in range(0, 20, 5)]
                    uvs = [(values[i + 3], values[i + 4]) for i in range(0, 20, 5)]
                else:
                    raise ValueError(f'{where}: a quad takes 12 numbers, or 20 with its UVs')
                scene['quads'].append((rest[0], corners, uvs))
            elif kind == 'sphere':
                if len(rest) not in (7, 9):
                    raise ValueError(f'{where}: a sphere takes 6 numbers, or 8 with its repeats')
                values = [float(word) for word in rest[1:5]]
                repeats = (float(rest[7]), float(rest[8])) if len(rest) == 9 else (1.0, 1.0)
                scene['spheres'].append({
                    'material': rest[0],
                    'center': Vector(values[0:3]),
                    'radius': values[3],
                    'segments': int(rest[5]),
                    'rings': int(rest[6]),
                    'repeats': repeats,
                })
            elif kind in ('point', 'sun'):
                values = [float(word) for word in rest]
                if len(values) not in (6, 7):
                    raise ValueError(f'{where}: a {kind} takes 6 numbers, or 7 with its size')
                size = values[6] if len(values) == 7 else 0.0
                scene['lights'].append({
                    'kind': kind.upper(),
                    'at': Vector(values[0:3]),
                    'color': values[3:6],
                    'size': size,
                })
            elif kind == 'spot':
                values = [float(word) for word in rest]
                if len(values) != 11:
                    raise ValueError(f'{where}: a spot takes 11 numbers')
                scene['lights'].append({
                    'kind': 'SPOT',
                    'at': Vector(values[0:3]),
                    'way': Vector(values[3:6]),
                    'color': values[6:9],
                    'cone': values[9],
                    'size': values[10],
                })
            elif kind == 'sky':
                if len(rest) != 22:
                    raise ValueError(f'{where}: a sky takes its size and 20 numbers')
                values = [float(word) for word in rest[2:]]
                scene['sky'] = {
                    'size': (int(rest[0]), int(rest[1])),
                    'zenith': values[0:3],
                    'horizon': values[3:6],
                    'ground': values[6:9],
                    'glow': values[9:12],
                    'toward_sun': values[12:15],
                    'sun': values[15:18],
                    'radius': values[18],
                    'turn': values[19],
                }
            elif kind == 'fog':
                values = [float(word) for word in rest]
                if len(values) != 5:
                    raise ValueError(f'{where}: a fog takes 5 numbers')
                scene['fog'] = {
                    'color': values[0:3],
                    'density': values[3],
                    'forward': values[4],
                }
            else:
                raise ValueError(f'{where}: no line starts {kind!r}')
    return scene


# From the scene's +Y up to Blender's +Z up: a quarter turn about X.
UP = Matrix.Rotation(math.pi / 2, 4, 'X')


def sphere_of(sphere):
    """The corners, normals and triangles of `sphere`, as `read_scene` reads it.

    Laid out as the scene file's format says. Corners are shared, one a place, so that each has one
    custom normal. Each triangle is three of its corners, each an index and its (U, V) there,
    glTF's: a seam's two sides share their corners and differ in U.
    """
    segments, rings = sphere['segments'], sphere['rings']
    repeat_u, repeat_v = sphere['repeats']

    def out(i, j):
        if j in (0, rings):
            return Vector((0.0, 1.0 if j == 0 else -1.0, 0.0))
        theta = math.pi * j / rings
        phi = 2.0 * math.pi * i / segments
        return Vector((math.sin(theta) * math.sin(phi), math.cos(theta),
                       math.sin(theta) * math.cos(phi)))

    # The poles, then rings 1 to RINGS - 1, each of its columns' corners.
    normals = [out(0, 0), out(0, rings)]
    normals += [out(i, j) for j in range(1, rings) for i in range(segments)]
    corners = [tuple(sphere['center'] + sphere['radius'] * normal) for normal in normals]

    def at(i, j):
        index = 2 + (j - 1) * segments + i % segments
        return index, (repeat_u * i / segments, repeat_v * j / rings)

    triangles = []
    for i in range(segments):
        middle = repeat_u * (i + 0.5) / segments
        triangles.append(((0, (middle, 0.0)), at(i, 1), at(i + 1, 1)))
        triangles.append(((1, (middle, repeat_v)), at(i + 1, rings - 1), at(i, rings - 1)))
        for j in range(1, rings - 1):
            a, b, c, d = at(i, j), at(i + 1, j), at(i + 1, j + 1), at(i, j + 1)
            if (i + j) % 2 == 0:
                triangles += [(a, d, c), (a, c, b)]
            else:
                triangles += [(a, d, b), (b, d, c)]
    return corners, normals, triangles


def image_of(name, texture):
    """An image of `texture`'s texels, as `read_scene` reads them.

    srgb and data texels are bytes, of an 8-bit image in sRGB or read as stored. A normal map's are
    X and Y, its Z what they leave of a unit's length, each stored as (N + 1) / 2 in a float image.
    """
    width, height = texture['size']
    kind = texture['kind']
    texels = texture['texels']
    count = width * height
    rgba = np.ones((height, width, 4))
    if kind == 'normal':
        if len(texels) != 2 * count:
            raise ValueError(f'texture {name!r} takes {2 * count} numbers, X and Y a texel')
        xy = np.array(texels).reshape(height, width, 2)
        exact = np.all(xy * 1024.0 == np.round(xy * 1024.0))
        if not exact or np.any(np.hypot(xy[..., 0], xy[..., 1]) >= 1.0):
            raise ValueError(f'texture {name!r} holds X and Y in 1/1024ths, inside the unit circle')
        z = np.sqrt(1.0 - xy[..., 0] ** 2 - xy[..., 1] ** 2)
        rgba[..., 0:2] = (xy + 1.0) / 2.0
        rgba[..., 2] = (z + 1.0) / 2.0
    else:
        if len(texels) != 3 * count:
            raise ValueError(f'texture {name!r} takes {3 * count} bytes, RGB a texel')
        rgba[..., 0:3] = np.array(texels).reshape(height, width, 3) / 255.0
    image = bpy.data.images.new(name, width, height, alpha=True, float_buffer=kind == 'normal')
    image.colorspace_settings.name = 'sRGB' if kind == 'srgb' else 'Non-Color'
    # Blender's rows run from the bottom.
    image.pixels.foreach_set(rgba[::-1].astype(np.float32).ravel())
    return image


def sky_texels(sky):
    """The texels of `sky`, as `read_scene` reads it: rows of RGB from the top.

    Each is the sky along the way through its center, as open_sky.txt says, worked out in 64 bits,
    then rounded to 32, then to a half float, as gpu.rs makes them: so both hold the same image. The
    dot product and the power keep gpu.rs's order of operations.
    """
    width, height = sky['size']
    across = 2.0 * math.pi * ((np.arange(width) + 0.5) / width - 0.5)
    down = math.pi * (np.arange(height) + 0.5) / height
    sine = np.sin(down)[:, None]
    x = sine * np.cos(across)[None, :]
    y = np.broadcast_to(np.cos(down)[:, None], x.shape)
    z = sine * np.sin(across)[None, :]
    toward = np.array(sky['toward_sun'], dtype=np.float64)
    toward = toward / math.sqrt(toward[0] ** 2 + toward[1] ** 2 + toward[2] ** 2)
    facing = x * toward[0] + y * toward[1] + z * toward[2]
    zenith, horizon, ground, glow, sun = (
        np.array(sky[key], dtype=np.float64)
        for key in ('zenith', 'horizon', 'ground', 'glow', 'sun')
    )
    above = horizon + (zenith - horizon) * y[..., None]
    light = np.where((y >= 0.0)[..., None], above, ground)
    squared = np.maximum(facing, 0.0) ** 2
    fourth = squared * squared
    light = light + glow * (fourth * fourth)[..., None]
    on_sun = facing >= math.cos(math.radians(sky['radius']))
    light = light + np.where(on_sun[..., None], sun, 0.0)
    return light.astype(np.float32).astype(np.float16).astype(np.float32)


def world_of(sky):
    """A world of `sky`, as `read_scene` reads it: its image through an Environment Texture.

    A Mapping node turns each way from the world's into the image's. Blender's +Z is the scene's +Y,
    so the image turned counterclockwise about it reads each way turned the other way.
    """
    width, height = sky['size']
    rgba = np.ones((height, width, 4), dtype=np.float32)
    rgba[..., 0:3] = sky_texels(sky)
    image = bpy.data.images.new('sky', width, height, alpha=True, float_buffer=True)
    image.colorspace_settings.name = 'Non-Color'
    # Blender's rows run from the bottom.
    image.pixels.foreach_set(rgba[::-1].ravel())
    world = bpy.data.worlds.new('sky')
    if hasattr(world, 'use_nodes'):
        world.use_nodes = True
    nodes = world.node_tree.nodes
    nodes.clear()
    links = world.node_tree.links
    coordinates = nodes.new('ShaderNodeTexCoord')
    turned = nodes.new('ShaderNodeMapping')
    turned.vector_type = 'VECTOR'
    turned.inputs['Rotation'].default_value = (0.0, 0.0, -math.radians(sky['turn']))
    texture = nodes.new('ShaderNodeTexEnvironment')
    texture.image = image
    texture.interpolation = 'Linear'
    texture.projection = 'EQUIRECTANGULAR'
    background = nodes.new('ShaderNodeBackground')
    background.inputs['Strength'].default_value = 1.0
    output = nodes.new('ShaderNodeOutputWorld')
    # A world's Object coordinates are the way each ray looks.
    links.new(coordinates.outputs['Object'], turned.inputs['Vector'])
    links.new(turned.outputs['Vector'], texture.inputs['Vector'])
    links.new(texture.outputs['Color'], background.inputs['Color'])
    links.new(background.outputs['Background'], output.inputs['Surface'])
    world.cycles.sampling_method = 'AUTOMATIC'
    return world


def fog_of(fog):
    """A mesh and its material, of `fog` as `read_scene` reads it: a cube of air 6 across."""
    mesh = bpy.data.meshes.new('fog')
    corners = [(x, y, z) for x in (-3.0, 3.0) for y in (-3.0, 3.0) for z in (-3.0, 3.0)]
    faces = [(0, 1, 3, 2), (4, 6, 7, 5), (0, 4, 5, 1), (2, 3, 7, 6), (0, 2, 6, 4), (1, 5, 7, 3)]
    mesh.from_pydata(corners, [], faces)
    material = bpy.data.materials.new('fog')
    if hasattr(material, 'use_nodes'):
        material.use_nodes = True
    nodes, links = material.node_tree.nodes, material.node_tree.links
    nodes.clear()
    scatter = nodes.new('ShaderNodeVolumeScatter')
    scatter.phase = 'HENYEY_GREENSTEIN'
    scatter.inputs['Anisotropy'].default_value = fog['forward']
    absorption = nodes.new('ShaderNodeVolumeAbsorption')
    both = nodes.new('ShaderNodeAddShader')
    for index, node in enumerate((scatter, absorption)):
        node.inputs['Color'].default_value = (*fog['color'], 1.0)
        node.inputs['Density'].default_value = fog['density']
        links.new(node.outputs['Volume'], both.inputs[index])
    output = nodes.new('ShaderNodeOutputMaterial')
    links.new(both.outputs['Shader'], output.inputs['Volume'])
    mesh.materials.append(material)
    return mesh


def material_of(name, made_of, textures, images):
    """The material `made_of` says, as `read_scene` reads it, with its maps of `textures`.

    Lambertian of its `reflectance` that gives off its `emission`, a metal of head-on color
    `metal` and `roughness`, a plastic of base color `plastic` and `roughness`, a layered
    material of base color `layered` and the rest of its line, or glass of base
    color `glass`, `roughness` and `ior`: a thin wall's if `thin`, else a solid's that `absorbs`
    the attenuation color it takes on each distance, or nothing. `images` holds each texture's
    image.
    """
    material = bpy.data.materials.new(name)
    if hasattr(material, 'use_nodes'):
        material.use_nodes = True
    material.cycles.use_bump_map_correction = False
    nodes = material.node_tree.nodes
    nodes.clear()
    output = nodes.new('ShaderNodeOutputMaterial')
    links = material.node_tree.links
    maps = made_of['maps']

    def sampled(slot):
        """The Image Texture node of the map in `slot`."""
        texture, _ = maps[slot]
        node = nodes.new('ShaderNodeTexImage')
        node.image = images[texture]
        node.interpolation = 'Closest'
        node.extension = EXTENSIONS[textures[texture]['wrap']]
        return node

    def times(slot, color, socket):
        """Links the color map in `slot` times `color` to `socket`, else sets it to `color`."""
        if slot not in maps:
            socket.default_value = (*color, 1.0)
            return
        multiplied = nodes.new('ShaderNodeVectorMath')
        multiplied.operation = 'MULTIPLY'
        links.new(sampled(slot).outputs['Color'], multiplied.inputs[0])
        multiplied.inputs[1].default_value = color
        links.new(multiplied.outputs['Vector'], socket)

    def bent(socket):
        """Links the normal map, if there is one, to `socket`, a shader's normal."""
        if 'normal' not in maps:
            return
        normal = nodes.new('ShaderNodeNormalMap')
        normal.space = 'TANGENT'
        normal.uv_map = UV_MAP
        normal.convention = 'OPENGL'
        normal.inputs['Strength'].default_value = maps['normal'][1]
        links.new(sampled('normal').outputs['Color'], normal.inputs['Color'])
        links.new(normal.outputs['Normal'], socket)

    if 'glass' in made_of:
        principled = nodes.new('ShaderNodeBsdfPrincipled')
        principled.distribution = 'MULTI_GGX'
        inputs = {
            'Metallic': 0.0,
            'Roughness': made_of['roughness'],
            'IOR': made_of['ior'],
            'Thin Wall': made_of['thin'],
            'Specular IOR Level': 0.5,
            'Specular Tint': (1.0, 1.0, 1.0, 1.0),
            'Diffuse Roughness': 0.0,
            'Subsurface Weight': 0.0,
            'Transmission Weight': 1.0,
            'Anisotropic': 0.0,
            'Coat Weight': 0.0,
            'Sheen Weight': 0.0,
            'Thin Film Thickness': 0.0,
            'Emission Strength': 0.0,
            'Alpha': 1.0,
        }
        for socket, value in inputs.items():
            principled.inputs[socket].default_value = value
        times('color', made_of['glass'], principled.inputs['Base Color'])
        bent(principled.inputs['Normal'])
        links.new(principled.outputs['BSDF'], output.inputs['Surface'])
        if made_of['absorbs'] is not None:
            # Volume Absorption absorbs its density times 1 less its color, each channel.
            color, distance = made_of['absorbs']
            absorbed = [-math.log(max(channel, 1e-30)) / distance for channel in color]
            density = max(absorbed)
            if density > 0.0:
                volume = nodes.new('ShaderNodeVolumeAbsorption')
                left = [1.0 - channel / density for channel in absorbed]
                volume.inputs['Color'].default_value = (*left, 1.0)
                volume.inputs['Density'].default_value = density
                links.new(volume.outputs['Volume'], output.inputs['Volume'])
        return material
    if 'metal' in made_of or 'plastic' in made_of or 'layered' in made_of:
        kind = next(kind for kind in ('metal', 'plastic', 'layered') if kind in made_of)
        coat, coat_roughness = made_of.get('coat', (0.0, 0.0))
        sheen = made_of.get('sheen')
        *sheen_color, sheen_roughness = sheen or (0.0, 0.0, 0.0, 0.5)
        principled = nodes.new('ShaderNodeBsdfPrincipled')
        principled.distribution = 'MULTI_GGX'
        inputs = {
            'Metallic': made_of.get('metallic', 1.0 if kind == 'metal' else 0.0),
            'Roughness': made_of['roughness'],
            'IOR': made_of.get('ior', 1.5),
            'Specular IOR Level': 0.5 * made_of.get('specular', 1.0),
            'Specular Tint': (*made_of.get('tint', (1.0, 1.0, 1.0)), 1.0),
            'Diffuse Roughness': 0.0,
            'Subsurface Weight': 0.0,
            'Transmission Weight': 0.0,
            'Anisotropic': 0.0,
            'Coat Weight': coat,
            'Coat Roughness': coat_roughness,
            'Coat IOR': 1.5,
            'Coat Tint': (1.0, 1.0, 1.0, 1.0),
            'Sheen Weight': 1.0 if sheen else 0.0,
            'Sheen Roughness': sheen_roughness,
            'Sheen Tint': (*sheen_color, 1.0),
            'Thin Film Thickness': 0.0,
            'Emission Strength': 0.0,
            'Alpha': 1.0,
        }
        for socket, value in inputs.items():
            principled.inputs[socket].default_value = value
        times('color', made_of[kind], principled.inputs['Base Color'])
        if 'surface' in maps:
            channels = nodes.new('ShaderNodeSeparateColor')
            links.new(sampled('surface').outputs['Color'], channels.inputs['Color'])
            for channel, socket in (('Green', 'Roughness'), ('Blue', 'Metallic')):
                product = nodes.new('ShaderNodeMath')
                product.operation = 'MULTIPLY'
                product.use_clamp = False
                links.new(channels.outputs[channel], product.inputs[0])
                product.inputs[1].default_value = principled.inputs[socket].default_value
                links.new(product.outputs['Value'], principled.inputs[socket])
        bent(principled.inputs['Normal'])
        if made_of.get('through'):
            share, color = made_of['through']
            translucent = nodes.new('ShaderNodeBsdfPrincipled')
            translucent.distribution = 'MULTI_GGX'
            inputs.update({
                'Thin Wall': True,
                'Subsurface Weight': 1.0,
                'Subsurface Anisotropy': 1.0,
                'Base Color': (*color, 1.0),
            })
            for socket, value in inputs.items():
                translucent.inputs[socket].default_value = value
            mixed = nodes.new('ShaderNodeMixShader')
            mixed.inputs['Factor'].default_value = share
            links.new(principled.outputs['BSDF'], mixed.inputs[1])
            links.new(translucent.outputs['BSDF'], mixed.inputs[2])
            links.new(mixed.outputs['Shader'], output.inputs['Surface'])
            return material
        links.new(principled.outputs['BSDF'], output.inputs['Surface'])
        return material
    if 'surface' in maps:
        raise ValueError(f'material {name!r} is Lambertian: it takes no metallic-roughness map')
    reflectance, emission = made_of['reflectance'], made_of['emission']
    shaders = []
    if any(channel > 0.0 for channel in reflectance) or not any(emission):
        diffuse = nodes.new('ShaderNodeBsdfDiffuse')
        times('color', reflectance, diffuse.inputs['Color'])
        diffuse.inputs['Roughness'].default_value = 0.0
        bent(diffuse.inputs['Normal'])
        shaders.append(diffuse.outputs['BSDF'])
    if any(channel > 0.0 for channel in emission):
        glow = nodes.new('ShaderNodeEmission')
        times('emission', emission, glow.inputs['Color'])
        glow.inputs['Strength'].default_value = 1.0
        shaders.append(glow.outputs['Emission'])
        material.cycles.emission_sampling = 'FRONT_BACK'
    if len(shaders) == 1:
        links.new(shaders[0], output.inputs['Surface'])
    else:
        added = nodes.new('ShaderNodeAddShader')
        links.new(shaders[0], added.inputs[0])
        links.new(shaders[1], added.inputs[1])
        links.new(added.outputs['Shader'], output.inputs['Surface'])
    return material


def build(read, bounces, shadows, point):
    """A new Blender scene of `read`, set to render it bouncing at most `bounces` times.

    Its objects cast shadows if `shadows`. Its pixels take a sample at their middles if `point`,
    else a box filter a pixel wide.
    """
    scene = bpy.data.scenes.new('cycles reference')
    images = {name: image_of(name, texture) for name, texture in read['textures'].items()}
    materials = {}

    def material(name):
        """The material named `name`, made once."""
        if name not in materials:
            made_of = read['materials'][name]
            materials[name] = material_of(name, made_of, read['textures'], images)
        return materials[name]

    def placed(name, mesh):
        """An object of `mesh` placed in `scene`, set as every object is."""
        thing = bpy.data.objects.new(name, mesh)
        thing.matrix_world = UP
        thing.shadow_terminator_geometry_offset = GEOMETRY_OFFSET
        thing.shadow_terminator_shading_offset = 0.0
        thing.visible_shadow = shadows
        scene.collection.objects.link(thing)

    for name, made_of in read['materials'].items():
        quads = [(corners, uvs) for material, corners, uvs in read['quads'] if material == name]
        if not quads:
            continue
        textured = any(uvs is not None for _, uvs in quads)
        if made_of['maps'] and not all(uvs is not None for _, uvs in quads):
            raise ValueError(f'material {name!r} has maps, so each of its quads takes UVs')
        mesh = bpy.data.meshes.new(name)
        vertices = [tuple(corner) for corners, _ in quads for corner in corners]
        faces = []
        for i in range(len(quads)):
            first = 4 * i
            faces.append((first, first + 1, first + 2))
            faces.append((first, first + 2, first + 3))
        mesh.from_pydata(vertices, [], faces)
        for polygon in mesh.polygons:
            polygon.use_smooth = False
        if textured:
            # glTF's V runs down an image, Blender's up it.
            uvs = [(u, 1.0 - v) for _, quad_uvs in quads for u, v in quad_uvs or [(0.0, 0.0)] * 4]
            layer = mesh.uv_layers.new(name=UV_MAP)
            for loop in mesh.loops:
                layer.data[loop.index].uv = uvs[loop.vertex_index]
        mesh.materials.append(material(name))
        mesh.update()
        placed(name, mesh)
    for number, sphere in enumerate(read['spheres']):
        corners, normals, triangles = sphere_of(sphere)
        name = f"{sphere['material']} sphere {number}"
        mesh = bpy.data.meshes.new(name)
        mesh.from_pydata(corners, [], [[index for index, _ in triangle] for triangle in triangles])
        for polygon in mesh.polygons:
            polygon.use_smooth = True
        layer = mesh.uv_layers.new(name=UV_MAP)
        for polygon, triangle in zip(mesh.polygons, triangles):
            for loop, (_, (u, v)) in zip(polygon.loop_indices, triangle):
                # glTF's V runs down an image, Blender's up it.
                layer.data[loop].uv = (u, 1.0 - v)
        mesh.normals_split_custom_set_from_vertices(normals)
        mesh.materials.append(material(sphere['material']))
        mesh.update()
        placed(name, mesh)
    if 'fog' in read:
        placed('fog', fog_of(read['fog']))
        for made in materials.values():
            made.cycles.emission_sampling = 'NONE'

    def shining(way):
        """A turn that points a light's -Z, the way it shines, along `way` of the file's world."""
        return (UP.to_3x3() @ way).normalized().to_track_quat('-Z', 'Y').to_matrix().to_4x4()

    for given in read['lights']:
        kind, where, color, size = (given[key] for key in ('kind', 'at', 'color', 'size'))
        strongest = max(color)
        if strongest <= 0.0:
            continue
        light = bpy.data.lights.new(kind.lower(), kind)
        light.color = [channel / strongest for channel in color]
        held = bpy.data.objects.new(kind.lower(), light)
        if kind in ('POINT', 'SPOT'):
            # A point's or a spot's power is a point's flux: each steradian gets a 4π-th of it.
            light.energy = 4.0 * math.pi * strongest
            light.shadow_soft_size = size
            light.cycles.use_multiple_importance_sampling = 'fog' not in read
            # A sphere, where soft falloff would be a disk facing what it lights.
            light.use_soft_falloff = False
            held.matrix_world = UP @ Matrix.Translation(where)
            if kind == 'SPOT':
                light.spot_size = 2.0 * math.radians(given['cone'])
                light.spot_blend = 0.0
                held.matrix_world = Matrix.Translation(UP @ where) @ shining(given['way'])
        else:
            # A sun's strength is what it gives a surface facing it. It shines down its -Z.
            light.energy = strongest
            light.angle = math.radians(size)
            held.matrix_world = shining(where)
        scene.collection.objects.link(held)
    eye, toward, fov = read['camera']
    camera = bpy.data.cameras.new('camera')
    camera.sensor_fit = 'VERTICAL'
    camera.angle_y = math.radians(fov)
    # Fog fills the way to the eye, so what's cut off before it would go unfogged.
    camera.clip_start = 0.00001 if 'fog' in read else 0.001
    camera.clip_end = 1000.0
    forward = (toward - eye).normalized()
    right = forward.cross(Vector((0.0, 1.0, 0.0))).normalized()
    up = right.cross(forward)
    # Blender's cameras look down their -Z, their +Y up.
    turn = Matrix((right, up, -forward)).transposed().to_4x4()
    seeing = bpy.data.objects.new('camera', camera)
    seeing.matrix_world = UP @ Matrix.Translation(eye) @ turn
    scene.collection.objects.link(seeing)
    scene.camera = seeing
    if 'sky' in read:
        scene.world = world_of(read['sky'])
    else:
        world = bpy.data.worlds.new('black')
        if hasattr(world, 'use_nodes'):
            world.use_nodes = True
        background = next(node for node in world.node_tree.nodes if node.type == 'BACKGROUND')
        background.inputs['Color'].default_value = (0.0, 0.0, 0.0, 1.0)
        background.inputs['Strength'].default_value = 0.0
        scene.world = world

    render = scene.render
    render.engine = 'CYCLES'
    render.resolution_x, render.resolution_y = read['size']
    render.resolution_percentage = 100
    render.pixel_aspect_x = render.pixel_aspect_y = 1.0
    render.film_transparent = False
    render.use_persistent_data = True
    if hasattr(render, 'use_texture_cache'):
        # The cache samples mipmaps by ray differentials. Without it, each image at its full size.
        render.use_texture_cache = False
    render.image_settings.file_format = 'OPEN_EXR'
    render.image_settings.color_depth = '32'
    render.image_settings.exr_codec = 'NONE'
    scene.view_settings.view_transform = 'Standard'
    scene.view_settings.look = 'None'
    scene.view_settings.exposure = 0.0
    scene.view_settings.gamma = 1.0
    cycles = scene.cycles
    cycles.max_bounces = bounces
    cycles.diffuse_bounces = bounces
    cycles.glossy_bounces = bounces
    cycles.transmission_bounces = bounces
    cycles.volume_bounces = bounces
    cycles.transparent_max_bounces = 64
    cycles.sample_clamp_direct = 0.0
    cycles.sample_clamp_indirect = 0.0
    cycles.blur_glossy = 0.0
    cycles.light_sampling_threshold = 0.0
    cycles.caustics_reflective = True
    cycles.caustics_refractive = True
    cycles.use_adaptive_sampling = False
    cycles.use_denoising = False
    cycles.use_guiding = False
    if point:
        # Cycles' box filter is a pixel wide whatever its width, so a Gaussian of the least width
        # Blender takes, its samples within 0.015 pixels of the middle.
        cycles.pixel_filter_type = 'GAUSSIAN'
        cycles.filter_width = 0.01
    else:
        cycles.pixel_filter_type = 'BOX'
        cycles.filter_width = 1.0
    cycles.film_exposure = 1.0
    cycles.use_animated_seed = False
    cycles.auto_scrambling_distance = False
    cycles.scrambling_distance = 1.0
    scene.view_layers[0].cycles.denoising_store_passes = False
    return scene


def use_gpu(scene):
    """Renders `scene` on the first GPU backend Cycles finds, else on the CPU.

    Returns the selected device's name.
    """
    preferences = bpy.context.preferences.addons['cycles'].preferences
    refresh = getattr(preferences, 'refresh_devices', None) or preferences.get_devices
    for kind in ('METAL', 'OPTIX', 'CUDA', 'HIP', 'ONEAPI'):
        try:
            preferences.compute_device_type = kind
        except TypeError:
            continue
        refresh()
        found = [device for device in preferences.devices if device.type == kind]
        if found:
            for device in preferences.devices:
                device.use = device.type == kind
            scene.cycles.device = 'GPU'
            return found[0].name
    preferences.compute_device_type = 'NONE'
    for device in preferences.devices:
        device.use = False
    scene.cycles.device = 'CPU'
    return 'CPU'


def write_pfm(path, pixels):
    """Writes `pixels`, rows of RGB from the bottom, as a PFM."""
    height, width, _ = pixels.shape
    with open(path, 'wb') as file:
        file.write(f'PF\n{width} {height}\n-1.0\n'.encode('ascii'))
        file.write(np.ascontiguousarray(pixels, dtype='<f4').tobytes())


def main(args):
    read = read_scene(args['scene'])
    batches = int(args.get('batches', 16))
    samples = int(args.get('samples', 16384))
    if batches < 1:
        raise ValueError(f'batches must be at least 1, got {batches}')
    if samples < 1:
        raise ValueError(f'samples must be at least 1, got {samples}')
    shadows = bool(args.get('shadows', True))
    filtered = args.get('filter', 'box')
    if filtered not in ('box', 'point'):
        raise ValueError(f'no filter {filtered!r}: box or point')
    scene = build(read, int(args['bounces']), shadows, filtered == 'point')
    device = use_gpu(scene)
    scene.cycles.samples = samples
    width, height = read['size']
    total = np.zeros((height, width, 3))
    squares = np.zeros((height, width, 3))
    seconds = []
    with tempfile.TemporaryDirectory(prefix='cycles_reference_') as folder:
        for batch in range(batches):
            scene.cycles.seed = batch
            exr_path = os.path.join(folder, f'batch_{batch}.exr')
            scene.render.filepath = exr_path
            started = time.monotonic()
            try:
                bpy.ops.render.render(write_still=True, scene=scene.name)
                seconds.append(round(time.monotonic() - started, 2))
                image = bpy.data.images.load(exr_path, check_existing=False)
                try:
                    pixels = np.empty(width * height * 4, dtype=np.float32)
                    image.pixels.foreach_get(pixels)
                finally:
                    bpy.data.images.remove(image)
            finally:
                if os.path.exists(exr_path):
                    os.remove(exr_path)
            light = pixels.reshape(height, width, 4)[:, :, :3].astype(np.float64)
            total += light
            squares += light * light
    mean = total / batches
    if batches > 1:
        spread = np.maximum(squares - batches * mean * mean, 0.0) / (batches - 1)
        error = np.sqrt(spread / batches)
    else:
        error = np.zeros_like(mean)
    out = args['out']
    write_pfm(out + '.pfm', mean)
    write_pfm(out + '_error.pfm', error)
    space = getattr(bpy.data, 'colorspace', None)
    return {
        'blender': bpy.app.version_string,
        'device': device,
        'working_space': getattr(space, 'working_space', None),
        'paths': batches * samples,
        'shadows': shadows,
        'filter': filtered,
        'seconds': seconds,
        'mean': [round(float(channel), 6) for channel in mean.mean(axis=(0, 1))],
        'largest_error': round(float(error.max()), 6),
    }


if __name__ == '__main__':
    # Blender leaves what follows `--` to the script.
    given = sys.argv[sys.argv.index('--') + 1:] if '--' in sys.argv else []
    if len(given) != 1:
        raise SystemExit('takes one JSON object after `--`, as its docstring shows')
    print(json.dumps(main(json.loads(given[0]))))
