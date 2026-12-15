# Widget chrome: item 4 of the showcase's AAA plan

Status: done (2026-12-15).

## Goal

Every game's menus read as a console game's: a player sees what can be changed, what a button is,
and every prompt inside the title-safe area.

## What the captures show

Captured live: the Interface scene in both themes, and the front end's title, main menu and
settings.

- **Menu rows already have a selection highlight**: a band under the focused entry, a bar at its
  left, the entry nudged right. The audit saw the Interface scene, where the focus was in another
  column, so that menu showed none. Nothing to add.
- **Option rows hide their arrows at rest.** Only the focused row shows `‹ Fullscreen ›`. Monitor
  and Frame rate limit read as plain text, like the locked Resolution.
- **Buttons look like the text field and the dropdown**: black boxes with a grey edge. The pointer
  takes the focus along (input/tests.rs), so a hovered button is focused and shows the accent.
- **The footer's prompts end 32 units above the view's bottom.** Title-safe is 54 (5% of 1,080).
  Pages keep their own content clear of the footer by hand-tuned numbers: pause 120, credits 110,
  ask and calibrate 150, levels 132.

## Changes

1. **Arrows at rest.** A stepper's arrows are dim at rest, as its value is, and lit by hover and
   focus. A locked row still hides them. gg.ui only.
2. **Buttons raised.** One theme token, `color.raised`: `#262626@0.92` in the default, its red in
   the brutal theme, whose hard shadow already sets a button apart. Focus stays the solid accent,
   and a press keeps today's sink and flash. Fields and drop-downs keep the darker surface, so they
   read as places to type or pick.
3. **The footer inside title-safe.** Its bottom margin goes from 20 to `$margin.y` (76), as the toast
   and the showcase's views bar have. Each page's clearance moves up by the same 56: pause 176,
   credits 166, ask and calibrate 206, levels 188. The rows and panels of settings, bindings and the
   launcher end 92 above the page's margin, not 36. The first run's panel ends 56 above it.

Rejected:

- The footer only to the safe line (a margin of 42): it lines up with nothing, and still moves
  every clearance.
- A token for the footer's margin: no game needs to set it apart from `margin.y`.
- Buttons tinted with `color.focus.from`: translucent, so white text fails 4.5:1 over a white scene.
- A hover fill (`color.raised.hover`, in the approved draft): a hovered button has the focus, which
  beats hover, so it would never show.
- A press dropping to `color.surface`: a pressed button is focused, so its black text would sit on
  black.

## Tests

- gg-ui's library tests already check what changes: text contrast in every state, over white and
  black scenes, in both themes; the focus by brightness; every token read.
- New, failing on revert:
  - a stepper's arrows show at rest, and a locked row's don't;
  - a button at rest stands apart from a field, by brightness or a shadow;
  - every front-end page lays out its footer's prompts inside the title-safe area, and no text,
    prompt or control of the page's is under the footer's strip, at 4:3, 16:9 and 21:9 views and
    the largest text. Its left end fades, and filled cards aren't counted: their clearances follow
    the rule of 56.
- Reference images updated and looked at: the front end's menu and settings in both themes, the
  levels and the pause. The titles' pixels didn't change, so their files stayed.
- End to end: the showcase's Interface scene and the front end's pages captured before and after,
  and read at 1600x900.

## Steps

Each step leaves the gates green.

1. Arrows at rest, with their test.
2. Raised buttons: the token, the style, the brutal theme, the test.
3. The footer and the pages' clearances, with the layout test.
4. References and captures.

## Risks and rollback

- Every game's buttons, option rows and footer change look. A game of its own whose page sits
  within 154 units of the bottom right would now meet the footer at the largest text. None in the
  workspace does after step 3.
- Undo: revert the commit. No data or save format changes.
