//! The engine's codes, every crate's `codes.rs` together: no code is declared twice. Games' codes
//! are their own, outside it.
//!
//! The test lives in gg-diag because no crate sees all the others.
//!
//! - Each crate that declares codes depends on gg-diag. So gg-diag can't depend on them, tests
//!   included (ARCHITECTURE.md's Layering rules).
//! - No crate above depends on all of them: `gg` builds without gg-engine, and the tools' and the
//!   editor's codes are in executables no crate links.
//!
//! So the test compiles each `codes.rs` itself, through `include!`, and walks the engine's members
//! for any it doesn't include.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use gg_diag::{Code, is_code};

mod cook {
    include!("../../../tools/cook/src/codes.rs");
}

mod editor {
    include!("../../../apps/editor/src/codes.rs");
}

mod gg {
    include!("../../../tools/gg/src/codes.rs");
}

mod gg_api {
    include!("../../gg-api/src/codes.rs");
}

mod gg_art {
    include!("../../../tools/art/src/codes.rs");
}

mod gg_core {
    include!("../../gg-core/src/codes.rs");
}

mod gg_engine {
    include!("../../gg-engine/src/codes.rs");
}

mod gg_gpu {
    include!("../../gg-gpu/src/codes.rs");
}

mod gg_relay {
    include!("../../gg-relay/src/codes.rs");
}

mod gg_renderer {
    include!("../../gg-renderer/src/codes.rs");
}

mod gg_sim {
    include!("../../gg-sim/src/codes.rs");
}

mod gg_ui {
    include!("../../gg-ui/src/codes.rs");
}

mod gg_world {
    include!("../../gg-world/src/codes.rs");
}

/// Each crate that declares codes, by its folder from the workspace's root, with its codes.
const CRATES: &[(&str, &[(Code, &str)])] = &[
    ("apps/editor", editor::ALL),
    ("crates/gg-api", gg_api::ALL),
    ("crates/gg-core", gg_core::ALL),
    ("crates/gg-engine", gg_engine::ALL),
    ("crates/gg-gpu", gg_gpu::ALL),
    ("crates/gg-relay", gg_relay::ALL),
    ("crates/gg-renderer", gg_renderer::ALL),
    ("crates/gg-sim", gg_sim::ALL),
    ("crates/gg-ui", gg_ui::ALL),
    ("crates/gg-world", gg_world::ALL),
    ("tools/art", gg_art::ALL),
    ("tools/cook", cook::ALL),
    ("tools/gg", gg::ALL),
];

/// The folders that hold the engine's members.
///
/// `games` isn't one: a game's codes are its own, which the engine's registry doesn't hold.
const MEMBERS: [&str; 3] = ["crates", "apps", "tools"];

#[test]
fn every_crate_s_codes_are_here() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut found = Vec::new();
    for folder in MEMBERS {
        let members = fs::read_dir(root.join(folder)).expect("the members' folder lists");
        for member in members {
            let member = member.expect("a member's folder lists").file_name();
            let member = format!("{folder}/{}", member.to_string_lossy());
            if root.join(&member).join("src/codes.rs").is_file() {
                found.push(member);
            }
        }
    }
    found.sort();
    let mut here: Vec<String> = CRATES
        .iter()
        .map(|(crate_, _)| (*crate_).to_owned())
        .collect();
    here.sort();
    assert_eq!(
        found, here,
        "each crate's `src/codes.rs` is included in gg-diag's tests/registry.rs, and named in \
         `CRATES`"
    );
}

#[test]
fn no_two_crates_declare_one_code() {
    let mut declared: BTreeMap<&str, &str> = BTreeMap::new();
    for &(crate_, codes) in CRATES {
        for &(code, meaning) in codes {
            let code = code.as_str();
            assert!(
                is_code(code),
                "{crate_}'s `{code}` isn't `area.name` in snake_case"
            );
            assert!(
                !meaning.is_empty() && !meaning.contains('\n'),
                "{crate_}'s `{code}` says what it means in a line"
            );
            if let Some(other) = declared.insert(code, crate_) {
                panic!("`{code}` is declared by both {other} and {crate_}: keep it in one");
            }
        }
    }
}
