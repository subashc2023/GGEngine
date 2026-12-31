---
name: gg-live
description: How edits reach a GGEngine game as it runs under `gg run`, and how to drive it. Read before running a game, editing a running game's code, scenes, scripts or UIs, or using the gg MCP tools or `gg` commands on it.
---

# Working on a running game

Run the game under `gg run`, in the background (`cargo gg run` in the engine's workspace). It
serves the tool API and applies each edit as it's saved:

| Edit | What happens |
|---|---|
| Regular function bodies, functions added, removed or re-signed, `use`s and constants only bodies use | Patched in |
| Types, fields, components, modules, startup code, saved callbacks, trait dispatch or possible changes to closure, future or `impl Trait` layouts | Restarted in place from a snapshot if the app names its function (`App::hot`), in the editor too |
| Code only `main` reaches, or anything outside the game's crate | Rebuilt and restarted from a snapshot, as after a crash or a hang |
| Code only a layer's `attach` or `try_attach` reaches | Shows after `gg rebuild --fresh`, which starts the game afresh: `attach` builds the world, and restarts skip it |

A restart from a snapshot keeps the world's edits. Local restarts also keep each author's undo
and redo, deletions too (`gg help undo`). Layer fields start over. A failed final save
leaves the game running. Fix the write error and ask for `gg rebuild` again.

For an edit across several files, run `gg hold` before the first save and `gg release` after the
last. `gg run` then builds once for them all, and a half-done edit never restarts the game.

After each save, `gg wait` waits for the edit to apply. Read its `reloads` and `warnings` for build
or script errors. After a crash or hang, compare `edits_at_risk` with the `pid` and `edit` of your
`set` and `apply` answers. Check the world before retrying. The log can miss edits.

## Repeating a check

In a game, `gg scenario` lists its checks. `gg scenario NAME` runs one. See `gg help scenario`
to keep a small case in `scenarios/NAME.json`. A case that steps or presses needs its own fresh,
paused play. It leaves the game where it stopped. Inspect the game after an unanswered input.

To check one condition, use a scoped wait. These leave ordinary `gg wait` results unread.

| What to verify | Command |
|---|---|
| A rendered frame for an edit and the current viewport | `gg wait --revision REV` |
| The published outputs of a recipe after saving a source | `gg wait --recipe NAME` |
| The game also accepted one output's PNG or JPEG bytes | `gg wait --recipe NAME --loaded PATH` |
| Two connected peers agree on the next 30 settled world hashes | `gg wait --peer-ticks 30` |

Only `state: ready` verifies every step. Read `first` for a difference, a superseding change or
missing evidence. A loaded texture can still be waiting for its first draw. On an ordinary wait,
`logs_incomplete` or `warnings_incomplete` means the event history has gaps.

## UI files

- gg-ui's root doc, `crates/gg-ui/src/lib.rs` in the engine, is the reference of `.ui` and `.theme`
  files.
- `gg ui check` reads every UI file and theme of the game without running it. It prints each fault
  with its place and what to write instead. Run it after writing a file that no running game has
  loaded.
- A running game takes each save and keeps the UI's state. `gg wait` answers what's wrong with one it
  can't take.
- `gg ui` shows each UI's data and nodes: where a node is, what it says and which states hold of it.
- `gg press NODE` works a button or a widget by name, `row:vsync` in a list, and answers what the
  game heard. `gg input` types into a text field and moves the focus.
- A file draws from the defaults of its `data` wherever code sets nothing. So change a default to see
  a state without playing to it.

## The world as edited, and the copy that plays

The game plays a copy of the world as edited.

- `gg set`, `gg apply`, the game's own Inspector and scene files' saves change both the copy and
  the world as edited.
- `gg scene save` writes those edits, not what play did.
- `gg stop` then `gg play` starts play over from the world as edited.
- Edits follow the game to the scene it plays. After it changes from the open scene, they're kept as
  the new scene's unsaved edits, which `kept_in` in the answer names and `also_unsaved` in
  `gg status` lists.
  - `gg scene save` writes every scene with unsaved edits.
  - After `gg stop`, `gg scene open` of that scene shows them, and there `gg undo` steps them.
- `--play` on `gg set` or `gg apply` changes only the copy. Use it for a test's setup, such as a
  health of 0 to see an end screen.

### Editing alongside another author

1. Read `gg get --context ENTITY Component.field` for the ID, value and `observation` together.
   `gg explain` and `gg status` give the same context. A scene reload with a `reload.error`
   leaves the last good scene in use.
2. In a local game, try `gg set` or `gg apply` with `--preview --if-revision REV` using
   `observation.revision`. Check the worlds and fields in `change`. A preview uses loaded assets
   and reserves no IDs.
3. Repeat without `--preview`. On `api.stale_revision`, read again and reconsider the edit.
   Ticks can change a field at the same revision, so use `--expect` too for such a field.

Before judging the picture, compare `revision`, `ticks` and `viewport` in `observation.frame`
with those in `observation`. The last frame can still show the previous camera or edit.
See `gg help status` for what the frame tells you.

### Testing a change in local play

1. Use `gg explain ENTITY Component.field` to find its ID, live and authored values, default
   and scene line where available. Keep the ID to target that entity through a rename.
2. In a disposable run, pause and measure a baseline. Use `gg input --hold N --observe ENTITY
   --fields FIELDS EVENTS` or `gg step N --observe ENTITY --fields FIELDS`. See `gg help input`
   for a jump that stops at landing. Check `reason` before treating the last tick as a landing.
3. Start the same play again with `gg stop` and `gg play`. Try `gg set --play ID Component.field
   NEW --expect OLD` and repeat the measurement from the same starting tick.
4. To keep the trial, use `gg set ID Component.field NEW --expect NEW --expect-authored OLD`.
   On `api.stale_value`, read again. Check for `not_kept` before saving. Verify the saved value
   with `explain` after reopening the scene.

## Calling `gg`

- Give each agent its own name. Set `GG_AGENT` for its shell or use `gg --agent terrain wait`
  and the same name on its other calls. Plain CLI calls share `gg`. An MCP session gets its own
  name unless given one. Reuse its name in the shell to share undo, retries and `wait` results.
- While the game runs, call `target/debug/gg`, which `cargo gg run` built, or the installed `gg`.
  `cargo gg` would wait on the build's lock while `gg run` rebuilds the game or checks its tests,
  so keep `cargo gg` for what starts things.
- `gg help <command>` says what a command answers, field by field, and its failures' codes. The gg
  MCP tools' `help` tool answers the same.
- `gg mcp` serves the tool API's commands over MCP (including `system`, `sessions`, `art` and
  `help`). Commands that start or manage builds or bypass MCP's bounds need a shell: `setup`,
  `run`, `check`, `ship`, `fetch`, `gates`, `new`, `quit` and `call` (plus `logs --follow`, and
  custom file paths on `capture` and `snapshot`). The project registers the server with
  Claude Code, Pi, Codex and Antigravity. If the server is unavailable, run the commands in a shell.
- Start `gg mcp --profile inspector` for `read,view`, or `--profile playtester` to add `play,input`.
  Both can change view settings. The default `developer` has every capability. See `gg help mcp`
  for the sandbox a restricted client needs.
- With `--grant`, a connection is kept to the listed capabilities (else `api.ungranted`): `system`
  needs `read`, an `input` with an aim or a `Point` action needs `view` too, sound analysis
  commands (`spectrogram`, `fit_sound`, `refine_sound`) need `read` and `files`, and `gg mcp --grant`
  refuses `art`.
- Captures are images, which fill an agent's context: to look at many, hand them to a subagent
  that reports what it saw.

Debugging and measuring a game: the gg-debug skill. Its sounds: gg-sound. Its art: gg-art, gg-model
for models and gg-pixel for pixel art.
