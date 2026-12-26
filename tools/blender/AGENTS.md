# tools/blender

Two scripts that run inside Blender, and render with Cycles as a plain path tracer.
[cycles_reference.py](cycles_reference.py) renders a scene file: the references that gg-renderer's GPU
tests hold paths traced to. [cycles_view.py](cycles_view.py) renders a view of the render lab from the
game's own files: the still that `gg render-lab` holds its traced light to.
[gg-renderer's AGENTS.md](../../crates/gg-renderer/AGENTS.md) says when to run each, and their
docstrings how.

- Nothing else in the engine runs Blender. Games' models and sprites are text
  ([ARCHITECTURE.md's Art](../../ARCHITECTURE.md#art)).
- They're GPL-3.0-or-later ([LICENSE](LICENSE)), as Blender treats code using its Python API, and say so
  in their SPDX lines. The engine never links them or Blender, so the rest stays MIT OR Apache-2.0.
- Run them with `--background --factory-startup`, which reads none of the user's settings. Never drive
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
- **The glTF importer gives Volume Absorption the attenuation color itself**, where glTF has light fall
  to it over a distance: `cycles_view.py` sets each channel's ln(1 / color) / distance.
- **A lamp's Normal is of the point drawn on it**, not the way to what it lights, which is Geometry's
  Incoming.
- **In a volume, Cycles 5.3 loses up to 5% of the light it finds both by next-event estimation and by
  hitting it.** `cycles_reference.py` has it find each light one way in fog.
