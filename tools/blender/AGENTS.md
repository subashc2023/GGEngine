# tools/blender

Python that runs inside Blender, for `gg art` ([ARCHITECTURE.md's Art](../../ARCHITECTURE.md#art)).
It's GPL-3.0-or-later ([LICENSE](LICENSE)), as Blender treats code using its Python API; every file
opens with that SPDX line. Nothing else in the repository imports it, and no crate holds it.

- [serve.py](serve.py): a worker's server, its protocol in its docstring.
- [gg_blender](gg_blender/__init__.py): the library a worker's code reaches as `gg`, its conventions
  in its docstring.
- [cycles_reference.py](cycles_reference.py): renders a scene file with Cycles as a plain path
  tracer, the references gg-renderer's GPU tests hold paths traced to.

## Working here

- Try code on a worker: `gg art run FILE.py`, or `--code`. A worker reads `gg_blender` anew when
  one of its files changes, so an edit shows on the next run without a restart.
- The tests are Rust and skip without Blender. [tools/art/tests](../art/tests) drive real workers:
  `cargo test -p gg-art`. [tools/cook/tests/kinds.rs](../cook/tests/kinds.rs) bakes the terrain's
  kinds in the engine and checks their seams: `cargo test -p cook --test kinds`.
- Blender's own Python and numpy are all there is: no packages to install.
- Never drive the user's open Blender. Workers start from factory settings and an empty file.

## Blender's traps

Each of these failed silently once.

- **Names are global per kind.** A taken name gets `.001`. Keep references to what you make; never
  look data up by a name you assume.
- **A view layer lags.** After linking an object, or reading a file in the background, its
  `objects` stay stale until `view_layer.update()`.
- **`view_layers[0].update()` makes that depsgraph active for good**, after which evaluating writes
  animated values back to the originals. To read another frame, `frame_set` a scene never updated.
- **`mode_set` on an object in a scene that isn't active crashes Blender.** Edit meshes through
  `gg.edit`'s bmesh instead.
- **Geometry nodes' inputs:** `modifier["Socket_2"]` raises TypeError in Blender 5, and identifiers
  move as a group's inputs change. Set them by name with `gg.gn`.
- **Multi-type nodes' socket indices change between versions:** pick sockets by name and type.
- **`Mesh.materials.clear()` zeroes every face's `material_index`.**
- **`rotation_euler` is ignored** when `rotation_mode` is a quaternion.
- **`transform_apply` applies location, rotation and scale** unless told otherwise.
- **Blender 5 has no `Action.fcurves`:** actions are slotted.
- **`normals_split_custom_set` stores normals as 16-bit angles**, up to 0.01 off. A FLOAT_VECTOR
  corner attribute named `custom_normal` is exact.
- **Selected-to-active bakes sample once a texel:** supersample them.
- **A pose bone's rotation, location and scale are along its own axes**, which its direction and roll
  set. `gg.pose` takes the model's axes and turns them to the bone's.
- **An action's `frame_range` that ends between frames is cut to a whole one**, so a loop ends short of
  its first pose. `gg.clip` rounds its length.
- **Cycles on Metal bakes a few texels differently each run**, so every rebuild rewrote every
  model. `gg.bake` bakes on the CPU, the same to the bit each run.
- **Faces inside or flush against other geometry bake black occlusion** on the CPU, and their
  texels bleed into faces beside them. Merge overlapping boxes into one surface before baking, as
  the kit's `_merge` does.
- **`bmesh.ops.dissolve_limit` below about 0.01 radians merges nothing**, even faces exactly flat.
- **A set of BMesh elements iterates by memory address**, which differs from run to run. bmesh
  ops whose result depends on their inputs' order get them in the mesh's order, by
  `dict.fromkeys`.
- **Smart UV Project's `island_margin` is a share of the map.** Islands under 2 texels apart bleed
  into each other through bilinear sampling, so `gg.unwrap` takes the size the map is baked at.
- **Data maps** render through the Raw view with dither off. The Vector Transform node's camera
  space has +Z into the picture.

## glTF export

- glTF's occlusion goes through a node group named `glTF Material Output`. The importer reuses any
  group of that name, so it carries the importer's every socket ([bake.py](gg_blender/bake.py)).
- The exporter merges an occlusion image the size of a roughness and metallic image into one ORM.
- It writes V as 1 − v, so a UV map that carries data stores 1 − value.
- It can't give n-gons tangents: triangulate first.
- MikkTSpace gives (0, 0, 0) tangents on triangles with no UV area, which glTF forbids.
- glTF's `doubleSided` flips back faces' normals: a card seen from both sides is two quads.
