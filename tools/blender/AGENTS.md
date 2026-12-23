# tools/blender

One script that runs inside Blender. [cycles_reference.py](cycles_reference.py) renders a scene file
with Cycles as a plain path tracer: the references that gg-renderer's GPU tests hold paths traced to.
[gg-renderer's AGENTS.md](../../crates/gg-renderer/AGENTS.md) says when to run it, and its docstring how.

- Nothing else in the engine runs Blender. Games' models and sprites are text
  ([ARCHITECTURE.md's Art](../../ARCHITECTURE.md#art)).
- It's GPL-3.0-or-later ([LICENSE](LICENSE)), as Blender treats code using its Python API, and says so
  in its SPDX line. The engine never links it or Blender, so the rest stays MIT OR Apache-2.0.
- Run it with `--background --factory-startup`, which reads none of the user's settings. Never drive
  the user's open Blender.
- Blender's own Python and numpy are all there is: no packages to install.

## Blender's traps

Each of these failed silently once.

- **Names are global per kind.** A taken name gets `.001`. Keep references to what you make; never
  look data up by a name you assume.
- **Multi-type nodes' socket indices change between versions:** pick sockets by name and type.
- **`normals_split_custom_set` stores normals as 16-bit angles**, up to 0.01 off. A FLOAT_VECTOR
  corner attribute named `custom_normal` is exact.
- **Renders on Metal differ by about a millionth from run to run**, so compare references by their
  values, not their bytes.
