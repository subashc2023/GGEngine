//! Definitions of the Luau API for luau-lsp, the Luau language server editors use.
//!
//! [`DEFINITIONS`] types the engine's calls. [`definitions`] adds a game's component types, as
//! `types` answers them, so `gg.component("Shard").angel` is an error in a `--!strict` script.
//! gg-engine's `luau::reference` test keeps them to the calls the VM has.

use crate::{FieldInfo, Shape, Type, Types};

/// The engine's definitions, where `gg.component` and `gg.declare` take any name.
pub const DEFINITIONS: &str = include_str!("gg.d.luau");

/// `gg.component`'s entry in [`DEFINITIONS`], which [`definitions`] gives an overload per type.
const COMPONENT: &str = "    component: (name: string) -> Handles,";

/// `gg.declare`'s entry in [`DEFINITIONS`], which [`definitions`] gives an overload per script's
/// type.
const DECLARE: &str =
    "    declare: (name: string, fields: Defaults, options: DeclareOptions?) -> Component,";

/// What the doc of a type a game's script declared starts with, as gg-engine's `luau::host::doc`
/// writes it. A mod's names the mod.
const SCRIPTS: &str = "Declared by `";

/// [`DEFINITIONS`] typed by a game's component types.
///
/// - `gg.component(name)` of a type returns its handles' table, by field name. A field scripts
///   can't reach has no handle.
/// - `gg.declare(name, ...)` of a type a script declared returns its handles and hooks.
/// - Other names return what [`DEFINITIONS`] says, so a script not yet loaded still checks.
pub fn definitions(types: &Types) -> String {
    let mut components = String::new();
    let mut declares = String::new();
    for component in &types.components {
        let info = types.types.iter().find(|info| info.name == component.name);
        let fields = match info.map(|info| &info.shape) {
            Some(Shape::Struct { fields, .. }) => handles(fields),
            _ => Vec::new(),
        };
        let name = quoted(&component.name);
        components.push_str(&format!(
            "        & ((name: {name}) -> {{ {} }})\n",
            fields.join(", ")
        ));
        if info.is_some_and(|info| info.doc.starts_with(SCRIPTS)) {
            let hooks = [
                "tick: Tick?",
                "added: Added?",
                "removed: Removed?",
                "received: Received?",
                "crafted: Crafted?",
                "arrived: Arrived?",
                "job_done: JobDone?",
            ];
            let all: Vec<String> = fields.into_iter().chain(hooks.map(String::from)).collect();
            declares.push_str(&format!(
                "        & ((name: {name}, fields: Defaults, options: DeclareOptions?) -> {{ {} }})\n",
                all.join(", ")
            ));
        }
    }
    let overloaded = |entry: &str, overloads: &str| {
        let (head, signature) = entry.split_once(": ").expect("an entry is `name: type`");
        let signature = signature.strip_suffix(',').expect("an entry ends with `,`");
        match overloads.strip_prefix("        & ") {
            None => entry.to_owned(),
            Some(overloads) => format!("{head}: {overloads}        & ({signature}),"),
        }
    };
    assert!(DEFINITIONS.contains(COMPONENT) && DEFINITIONS.contains(DECLARE));
    DEFINITIONS
        .replacen(COMPONENT, &overloaded(COMPONENT, &components), 1)
        .replacen(DECLARE, &overloaded(DECLARE, &declares), 1)
}

/// The entries `name: Field` of the fields scripts reach, as gg-engine's `luau::Field::of` has
/// them.
fn handles(fields: &[FieldInfo]) -> Vec<String> {
    let reached = |ty: &Type| match ty {
        Type::Bool
        | Type::Int { .. }
        | Type::F32
        | Type::F64
        | Type::Vec2
        | Type::Vec3
        | Type::Vec4
        | Type::Dvec3
        | Type::Quat
        | Type::Entity => true,
        Type::Option(inner) => matches!(**inner, Type::Entity | Type::Vec3),
        _ => false,
    };
    let fields = fields.iter().filter(|field| reached(&field.ty));
    fields
        .map(|field| format!("{}: Field", key(&field.name)))
        .collect()
}

/// `name` as a table type's key: bare if it's a name Luau allows there, else `["name"]`.
fn key(name: &str) -> String {
    const KEYWORDS: [&str; 21] = [
        "and", "break", "do", "else", "elseif", "end", "false", "for", "function", "if", "in",
        "local", "nil", "not", "or", "repeat", "return", "then", "true", "until", "while",
    ];
    let mut chars = name.chars();
    let bare = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !KEYWORDS.contains(&name);
    match bare {
        true => name.to_owned(),
        false => format!("[{}]", quoted(name)),
    }
}

/// `text` as a Luau string literal.
fn quoted(text: &str) -> String {
    let escaped = text.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ComponentInfo, TypeInfo};

    fn field(name: &str, ty: Type) -> FieldInfo {
        FieldInfo {
            name: name.to_owned(),
            ty,
            min: None,
            max: None,
            show: Default::default(),
            doc: String::new(),
            default: None,
        }
    }

    fn component(
        name: &str,
        doc: &str,
        fields: Vec<FieldInfo>,
        tuple: bool,
    ) -> (ComponentInfo, TypeInfo) {
        let info = TypeInfo {
            name: name.to_owned(),
            doc: doc.to_owned(),
            shape: Shape::Struct { fields, tuple },
        };
        let component = ComponentInfo {
            name: name.to_owned(),
            default: None,
            refused: None,
        };
        (component, info)
    }

    /// Each type gets an overload of the fields scripts reach, and a script's type one of
    /// `gg.declare`.
    #[test]
    fn a_game_s_types_overload_component_and_declare() {
        let (components, types) = [
            component(
                "Shard",
                "A shard.",
                vec![
                    field("angle", Type::F32),
                    field("label", Type::String),
                    field("home", Type::Option(Box::new(Type::Vec3))),
                    field("end", Type::Bool),
                ],
                false,
            ),
            component("Tint", "", vec![field("0", Type::Vec4)], true),
            component(
                "Spin",
                "Declared by `scripts/spin.luau`.",
                vec![field("speed", Type::F64)],
                false,
            ),
        ]
        .into_iter()
        .unzip();
        let written = definitions(&Types {
            components,
            types,
            revision: 1,
        });
        let component = "    component: ((name: \"Shard\") -> { angle: Field, home: Field, \
                         [\"end\"]: Field })\n        \
                         & ((name: \"Tint\") -> { [\"0\"]: Field })\n        \
                         & ((name: \"Spin\") -> { speed: Field })\n        \
                         & ((name: string) -> Handles),\n";
        assert!(written.contains(component), "{written}");
        let declare = "    declare: ((name: \"Spin\", fields: Defaults, options: DeclareOptions?) \
                       -> { speed: Field, tick: Tick?, added: Added?, removed: Removed?, \
                       received: Received?, crafted: Crafted?, arrived: Arrived?, \
                       job_done: JobDone? })\n        \
                       & ((name: string, fields: Defaults, options: DeclareOptions?) -> \
                       Component),\n";
        assert!(written.contains(declare), "{written}");
    }

    /// Without types, the definitions are the engine's.
    #[test]
    fn no_types_leave_the_engine_s_definitions() {
        let types = Types {
            components: Vec::new(),
            types: Vec::new(),
            revision: 0,
        };
        assert_eq!(definitions(&types), DEFINITIONS);
    }
}
