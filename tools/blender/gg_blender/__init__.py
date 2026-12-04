# SPDX-License-Identifier: GPL-3.0-or-later
"""The library a worker's code reaches as `gg`: models made, baked and exported for GGEngine.

Conventions every function keeps:

- Units are metres, Blender's ground is XY with +Z up, and a model's front faces -Y, which glTF's
  export turns to +Z.
- A model's pivot is the centre of its base, at the origin.
- Functions make their own data under the names they're given and return it. Never look data up
  by an assumed name: Blender gives a taken name `.001` silently.
- Nothing here touches a file the user has open. Workers start from an empty file.
"""

from .scene import cycles, edit, empty, gn, unwrap
from .bake import bake
from .export import export_glb

__all__ = ["bake", "cycles", "edit", "empty", "export_glb", "gn", "unwrap"]
