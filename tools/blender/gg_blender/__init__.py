# SPDX-License-Identifier: GPL-3.0-or-later
"""The library a worker's code reaches as `gg`: models made, baked and exported for GGEngine.

Conventions every function keeps:

- Units are metres, Blender's ground is XY with +Z up, and a model's front faces -Y, which glTF's
  export turns to +Z.
- A model's pivot is the centre of its base, at the origin.
- Functions make their own data under the names they're given and return it. Never look data up
  by an assumed name: Blender gives a taken name `.001` silently.
- Nothing here touches a file the user has open. Workers start from an empty file.

What's here, by module:

- `scene`: the file, Cycles, bmesh edits (`edit`), geometry nodes' inputs (`gn`), UVs (`unwrap`).
- `bake` and `export`: materials baked to images (`bake`, `finish`), and GLBs (`export_glb`,
  `export_set` for a set's pieces).
- `field` and `materials`: noise that repeats every tile, and terrain's procedural materials.
- `ground`: a ground's tile (`tile`) and its 16 dual-grid pieces (`dual`).
- `kit`: a cliff's 16 dual-grid pieces (`cliffs`), a ramp (`ramp`) and copies turned
  (`turned`), walls' and decks' 16 pieces that join by sides (`walls`, `deck`, with its rails'
  fronts), a clear piece (`blank`).
- `props`: rocks, trees and grass tufts (`rock`, `tree`, `grass`).
- `shape`: organic models: shapes that blend (`capsule`, `ellipsoid`, `lathe`, `tube`...), made
  meshes (`solid`) in painted colors (`Paint`, `surface`), with grass and leaves (`blades`, `leaves`).
- `rig`: bones (`rig`), what they move (`bind`), and clips of their poses (`clip`, `pose`).
- `ledge`: a side view's ground, its 16 dual-grid pieces (`ledges`).

The terrain's kinds are checked against the engine's baker by tools/cook's tests/kinds.rs.
"""

from . import field, materials
from .scene import cycles, edit, empty, gn, unwrap
from .bake import bake, finish
from .export import export_glb, export_set
from .ground import dual, plane, tile
from .kit import blank, cliffs, deck, ramp, turned, walls
from .ledge import ledges
from .props import grass, rock, tree
from .rig import bind, clip, pose, rig
from .shape import (
    Paint,
    Shape,
    blades,
    box,
    capsule,
    color,
    ellipsoid,
    lathe,
    leaves,
    mesh,
    noise,
    solid,
    sphere,
    surface,
    torus,
    tube,
)

__all__ = [
    "Paint",
    "Shape",
    "bake",
    "bind",
    "blades",
    "blank",
    "box",
    "capsule",
    "cliffs",
    "clip",
    "color",
    "cycles",
    "deck",
    "dual",
    "edit",
    "ellipsoid",
    "empty",
    "export_glb",
    "export_set",
    "field",
    "finish",
    "gn",
    "grass",
    "lathe",
    "leaves",
    "ledges",
    "materials",
    "mesh",
    "noise",
    "plane",
    "pose",
    "ramp",
    "rig",
    "rock",
    "solid",
    "sphere",
    "surface",
    "tile",
    "torus",
    "tree",
    "tube",
    "turned",
    "unwrap",
    "walls",
]
