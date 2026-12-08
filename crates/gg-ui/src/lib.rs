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
//! - A **theme** (`.theme`) is named values, its tokens. One theme is the run's, over the engine's
//!   default.
//! - A **style** says how nodes look in each state, how they move, and what they sound like.
//! - A **component** is a piece of tree with parameters.
//!
//! Three marks have one meaning each: braces read data (`{gold}`), `$` reads the theme
//! (`$color.accent`), and a bare word is a literal (`fill`).
//!
//! # A whole file
//!
//! ```ui
//! // ui/hud.ui
//! data {
//!     gold: 0
//!     health: 1.0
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
//!             button slot { width: 72; height: 72; fill: $color.surface
//!                 image { source: {slot.icon}; width: 48; height: 48 }
//!                 text "{slot.count}" { show: {slot.count > 1} }
//!             }
//!         }
//!     }
//!     bar health { style: hud.health; value: {health}; flag low: {health < 0.25} }
//! }
//! ```
//!
//! Its code sets `gold`, `health` and `slots` each frame, and hears `Pressed("slot:1")`.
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
//! focus: play                           the node focused first
//! wasd: true                            W, A, S and D move the focus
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
//! - In a `stack`, `align` is `center center` by default. One word of `align` or `anchor` is for
//!   both ways.
//! - `fill` shares out the room that a row's or a column's other children leave. The other way, and
//!   in a stack, it takes all the room.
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
//!
//! - `opacity`, `scale` and `offset` act on everything in the node, and move no other.
//! - A slice is how far in the corners reach, as a share of the texture, then how wide they draw.
//!
//! ## Text
//!
//! They go on texts, prompts and controls. A container's do nothing for the texts in it.
//!
//! | Property | Takes |
//! |---|---|
//! | `text.font` | a font: `$font.body` by default |
//! | `text.size` | a length: `$type.body` by default, times the player's text size |
//! | `text.color` | a color: `$color.text` by default |
//! | `text.case` | `upper`, `lower` or `as_written` |
//! | `text.align` | where lines go across the text's box: `start`, `center` or `end` |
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
//! | `disabled`, `selected` | controls | A flag: the node's state of that name. |
//! | `parts` | controls | `first` or `last`: where its own parts go. |
//! | `focus` | containers | `group`, then any of `wrap`, `trap` and `first NAME`. |
//! | `highlight` | containers | A component drawn under the focused child. See [Motion][m]. |
//! | `stagger` | containers | Seconds between its children's `enter`s. |
//! | `axis` | `scroll` | `down`, the default, or `across`. |
//! | `fade` | `scroll` | How far in from each edge its children fade, in canvas units. |
//! | `at` | `scroll` | How far it's scrolled, for code to scroll it. |
//! | `wrap` | `text` | `true` breaks lines at spaces to the width it's given. |
//! | `lines` | `text` | The most lines it shows. What's past them is cut with an ellipsis. |
//! | `reveal` | `text` | How many of its characters show, for text that types itself. |
//! | `source` | `image` | The texture, by path, ID or name, or data that holds one. |
//! | `fit` | `image` | `contain`, the default, `cover` or `stretch`. |
//! | `mask` | `image` | `true` draws its alpha in `tint`, so `shine` and `reveal` work on it. |
//! | `value` | `bar`, `slider` | A number. A bar's is from 0 to 1. |
//! | `min`, `max`, `step` | `slider` | Numbers: 0, 1 and 0, for no step, by default. |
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
//! A stepper without `options` shows its `text` and gives `Stepped`.
//!
//! [m]: #motion-and-sounds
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
//! - A list's items each have a `key`: a whole number or a name that no other item has. The first
//!   item names every field. It gives each its type, and its value for an item that leaves it out.
//! - Text names an image as well: `source: {slot.icon}` reads the `icon` above.
//!
//! A binding is a name, or one test of it:
//!
//! | Binding | Gives |
//! |---|---|
//! | `{gold}`, `{slot.count}` | The value. The second is a field of a `for`'s item. |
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
//! **Whose value a widget shows.** One whose value is bound (`on: {vsync}`) shows the data. After
//! input it shows the player's value until code next sets that name. So code that sets the old
//! value again puts the widget back. A widget whose value is written out, or left out, holds its
//! own.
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
//!   `else if` chains. `show` hides a node that stays made.
//! - A `for` can't go in another.
//!
//! # Components
//!
//! ```ui
//! data { gold: 250 }
//!
//! component Stat(label, value, tint = $color.text) {
//!     column {
//!         text "{label}"
//!         text "{value}" { text.color: {tint} }
//!     }
//! }
//! component Card(title) {
//!     column { padding: 24; fill: $color.surface
//!         text "{title}" { style: head }
//!         slot
//!     }
//! }
//!
//! Card { title: "PURSE"
//!     Stat { label: "GOLD"; value: "{gold}"; tint: $color.accent }
//! }
//! ```
//!
//! - An instance gives each parameter a value, a string or a binding, as a property is written. One
//!   with a default may be left out, and a default also gives the type.
//! - A component reads only its parameters, never the file's data.
//! - `slot` is where the nodes in an instance's braces go.
//! - In a `for`, `..item` gives each of the item's fields to the parameter of its name:
//!   `SettingRow { ..row }`.
//! - An instance may have a name: `Stat gold { … }`. The component's top node then has that name,
//!   and a node `plus` in it is `gold.plus`. Without one, the component's nodes keep the names it
//!   gives them.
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
//! 2. Its style's blocks for the states that hold now. From the strongest: `disabled`, `press`,
//!    `focus`, `hover`, `on`, `selected`, then flags' in the order the style writes them.
//! 3. Its style's own properties.
//! 4. The style its style extends, the same way, and so on up.
//! 5. The property's default.
//!
//! There are no selectors. Nothing is inherited down the tree, except that `opacity`, `scale` and
//! `offset` act on everything in a node.
//!
//! - **A node has the states of its control**, the button or widget at or above it. So a label in a
//!   focused row is `focus` too. A node outside every control has only its flags.
//! - A flag is a state of one node's own: `flag low: {health < 0.25}`, and a block `low { … }` in
//!   its style.
//! - `pad` and `keys` hold everywhere, as the device last used. They rank among flags.
//! - A style may extend the one it replaces: `style button: button { … }`.
//!
//! A widget's parts are styled by `part` blocks, each a small style with states of its own. A part
//! has its widget's states and flags.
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
//! | `prompt` | `cap` |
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
//! | `sound.E: NAME` | The sound of an event. `back` has one too. Code moving the focus has none. |
//!
//! - A motion is `none`; `ease S`, S seconds, with `smooth` (the default), `arrive` or `linear`
//!   after it; or `spring R`, most of the way in 3/R seconds and never past. A block without one
//!   eases over 0.2 s, and a loop without a `period` takes 2 s.
//! - Events are `press`, `change`, `focus` and `deny`. `change` is the control's value changing. On
//!   a node outside every control, it's the node's own text or value.
//! - Paint and text properties move, except `text.font`, `text.case`, `text.align`, `text.line` and
//!   an image as a fill. Layout's don't.
//! - A style's `enter`, `leave`, `loop` or pulse of an event replaces the whole block of the style
//!   it extends.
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
//! whose `selected` holds. The component is one node and what's in it, with no buttons or widgets.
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
//! | `title`, `head`, `body` | Text: a game's title, small with a flag `small`; a heading; prose. |
//! | `title.prompt` | A line under a title that breathes. |
//! | `menu.item`, `menu.highlight` | A menu's entries, and what's behind the focused one. |
//! | `tab`, `tab.underline` | Tabs, and the line under the selected one. |
//! | `setting.row`, `setting.label`, `setting.number` | A widget as a row of settings, and in it. |
//! | `fade` | Anything that fades in and out as it comes and goes. |
//!
//! | Components | Are |
//! |---|---|
//! | `MenuHighlight`, `TabUnderline` | Highlights for a menu and for tabs. |
//! | `SettingRow(label, shape, text, fraction, on, enabled)` | A toggle, a choice or a slider. |
//! | `Prompt(control, label)` | A key or a button, and what it does. |
//! | `Footer(confirm, back, alt, tabs)` | The view's prompts, each shown if it's given a label. |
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
//! - Arrows, the D-pad and the left stick move it to the nearest control that way. Tab goes through
//!   controls in the file's order. The pointer takes it along.
//! - `focus: group` keeps moves inside the container while there's a control that way. A group
//!   remembers which child had the focus. With `wrap`, a fresh press at its end goes round. With
//!   `trap`, moves never leave. `first NAME` is where a move into it goes first.
//! - A node made by a `for` is named with its key there too: `first entry:quit`.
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
//! | `ui.syntax` | The text can't be read. Says what was expected. |
//! | `ui.old_format` | The file is in the old form, RON. |
//! | `ui.bad_name` | What can't be a name, or a button or a widget without one. |
//! | `ui.duplicate_name` | A name, a property or a block given twice. |
//! | `ui.duplicate_key` | Two items of a list with one key. |
//! | `ui.no_kind` | A node of no kind. |
//! | `ui.bad_property` | A property, a state or a part that isn't there, or that a kind lacks. |
//! | `ui.bad_value` | A value of the wrong form or out of range. |
//! | `ui.no_token` | A `$name` that no theme gives. |
//! | `ui.no_style`, `ui.no_component` | A style or a component that isn't in scope. |
//! | `ui.no_file` | A `use` of a file that can't be read. |
//! | `ui.no_node` | A `focus` or `first` that names no button or widget. |
//! | `ui.bad_param` | A parameter that's missing or isn't one, or nodes with no `slot` to go in. |
//! | `ui.cycle` | A style, a component, a token or a `use` that comes back to itself. |
//! | `ui.no_data` | A name that `data`, a list's items or a component's parameters don't have. |
//! | `ui.wrong_type` | Data of another type than is needed there. |
//! | `ui.too_many_nodes` | Past a file's nodes. As it runs, past a UI's: later items are dropped. |
//! | `ui.too_big` | Past another limit. |
//!
//! As a UI runs, [`Ui::warnings`] gives `ui.unbound` for a name that code sets and the file doesn't
//! declare, `ui.wrong_type` for a value of another type than its default, and `ui.duplicate_key`.

// Counting a unit test's allocations takes a global allocator: unsafe code, allowed only here.
#[cfg(test)]
#[allow(unsafe_code)]
mod allocations;
mod ast;
mod data;
// Only B's data and tree warn as they run.
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "B calls `Warnings`, and removes this")
)]
mod diag;
mod host;
mod input;
mod inspect;
#[allow(dead_code, reason = "C writes what's read here, and removes this")]
mod layout;
mod lex;
mod library;
mod motion;
#[allow(dead_code, reason = "B, C and D read these structs; G removes this")]
mod node;
mod paint;
#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "B, C and D call what only tests do yet; G removes this"
    )
)]
mod style;
mod syntax;
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "B reads what only tests do yet, and removes this")
)]
mod template;
#[cfg(test)]
mod testing;
mod theme;
#[allow(
    dead_code,
    reason = "D calls `touched` and `put_text`, and removes this"
)]
mod tree;
#[allow(dead_code, reason = "B, C and D read `UiState`; G removes this")]
mod ui;
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "D moves what only tests do yet, and removes this")
)]
mod value;
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "B makes the parts, and removes this")
)]
mod widgets;

pub use data::{ItemWriter, ListWriter};
pub use diag::{Checked, Diagnostic};
pub use host::{
    Align, Ambient, AssetKind, Assets, By, Control, Data, Device, Edit, FontId, Frame, ImageId,
    Input, Key, Measure, Mods, PadLook, Paint, Piece, Prompt, Rect, SoundId, Source, TextLook,
    UiEvent, UiValue, Way, key_of,
};
pub use inspect::{Inspected, InspectedData, InspectedNode};
pub use library::{DEFAULT_THEME, FileId, LIBRARY, Library};
pub use node::Kind;
pub use ui::Ui;
