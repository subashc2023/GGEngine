# GGEngine Atlas

The atlas maps the workspace from Cargo dependencies down to individual calls.

From a full clone, run with Git and Python 3.11 or newer. Put Repograph on the path to include
functions and source.

```sh
python3 tools/atlas/build.py
```

Open `target/atlas/index.html` in a browser. It works offline. The HTML and optional JSON contain
committed source when Repograph runs. Use `--no-code` to leave out source and function links.

## Explore

- **Architecture** groups related packages. Arrows point to dependencies. Choose **Direct neighbors**
  to see dependencies and dependents by name.
- **Zoom** over a package with the wheel or double-click it. Choose a module, file and function.
  Use the breadcrumbs or zoom out to return. The filter narrows the current level.
- **Calls** run from left to right. Follow a caller or callee across crates. Backspace retraces calls.
  Select a line number in Details to read the call in context. The center node opens the definition.
- **Search** with `/` for a package, file, commit, function or `path:line`. Try `Stack::roll_back`
  and follow `World::rewind` from the engine into the world.
- **Files** sizes areas by source lines or tracked files. Select a file to see its history.
- **History** steps through commits and milestones. Pick **Compare from here** and move the slider
  to see net changes since that revision.
- **Walkthroughs** follow data and control at the revision in [guide.json](guide.json).

## Revisions and exports

Each build indexes calls at its final revision. Scrubbing to older commits shows their packages,
modules and files. To inspect calls at an earlier revision, build a second page.

```sh
python3 tools/atlas/build.py --at 5ee3211 -o target/atlas/before.html
```

Use `--json PATH` to export the data. With Node.js, `--svg PATH` saves the final package diagram.
The download button saves the key links at the selected commit.

## Data

[build.py](build.py) reads committed Git objects. A step is one first-parent commit. A merge includes
changes since its first parent. Dates use the committer’s time zone. Moves transfer lines between paths.
Source lines count Rust, Luau and Slang outside vendor directories.

Each non-vendored package manifest below the root defines a package. The map combines optional,
build, test and target-specific dependencies by package pair. See [Architecture](../../ARCHITECTURE.md#crates)
for the layering rules.

The zoom view groups code by source path. It joins a Rust module file with its same-named
directory and keeps inline modules in their file. Tile area uses the square root of line count
with a minimum for small targets. Hover a tile to highlight direct calls between visible siblings.

[repograph_data.py](repograph_data.py) runs Repograph against a temporary tree of committed files.
It reads the index layout used by Repograph 0.1 and checks its counts against the CLI.
A format change may require updating this reader. Links include resolved direct references between
functions and tests. Guesses, dynamic dispatch, generated code and external callers can leave gaps.

The JSON indexes paths and dependency graphs by number. Each commit updates files with pairs of
path index and absolute line count. A null count removes a path. Zero keeps it.

| Code table | Contents |
|---|---|
| `functions` | Path index, first and last line, name, owner, test flag and unresolved reference count |
| `edges` | Caller and callee indices into `functions`, then the call-site line |
| `sources` | UTF-8 files compressed with zlib and encoded as base64, keyed by path index |
| `gaps` | Coverage warnings from Repograph |
