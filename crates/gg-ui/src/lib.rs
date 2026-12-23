//! The engine's UI: its language, themes, styles, and the tree, layout, motion and input of each
//! UI.
//!
//! This page is the reference of the language that `.ui` and `.theme` files are written in. The
//! crate is pure: it opens no window, file, font or sound. Its host, gg-engine, lends it text's
//! sizes ([`Measure`]) and assets' handles ([`Assets`]), gives it [`Input`], and draws the
//! [`Piece`]s it paints.
//!
//! 1. [How it works](#how-it-works)
//! 2. [A whole file](#a-whole-file)
//! 3. [Words](#words)
//! 4. [What a file holds](#what-a-file-holds)
//! 5. [Kinds](#kinds)
//! 6. [Properties](#properties)
//! 7. [Data and bindings](#data-and-bindings)
//! 8. [Lists and branches](#lists-and-branches)
//! 9. [Components](#components)
//! 10. [Styles and states](#styles-and-states)
//! 11. [Motion and sounds](#motion-and-sounds)
//! 12. [Themes](#themes)
//! 13. [The library](#the-library)
//! 14. [Events and the focus](#events-and-the-focus)
//! 15. [Limits](#limits)
//! 16. [Diagnostics](#diagnostics)
//!
//! # How it works
//!
//! - A **UI file** (`.ui`) holds a tree of nodes and the data it reads, with a default for each
//!   name. It draws from the defaults alone, so a file can be seen before any code sets it.
//! - **Code sets data and hears events.** It never builds nodes. In Rust,
//!   `hud.set(cx, "gold", 12)`; in Luau, `gg.ui.set("hud", "gold", 12)`.
//! - **Widgets write data too.** What the player gives a slider that shows `{volume}` goes into
//!   `volume`, and all that reads it follows.
//! - A **theme** (`.theme`) is named values, its tokens. One theme is the run's, over the engine's
//!   default.
//! - A **style** says how nodes look in each state, how they move, and what they sound like.
//! - A **component** is a piece of tree with parameters.
//!
//! Three marks have one meaning each: braces read data (`{gold}`), `$` reads the theme
//! (`$color.accent`), and a bare word is a literal (`fill`).
//!
//! The language is small on purpose. Where CSS has a cascade, selectors and arithmetic, a node here
//! names one style, a flag says when it looks otherwise, and code computes.
//!
//! # A whole file
//!
//! ```ui
//! // ui/hud.ui
//! data {
//!     gold: 0
//!     health: 30; most: 40
//!     slots: [ { key: 1, icon: "ui/sword.png", count: 2 } ]
//! }
//!
//! style hud.health {
//!     width: 320; height: 10
//!     part track { fill: $color.track; radius: $radius.round }
//!     part fill  { fill: $color.text; radius: $radius.round; transition: ease 0.15
//!                  low { fill: $color.danger } }
//! }
//!
//! column {
//!     anchor: start end                 // the view's lower left
//!     margin: $space.l
//!     gap: $space.s
//!     text "GOLD {gold}" { style: head }
//!     row {
//!         gap: $space.xs
//!         for slot in slots {
//!             button slot { width: 72; height: 72; padding: 0; fill: $color.surface
//!                 image { source: {slot.icon}; width: 48; height: 48 }
//!                 text "{slot.count}" { show: {slot.count > 1} }
//!             }
//!         }
//!     }
//!     bar health { style: hud.health; value: {health}; max: {most}; flag low: {health < 10} }
//! }
//! ```
//!
//! Its code sets the data each frame, as often as it likes: only what changed costs anything. In
//! Rust, a struct whose fields have the data's names sets all of it, each slot by its `id`:
//!
//! ```text
//! hud.set_all(cx, &run);
//! ```
//!
//! Or it's set by name, which is how code gives what it works out:
//!
//! ```text
//! hud.set(cx, "gold", run.gold);
//! hud.set_fmt(cx, "clock", format_args!("{minutes}:{seconds:02}"));
//! let mut slots = hud.list(cx, "slots");            // the list, whole, in order
//! for slot in &run.slots {
//!     slots.item(slot.id).set("icon", &slot.icon).set("count", slot.count);
//! }
//! ```
//!
//! It hears `Pressed("slot:1")` as the first slot is pressed, and gets the 1 back by its name:
//!
//! ```text
//! if let Some(UiEvent::Pressed(name)) = hud.event(cx, event) {
//!     if let Some(slot) = number_of(&name) { run.equip(slot) }
//! }
//! ```
//!
//! # Words
//!
//! - A statement ends at a new line or `;`, or where its braces close. `//` starts a comment.
//! - A `{` is on the line of what it opens.
//! - A name starts with a letter and holds ASCII letters, digits, `_` and `-`, up to 64 bytes. The
//!   names of styles and tokens may hold `.` too. Kinds are in lower case, and components start
//!   with a capital.
//! - A value of several parts has spaces between them: `padding: 24 16`.
//!
//! | Written | Is |
//! |---|---|
//! | `24`, `-0.5` | A number. A length is in canvas units, 1,080 to the view's height. |
//! | `2.4em` | A length: that many of the node's own text size, the player's setting in it. |
//! | `62%` | A share of the parent's room, on `width` and `height` only. |
//! | `0.2` | A time is in seconds. |
//! | `#f2b23a` | A color in sRGB as CSS writes it: `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`. |
//! | `$color.accent` | A token of the theme: all the parts it stands for. |
//! | `#000000@0.6`, `$color.text@0.6`, `{tint}@0.6` | A color with its alpha multiplied. |
//! | `"GOLD {gold}"` | A string on one line. Braces read data; `{{` and `}}` are braces. |
//! | `\n`, `\"`, `\\` | In a string: a line break, a quote, a backslash. |
//! | `{gold}`, `{gold > 10}` | A binding: data, or a test of it. |
//! | `true`, `false` | A flag. |
//! | `fill`, `ui/coin.png`, `gg:move` | A literal word. An asset's ID goes in quotes. |
//!
//! # What a file holds
//!
//! ```text
//! use "ui/common.ui"                    the styles and components of another file
//! data { name: default … }              what the file reads
//! focus: play                           the button, widget or container focused first
//! wasd: true                            W, A, S and D move the focus
//! prompts: none                         pointer-only UI; silences `ui.no_prompts` warnings
//! style name { … }                      a style; `style name: parent { … }` extends another
//! component Name(a, b = 0) { … }        a component
//! kind name "text" { … }                a node; its name, text and braces may be left out
//! ```
//!
//! - They come in any order.
//! - Nodes outside every other are placed in the view by their `anchor`, the middle by default.
//!   Nodes draw in the file's order, each over those before it, and its children over it.
//! - A node's braces hold its properties, its flags and its children, in any order.
//! - Every file sees the styles and components of the engine's library, `gg.ui`, without a `use`.
//!   Where several files have a name, the file's own is meant, then the last `use`'s, then the
//!   library's. A `use` brings in only what its own file holds, not what that one uses.
//!
//! **A button and every widget needs a name**, because code hears them by it. No two nodes that can
//! be there at once have the same name.
//!
//! Name other nodes whose state matters too, such as a `scroll`. As the file is saved while it
//! runs, a node keeps its state by its name, and an unnamed one by its place among those of its
//! kind.
//!
//! # Kinds
//!
//! | Kind | What it is |
//! |---|---|
//! | `row`, `column` | A container: its children side by side, or one under another. |
//! | `stack` | A container: its children one over another. With a `fill`, it's a panel. |
//! | `scroll` | A column, or a row with `axis: across`, that clips and scrolls its children. |
//! | `text` | Text: `text title "TITLE"`. |
//! | `image` | A texture: `image { source: "ui/coin.png" }`. |
//! | `bar` | A track and a fill, for health and progress. |
//! | `spacer` | Room in a row or a column: `spacer` takes what's spare, `spacer 24` is fixed. |
//! | `area` | A rectangle that code draws in itself, such as a minimap. Code reads its place. |
//! | `prompt` | The key or pad button for a control or an action, for the device last used. |
//! | `button` | Takes the focus and is pressed. |
//! | `toggle` | A widget: on or off. |
//! | `slider` | A widget: a number from `min` to `max`. |
//! | `stepper` | A widget: one of several options, or a value that code gives, `‹ High ›`. |
//! | `dropdown` | A widget: one of several options, in a list that opens. |
//! | `field` | A widget: a line of text to type in. |
//!
//! - Every node paints its own `fill`, `border` and `shadow`, so there's no separate panel.
//! - Buttons and widgets are controls: they take the focus. Each is also a row, so its children are
//!   yours to write. Its string, if it has one, comes first, as a text with the control's own
//!   `text` properties.
//! - A widget's own parts, such as a toggle's switch, come after its children as one last child.
//!   `parts: first` puts them first. So a settings row is a `toggle` with a label in it.
//!
//! # Properties
//!
//! A node writes `name: value` in its braces. Layout, paint and text properties go in styles too.
//! Data may give any number or color of a node's property, but nothing in a style.
//!
//! ## Layout
//!
//! | Property | Takes | Default |
//! |---|---|---|
//! | `width`, `height` | a length, `fit`, `fill`, `fill 2` (two shares) or `50%` | `fit` |
//! | `min_width`, `max_width`, `min_height`, `max_height` | a length | none |
//! | `padding`, `margin` | one length, `x y`, or `left top right bottom` | 0 |
//! | `gap` | a length between children, not in a stack | 0 |
//! | `align` | where children go: `start`, `center` or `end` across, then down | `start start` |
//! | `anchor` | where the node goes in its parent instead, written like `align` | none |
//! | `clip` | `true` cuts children at its padding | `false` |
//!

#![cfg_attr(
    test,
    allow(clippy::let_underscore_must_use, reason = "tests discard freely")
)]
//! - In a `stack`, `align` is `center center` by default. One word of `align` or `anchor` is for
//!   both ways.
//! - `fill` shares out the room that a row's or a column's other children leave. The other way, and
//!   in a stack, it takes all the room.
//! - What's larger than its parent's room goes past it. Four things give way first: a text that
//!   wraps, down to its longest word; a text with `lines`; a `scroll`, along itself; and an `image`
//!   that fills.
//! - A scroll's bar lies over its right edge. Give its rows a right margin to keep clear of it.
//! - An image with only one side given keeps its texture's shape.
//! - `min_width` wins over `max_width`, and `min_height` over `max_height`.
//!
//! ## Paint
//!
//! | Property | Takes |
//! |---|---|
//! | `fill` | a color; `across A B` or `down A B`, a shade; `corners A B C D`, top ones first |
//! | `fill` | or `image "ui/frame.png" slice 0.3 24`, a texture cut in nine |
//! | `radius`, `softness` | a length: round corners, and edges that fade in from the rim |
//! | `border` | a width and a color |
//! | `shadow` | x, y, a blur and a color |
//! | `opacity`, `scale` | a number, 1 by default |
//! | `offset` | x and y, + down |
//! | `tint` | the color that an image, or a fill's, is multiplied by |
//! | `shine` | a band of light: its middle and half width in shares of the width, and a color |
//! | `reveal` | how much shows from the left, 0 to 1 |
//! | `light` | what the node's white shows at on an HDR display, in nits up to 10,000 |
//!
//! - `opacity`, `scale` and `offset` act on everything in the node, and move no other.
//! - A slice is how far in the corners reach, as a share of the texture, then how wide they draw.
//!
//! ### Light past white
//!
//! A color's white is the display's paper white: the player's setting on an HDR display. `light`
//! gives a node's own colors an absolute light instead, so the paper white doesn't move them.
//!
//! - `light: 1000` shows the node's white at 1,000 nits, and its other colors in proportion. It
//!   acts on the node's fill, border, tint and text, and on no child.
//! - It may be brighter than the display's peak. The display then clips it, which is how a picture
//!   to set the peak by works ([the library's `PeakTest`](#the-library)).
//! - 0, the default, leaves the colors at the paper white. So does an SDR display, whatever it is
//!   ([`Ambient::paper_white`]).
//! - Data may give it, and motion may move it: `light: {peak}`.
//!
//! ## Text
//!
//! They go on texts, prompts and controls. A container's do nothing for the texts in it. A field's
//! are for what's typed: in `text.case: upper`, code hears capitals too.
//!
//! | Property | Takes |
//! |---|---|
//! | `text.font` | a font: `$font.body` by default |
//! | `text.size` | a length: `$type.body` by default, times the player's text size |
//! | `text.color` | a color: `$color.text` by default |
//! | `text.case` | `upper`, `lower` or `as_written` |
//! | `text.align` | where lines go across the text's box: `start`, `center` or `end`, `start` the right for text that runs right to left |
//! | `text.tracking` | ems more between letters |
//! | `text.line` | ems between baselines, 0 for the font's own |
//! | `text.outline` | a width in ems, at most 0.08, and a color |
//! | `text.shadow` | x, y and a blur in ems, the blur at most 0.08, and a color |
//! | `text.glow` | a blur in canvas units and a color, for a wide glow behind the text |
//!
//! ## What a node does
//!
//! These go on nodes, never in styles.
//!
//! | Property | On | Takes |
//! |---|---|---|
//! | `style` | any | A style's name. Without one, the style named after the kind, if any. |
//! | `show` | any | A flag. A hidden node takes no room. |
//! | `keep_room` | any | `true` keeps the room of a hidden node. |
//! | `watch` | any | Data that runs the node's `pulse change` as it changes. See [Motion][m]. |
//! | `disabled`, `selected` | controls | A flag: the node's state of that name. |
//! | `shortcut` | `button` | A control that presses it, wherever the focus is. See [Events][e]. |
//! | `control` | `button` | `back`, `alt`, `next` or `previous`: a click on it is that control. |
//! | `parts` | controls | `first` or `last`: where its own parts go. |
//! | `focus` | containers | `group`, then any of `wrap`, `trap` and `first NAME`. |
//! | `highlight` | containers | A component drawn under the focused child. See [Motion][m]. |
//! | `stagger` | containers | Seconds between its children's `enter`s. |
//! | `axis` | `scroll` | `down`, the default, or `across`. |
//! | `fade` | `scroll` | How far in from each edge its children fade, in canvas units. |
//! | `at` | `scroll` | How far it's scrolled, for code to scroll it. |
//! | `wrap` | `text` | `true` breaks lines at spaces to the width it's given, at its final size. |
//! | `lines` | `text` | The most lines it shows. What's past them is cut with an ellipsis. |
//! | `reveal` | `text` | How many of its characters show, for text that types itself. |
//! | `source` | `image` | The texture, by path, ID or name, or data that holds one. |
//! | `fit` | `image` | `contain`, the default, `cover` or `stretch`. |
//! | `mask` | `image` | `true` draws its alpha in `tint`, so `shine` and `reveal` work on it. |
//! | `value` | `bar`, `slider` | A number. |
//! | `max` | `bar`, `slider` | What it's full at, 1 by default. At 0 or less, a bar is empty. |
//! | `min`, `step` | `slider` | Numbers, 0 by default. A `step` of 0 is none. |
//! | `adjust` | `slider` | `code`: left and right give `Stepped`, and code sets the value. |
//! | `on` | `toggle` | A flag. |
//! | `options` | `stepper`, `dropdown` | `["Low", "High"]`, or a list whose items have a `label`. |
//! | `choice` | `stepper`, `dropdown` | The chosen option's place, from 0. |
//! | `text` | `stepper`, `dropdown` | What it shows instead of the chosen option. |
//! | `hint` | `field` | What it says while empty. |
//! | `most` | `field` | The most characters it holds, 64 by default. |
//! | `control` | `prompt` | `confirm`, `back`, `next`, `previous`, `alt` or `move`. |
//! | `action` | `prompt` | The name of one of the game's actions. |
//!
//! - A stepper without `options` shows its `text` and gives `Stepped`.
//! - `stagger` counts only the children that come together. From the 17th on they come as one, so a
//!   long list is soon all there.
//! - A bar's own `fill` is behind its track. The part `fill` is what its value fills.
//!
//! [m]: #motion-and-sounds
//! [e]: #events-and-the-focus
//!
//! # Data and bindings
//!
//! ```ui
//! data {
//!     gold: 0                           // a number
//!     over: false                       // a flag
//!     title: "SHOWCASE"                 // text
//!     tint: #ffffff                     // a color
//!     icon: image "ui/coin.png"         // an image
//!     slots: [                          // a list, with the items shown until code gives others
//!         { key: 1, icon: "ui/sword.png", count: 3 }
//!         { key: 2, count: 1 }
//!     ]
//! }
//! ```
//!
//! - Every name a file reads is declared in its `data`. The default gives the type, which stays.
//! - A list's items each have a `key`: a whole number or a name that no other item has.
//! - The first item names every field. It gives each its type, and its value for an item that
//!   leaves it out, code's items too. So give the first item the plainest values.
//! - `slots: empty [ { key: 1, icon: "ui/sword.png", count: 3 } ]` has the fields of its items and
//!   none of them, until code gives some.
//! - Text names an image as well: `source: {slot.icon}` reads the `icon` above.
//!
//! A binding is a name, or one test of it:
//!
//! | Binding | Gives |
//! |---|---|
//! | `{gold}` | The value. |
//! | `{slot.icon}`, `{slot.key}` | A field of a `for`'s item, and its key. |
//! | `{slots.count}` | How many items the list has, unless a `for`'s item is called `slots` too. |
//! | `{!over}` | The other flag. |
//! | `{tab == "audio"}`, `{row.key != focused}` | A flag. Text is in quotes, names aren't. |
//! | `{health < 0.25}` | A flag: `<`, `<=`, `>` and `>=` compare numbers. |
//!
//! There's no arithmetic and no `and`: code computes, and sets the result.
//!
//! In a string, a binding is a name and maybe a format:
//!
//! | Format | Shows |
//! |---|---|
//! | `{gold}` | Text as it is, or a number with up to three decimals: `3`, `0.5`. |
//! | `{volume:%}` | 0.5 as `50%`. |
//! | `{speed:.1}` | One decimal: `2.0`. |
//! | `{seconds:time}` | 125 as `02:05`, and from an hour on `1:02:05`. |
//! | `{name:upper}`, `{name:lower}` | Text in capitals, or without. |
//!
//! **A widget writes the data it's bound to.** What the player gives it goes into that name, so all
//! that reads the name follows in the same frame. Code hears `Changed` besides.
//!
//! ```ui
//! data { volume: 0.5; muted: false; name: "" }
//! slider volume { value: {volume}; text "Volume {volume:%}"; disabled: {muted} }
//! toggle sound "Sound" { on: {!muted} }
//! field name "{name}" { hint: "Type a name" }
//! if name != "" { text "Hello, {name}" }
//! ```
//!
//! - It holds for a toggle's `on`, a slider's `value`, a `choice`, and a field's string that's one
//!   name and nothing else. `{!muted}` is written turned round, and `{row.on}` in its item.
//! - Code puts a widget back by setting the old value. Writing a list again with the old value does
//!   so too. Code that writes everything each frame takes what `Changed` says into what it writes.
//! - While the pointer drags a slider, it shows the player's value whatever code sets.
//! - A test can't be written. With `on: {mode == "easy"}`, the widget shows the player's value
//!   until code sets `mode`, and so does a slider with `adjust: code` that's dragged.
//! - A widget whose value is written out, or left out, holds its own. Code asks for it by its name.
//!
//! # Lists and branches
//!
//! ```ui
//! data {
//!     entries: [ { key: play, label: "Play" }, { key: quit, label: "Quit" } ]
//!     saving: false
//! }
//! column {
//!     for entry in entries {
//!         button entry "{entry.label}"
//!     }
//!     if saving { text "SAVING" } else { text "SAVED" }
//! }
//! ```
//!
//! - `for` makes what's in it once for each item. A node in it is named with its item's key: here
//!   `entry:play` and `entry:quit`. An item's nodes keep their state by its key as the list
//!   changes.
//! - `if` makes one branch or the other, as its test says. The test has no braces of its own.
//!   `else if` chains. `if slots.count == 0 { text "Nothing here" }` is what an empty list shows.
//! - What an `if` takes away is gone with its state, such as a scroll's place. `show` hides a node
//!   that stays made and keeps it. Either way it goes by its `leave` and comes by its `enter`.
//! - A `for` can't go in another.
//!
//! # Components
//!
//! ```ui
//! data { rope: 35 }
//!
//! component Price(amount, tint = $color.text, look = body) {
//!     row { gap: $space.xs; align: start center
//!         image { source: "ui/coin.png"; width: 24 }
//!         text "{amount}" { style: {look}; text.color: {tint} }
//!     }
//! }
//! component Card(title) {
//!     column { padding: 24; fill: $color.surface
//!         text "{title}" { style: head }
//!         slot
//!     }
//! }
//!
//! Card { title: "Rope"
//!     Price { amount: {rope}; tint: $color.accent; look: head }
//!     button buy "Buy"
//! }
//! ```
//!
//! - An instance gives each parameter a value, a string or a binding, as a property is written. One
//!   with a default may be left out, and a default also gives the type.
//! - **A parameter may give a word** where data can't, if an instance writes the word or leaves it
//!   to the default: `align: {side}`, `anchor: {corner}`, `style: {look}`, `wrap: {wraps}`. A style
//!   is looked for in the file that names it.
//! - A component reads only its parameters, never the file's data.
//! - `slot` is where the nodes in an instance's braces go.
//! - In a `for`, `..item` gives each of the item's fields to the parameter of its name:
//!   `SettingRow { ..row }`.
//! - An instance may have a name: `Price rope { … }`. The component's top node then has that name,
//!   and a node `sum` in it is `rope.sum`. Without one, the component's nodes keep the names it
//!   gives them.
//! - A widget in a component writes the data that its parameter was given: `toggle row { on: {on}
//!   }` in one that got `on: {vsync}`.
//! - An instance takes no properties but its parameters. Put it in a `stack` to place it.
//!
//! # Styles and states
//!
//! ```ui
//! style card {
//!     padding: $space.m
//!     fill: $color.surface
//!     transition: $motion.quick
//!     focus    { fill: $color.surface@0.8; border: 2 $color.accent }
//!     disabled { opacity: 0.4 }
//!     sale     { border: 2 $color.danger }
//! }
//! style card.large: card { padding: $space.l }
//!
//! data { off: 0.2 }
//! button buy "BUY" { style: card.large; flag sale: {off > 0} }
//! ```
//!
//! A property's value is the first of these that gives one:
//!
//! 1. What the node writes itself.
//! 2. The blocks of its style, and of those it extends, for the states that hold now. From the
//!    strongest: `disabled`, `press`, `focus`, `hover`, `on`, `selected`, then flags' in the order
//!    the style writes them. Of one state's blocks, its style's own comes first.
//! 3. Its style's own properties, then those of the style it extends, and so on up.
//! 4. The property's default.
//!
//! So `style danger: button { fill: $color.danger }` still shows the focus as `button` does.
//!
//! There are no selectors. Nothing is inherited down the tree, except that `opacity`, `scale` and
//! `offset` act on everything in a node.
//!
//! | State | Holds while |
//! |---|---|
//! | `disabled` | The control's `disabled` does. It takes no input, focus or press then. |
//! | `press` | The control is held down, or its options are open. |
//! | `focus` | The control has the focus. |
//! | `hover` | The pointer is over the control, and was used last. |
//! | `on` | The toggle is on. |
//! | `selected` | The control's `selected` does. Code says which tab or row is the chosen one. |
//! | `pad`, `keys` | That device was used last. They hold everywhere, and rank among flags. |
//! | a flag's name | The node's flag does. |
//!
//! - **A node has the states of its control**, the button or widget at or above it. So a label in a
//!   focused row is `focus` too. A node outside every control has only its flags.
//! - A flag is a state of one node's own: `flag low: {health < 0.25}`, and a block `low { … }` in
//!   its style.
//! - A style may extend the one it replaces: `style button: button { … }`.
//!
//! A widget's parts are styled by `part` blocks, each a small style with state blocks of its own:
//! `part knob { fill: $color.text; focus { scale: 1.2 } }`. A part has its widget's states and
//! flags. Only a drop-down's options differ: `focus` is only the one's that confirm would choose,
//! and `selected` only the chosen one's.
//!
//! | Widget | Parts |
//! |---|---|
//! | `toggle` | `switch`, `knob` |
//! | `slider` | `track`, `filled`, `knob` |
//! | `stepper` | `arrow`, `value` |
//! | `dropdown` | `value`, `arrow`, `options`, `option` |
//! | `field` | `caret`, `selection`, `hint` |
//! | `bar` | `track`, `fill`, `trail`, which follows the fill |
//! | `scroll` | `bar` |
//! | `prompt` | `cap`; `icon`, for a button's picture; or `keys`, which hold a `key` for each of W, A, S, D |
//!
//! # Motion and sounds
//!
//! All of it is written in styles.
//!
//! | Written | Does |
//! |---|---|
//! | `transition: M` | A property whose value changes moves there by `M` instead of at once. |
//! | `transition.offset: M` | The motion of one property. It beats `transition`. |
//! | `transition.place: M` | The node glides to where layout puts it. |
//! | `enter { … motion: M }` | A node made or shown comes from these values. |
//! | `leave { … motion: M }` | A node removed or hidden goes to these values, then is gone. |
//! | `pulse E { … motion: M }` | On event `E`, jumps to these values and moves back. |
//! | `sweep: 0.35` | In a pulse: a band of light crosses the node in that many seconds. |
//! | `loop { … period: 3 }` | Goes to these values and back for as long as it shows. |
//! | `sound.E: NAME` | The sound of an event, or `none`. `back` has one too. |
//!
//! - A motion is `none`; `ease S`, S seconds, with `smooth` (the default), `arrive` or `linear`
//!   after it; or `spring R`, most of the way in 3/R seconds and never past. A block without one
//!   eases over 0.2 s, and a loop without a `period` takes 2 s.
//! - Events are `press`, `change`, `focus` and `deny`.
//!   - `change` is the control's value changing. On a node outside every control, it's the node's
//!     own text or value, so a number in a HUD flashes by `pulse change`.
//!   - `watch: {health}` on a node has its `pulse change` answer to that data instead. So a whole
//!     panel jolts as what's in it loses health. On a control, and in one, it adds to the
//!     control's. A string watches several: `watch: "{health} {block}"`.
//!   - `deny` is a control refusing: a step past its end, or a click while it's disabled.
//! - Only the player makes sounds, never code that moves the focus or sets a value.
//! - Paint and text properties move, except `text.font`, `text.case`, `text.align`, `text.line` and
//!   an image as a fill. Layout's don't.
//! - A style's `enter`, `leave`, `loop` or pulse of an event replaces the whole block of the style
//!   it extends.
//! - What's still is on whole pixels, so its edges and letters are crisp. What moves or grows goes
//!   between them, its text with it, and lands on them without a jump.
//! - Each node of what comes or goes runs its own `enter` or `leave`. What goes takes no more room
//!   or input. A node in it without a `leave` waits for the others in it. Of a UI that code hides,
//!   each top node goes by itself, and one with no `leave` in it waits for them all.
//! - A `scroll` goes to where it's sent by its `transition`, and without one by the theme's
//!   `motion.slide`. That's how highlights go, so the two keep step.
//!
//! **A highlight** is one instance of a component that a container moves to its focused child:
//!
//! ```ui
//! data { entries: [ { key: play, label: "Play" } ] }
//! style mark { fill: $color.accent@0.2; transition.place: spring 22 }
//! component Mark() { stack { style: mark } }
//! column { focus: group wrap; highlight: Mark; stagger: 0.035
//!     for entry in entries { button entry "{entry.label}" }
//! }
//! ```
//!
//! It draws under the children, at the child's size, with the child's states and pulses. It fades
//! out when the focus leaves the container. `highlight: Mark follows selected` is at the child
//! whose `selected` holds, and a `scroll` it's in goes to where that child shows. The component is
//! one node and what's in it, with no buttons or widgets.
//!
//! **Reduced motion**, a setting of the player's, needs nothing written. Offsets, scales, sizes and
//! places then change at once, an `enter` or a `leave` only fades, and nothing sweeps.
//!
//! # Themes
//!
//! ```theme
//! // ui/night.theme
//! color.accent:   #7fd4ff
//! color.warm:     #ffb37f                     // a token of the game's own
//! color.danger:   $color.warm                 // another token's value
//! motion.slide:   spring 30
//! font.body:      "fonts/plex.ttf"
//! ```
//!
//! - A theme holds only tokens. It lies over the engine's default, `default.theme`, so it gives
//!   only what it changes, and may add its own.
//! - A token of the default's keeps its form: a color stays a color, a motion a motion.
//! - `type` tokens are text sizes, and `track` ones tracking. Text that sits on the live scene
//!   reads `$text.shadow.scene` and `$text.outline.scene`.
//! - `none` turns off a motion or a sound: `sound.move: none`. A shadow or an outline is off at
//!   `0 0 0 #00000000` or `0 #00000000`.
//!
//! The default theme, whole:
//!
//! ```theme
#![doc = include_str!("../assets/default.theme")]
//! ```
//!
//! # The library
//!
//! What every file sees of the engine's, in `crates/gg-ui/assets/gg.ui`:
//!
//! | Styles | For |
//! |---|---|
//! | `title` | A game's name over the live scene. The flag `small` is for over a menu. |
//! | `title.page`, `title.prompt` | A page's name, and a line under a title that breathes. |
//! | `head`, `body`, `small` | On a page or a panel: a heading, prose and a note. |
//! | `group.heading` | The name of a group of rows. |
//! | `shade.page` | A `stack` over the live scene, behind a whole page. A menu has a `Shade`. |
//! | `fade` | Anything that only fades as it comes and goes. |
//! | `menu.item`, `list.item` | A menu's entry, and a row of a long list. |
//! | `tab` | A page's tab. |
//! | `setting.row`, `setting.button` | A widget, and a `button`, as a row of settings. |
//! | `setting.locked` | A `stepper` as a row that can't be changed now. |
//! | `setting.label`, `setting.number` | In a row: what it's called, and its value in words. |
//! | `button`, `toggle`, `slider`, `stepper`, `dropdown`, `field` | Each kind by itself. |
//! | `bar`, `scroll`, `prompt` | Those kinds. A bar's flag `low` turns its fill to danger. |
//! | `gauge` | The bar of a `Gauge`, thicker. |
//! | `prompt.label` | What a prompt does. |
//! | `prompt.button` | A `button` that stands for a control, with its prompt in it. |
//! | `hud.label`, `hud.value`, `hud.panel` | What a number is, the number, and a panel of a HUD. |
//! | `footer`, `footer.end` | The strip a `Footer`'s prompts are on, and its faded left. |
//! | `toast` | A strip from the view's left edge that comes and goes. |
//! | `widget`, `control` | To extend: what widgets share, and what those outside lists do. |
//!
//! Text that can stand on the live scene has a rim and a shadow from the theme. That of `head`,
//! `body`, `small`, widgets and the `setting` styles has neither. Put a shade or a panel behind it.
//!
//! | Components | Are |
//! |---|---|
//! | `Shade()` | The dark at the view's left, over the live scene and behind a menu. |
//! | `Menu()` | A column of `menu.item`s that arrive in turn, with its highlight. |
//! | `MenuHighlight()` | A highlight for menus, lists and settings. |
//! | `TabUnderline()` | One for tabs: `highlight: TabUnderline follows selected`. |
//! | `SettingRow(label, shape, text, fraction, on, enabled)` | A row of settings. |
//! | `BrightnessMark()`, `ColorSwatches()` | What brightness and a color filter are set by. |
//! | `HdrPicture(a, b, c)` | What HDR is judged by: the mark at four lights, in nits. |
//! | `PeakTest(peak)` | What the peak is set by: the mark on a field no display shows. |
//! | `WhitePicture(peak)` | What the paper white is set by: white beside the peak. |
//! | `Prompt(label, control, action)` | A key or a button for either, and what it does. |
//! | `ActionRow(action, label)` | What an action does, then its key, for a list of controls. |
//! | `PromptButton(label, control)` | A control's prompt that a click presses. |
//! | `Footer(confirm, back, alt, tabs, move)` | A page's prompts, each there if it's given a label. |
//! | `Stat(label, value, align)` | A HUD's number under what it counts. It flashes as it changes. |
//! | `Gauge(label, value, max, low, style)` | A label, its number, and a bar of it under both. |
//! | `Toast(title, group)` | A toast with a name, what it's in, and the nodes in its braces. |
//!
//! - A `Gauge`'s `style` is its bar's, which is as wide as the rest: `style energy: gauge { width:
//!   200 }`. What's in its braces goes after the label.
//! - A `SettingRow`'s `shape` is `"toggle"`, `"choice"`, `"slider"` or `"button"`, and its node is
//!   named `row`. `text` is its value in words, a toggle's too.
//! - One with `enabled: false` shows its label and its `text`, dim, whatever its shape. It takes
//!   the focus, so that a page can say why, and refuses every change. Code hears `Stepped`, and
//!   does nothing.
//! - What components draw has styles to change: `shade`, `menu.highlight` and `menu.highlight.bar`,
//!   `tab.underline` and `tab.underline.bar`.
//!
//! A menu over the live scene:
//!
//! ```ui
//! Shade
//! column {
//!     anchor: start end
//!     margin: $margin.x $margin.y
//!     width: 560
//!     text "PAUSED" { style: title.page }
//!     Menu {
//!         button resume "Resume" { style: menu.item }
//!         button quit "Quit" { style: menu.item }
//!     }
//! }
//! Footer { confirm: "Select"; back: "Resume" }
//! ```
//!
//! # Events and the focus
//!
//! Code hears what the player did as events, each with the node's whole name:
//!
//! | Event | When |
//! |---|---|
//! | `Pressed("buy")` | A button was pressed, or Enter in a field. |
//! | `Changed("vsync", On(true))` | A widget took a value from the player. |
//! | `Stepped { name, by, repeat }` | Left or right, -1 or 1, on a widget whose value is code's. |
//! | `Focused("row:vsync")` | The player moved the focus there. |
//! | `Next(1)`, `Alt`, `Back` | The shoulders or Q and E; North or R; East or Escape. |
//!
//! - `Changed("quality", Choice(2))` has the option's place. [`UiInstance::option`] gives what that
//!   says: `menu.option(cx, "quality", 2)`.
//! - A `for`'s node is named with its item's key. [`key_of`] gives the key as text, and
//!   [`number_of`] as the number that code gave the item.
//! - `shortcut: back` on a button has that control press it, as confirm would, and so do `alt`,
//!   `next` and `previous`. Code then hears `Pressed`, not `Back`. The button must show, not be
//!   disabled, and be in the group that traps the focus, if one does. Of two, the last in the
//!   file's order has it.
//! - `control: back` on a button makes it stand for that control, as a `Footer`'s prompts do: code
//!   hears `Back` from a click on it as from the key, and the key presses it too. It never takes
//!   the focus. Its style's `sound.back` is the sound of Back, and `sound.press` of the others.
//!
//! What the player does to the control with the focus:
//!
//! | Control | Confirm: Enter, Space, South | Left and right |
//! |---|---|---|
//! | `button` | Presses it. | Move the focus. |
//! | `toggle` | Turns it. | Turn it off and on, where no control is beside it that way. |
//! | `slider` | Nothing. | Step it. Home and End take it to its ends. |
//! | `stepper` | Goes to the next option, and round. | Step it, round by a fresh press. |
//! | `dropdown` | Opens its options, and chooses the lit one. | Step it. |
//! | `field` | Presses it, for Enter. Space types. | Move the caret. |
//!
//! A `Stepped` widget shows what code sets in answer. If nothing changes, it's heard as `deny`.
//!
//! **The focus.** Without a `focus:` in the file, nothing has it until the player moves, confirms
//! or points. Naming a container there gives it to the first control in it, such as a list's first
//! entry. It stays in view as rows come, go and grow with the player's text size.
//!
//! - Arrows, the D-pad and the left stick move it to the nearest control that way, and again while
//!   they're held. Tab goes through controls in the file's order. The pointer takes it along,
//!   except to a field, which a click gives it to.
//! - The wheel scrolls what's under the pointer. Page Up, Page Down and the right stick scroll what
//!   the focus is in.
//! - `focus: group` keeps moves inside the container while there's a control that way. A group
//!   remembers which child had the focus. With `wrap`, a fresh press at its end goes round.
//!   `first NAME` is where a move into it goes first: a control, or a container's first.
//! - With `trap`, moves never leave the group. It takes the focus as it shows, at its `first`, and
//!   gives it back as it goes.
//! - A node made by a `for` is named with its key there too: `first entry:quit`.
//! - Code moves it by `focus(cx, "hand")`, to the control that last had it there. For a list that's
//!   new, `focus_first(cx, "hand")` goes to the first.
//!
//! So a question over a menu is a group that traps. The shade before it keeps clicks from the menu:
//!
//! ```ui
//! data { asks: false }
//! Menu { button quit "Quit" { style: menu.item } }
//! if asks {
//!     stack { style: shade.page }
//!     column { gap: $space.l; focus: group trap first no
//!         text "Quit to desktop?" { style: head }
//!         row { gap: $space.m; button yes "Quit"; button no "Cancel" }
//!     }
//! }
//! ```
//!
//! # Limits
//!
//! | What | Most |
//! |---|---|
//! | A file or a theme | 1 MiB |
//! | Nodes, instances, `for`s and `if`s that a file makes, with one item of each list | 10,000 |
//! | Nodes of a UI as it runs | 65,536 |
//! | Braces in braces, and nodes in nodes once components are in place | 64, and 96 |
//! | Flags that a file's nodes have between them, its components' counted | 8 |
//! | Names in `data`; fields of an item; items in a file's list | 1,024; 64; 1,024 |
//! | Parameters of a component | 64 |
//! | Styles of a file; styles that one extends in a line | 2,048; 16 |
//! | Files that a file uses, theirs counted | 64 |
//! | Tokens of a theme | 4,096 |
//! | A length, in canvas units | 1,000,000 |
//!
//! # Diagnostics
//!
//! [`Library::load`] and [`Library::set_theme`] give every fault they find, up to 64, each with its
//! line, its column and what to write instead.
//!
//! | Code | When |
//! |---|---|
//! | [`ui.syntax`] | The text can't be read. Says what was expected. |
//! | [`ui.old_format`] | The file is in the old form, RON. |
//! | [`ui.bad_name`] | What can't be a name, or a button or a widget without one. |
//! | [`ui.duplicate_name`] | A name, a property or a block given twice, or a node as it runs. |
//! | [`ui.duplicate_key`] | Two items of a list with one key. |
//! | [`ui.no_kind`] | A node of no kind. |
//! | [`ui.bad_property`] | A property, a state or a part that isn't there, or that a kind lacks. |
//! | [`ui.bad_value`] | A value of the wrong form or out of range. |
//! | [`ui.no_token`] | A `$name` that no theme gives. |
//! | [`ui.no_style`], [`ui.no_component`] | A style or a component that isn't in scope. |
//! | [`ui.no_file`] | A `use` of a file that can't be read. |
//! | [`ui.no_node`] | A `focus` or `first` that names no button or widget, nor what holds one. |
//! | [`ui.bad_param`] | A parameter that's missing or isn't one, or nodes with no `slot` to go in. |
//! | [`ui.cycle`] | A style, a component, a token or a `use` that comes back to itself. |
//! | [`ui.no_data`] | A name that `data`, a list's items or a component's parameters don't have. |
//! | [`ui.wrong_type`] | Data of another type than is needed there. |
//! | [`ui.too_many_nodes`] | Past a file's nodes. As it runs, past a UI's: later items are dropped. |
//! | [`ui.too_big`] | Past another limit. |
//!
//! As a UI runs, [`UiInstance::warnings`] gives [`ui.unbound`] for a name that code sets and the
//! file doesn't declare, [`ui.wrong_type`] for a value of another type than its default,
//! [`ui.duplicate_key`], [`ui.too_many_nodes`], and [`ui.duplicate_name`] where two `if`s, or the
//! items of two lists, make a node of one name at once. The second node or item is left out.
//!
//! [`Library::warnings`] gives [`ui.no_token`] for a theme's token that nothing reads and that's
//! nearly one of the default's (`color.acent`), and [`ui.no_prompts`] for an interactive UI file
//! that lacks navigation or confirmation prompts (opt out with `prompts: none`).
//!
//! [`ui.bad_name`]: codes::UI_BAD_NAME
//! [`ui.bad_param`]: codes::UI_BAD_PARAM
//! [`ui.bad_property`]: codes::UI_BAD_PROPERTY
//! [`ui.bad_value`]: codes::UI_BAD_VALUE
//! [`ui.cycle`]: codes::UI_CYCLE
//! [`ui.duplicate_key`]: codes::UI_DUPLICATE_KEY
//! [`ui.duplicate_name`]: codes::UI_DUPLICATE_NAME
//! [`ui.no_component`]: codes::UI_NO_COMPONENT
//! [`ui.no_data`]: codes::UI_NO_DATA
//! [`ui.no_file`]: codes::UI_NO_FILE
//! [`ui.no_kind`]: codes::UI_NO_KIND
//! [`ui.no_node`]: codes::UI_NO_NODE
//! [`ui.no_prompts`]: codes::UI_NO_PROMPTS
//! [`ui.no_style`]: codes::UI_NO_STYLE
//! [`ui.no_token`]: codes::UI_NO_TOKEN
//! [`ui.old_format`]: codes::UI_OLD_FORMAT
//! [`ui.syntax`]: codes::UI_SYNTAX
//! [`ui.too_big`]: codes::UI_TOO_BIG
//! [`ui.too_many_nodes`]: codes::UI_TOO_MANY_NODES
//! [`ui.unbound`]: codes::UI_UNBOUND
//! [`ui.wrong_type`]: codes::UI_WRONG_TYPE

// Counting a unit test's allocations takes a global allocator: unsafe code, allowed only here.
#[cfg(test)]
#[allow(unsafe_code)]
mod allocations;
mod ast;
/// The codes of gg-ui's diagnostics and errors.
pub mod codes;
mod data;
mod diag;
mod elsewhere;
mod host;
mod input;
mod inspect;
mod layout;
mod lex;
mod library;
mod motion;
mod node;
mod paint;
mod style;
mod syntax;
mod template;
#[cfg(test)]
mod testing;
mod theme;
mod tree;
mod ui;
mod value;
mod widgets;

pub use data::{ItemWriter, ListWriter};
pub use diag::{Checked, Diagnostic};
pub use host::{
    Align, Ambient, AssetKind, Assets, By, Control, Data, Device, Edit, FontId, Frame, ImageId,
    Input, Key, Legend, Measure, Mods, Most, PadLook, Paint, Piece, Prompt, Rect, SoundId, Source,
    TextLook, UiEvent, UiValue, Way, key_of, number_of,
};
pub use inspect::{Inspected, InspectedData, InspectedNode};
pub use library::{DEFAULT_THEME, FileId, LIBRARY, Library};
pub use node::Kind;
pub use ui::UiInstance;
