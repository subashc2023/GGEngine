//! The world names nothing above it, so it can become a crate of its own.
//!
//! Each file under `src/world` is read as text. Every `crate::` path in its code and its doc links,
//! tests included, must start with a world module or a name the crate's root imports from one. No
//! `super::` path may climb out of `world`.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// The source's code with comments, strings and characters blanked to spaces, and its doc comments'
/// text on their own, each with its line.
struct Source {
    code: String,
    docs: Vec<(usize, String)>,
}

impl Source {
    fn read(text: &str) -> Self {
        let bytes = text.as_bytes();
        let mut code = String::with_capacity(text.len());
        let mut docs = Vec::new();
        let (mut at, mut line) = (0, 1);
        let blank = |code: &mut String, part: &str| {
            code.extend(part.chars().map(|c| if c == '\n' { '\n' } else { ' ' }));
        };
        while at < bytes.len() {
            let rest = &text[at..];
            let end = if rest.starts_with("//") {
                let end = rest.find('\n').unwrap_or(rest.len());
                if rest.starts_with("///") || rest.starts_with("//!") {
                    docs.push((line, rest[3..end].to_owned()));
                }
                end
            } else if rest.starts_with("/*") {
                rest.find("*/").map_or(rest.len(), |end| end + 2)
            } else if let Some(hashes) = raw_string(rest) {
                let close = format!("\"{}", "#".repeat(hashes));
                let open = hashes + 2;
                rest[open..]
                    .find(&close)
                    .map_or(rest.len(), |end| open + end + close.len())
            } else if rest.starts_with('"') {
                let mut end = 1;
                while end < rest.len() && rest.as_bytes()[end] != b'"' {
                    end += if rest.as_bytes()[end] == b'\\' { 2 } else { 1 };
                }
                (end + 1).min(rest.len())
            } else if let Some(len) = character(rest) {
                len
            } else {
                let c = rest.chars().next().expect("not at the end");
                code.push(c);
                line += usize::from(c == '\n');
                at += c.len_utf8();
                continue;
            };
            let part = &rest[..end];
            blank(&mut code, part);
            line += part.matches('\n').count();
            at += end;
        }
        Self { code, docs }
    }
}

/// The hashes of a raw string starting `text`, as `r#"`.
fn raw_string(text: &str) -> Option<usize> {
    let after = text.strip_prefix('r').or_else(|| text.strip_prefix("br"))?;
    let hashes = after.len() - after.trim_start_matches('#').len();
    let prefix = text.len() - after.len();
    after[hashes..]
        .starts_with('"')
        .then_some(hashes + prefix - 1)
}

/// The length of a character literal starting `text`, not a lifetime.
fn character(text: &str) -> Option<usize> {
    let after = text.strip_prefix('\'')?;
    let mut chars = after.char_indices();
    let (_, first) = chars.next()?;
    let len = if first == '\\' {
        after.find('\'')? + 1
    } else {
        let (next, c) = chars.next()?;
        (c == '\'').then_some(next + 1)?
    };
    Some(len + 1)
}

/// Each `crate::` path's first segment in `code`, with its line; a group's each.
fn crate_paths(code: &str) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    for (at, _) in code.match_indices("crate::") {
        let before = code[..at].chars().next_back();
        if before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$') {
            continue;
        }
        let line = code[..at].matches('\n').count() + 1;
        let rest = code[at + "crate::".len()..].trim_start();
        if let Some(group) = rest.strip_prefix('{') {
            let mut depth = 0;
            let mut start = true;
            for (i, c) in group.char_indices() {
                match c {
                    '{' => depth += 1,
                    '}' if depth == 0 => break,
                    '}' => depth -= 1,
                    ',' if depth == 0 => start = true,
                    c if start && (c.is_alphanumeric() || c == '_') => {
                        start = false;
                        found.push((line, ident(&group[i..])));
                    }
                    _ => {}
                }
            }
        } else {
            found.push((line, ident(rest)));
        }
    }
    found
}

fn ident(text: &str) -> String {
    let end = text
        .find(|c: char| !(c.is_alphanumeric() || c == '_'))
        .unwrap_or(text.len());
    text[..end].to_owned()
}

/// Each `super::` chain in `code` that climbs more than `depth` modules, with its line.
fn climbs(code: &str, depth: usize) -> Vec<usize> {
    let modules = inline_modules(code);
    let mut found = Vec::new();
    for (at, _) in code.match_indices("super::") {
        let before = code[..at].trim_end();
        if before.ends_with("::") {
            continue;
        }
        let chain = code[at..]
            .split("::")
            .take_while(|part| part.trim() == "super");
        // Inside an inline module, a chain climbs that module first.
        let inline = modules.iter().filter(|range| range.contains(&at)).count();
        if chain.count() > depth + inline {
            found.push(code[..at].matches('\n').count() + 1);
        }
    }
    found
}

/// Where each inline `mod name { .. }` block of `code` is.
fn inline_modules(code: &str) -> Vec<std::ops::Range<usize>> {
    let mut open: Vec<Option<usize>> = Vec::new();
    let mut modules = Vec::new();
    for (i, c) in code.char_indices() {
        match c {
            '{' => {
                let head = &code[i.saturating_sub(128)..i];
                let mut words = head.split_whitespace().rev();
                let name = words.next().unwrap_or_default();
                let named = name.chars().all(|c| c.is_alphanumeric() || c == '_');
                open.push((named && words.next() == Some("mod")).then_some(i));
            }
            '}' => {
                if let Some(Some(start)) = open.pop() {
                    modules.push(start..i);
                }
            }
            _ => {}
        }
    }
    modules
}

/// The names `use` declarations in `code` bring in from `module` or one of `modules`: each item's
/// last segment, or its alias.
fn imported(code: &str, modules: &BTreeSet<String>) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for statement in code.split(';') {
        // Past its attributes, such as `#[doc(inline)]`.
        let statement = statement.rsplit(']').next().unwrap_or(statement).trim();
        let Some(tree) = statement
            .split_once("use ")
            .filter(|(before, _)| before.trim().is_empty() || before.trim().starts_with("pub"))
            .map(|(_, tree)| tree)
        else {
            continue;
        };
        for path in expand(tree) {
            let parts: Vec<&str> = path.split("::").map(str::trim).collect();
            let first = parts.first().copied().unwrap_or_default();
            let from_world = first == "world" || modules.contains(first);
            if from_world && let Some(last) = parts.last() {
                let name = last.rsplit(" as ").next().unwrap_or(last).trim();
                if name != "self" && name != "*" {
                    names.insert(name.to_owned());
                }
            }
        }
    }
    names
}

/// The paths a use tree names.
fn expand(tree: &str) -> Vec<String> {
    let tree: String = tree.split_whitespace().collect::<Vec<_>>().join(" ");
    let Some(open) = tree.find('{') else {
        return vec![tree];
    };
    let (head, body) = (
        &tree[..open],
        &tree[open + 1..tree.rfind('}').unwrap_or(tree.len())],
    );
    let mut items = Vec::new();
    let (mut depth, mut start) = (0, 0);
    for (i, c) in body.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            ',' if depth == 0 => {
                items.push(&body[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    items.push(&body[start..]);
    let items = items
        .into_iter()
        .map(str::trim)
        .filter(|item| !item.is_empty());
    items
        .flat_map(|item| expand(item).into_iter().map(|path| format!("{head}{path}")))
        .collect()
}

fn files(folder: &Path, out: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(folder).expect("the world's sources list");
    for entry in entries {
        let path = entry.expect("a source lists").path();
        if path.is_dir() {
            files(&path, out);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            out.push(path);
        }
    }
}

/// The names a world file may start a `crate::` path with: the world's modules and the root's
/// own functions, and what the crate's root imports from them.
fn allowed(src: &Path) -> BTreeSet<String> {
    let world = Source::read(&fs::read_to_string(src.join("world/mod.rs")).expect("read"));
    let mut modules = BTreeSet::new();
    for line in world.code.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        let item = words.iter().position(|&word| word == "mod" || word == "fn");
        if let Some(name) = item.and_then(|at| words.get(at + 1)) {
            modules.insert(ident(name));
        }
    }
    let root = Source::read(&fs::read_to_string(src.join("lib.rs")).expect("read"));
    let mut allowed = imported(&root.code, &modules);
    allowed.extend(modules);
    allowed
}

#[test]
fn names_nothing_above() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let allowed = allowed(&src);
    for name in ["World", "Entity", "Transform", "Tick", "ecs", "cut"] {
        assert!(allowed.contains(name), "{name} is the world's: {allowed:?}");
    }
    let mut paths = Vec::new();
    files(&src.join("world"), &mut paths);
    paths.sort();
    let mut above = Vec::new();
    for path in &paths {
        let text = fs::read_to_string(path).expect("read");
        let source = Source::read(&text);
        let shown = path.strip_prefix(&src).unwrap_or(path).display();
        let mut names = crate_paths(&source.code);
        for (line, doc) in &source.docs {
            names.extend(crate_paths(doc).into_iter().map(|(_, name)| (*line, name)));
        }
        for (line, name) in names {
            // An empty name is prose naming `crate::` itself.
            if !name.is_empty() && !allowed.contains(&name) {
                above.push(format!("{shown}:{line}: crate::{name}"));
            }
        }
        // A file's modules under `world`: `world/x.rs` and `world/x/mod.rs` are one deep.
        let relative = path.strip_prefix(src.join("world")).expect("under world");
        let mut depth = relative.components().count();
        if relative.file_name().is_some_and(|name| name == "mod.rs") {
            depth -= 1;
        }
        for line in climbs(&source.code, depth) {
            above.push(format!("{shown}:{line}: super:: out of world"));
        }
    }
    assert!(
        above.is_empty(),
        "the world names what's above it:\n{}",
        above.join("\n")
    );
}

/// The scan finds what it's for: a path above, a group's item above, and a climb out.
#[test]
fn the_scan_finds_paths_above() {
    let code = Source::read(
        "use crate::{ecs::World, layer::Tick};\n// crate::not_code\nlet s = \"crate::str\";\n\
         /// [`Camera`](crate::Camera)\nfn f() { super::super::x(); }\n",
    );
    let names: Vec<String> = crate_paths(&code.code)
        .into_iter()
        .map(|(_, n)| n)
        .collect();
    assert_eq!(names, ["ecs", "layer"]);
    let docs: Vec<String> = (code.docs.iter())
        .flat_map(|(_, doc)| crate_paths(doc))
        .map(|(_, n)| n)
        .collect();
    assert_eq!(docs, ["Camera"]);
    assert_eq!(climbs(&code.code, 1), [5]);
    assert!(climbs(&code.code, 2).is_empty());
    let inline = Source::read("mod tests {\n    use super::super::x;\n}\n");
    assert!(
        climbs(&inline.code, 1).is_empty(),
        "a test module climbs one more"
    );
    let modules = BTreeSet::from(["ecs".to_owned()]);
    let names = imported(
        "pub use ecs::{World, id::EntityId as Id};\nuse layer::Tick;",
        &modules,
    );
    assert_eq!(names, BTreeSet::from(["Id".to_owned(), "World".to_owned()]));
}
