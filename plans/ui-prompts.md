# UI Input Prompts and Affordance Checks

Status: completed (2026-12-19).

## Goal

Prevent interactive `.ui` screens (menus, dialogue choices, card hands, shops, modal traps) from
missing keyboard/gamepad navigation and confirmation instructions, and keep the prompts shown
accurate to the controls the UI actually accepts.

## What happens now

1. **Input handling and prompts are completely decoupled in `gg-ui`.**
   - Adding focusable controls (`button`, `toggle`, `slider`, `stepper`, `dropdown`, `field`) or a
     `Menu` / `focus: group trap` automatically wires up keyboard and gamepad focus movement and
     confirmation (`crates/gg-engine/src/game_ui/events.rs`), while rendering zero prompts unless
     the author manually adds `Prompt` or `Footer` nodes for every interactive state.
   - `games/showcase/ui/dialogue.ui` omitted both `move` and `confirm` prompts in its `if choosing`
     branch (fixed short-term in this branch) and omitted `wasd: true`, leaving players who just
     walked with WASD and pressed `E` to talk with no indication of how to switch or accept choices.
   - `games/cards/ui/fight.ui` has the same gap: a focused card hand (`focus: hand`) and a
     victory/defeat `focus: group trap` with no `move` or `confirm` prompts and no `wasd: true`.

2. **`Control::Move` is unused and ignores `wasd: true`.**
   - `Control::Move` exists in `crates/gg-ui/src/host.rs`, and `crates/gg-engine/src/game_ui/host.rs`
     renders it as `"Arrows"` on keyboard or a 4-way D-pad icon on gamepad—even when the UI sets
     `wasd: true`.
   - `Footer` in `crates/gg-ui/assets/gg.ui` accepts `(confirm, back, alt, tabs)` and has no `move`
     parameter. Before the short-term `dialogue.ui` fix, zero `.ui` files in the workspace used
     `control: move`.

3. **Nothing checks for missing prompts or missing `wasd` on modal traps.**
   - `Library::warnings` (`crates/gg-ui/src/library.rs`) only checks misspelled theme tokens.
   - `cargo gg ui check` (`tools/gg/src/ui.rs`) passes interactive `.ui` files that contain zero
     prompts for their focusable controls.

## Assumptions

- `gg-ui` remains a pure crate (no window, font, or binding knowledge); `gg-engine` remains the sole
  host mapping `Prompt` + `Device` to key caps and pad icons.
- `gg-ui`'s language stays small and declarative: no imperative UI scripting or hidden magic layout
  injected outside the author's tree.
- Existing front-end reference screenshots (`crates/gg-engine/tests/references/*.png`) should only
  change intentionally; adding an optional `move = ""` parameter to `Footer` with default `""`
  preserves every existing `Footer` caller until opted in.
- No new dependencies, wire protocol changes, or scene format changes.

## Open questions

1. **Keyboard label for `Control::Move` when `wasd: true`:**
   - Recommendation: `"WASD / Arrows"` (or compact `"W A S D"` if single-cap width is preferred;
     `"WASD / Arrows"` is immediately accurate for both left-hand WASD and arrow-key users and fits
     comfortably in one cap).
   - Alternative: keep `"Arrows"` when `wasd: false` and show `"W A S D"` when `wasd: true`.
2. **Should `Footer` on front-end screens (`menu.ui`, `pause.ui`, `settings.ui`, `levels.ui`, etc.)
   also display `move` (`"Navigate"`), or only embed/in-game UIs like `dialogue.ui` and `fight.ui`?**
   - Recommendation: keep `Footer`'s `move` parameter default `""` initially so front-end references
     don't churn unexpectedly, and opt in on `dialogue.ui`, `fight.ui`, and any full-screen menus
     where you want `[WASD / Arrows] Navigate` shown explicitly.
3. **Should `MenuHighlight` also render an optional inline `confirm` badge on the focused row when
   using keyboard/pad (hidden while hovering with the mouse), or is a bottom prompt row / `Footer`
   enough?**
   - Recommendation: start with the prompt row / `Footer` + static lint (smaller surface, zero
     visual clutter inside narrow lists like `levels.ui` or `dialogue.ui`); add a `pointing` state
     only if we later want inline focus badges that hide under mouse hover.
4. **Should `focus: group trap` implicitly enable `wasd` navigation (since modal traps pause/block
   normal gameplay movement), or stay explicit and be checked by lint?**
   - Recommendation: keep `wasd: true` explicit in `.ui` files (local and unambiguous—a trap in a
     typing modal still won't surprise anyone) and warn when a file with a `focus: group trap` and
     multiple focusable controls omits `wasd`.

## Options and trade-offs

### Option A (Pick): `wasd`-aware `Prompt::Move` + `Footer` `move` slot + static `ui.no_prompts` lint + `fight.ui` fix

- **What it does:**
  1. Makes `Prompt` distinguish `Control` (the 5 discrete controls) from `Move { wasd: bool }`, so
     `gg-engine`'s host renders accurate keyboard caps when `wasd: true`.
  2. Adds an optional `move = ""` parameter to `Footer` in `crates/gg-ui/assets/gg.ui`.
  3. Adds a compile-time analysis in `gg-ui` (`Library::warnings`) emitting `ui.no_prompts` when a
     `.ui` file declares focusable controls (controls with `!aside`) yet contains no `confirm`
     prompt (or has a `for`/multi-control focus group with no `move` prompt), unless opted out with
     `prompts: none` at file root (for intentionally pointer-only UIs like `views.ui`).
  4. Surfaces those warnings automatically in `cargo gg ui check` (already wired to
     `Library::warnings`) and adds a regression test across workspace `.ui` files.
  5. Fixes `games/cards/ui/fight.ui` (`wasd: true`, `move` and `confirm` prompts) and marks
     `games/showcase/ui/views.ui` as `prompts: none`.
- **Trade-offs:**
  - Minimal API and language surface (one file-level flag `prompts: none`, one `Footer` parameter,
    one `Prompt` enum variant, one warning code).
  - Non-breaking for existing games (`ui.no_prompts` is a warning, not a load error).
  - Catches every future human- or agent-authored UI automatically via `gg ui check` and tests.
  - Does not auto-generate layout nodes, so authors still place prompts where they fit the scene's
    composition.

### Option B: Automatic runtime `Hints` node built into `gg-ui`

- **What it does:** Adds a new built-in node kind `hints` that inspects `UiState::focus`, the
  focused widget's kind, sibling count/axis, and active `shortcut`/`control` buttons each frame and
  synthesizes `Prompt` children automatically.
- **Trade-offs:**
  - Guarantees prompts always match live focus state (even across branches like `choosing` vs
    `more`) and removes per-row `confirm` bookkeeping in `front_end/settings.rs`.
  - Larger design surface: needs per-control verb overrides (`hint: "Buy"`), layout/style rules for
    synthesized subtrees, rebuild/allocation invariants (steady-state frames must not allocate), and
    still requires authors to remember to place a `hints` node in their `.ui` file (so it still
    needs Option A's static lint anyway).
  - Can be layered cleanly on top of Option A later if per-branch prompt boilerplate becomes painful.

### Option C: Inline `confirm` badge inside `MenuHighlight`

- **What it does:** Adds a `pointing` state to `gg-ui` and places a `prompt { control: confirm }`
  inside `MenuHighlight` when not hovering with the mouse.
- **Trade-offs:**
  - Solves "how do I accept the highlighted item?" directly at the player's focal point.
  - Does not solve "how do I switch items?" (`move`), conflicts visually with right-aligned values
    in `SettingRow` (`setting.number`), and doesn't cover standalone buttons outside `Menu`.

**Why Option A:** It follows the minimum-surface ladder, fixes the accuracy bug (`Control::Move`
ignoring `wasd`), gives `Footer` first-class `move` support, and rules out the whole class of
silent regressions in `gg ui check` and tests. Option B remains a clean follow-up if needed.

## Interfaces

### 1. `crates/gg-ui/src/host.rs`

Make `wasd` impossible to forget on `move` prompts and impossible to attach to other controls:

```rust
/// What a `prompt` node is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prompt<'a> {
    /// A discrete control of every UI: `confirm`, `back`, `next`, `previous` or `alt`.
    Control(Control),
    /// Focus navigation (`move`), with whether the UI's file also accepts W, A, S and D.
    Move { wasd: bool },
    /// A game's action, by its name.
    Action(&'a str),
}

/// A discrete control of every UI, as the `control` of a prompt or button names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Confirm,
    Back,
    Next,
    Previous,
    Alt,
}
```

- `Control::NAMED` lists the 5 discrete controls; `prompt { control: move }` remains valid syntax in
  `.ui` files and compiles/resolves to `Prompt::Move { wasd: self.template.wasd }` in
  `crates/gg-ui/src/tree.rs` (and `template/compile.rs`).
- `Assets::prompt(&mut self, prompt: Prompt<'_>, device: Device, into: &mut String) -> bool` keeps
  its exact signature; `crates/gg-engine/src/game_ui/host.rs` matches `Prompt::Move { wasd }` and
  writes `WASD_OR_ARROWS` (`"WASD / Arrows"`) when `wasd` is true, `"Arrows"` when false, and
  `Icon::DPad([true; 4])` on any gamepad.

### 2. `crates/gg-ui/assets/gg.ui`

Extend `Footer` with an optional `move` slot (default `""`, backward-compatible):

```ui
// A page's prompts at the view's lower right, inside the title-safe area, each there if it's given a
// label. All but move and confirm can be clicked: a click confirms whatever it's on.
component Footer(confirm = "", back = "", alt = "", tabs = "", move = "") {
    row { style: fade; anchor: end end; margin: 0 0 0 $margin.y
        stack { style: footer.end }
        row { style: footer
            if tabs != "" {
                row { gap: $space.s; align: start center
                    PromptButton footer-previous { control: previous }
                    PromptButton footer-next { control: next; label: {tabs} }
                }
            }
            if move != "" { Prompt { control: move; label: {move} } }
            if alt != "" { PromptButton footer-alt { control: alt; label: {alt} } }
            if confirm != "" { Prompt { control: confirm; label: {confirm} } }
            if back != "" { PromptButton footer-back { control: back; label: {back} } }
        }
    }
}
```

Note: verify `move` is a valid parameter identifier in `gg-ui`'s lexer/parser (`move` is already used
as a bare word in `control: move`; if reserved anywhere, name the parameter `navigate` instead).

### 3. `crates/gg-ui/src/codes.rs`, `template.rs`, `template/compile.rs`, `library.rs`

- Add a file-level opt-out property alongside `focus` and `wasd`:
  - `prompts: none` (compiled into `Template::no_prompts: bool`, default `false`).
  - Document in `crates/gg-ui/src/lib.rs` under `# What a file holds` and `# Diagnostics`.
- Add diagnostic code in `crates/gg-ui/src/codes.rs`:
  ```rust
  /// A UI file has focusable controls but no prompts showing how to navigate or confirm them.
  UI_NO_PROMPTS = "ui.no_prompts";
  ```
- During `Template` compilation, record lightweight summary facts on `Template`:
  - `focusables: u16` (capped count of non-`aside` control templates; a `for` loop containing a
    control counts as `>= 2`),
  - `has_confirm_prompt: bool` (whether any `prompt` node targets `confirm` or a dynamic control
    expression),
  - `has_move_prompt: bool` (whether any `prompt` node targets `move` or a dynamic control
    expression).
- In `Library::warnings(&self) -> Vec<Diagnostic>`:
  - Keep existing misspelled-token theme warnings.
  - For each loaded non-library file (excluding `LIBRARY` and files imported only as component/style
    libraries with zero top-level nodes):
    - If `!template.no_prompts && template.focusables > 0 && !template.has_confirm_prompt`, emit
      `UI_NO_PROMPTS` advising `Prompt { control: confirm; ... }`, `Footer`, or `prompts: none`.
    - If `!template.no_prompts && template.focusables > 1 && !template.has_move_prompt && !template.has_confirm_prompt`,
      combine into one clear diagnostic mentioning both `move` and `confirm`.
    - (Open question 4 check: if `!template.no_prompts && template.traps && template.focusables > 1 && !template.wasd`,
      optionally include a note/warning or separate check.)
  - `tools/gg/src/ui.rs` already forwards `Library::warnings()` as JSON `"level":"warning"` entries
    without breaking `gg ui check` exit status.

## Steps

Each step leaves all tests and gates green:

1. **Structural: Split `Prompt::Move { wasd }` out of `Control`** in `crates/gg-ui/src/host.rs`,
   `crates/gg-ui/src/template/compile.rs`, `crates/gg-ui/src/tree.rs`, `crates/gg-ui/src/testing.rs`,
   and `crates/gg-engine/src/game_ui/host.rs` (preserving existing `"Arrows"` output first).
2. **Behavioral: Render `wasd`-aware `Prompt::Move` labels** in
   `crates/gg-engine/src/game_ui/host.rs` and add unit tests covering `Device::Keys` (`wasd: false`
   vs `wasd: true`) and `Device::Pad(_)`.
3. **Behavioral: Add `move = ""` parameter to `Footer`** in `crates/gg-ui/assets/gg.ui` and update
   `crates/gg-ui/src/lib.rs` docs; add a `gg-ui` test checking `Footer { move: "Navigate"; confirm: "Select" }`.
4. **Behavioral: Add `prompts: none` and `ui.no_prompts` warning** in `crates/gg-ui` (`codes.rs`,
   `template.rs`, `template/compile.rs`, `library.rs`, `lib.rs`) and verify `cargo gg ui check`
   reports it cleanly.
5. **Behavioral: Audit and fix workspace `.ui` files + add workspace warning-free test:**
   - Update `games/cards/ui/fight.ui` (`wasd: true` + `move`/`confirm` prompts for the card hand and
     outcome screen).
   - Mark `games/showcase/ui/views.ui` with `prompts: none` (pointer-only bar with its own
     `previous`/`next` prompts).
   - Add a test in `tools/gg/src/ui.rs` (or `crates/gg-engine`) asserting every workspace game's `.ui`
     files pass `gg ui check` with zero warnings.

## Tests and end-to-end check

- **Unit tests (fail on revert):**
  - `gg-engine::game_ui`: `Prompt::Move { wasd: false }` → `"Arrows"`, `Prompt::Move { wasd: true }`
    → `"WASD / Arrows"`, `Device::Pad(_)` → D-pad icon.
  - `gg-ui`: `Footer` renders `move` prompt only when `move != ""`; `Library::warnings()` emits
    `ui.no_prompts` for a file with focusable buttons and no prompts, stays silent when `Prompt` /
    `Footer` is present or `prompts: none` is set, and stays silent for pure HUDs or `use`-only
    libraries.
  - `tools/gg`: `gg ui check` JSON output includes `ui.no_prompts` warning for an interactive file
    missing prompts, and passes with 0 warnings on `games/showcase` and `games/cards`.
  - `games/cards`: test verifying `fight.ui` shows navigation/confirm prompts and responds to WASD.
- **End-to-end check:**
  - Run `cargo gg gates`.
  - Run `cargo gg ui check` against `games/showcase`, `games/cards`, `games/platformer`,
    `games/topdown`, `games/tps`, and `crates/gg-engine/assets/front_end/` (0 faults, 0 warnings).
  - Run `games/showcase` (`talk.ron`) and `games/cards` interactively or via headless capture to
    verify key caps (`WASD / Arrows`, `Enter`) and gamepad icons switch cleanly without overlap at
    4:3 and 16:9, normal and 1.4× text scale.

## Risks, rollback, and observable changes

- **Observable changes:**
  - `Prompt { control: move }` on keyboard in a `wasd: true` UI now displays `"WASD / Arrows"`
    instead of `"Arrows"` (widening that single cap slightly—verify fit in `dialogue.ui` at 4:3 and
    1.4× text scale).
  - `gg_ui::Prompt` gains `Prompt::Move { wasd: bool }`, and `gg_ui::Control::Move` is removed
    (semver breaking inside the workspace; `gg-engine` is the only external consumer).
  - `cargo gg ui check` may emit `ui.no_prompts` warnings on user games whose interactive UIs lack
    prompts; it remains a non-fatal warning and can be silenced with `prompts: none`.
  - `games/cards/ui/fight.ui` gains `wasd: true` and navigation/confirm prompts.
- **Blast radius:** `crates/gg-ui`, `crates/gg-engine/src/game_ui`, `tools/gg/src/ui.rs`, and game
  `.ui` files (`games/cards/ui/fight.ui`, `games/showcase/ui/views.ui`). No renderer, ECS, network,
  or replay-hash impact.
- **Rollback:** Revert the commits; `.ui` files that don't use `prompts: none` or `Footer { move }`
  remain valid under the old compiler.
