# gg's executable stays free while gg runs

Status: approved with the picks below (2026-12-19), implemented without `own_exe` (see
Interfaces).

## Goal

On Windows, cargo can rebuild gg while `gg mcp` or `gg run` runs from `target\debug\gg.exe`.
Today `cargo gg`, the editor's `gg run` and `cargo build -p gg` fail there with "failed to remove
file `target\debug\gg.exe` … Access is denied. (os error 5)". Seen 2026-11-10, 12-10 and 12-19.

## What happens now

- `.mcp.json` and `.pi/mcp.json` start `target/debug/gg mcp`, so each agent session in the
  workspace holds the exe for its whole life. On 2026-12-19 three sessions held it.
- A live `cargo gg run`, or the editor's `gg run --embedded`, holds it the same way.
- Windows refuses to delete or replace a running exe, but lets it be renamed.
- After every build, fresh or not, cargo hard-links `deps\gg.exe` to `gg.exe`. It removes the old
  `gg.exe` first unless both are already the same file (cargo's `hardlink_or_copy`). rustc relinks
  `deps\gg.exe` fine: the removal is what fails.
- Code to reuse:
  - `gg gates` moves its own exe aside while it builds (`step_aside_in`, gates.rs).
  - `gg run` runs games from copies (`running_copy`) and sweeps dead runs' copies
    (`remove_leftovers`), in run.rs.
- Windows reports a renamed exe by its old path. So after a move, `current_exe()` names the copy,
  not the running file. Checked on the three MCP servers after renaming their exe.

Probe (a scratch script, 2026-12-19):
1. With `gg mcp` running, touch tools/gg/src/main.rs and run `cargo build -p gg`: os error 5,
   exit 101.
2. Copy gg.exe, rename the running one to `gg-running-<pid>.exe`, and put the copy at gg.exe.
3. Touch main.rs again and rebuild: exit 0. Cargo re-linked gg.exe to `deps\gg.exe`.
4. The held process ran on and exited 0. Its moved file could then be deleted.

## Options

1. **Pick: gg moves itself aside when a long-lived command starts.** Fixes every rebuilder
   (cargo, the editor, `cargo gg`) at the one holder. It costs about 15 ms and 13 MB of disk per
   process.
2. The editor moves a held gg.exe aside before it builds. Rejected: `cargo gg` and `cargo build`
   in a terminal would still fail, because the alias is plain cargo.
3. `.mcp.json` starts gg through a launcher or `cargo gg mcp`. Rejected: a launcher is another exe
   that holds itself. `cargo run` runs the same file, and waits on the build lock while a game
   builds (README).
4. `.mcp.json` runs the installed `gg`. Rejected: it drifts from the workspace's games' protocol,
   and `cargo install` hits the same lock.

## Open questions (my pick first)

1. **Which commands: `mcp` and `run`.** They outlive a call, and both were seen holding the exe.
   Others:
   - add `wait`, `rebuild`, `hold` and `art`, which last up to 50 s by default (`art` minutes);
   - every command, at 15 ms and a 13 MB file per call in flight.
2. **Gates stays as it is.** Moving it onto the new helper would delete its `Aside` and that test,
   about 60 lines, and change how gates behaves. A separate change if wanted.
3. **A failed move warns `gg.aside`**, with that code's doc widened, rather than a new code.

## Interfaces

In tools/gg/src/run.rs, beside `running_copy`:

```rust
/// On Windows, moves the executable this process runs from to `gg-running-<pid>.exe` beside it,
/// and puts a copy at its path, so cargo can rebuild gg meanwhile.
///
/// Does nothing on other systems, or outside a cargo profile, as for an installed gg. First
/// removes what other processes moved aside and no longer run. If the move fails, warns
/// `gg.aside` and runs on from the path.
pub(crate) fn move_aside();

/// [`move_aside`]'s work for `exe` and `pid`. Moves nothing outside a cargo profile.
fn move_aside_in(exe: &Path, pid: u32) -> io::Result<()>;
```

- The order: copy exe to `gg-copying-<pid>.exe`, rename exe to `gg-running-<pid>.exe`, hard-link
  the copy to exe, remove the copy. The exe's path is empty only between the rename and the link.
  If the link fails, the running file moves back.
- A hard link puts the copy in place because Windows' rename replaces. A rename could put back an
  older gg over one cargo had just linked.
- `run::run` and `mcp::serve` call `move_aside` first.
- `game::own_target` becomes `pub(crate)`, for the profile check.
- Dropped while implementing: `own_exe`, for hotpatch's two `current_exe()` calls. gg links its own
  patches only on macOS (`dx::own_patches`), where nothing moves. On Windows dx links them.

## Tests

- **Unit**, in run.rs, sized like gates' `step_aside_moves_a_target_binary_only_…`. In a temp
  `target/debug` with a `deps` folder, after `move_aside_in(gg.exe, 42)`:
  - `gg.exe` and `gg-running-42.exe` both hold the old bytes;
  - writing `gg.exe` leaves `gg-running-42.exe` unchanged, so they're separate files;
  - a dead `gg-running-7.exe` is gone, and no `gg-copying` file is left;
  - outside a profile, nothing moves.
  
  Watched failing against a stub that moves nothing.
- **End to end**, as a scratch script, not kept: it builds gg, which would wait on the target lock
  inside `cargo test`.
  - Hold the new `gg mcp`, touch main.rs, and check `cargo build -p gg` exits 0.
  - The held server still answers `initialize` and `tools/list`.
  - A second `gg mcp`, started after the first quits, removes the first's moved file.
- **`gg run`**: run sandbox under the new gg, check its gg moved aside, rebuild gg while it runs,
  and check an edit to sandbox's code still patches in.
- `cargo gg gates`.

## Steps

1. One commit: `move_aside` and `own_exe`, the three call sites, the unit test, `gg.aside`'s doc,
   and a line in ARCHITECTURE.md's Clients. No structural part is worth its own commit.
2. After it lands: update my memory note on the lock.

## Risks and rollback

- Each gg process leaves a 13 MB `gg-running-<pid>.exe` until a later `gg mcp` or `gg run`
  sweeps it, or `cargo clean`.
- A crash between the copy and the link leaves a `gg-copying-<pid>.exe` that nothing sweeps. The
  window is a few milliseconds.
- When two gg processes start at once, the second may move the first's copy instead of its own
  file. gg.exe ends free either way, and the sweep removes the extra file.
- Sessions open before the change keep holding gg.exe until they restart.
- Rollback: revert the commit.

## Observable changes

- On Windows, `target\debug\gg-running-<pid>.exe` sits beside gg.exe while `gg mcp` or `gg run`
  lives. A failed move prints a `gg.aside` warning on stderr.
- No new dependency, flag, setting or schema.
