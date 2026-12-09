//! Keeps docs/LUAU.md and gg-api's definitions for luau-lsp from drifting.
//!
//! docs/LUAU.md must have an entry for each key of the `gg` table, in a game's VM and a mod's. It
//! must have one for each diagnostic code these files name for a script. It must name no `gg`
//! function that isn't there.
//!
//! The definitions must declare each key of `gg` and of `vector`, and no other.

use std::collections::BTreeSet;

use mlua::{Table, Value as Lua_};

use super::{Held, Host, Scripts};
use crate::grant::Grant;

/// docs/LUAU.md, the reference.
const REFERENCE: &str = include_str!("../../../../docs/LUAU.md");

/// gg-api's definitions of the API, for luau-lsp.
const DEFINITIONS: &str = include_str!("../../../gg-api/src/gg.d.luau");

/// The keys of `gg` that are tables of functions.
const TABLES: [&str; 3] = ["action", "quat", "ui"];

/// The sources whose diagnostic codes a script or mod load can see.
const SOURCES: [&str; 16] = [
    include_str!("mod.rs"),
    include_str!("api.rs"),
    include_str!("events.rs"),
    include_str!("saves.rs"),
    include_str!("compile.rs"),
    include_str!("fields.rs"),
    include_str!("host.rs"),
    include_str!("mods.rs"),
    include_str!("data.rs"),
    include_str!("factory.rs"),
    include_str!("entities.rs"),
    include_str!("contacts.rs"),
    include_str!("finding.rs"),
    include_str!("random.rs"),
    include_str!("ui.rs"),
    include_str!("../grant.rs"),
];

/// Each key of `gg` in `host`'s VM. Keys of its tables are written like `quat.identity` and
/// `ui.set`.
fn keys(host: &Host) -> BTreeSet<String> {
    keys_of(host, "gg")
}

/// Each key of the global table `global` in `host`'s VM, as [`keys`] writes them.
fn keys_of(host: &Host, global: &str) -> BTreeSet<String> {
    let gg: Table = host.lua.globals().get(global).expect("the global table");
    let mut keys = BTreeSet::new();
    for pair in gg.pairs::<String, Lua_>() {
        let (key, value) = pair.expect("a string key");
        if let Lua_::Table(inner) = value {
            for pair in inner.pairs::<String, Lua_>() {
                keys.insert(format!("{key}.{}", pair.expect("a string key").0));
            }
        } else {
            keys.insert(key);
        }
    }
    keys
}

/// The names `text` gives `gg` (`gg.spawn`, `gg.quat.rotate`, `gg.ui.set`), without the `gg.`.
fn mentioned(text: &str) -> BTreeSet<String> {
    let name = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_';
    let mut found = BTreeSet::new();
    for (at, _) in text.match_indices("gg.") {
        let before = text[..at].chars().next_back();
        if before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            continue;
        }
        let rest = &text[at + 3..];
        // The definitions' file, `gg.d.luau`, isn't a function.
        if rest.starts_with("d.luau") {
            continue;
        }
        let end = rest.find(|c| !name(c)).unwrap_or(rest.len());
        let head = &rest[..end];
        if head.is_empty() {
            continue;
        }
        let after = rest[end..].strip_prefix('.');
        match after {
            Some(sub)
                if TABLES.contains(&head) && sub.starts_with(|c: char| c.is_ascii_lowercase()) =>
            {
                let end = sub.find(|c| !name(c)).unwrap_or(sub.len());
                found.insert(format!("{head}.{}", &sub[..end]));
            }
            _ => {
                found.insert(head.to_owned());
            }
        }
    }
    found
}

/// The keys the definitions give the global table `global`, as [`keys`] writes them.
///
/// Its entries are the lines `    name: ...` of its `declare global: {` block, and of a table
/// entry's block, `        name: ...` under `    head: {`.
fn declared(global: &str) -> BTreeSet<String> {
    let start = format!("declare {global}: {{");
    let lines = DEFINITIONS
        .lines()
        .skip_while(|line| *line != start)
        .skip(1);
    let mut keys = BTreeSet::new();
    let mut head = None;
    for line in lines.take_while(|line| *line != "}") {
        let name = |line: &str| line.split_once(':').map(|(name, _)| name.to_owned());
        if let Some(entry) = line.strip_prefix("        ") {
            if let (Some(head), Some(name)) = (&head, name(entry))
                && !entry.starts_with("--")
            {
                keys.insert(format!("{head}.{name}"));
            }
        } else if let Some(entry) = line.strip_prefix("    ")
            && !entry.starts_with("--")
            && let Some(name) = name(entry)
        {
            head = entry.ends_with('{').then(|| name.clone());
            if head.is_none() {
                keys.insert(name);
            }
        }
    }
    keys
}

/// A game's VM, and a mod's.
fn hosts() -> [Host; 2] {
    let held = Held::new("reference".to_owned(), Grant::default());
    let game = Scripts::new().expect("Luau starts");
    let game = std::rc::Rc::try_unwrap(game.host).ok().expect("one owner");
    [
        game.into_inner(),
        Host::new(Some((held, 1 << 20))).expect("Luau starts"),
    ]
}

#[test]
fn docs_luau_has_an_entry_for_each_gg_function_and_none_for_one_that_is_gone() {
    let documented = mentioned(REFERENCE);
    let [game, held] = hosts();
    let keys = keys(&game);
    assert_eq!(keys, self::keys(&held), "a mod's VM has the game's gg");
    let missing: Vec<&String> = keys.difference(&documented).collect();
    assert!(
        missing.is_empty(),
        "docs/LUAU.md has no `gg.<name>` entry for: {missing:?}"
    );
    // `gg.quat` and `gg.ui` themselves are keys of `gg`. They are tables, and their own keys are
    // listed.
    let stale: Vec<&String> = documented
        .iter()
        .filter(|name| !TABLES.contains(&name.as_str()) && !keys.contains(*name))
        .collect();
    assert!(
        stale.is_empty(),
        "docs/LUAU.md names `gg` functions that aren't there: {stale:?}"
    );
}

#[test]
fn docs_luau_names_each_diagnostic_code_a_script_or_a_mod_s_load_can_see() {
    let mut codes = BTreeSet::new();
    for source in SOURCES {
        // What the tests assert isn't what scripts see: `script.not_stopped` is the debugger's.
        let source = source
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .unwrap_or(source);
        // Each code of those areas whose constant the source names, as `codes::MOD_BAD`.
        for &(code, _) in crate::codes::ALL {
            let text = code.as_str();
            let Some((area, _)) = text.split_once('.') else {
                continue;
            };
            if !["script", "mod", "grant"].contains(&area) {
                continue;
            }
            let constant = format!("codes::{}", text.to_uppercase().replace('.', "_"));
            let named = source.match_indices(&constant).any(|(at, _)| {
                let after = source[at + constant.len()..].chars().next();
                !after.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
            });
            if named {
                codes.insert(text.to_owned());
            }
        }
    }
    assert!(codes.len() >= 20, "found the codes: {codes:?}");
    let missing: Vec<&String> = codes
        .iter()
        .filter(|code| !REFERENCE.contains(&format!("`{code}`")))
        .collect();
    assert!(
        missing.is_empty(),
        "docs/LUAU.md doesn't name the diagnostic codes: {missing:?}"
    );
}

/// The definitions' `type`s are Luau's syntax. Its parser refuses `declare`, which only luau-lsp
/// reads.
#[test]
fn the_definitions_types_parse() {
    let [game, _] = hosts();
    let types = DEFINITIONS.split("\n\n").filter_map(|block| {
        let start = block.find("\ntype ").map(|at| at + 1);
        let start = start.or(block.starts_with("type ").then_some(0))?;
        Some(&block[start..])
    });
    let mut parsed = 0;
    for text in types {
        let read = game.lua.load(text).into_function();
        assert!(read.is_ok(), "{text}: {}", read.expect_err("refused"));
        parsed += 1;
    }
    assert!(parsed >= 10, "{parsed} types");
}

#[test]
fn the_definitions_declare_each_key_of_gg_and_vector_and_no_other() {
    let [game, _] = hosts();
    for global in ["gg", "vector"] {
        let keys = keys_of(&game, global);
        assert_eq!(
            declared(global),
            keys,
            "crates/gg-api/src/gg.d.luau declares `{global}` otherwise than the VM has it"
        );
    }
}
