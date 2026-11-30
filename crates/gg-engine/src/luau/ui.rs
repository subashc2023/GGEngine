//! `gg.ui` (docs/LUAU.md): what a script sets of the UIs a layer added, by the names it added them
//! as.
//!
//! A set is queued in the world and applies once the tick has run (`World::set_ui`). What a UI
//! shows is the run's, never the world's, so a script sets it and never reads it. A mod sets no
//! UI, because no grant reaches its game's UIs.

use std::sync::Arc;

use mlua::{Lua, LuaString, Table, Value as Lua_};

use super::api::text_of;
use super::entities::{self, argument};
use super::{Shared, shared};
use crate::game_ui::UiSet;

/// Adds `gg.ui` and its functions to `gg`.
pub(super) fn install(lua: &Lua, gg: &Table) -> mlua::Result<()> {
    let ui = lua.create_table()?;
    ui.raw_set("set_text", lua.create_function(set_text)?)?;
    ui.raw_set("set_visible", lua.create_function(set_visible)?)?;
    ui.raw_set("set_disabled", lua.create_function(set_disabled)?)?;
    ui.raw_set("set_value", lua.create_function(set_value)?)?;
    ui.set_readonly(true);
    gg.raw_set("ui", ui)
}

/// A call's three arguments: the UI's name, the node's name, and what it sets.
type Args = (Lua_, Lua_, Lua_);

/// `gg.ui.set_text(ui, node, text)`: what a text, button, toggle or text field says.
fn set_text(_: &Lua, (ui, node, text): Args) -> mlua::Result<()> {
    shared(|shared| {
        let (ui, node) = names(shared, "set_text", &ui, &node)?;
        let Lua_::String(text) = text else {
            return Err(argument("`gg.ui.set_text`'s text", "a string", &text));
        };
        set(shared, ui, node, &text, false)
    })
}

/// `gg.ui.set_visible(ui, node, visible)`: whether a node and what's under it show.
fn set_visible(_: &Lua, (ui, node, visible): Args) -> mlua::Result<()> {
    shared(|shared| {
        let (ui, node) = names(shared, "set_visible", &ui, &node)?;
        let visible = boolean("`gg.ui.set_visible`'s visibility", &visible)?;
        shared
            .world
            .borrow_mut()
            .set_ui(ui, node, UiSet::Visible(visible));
        Ok(())
    })
}

/// `gg.ui.set_disabled(ui, node, disabled)`: whether a button or widget is disabled.
fn set_disabled(_: &Lua, (ui, node, disabled): Args) -> mlua::Result<()> {
    shared(|shared| {
        let (ui, node) = names(shared, "set_disabled", &ui, &node)?;
        let disabled = boolean("`gg.ui.set_disabled`'s disabling", &disabled)?;
        shared
            .world
            .borrow_mut()
            .set_ui(ui, node, UiSet::Disabled(disabled));
        Ok(())
    })
}

/// `gg.ui.set_value(ui, node, value)`: what a widget holds.
///
/// - A number is a slider's, or a drop-down's choice counted from 0.
/// - A boolean is a toggle's.
/// - A string is a text field's.
fn set_value(_: &Lua, (ui, node, value): Args) -> mlua::Result<()> {
    shared(|shared| {
        let (ui, node) = names(shared, "set_value", &ui, &node)?;
        let set = match value {
            Lua_::Integer(number) => UiSet::Number(number as f64),
            Lua_::Number(number) => UiSet::Number(number),
            Lua_::Boolean(on) => UiSet::On(on),
            Lua_::String(text) => return set(shared, ui, node, &text, true),
            other => {
                let expected = "a number, a boolean or a string";
                return Err(argument("`gg.ui.set_value`'s value", expected, &other));
            }
        };
        shared.world.borrow_mut().set_ui(ui, node, set);
        Ok(())
    })
}

/// The UI's and node's names, `ui` and `node`, that `gg.ui.<call>` sets, once it may.
///
/// Fails with:
///
/// - `script.loading`: called as a chunk runs, because a chunk runs again as a lockstep joiner
///   loads it.
/// - `mod.ungranted`: called by a mod.
/// - `script.bad_argument`: a name that isn't a string.
///
/// Also fails as mlua does for a name that isn't UTF-8.
fn names(
    shared: &Shared,
    call: &str,
    ui: &Lua_,
    node: &Lua_,
) -> mlua::Result<(Arc<str>, Arc<str>)> {
    entities::ticking(shared, "sets a UI")?;
    if let Some(held) = &shared.held {
        let message = format!(
            "mod `{}` set a UI by `gg.ui.{call}`: a mod sets none, as no grant reaches its game's \
             UIs",
            held.name
        );
        return Err(mlua::Error::external(gg_core::Error::new(
            "mod.ungranted",
            message,
        )));
    }
    let named = |what: &str, value: &Lua_| match value {
        Lua_::String(name) => text_of(shared, name),
        other => Err(argument(
            &format!("`gg.ui.{call}`'s {what}"),
            &format!("a {what}'s name"),
            other,
        )),
    };
    Ok((named("UI", ui)?, named("node", node)?))
}

/// Queues setting node `node` of UI `ui` to `text`.
///
/// `text` is what the node says, or a text field's value if `typed`.
///
/// Fails as mlua does for text that isn't UTF-8.
fn set(
    shared: &Shared,
    ui: Arc<str>,
    node: Arc<str>,
    text: &LuaString,
    typed: bool,
) -> mlua::Result<()> {
    let text = text.to_str()?;
    let set = if typed {
        UiSet::Typed(&text)
    } else {
        UiSet::Text(&text)
    };
    shared.world.borrow_mut().set_ui(ui, node, set);
    Ok(())
}

/// `value` as a boolean, for argument `what`.
///
/// Fails with `script.bad_argument` for a value of another kind.
fn boolean(what: &str, value: &Lua_) -> mlua::Result<bool> {
    match value {
        Lua_::Boolean(value) => Ok(*value),
        other => Err(argument(what, "a boolean", other)),
    }
}

#[cfg(test)]
mod tests {
    use gg_core::Error;
    use mlua::FromLuaMulti;

    use super::super::host::lent;
    use super::super::{BUDGET, Held, Host};
    use super::*;
    use crate::World;
    use crate::grant::Grant;

    /// Runs `text` in `host`'s VM with `world` lent, as a tick does.
    fn call<R: FromLuaMulti>(host: &mut Host, world: &mut World, text: &str) -> mlua::Result<R> {
        let Host { lua, shared, .. } = host;
        lent(shared, world, || {
            shared.budget.set(BUDGET);
            lua.load(text).call(())
        })
    }

    fn code<R>(ran: mlua::Result<R>) -> Option<&'static str> {
        let error = ran.err()?;
        error.downcast_ref::<Error>().map(Error::code)
    }

    /// Each call queues its set in the world, in order, keeping each name once.
    #[test]
    fn a_script_queues_what_it_sets_of_a_ui() {
        let mut host = Host::new(None).expect("Luau starts");
        let mut world = World::default();
        let text = "gg.ui.set_text(\"hud\", \"gold\", `GOLD {30}`)\n\
                    gg.ui.set_visible(\"hud\", \"over\", false)\n\
                    gg.ui.set_disabled(\"hud\", \"start\", true)\n\
                    gg.ui.set_value(\"hud\", \"volume\", 0.25)\n\
                    gg.ui.set_value(\"hud\", \"difficulty\", 2)\n\
                    gg.ui.set_value(\"hud\", \"sound\", true)\n\
                    gg.ui.set_value(\"hud\", \"player\", \"ADA\")";
        call::<()>(&mut host, &mut world, text).expect("set");
        let expected = [
            ("gold", UiSet::Text("GOLD 30")),
            ("over", UiSet::Visible(false)),
            ("start", UiSet::Disabled(true)),
            ("volume", UiSet::Number(0.25)),
            ("difficulty", UiSet::Number(2.0)),
            ("sound", UiSet::On(true)),
            ("player", UiSet::Typed("ADA")),
        ];
        let expected: Vec<_> = (expected.into_iter())
            .map(|(node, set)| ("hud", node, set))
            .collect();
        assert_eq!(world.ui_sets(), expected);
        let names = host.shared.names.borrow();
        let kept: Vec<&str> = names.iter().map(|(_, name)| &**name).collect();
        let nodes = [
            "gold",
            "over",
            "start",
            "volume",
            "difficulty",
            "sound",
            "player",
        ];
        assert_eq!(kept, [&["hud"][..], &nodes].concat());
    }

    /// Arguments of other kinds are refused. A mod's set is refused too, at any grant.
    #[test]
    fn sets_a_ui_can_t_take_are_refused() {
        let mut host = Host::new(None).expect("Luau starts");
        let mut world = World::default();
        for text in [
            "gg.ui.set_text(1, \"gold\", \"GOLD\")",
            "gg.ui.set_text(\"hud\", nil, \"GOLD\")",
            "gg.ui.set_text(\"hud\", \"gold\", 30)",
            "gg.ui.set_visible(\"hud\", \"over\", 0)",
            "gg.ui.set_disabled(\"hud\", \"start\", nil)",
            "gg.ui.set_value(\"hud\", \"volume\", {})",
        ] {
            let ran = call::<()>(&mut host, &mut world, text);
            assert_eq!(code(ran), Some("script.bad_argument"), "{text}");
        }
        assert!(world.ui_sets().is_empty());
        let grant = Grant::parse(["write"]).expect("capabilities");
        let held = Held::new("skin".to_owned(), grant);
        let mut modded = Host::new(Some((held, 1 << 24))).expect("Luau starts");
        let text = "gg.ui.set_text(\"hud\", \"gold\", \"GOLD\")";
        let ran = call::<()>(&mut modded, &mut world, text);
        assert_eq!(code(ran), Some("mod.ungranted"));
    }
}
