//! The text of a recording's values: the world's value text ([`crate::reflect::text`]), and the
//! mods' lines.

pub(crate) use crate::reflect::text::*;

use crate::ecs::quote;
use crate::luau::ModText;

/// Writes the mod `text` the way a `mod` line holds it: a list of its manifest's text, then each
/// file's path and text, its data scripts' and then its scripts'.
pub(crate) fn write_mod(out: &mut String, text: &ModText) {
    out.push_str("List([String(");
    quote(out, &text.manifest);
    out.push(')');
    for (path, script) in &text.files {
        for string in [path, script] {
            out.push_str(", String(");
            quote(out, string);
            out.push(')');
        }
    }
    out.push_str("])");
}

/// Reads what [`write_mod`] wrote, by its shape, like [`read_strings`].
pub(crate) fn read_mod(text: &str) -> Option<ModText> {
    let (manifest, mut rest) = read_quoted(text.strip_prefix("List([")?)?;
    let mut files = Vec::new();
    while let Some(next) = rest.strip_prefix(", ") {
        let (path, after) = read_quoted(next)?;
        let (script, after) = read_quoted(after.strip_prefix(", ")?)?;
        files.push((path, script));
        rest = after;
    }
    (rest == "])").then_some(ModText { manifest, files })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mods_text_reads_back_by_its_shape() {
        let text = ModText {
            manifest: "(name: \"a\")\n".to_owned(),
            files: vec![("a b.luau".to_owned(), "return \"a\"\n".to_owned())],
        };
        let mut written = String::new();
        write_mod(&mut written, &text);
        assert_eq!(read_mod(&written), Some(text));
        assert_eq!(read_mod(r#"List([String("m"), String("a.luau")])"#), None);
    }
}
