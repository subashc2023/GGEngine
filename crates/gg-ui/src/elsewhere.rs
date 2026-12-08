//! What CSS, HTML and other UI languages call things, and what to write here for each.
//!
//! People and agents bring those names along. Only messages read these tables.

/// `name` as the tables have it: `font-size`, `fontSize` and `font_size` are one.
fn plain(name: &str) -> String {
    let mut plain = String::new();
    for c in name.chars() {
        if c.is_ascii_uppercase() && !plain.is_empty() && !plain.ends_with('_') {
            plain.push('_');
        }
        plain.push(match c {
            '-' => '_',
            c => c.to_ascii_lowercase(),
        });
    }
    plain
}

/// What to write for a property called `name` elsewhere.
pub(crate) fn property(name: &str) -> Option<&'static str> {
    Some(match &*plain(name) {
        "background" | "background_color" | "bg" => "a node's background is its `fill`",
        "color" | "colour" => {
            "a node's background is its `fill`, and its text's color `text.color`"
        }
        "text_color" | "font_color" => "a text's color is its `text.color`",
        "font" | "font_family" => "a text's font is its `text.font`",
        "font_size" => "a text's size is its `text.size`",
        "font_weight" | "font_style" | "bold" => {
            "a weight is a font of its own: `text.font: $font.strong`"
        }
        "size" => "a text's size is its `text.size`, and a node's its `width` and `height`",
        "text_align" => "where a text's lines go is its `text.align`",
        "text_transform" | "case" => "a text's capitals are its `text.case`",
        "letter_spacing" | "tracking" => "the room between letters is `text.tracking`, in ems",
        "line_height" => "the room between lines is `text.line`, in ems",
        "text_shadow" => "a text's shadow is its `text.shadow`",
        "box_shadow" | "drop_shadow" => "a node's shadow is its `shadow`: `0 8 24 #000000@0.5`",
        "visible" | "hidden" | "display" | "visibility" => {
            "a node shows or hides by `show: {name}`"
        }
        "enabled" => "a control is turned off by `disabled: {name}`",
        "alpha" | "transparency" => "how much of a node shows is its `opacity`",
        "corner_radius" | "border_radius" | "rounding" | "rounded" => {
            "a node's corners have a `radius`"
        }
        "border_width" | "border_color" | "outline" | "stroke" => {
            "a border is both: `border: 2 $color.line`"
        }
        "spacing" => "children are spaced by `gap`",
        "margin_left" | "margin_top" | "margin_right" | "margin_bottom" => {
            "a margin's sides go together, left, top, right, bottom: `margin: 8 0 0 0`"
        }
        "padding_left" | "padding_top" | "padding_right" | "padding_bottom" => {
            "a padding's sides go together, left, top, right, bottom: `padding: 8 0 0 0`"
        }
        "flex" | "grow" | "flex_grow" | "expand" => {
            "a node fills spare room by `width: fill` or `height: fill`"
        }
        "justify" | "justify_content" | "align_items" | "align_content" => {
            "children are placed by `align`, across then down: `align: start center`"
        }
        "align_self" => "a node is placed by its `anchor`, instead of its parent's `align`",
        "left" | "top" | "right" | "bottom" | "x" | "y" | "position" => {
            "a node is placed by `anchor`, such as `anchor: end start`, and `margin`, and moved \
             from there by `offset`"
        }
        "transform" | "translate" => "a node is moved by `offset` and sized by `scale`",
        "z" | "z_index" | "z_order" | "layer" | "order" => {
            "nodes draw in the file's order, each over those before it"
        }
        "overflow" => "`clip: true` cuts what's past a node, and a `scroll` scrolls it",
        "name" | "id" | "key" => "a node's name follows its kind: `button play \"PLAY\"`",
        "class" | "class_name" => "a node has one style, by its name: `style: card`",
        "children" | "nodes" => "nodes go in the braces as they are",
        "texture" | "image" | "src" => "an image's file is its `source`",
        "label" | "title" | "content" | "caption" => {
            "a node's string follows its name: `button play \"PLAY\"`"
        }
        "placeholder" => "what a field says while it's empty is its `hint`",
        "max_length" | "maxlength" => "the most characters of a field is its `most`",
        "checked" => "whether a toggle is on is its `on`",
        "maximum" | "max_value" | "total" => "the most that a bar or a slider shows is its `max`",
        "bind" | "bound" | "model" | "v_model" => {
            "a widget is bound by braces, and what the player gives it goes into the data: \
             `value: {volume}`"
        }
        "hotkey" | "accelerator" | "access_key" | "keybind" => {
            "a button is pressed from anywhere by its `shortcut: back` or `shortcut: alt`"
        }
        "trigger" | "observe" | "depends_on" => {
            "`watch: {health}` runs the node's `pulse change` as that data changes"
        }
        "on_click" | "on_press" | "onclick" | "click" | "on_change" | "onchange" => {
            "code hears what the player does as events, each with the node's name"
        }
        "width_percent" => "half the parent's room is `width: 50%`",
        "animation" | "animate" | "duration" | "delay" | "easing" => {
            "motion goes in a style, and how long it takes is in it: `transition: ease 0.2`"
        }
        _ => return None,
    })
}

/// The kind that does what `name` does elsewhere.
pub(crate) fn kind(name: &str) -> Option<&'static str> {
    Some(match &*plain(name) {
        "panel" | "box" | "div" | "frame" | "card" | "group" => {
            "a `stack` with a `fill` is one, as is a `row` or a `column`"
        }
        "list" | "scrollview" | "scroll_view" => "a `scroll` scrolls what's in it",
        "label" | "span" | "p" | "h1" => "a `text` shows text",
        "img" | "icon" | "sprite" | "texture" => "an `image` shows a texture",
        "input" | "textbox" | "text_field" | "textfield" => "a `field` is typed into",
        "checkbox" | "switch" => "a `toggle` is on or off",
        "select" | "combobox" | "combo" => "a `dropdown` or a `stepper` chooses",
        "progress" | "progressbar" | "progress_bar" | "meter" => "a `bar` shows a share",
        "hbox" | "horizontal" | "hstack" => "a `row` goes across",
        "vbox" | "vertical" | "vstack" => "a `column` goes down",
        "overlay" | "zstack" => "a `stack` puts its children over one another",
        "gap" | "separator" => "a `spacer` is room",
        _ => return None,
    })
}

/// What to write for a statement that starts with `word` elsewhere.
pub(crate) fn statement(word: &str) -> Option<&'static str> {
    Some(match word {
        "elif" | "elseif" | "elsif" => "a second test is `else if`: `} else if gold > 10 { … }`",
        "import" | "include" | "require" => {
            "another file's styles and components come by `use \"ui/common.ui\"`"
        }
        "var" | "let" | "const" | "state" | "props" => {
            "what a file reads is declared with its default: `data { gold: 0 }`"
        }
        _ => return None,
    })
}

/// What to write for `word(…)` in a value.
pub(crate) fn function(word: &str) -> &'static str {
    match &*plain(word) {
        "rgb" | "rgba" | "hsl" | "hsla" | "color" | "vec4" => {
            "a color is in hex: `#ff0000`, or `#ff0000@0.5` with an alpha"
        }
        "linear_gradient" | "gradient" | "radial_gradient" => {
            "a shade goes from color to color: `across #000000 #ffffff`, or `down`"
        }
        "url" | "src" => {
            "an image's path is in quotes: `fill: image \"ui/frame.png\"`, or an image's `source: \
             \"ui/coin.png\"`"
        }
        "var" => "a token is read by a `$`: `$color.accent`",
        _ => {
            "a value has no functions and no arithmetic: code computes, and a token names a result"
        }
    }
}

/// Whether `field` asks elsewhere for how many items a list has.
pub(crate) fn counts(field: &str) -> bool {
    matches!(field, "length" | "len" | "size" | "num" | "total")
}

/// The hex of a color that has a name elsewhere.
pub(crate) fn color(word: &str) -> Option<&'static str> {
    Some(match word {
        "none" | "transparent" | "clear" => "#00000000",
        "black" => "#000000",
        "white" => "#ffffff",
        "gray" | "grey" => "#808080",
        "red" => "#ff0000",
        "orange" => "#ffa500",
        "yellow" => "#ffff00",
        "green" => "#008000",
        "lime" => "#00ff00",
        "cyan" | "aqua" => "#00ffff",
        "blue" => "#0000ff",
        "purple" => "#800080",
        "magenta" | "fuchsia" => "#ff00ff",
        "pink" => "#ffc0cb",
        "gold" => "#ffd700",
        "brown" => "#a52a2a",
        _ => return None,
    })
}

/// A default of the type that `word` names elsewhere, which gives data that type here.
pub(crate) fn default_of(word: &str) -> Option<&'static str> {
    Some(match &*plain(word) {
        "int" | "integer" | "uint" | "float" | "double" | "number" | "i32" | "u32" | "i64"
        | "u64" | "f32" | "f64" => "`0`",
        "string" | "str" | "text" => "`\"\"`",
        "bool" | "boolean" | "flag" => "`false`",
        "color" | "colour" => "`#ffffff`",
        "image" | "texture" | "asset" => "`image \"ui/coin.png\"`",
        "list" | "array" | "vec" => "`[ { key: 1 } ]`",
        "empty" => "`empty [ { key: 1 } ]`",
        "null" | "nil" | "none" | "undefined" | "any" => "`\"\"`, `0` or `false`",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::Kind;
    use crate::value::Prop;

    /// A name that's good here as it is has no hint, and each way to write one finds the same.
    #[test]
    fn names_are_found_however_they_are_written() {
        for name in ["font-size", "fontSize", "font_size", "FontSize"] {
            assert!(property(name).is_some_and(|hint| hint.contains("text.size")));
        }
        for prop in Prop::ALL {
            assert_eq!(property(prop.name()), None);
        }
        for known in Kind::ALL {
            assert_eq!(kind(known.name()), None);
        }
    }
}
