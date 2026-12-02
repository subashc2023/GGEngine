//! `gg.ui` (docs/LUAU.md): what a script sets of the UIs a layer added, by the names it added them
//! as, and what players pressed and changed of them.
//!
//! - A set is queued in the world and applies once the tick has run (`World::set_ui`). What a UI
//!   shows is the run's, never the world's, so a script sets it and never reads it.
//! - What players pressed and changed is the tick's input (the crate's `player_input` module),
//!   which every run of the tick reads alike.
//! - A mod neither sets nor reads a UI, because no grant reaches its game's UIs.

use std::sync::Arc;

use gg_core::math::{Vec2, Vec4};
use mlua::{FromLuaMulti, Function, Lua, LuaString, Table, Value as Lua_};

use super::action::player_of;
use super::api::text_of;
use super::entities::{self, argument};
use super::{Shared, shared};
use crate::World;
use crate::game_ui::UiSet;
use crate::player_input::UiChange;

/// The UIs' nodes and the actions a VM's scripts read, each queued once for the run to check
/// (`World::read_ui`, `World::read_action`).
///
/// A check only warns, so it never feeds the world. Past [`READ`] of either, no more are checked.
#[derive(Default)]
pub(super) struct Read {
    nodes: Vec<(Arc<str>, Arc<str>)>,
    actions: Vec<Arc<str>>,
}

/// The most UIs' nodes, and the most actions, a VM queues to check.
const READ: usize = 256;

impl Read {
    /// Queues node `node` of UI `ui` in `world` for the run to check, unless it was before.
    ///
    /// Allocates only as it queues.
    fn node(&mut self, world: &mut World, ui: &Arc<str>, node: &Arc<str>) {
        let same = |name: &Arc<str>, other: &Arc<str>| Arc::ptr_eq(name, other) || name == other;
        let mut nodes = self.nodes.iter();
        if nodes.any(|(u, n)| same(u, ui) && same(n, node)) || self.nodes.len() >= READ {
            return;
        }
        self.nodes.push((Arc::clone(ui), Arc::clone(node)));
        world.read_ui(Arc::clone(ui), Arc::clone(node));
    }

    /// Queues action `action` in `world` for the run to check, unless it was before.
    ///
    /// Allocates only as it queues.
    pub(super) fn action(&mut self, world: &mut World, action: &Arc<str>) {
        let same = |name: &Arc<str>| Arc::ptr_eq(name, action) || name == action;
        if self.actions.iter().any(same) || self.actions.len() >= READ {
            return;
        }
        self.actions.push(Arc::clone(action));
        world.read_action(Arc::clone(action));
    }
}

/// Adds `gg.ui` and its functions to `gg`.
pub(super) fn install(lua: &Lua, gg: &Table) -> mlua::Result<()> {
    let ui = lua.create_table()?;
    ui.raw_set("set_text", lua.create_function(set_text)?)?;
    ui.raw_set("set_visible", lua.create_function(set_visible)?)?;
    ui.raw_set("set_disabled", lua.create_function(set_disabled)?)?;
    ui.raw_set("set_value", lua.create_function(set_value)?)?;
    ui.raw_set("set_offset", lua.create_function(set_offset)?)?;
    ui.raw_set("set_fill", lua.create_function(set_fill)?)?;
    ui.raw_set("set_reveal", lua.create_function(set_reveal)?)?;
    ui.raw_set("set_color", lua.create_function(set_color)?)?;
    ui.raw_set("set_image", lua.create_function(set_image)?)?;
    ui.raw_set("set_focus", lua.create_function(set_focus)?)?;
    ui.raw_set("pressed", lua.create_function(pressed)?)?;
    ui.raw_set("changed", lua.create_function(changed)?)?;
    ui.raw_set("of", lua.create_function(of)?)?;
    ui.set_readonly(true);
    gg.raw_set("ui", ui)
}

/// The registry's table of `gg.ui.of`'s tables, by player.
const OF: &str = "gg.ui.of";

/// `gg.ui.of(player)`: `gg.ui`'s setters, whose sets only `player`'s run applies.
///
/// A VM makes each player's table once and keeps it, so a call after the first allocates nothing.
/// Fails with `script.bad_argument` for a player that isn't a whole number from 0 to 255.
fn of(lua: &Lua, player: Lua_) -> mlua::Result<Table> {
    let player = player_of(&player, "`gg.ui.of`'s player")?;
    let kept = match lua.named_registry_value::<Option<Table>>(OF)? {
        Some(kept) => kept,
        None => {
            let kept = lua.create_table()?;
            lua.set_named_registry_value(OF, &kept)?;
            kept
        }
    };
    if let Some(table) = kept.raw_get::<Option<Table>>(player)? {
        return Ok(table);
    }
    let table = lua.create_table()?;
    table.raw_set("set_text", bound(lua, player, set_text)?)?;
    table.raw_set("set_visible", bound(lua, player, set_visible)?)?;
    table.raw_set("set_disabled", bound(lua, player, set_disabled)?)?;
    table.raw_set("set_value", bound(lua, player, set_value)?)?;
    table.raw_set("set_offset", bound(lua, player, set_offset)?)?;
    table.raw_set("set_fill", bound(lua, player, set_fill)?)?;
    table.raw_set("set_reveal", bound(lua, player, set_reveal)?)?;
    table.raw_set("set_color", bound(lua, player, set_color)?)?;
    table.raw_set("set_image", bound(lua, player, set_image)?)?;
    table.raw_set("set_focus", bound(lua, player, set_focus)?)?;
    table.set_readonly(true);
    kept.raw_set(player, &table)?;
    Ok(table)
}

/// Setter `set`, whose sets only `player`'s run applies.
fn bound<A: FromLuaMulti + 'static>(
    lua: &Lua,
    player: u8,
    set: fn(&Lua, A) -> mlua::Result<()>,
) -> mlua::Result<Function> {
    lua.create_function(move |lua, args: A| {
        shared(|shared| {
            shared.ui_player.set(Some(player));
            Ok(())
        })?;
        let done = set(lua, args);
        shared(|shared| {
            shared.ui_player.set(None);
            Ok(())
        })?;
        done
    })
}

/// A call's three arguments: the UI's name, the node's name, and what it sets.
type Args = (Lua_, Lua_, Lua_);

/// `gg.ui.set_text(ui, node, text)`: what a text, button, toggle or text field says.
fn set_text(_: &Lua, (ui, node, text): Args) -> mlua::Result<()> {
    shared(|shared| {
        let (ui, node) = names(shared, "set_text", SETS, &ui, &node)?;
        let Lua_::String(text) = text else {
            return Err(argument("`gg.ui.set_text`'s text", "a string", &text));
        };
        set(shared, ui, node, &text, false)
    })
}

/// `gg.ui.set_visible(ui, node, visible)`: whether a node and what's under it show.
fn set_visible(_: &Lua, (ui, node, visible): Args) -> mlua::Result<()> {
    shared(|shared| {
        let (ui, node) = names(shared, "set_visible", SETS, &ui, &node)?;
        let visible = boolean("`gg.ui.set_visible`'s visibility", &visible)?;
        shared.world.borrow_mut().set_ui_for(
            shared.ui_player.get(),
            ui,
            node,
            UiSet::Visible(visible),
        );
        Ok(())
    })
}

/// `gg.ui.set_disabled(ui, node, disabled)`: whether a button or widget is disabled.
fn set_disabled(_: &Lua, (ui, node, disabled): Args) -> mlua::Result<()> {
    shared(|shared| {
        let (ui, node) = names(shared, "set_disabled", SETS, &ui, &node)?;
        let disabled = boolean("`gg.ui.set_disabled`'s disabling", &disabled)?;
        shared.world.borrow_mut().set_ui_for(
            shared.ui_player.get(),
            ui,
            node,
            UiSet::Disabled(disabled),
        );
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
        let (ui, node) = names(shared, "set_value", SETS, &ui, &node)?;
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
        let player = shared.ui_player.get();
        shared.world.borrow_mut().set_ui_for(player, ui, node, set);
        Ok(())
    })
}

/// `gg.ui.set_offset(ui, node, offset)`: how far a node and its subtree move from where layout put
/// them, a vector's `x` and `y` in canvas units, +Y down.
fn set_offset(_: &Lua, (ui, node, offset): Args) -> mlua::Result<()> {
    shared(|shared| {
        let (ui, node) = names(shared, "set_offset", SETS, &ui, &node)?;
        let Lua_::Vector(offset) = offset else {
            return Err(argument("`gg.ui.set_offset`'s offset", "a vector", &offset));
        };
        let offset = Vec2::new(offset.x(), offset.y());
        shared.world.borrow_mut().set_ui_for(
            shared.ui_player.get(),
            ui,
            node,
            UiSet::Offset(offset),
        );
        Ok(())
    })
}

/// `gg.ui.set_fill(ui, node, across, down)`: what a panel or image keeps of its laid-out size,
/// across from its left and down from its bottom, each 0 to 1. `down` is 1 if left out.
fn set_fill(_: &Lua, (ui, node, across, down): (Lua_, Lua_, Lua_, Lua_)) -> mlua::Result<()> {
    shared(|shared| {
        let (ui, node) = names(shared, "set_fill", SETS, &ui, &node)?;
        let across = number("`gg.ui.set_fill`'s fill across", &across)?;
        let down = match down {
            Lua_::Nil => 1.0,
            down => number("`gg.ui.set_fill`'s fill down", &down)?,
        };
        let fill = Vec2::new(across as f32, down as f32);
        shared
            .world
            .borrow_mut()
            .set_ui_for(shared.ui_player.get(), ui, node, UiSet::Fill(fill));
        Ok(())
    })
}

/// `gg.ui.set_focus(ui, node)`: moves the focus to a button or widget, like a menu's first choice
/// as it opens.
fn set_focus(_: &Lua, (ui, node): (Lua_, Lua_)) -> mlua::Result<()> {
    shared(|shared| {
        let (ui, node) = names(shared, "set_focus", SETS, &ui, &node)?;
        let player = shared.ui_player.get();
        (shared.world.borrow_mut()).set_ui_for(player, ui, node, UiSet::Focus);
        Ok(())
    })
}

/// `gg.ui.set_reveal(ui, node, characters)`: how many of a text's characters show, rounded down,
/// or nil for all of them.
///
/// Fails with `script.bad_argument` for a number that isn't finite.
fn set_reveal(_: &Lua, (ui, node, characters): Args) -> mlua::Result<()> {
    shared(|shared| {
        let (ui, node) = names(shared, "set_reveal", SETS, &ui, &node)?;
        let what = "`gg.ui.set_reveal`'s characters";
        let characters = match characters {
            Lua_::Nil => None,
            given => {
                let count = number(what, &given)?;
                if !count.is_finite() {
                    return Err(argument(what, "a finite number or nil", &given));
                }
                // `as` saturates: below 0 shows none, past u32's range all.
                Some(count.floor() as u32)
            }
        };
        let set = UiSet::Reveal(characters);
        let player = shared.ui_player.get();
        shared.world.borrow_mut().set_ui_for(player, ui, node, set);
        Ok(())
    })
}

/// `gg.ui.set_color(ui, node, color)`: a panel's, text's, image's or list's color, a vector of
/// linear red, green, blue and alpha.
fn set_color(_: &Lua, (ui, node, color): Args) -> mlua::Result<()> {
    shared(|shared| {
        let (ui, node) = names(shared, "set_color", SETS, &ui, &node)?;
        let Lua_::Vector(color) = color else {
            return Err(argument("`gg.ui.set_color`'s color", "a vector", &color));
        };
        let color = Vec4::new(color.x(), color.y(), color.z(), color.w());
        shared
            .world
            .borrow_mut()
            .set_ui_for(shared.ui_player.get(), ui, node, UiSet::Color(color));
        Ok(())
    })
}

/// `gg.ui.set_image(ui, node, texture)`: the texture a panel or image shows, by asset ID or path
/// from the asset root.
fn set_image(_: &Lua, (ui, node, texture): Args) -> mlua::Result<()> {
    shared(|shared| {
        let (ui, node) = names(shared, "set_image", SETS, &ui, &node)?;
        let Lua_::String(texture) = texture else {
            return Err(argument(
                "`gg.ui.set_image`'s texture",
                "a string",
                &texture,
            ));
        };
        let texture = texture.to_str()?;
        shared.world.borrow_mut().set_ui_for(
            shared.ui_player.get(),
            ui,
            node,
            UiSet::Image(&texture),
        );
        Ok(())
    })
}

/// For [`names`]: the call sets a UI.
const SETS: bool = false;

/// For [`names`]: the call reads a UI's presses or changes.
const READS: bool = true;

/// `gg.ui.pressed(ui, node)`: the player who pressed the button this tick, or nil.
///
/// If several did, it's the first in the tick's inputs: the host's before the joiner's.
fn pressed(_: &Lua, (ui, node): (Lua_, Lua_)) -> mlua::Result<Option<u8>> {
    shared(|shared| {
        let (ui, node) = names(shared, "pressed", READS, &ui, &node)?;
        let mut world = shared.world.borrow_mut();
        shared.read.borrow_mut().node(&mut world, &ui, &node);
        Ok(world.ui_pressed(&ui, &node))
    })
}

/// `gg.ui.changed(ui, node)`: what a widget holds after this tick's changes, and the player who
/// made the last; or nil.
///
/// The value is a slider's number, a toggle's boolean, a drop-down's choice from 0, or a text
/// field's string, as `gg.ui.set_value` takes them.
fn changed(lua: &Lua, (ui, node): (Lua_, Lua_)) -> mlua::Result<(Lua_, Option<u8>)> {
    shared(|shared| {
        let (ui, node) = names(shared, "changed", READS, &ui, &node)?;
        shared
            .read
            .borrow_mut()
            .node(&mut shared.world.borrow_mut(), &ui, &node);
        let world = shared.world.borrow();
        let Some((change, player)) = world.ui_changed(&ui, &node) else {
            return Ok((Lua_::Nil, None));
        };
        let value = match change {
            UiChange::Number(number) => Lua_::Number(f64::from(number)),
            UiChange::On(on) => Lua_::Boolean(on),
            UiChange::Choice(choice) => Lua_::Number(f64::from(choice)),
            UiChange::Text(text) => Lua_::String(lua.create_string(text)?),
        };
        Ok((value, Some(player)))
    })
}

/// The UI's and node's names, `ui` and `node`, that `gg.ui.<call>` names, once it may.
///
/// `reads` says whether the call reads the UI rather than setting it, for the refusals.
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
    reads: bool,
    ui: &Lua_,
    node: &Lua_,
) -> mlua::Result<(Arc<str>, Arc<str>)> {
    let (does, doing) = if reads {
        ("reads a UI", "read a UI")
    } else {
        ("sets a UI", "set a UI")
    };
    entities::ticking(shared, does)?;
    if let Some(held) = &shared.held {
        let message = format!(
            "mod `{}` {doing} by `gg.ui.{call}`: a mod neither sets nor reads one, as no grant \
             reaches its game's UIs",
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
    let player = shared.ui_player.get();
    shared.world.borrow_mut().set_ui_for(player, ui, node, set);
    Ok(())
}

/// `value` as a number, for argument `what`.
///
/// Fails with `script.bad_argument` for a value of another kind.
fn number(what: &str, value: &Lua_) -> mlua::Result<f64> {
    match *value {
        Lua_::Integer(number) => Ok(number as f64),
        Lua_::Number(number) => Ok(number),
        ref other => Err(argument(what, "a number", other)),
    }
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
                    gg.ui.set_value(\"hud\", \"player\", \"ADA\")\n\
                    gg.ui.set_offset(\"hud\", \"card\", vector.create(4, -8, 0))\n\
                    gg.ui.set_fill(\"hud\", \"health\", 0.25)\n\
                    gg.ui.set_fill(\"hud\", \"cooldown\", 1, 0.5)\n\
                    gg.ui.set_reveal(\"hud\", \"line\", 12.7)\n\
                    gg.ui.set_reveal(\"hud\", \"line\", -3)\n\
                    gg.ui.set_reveal(\"hud\", \"line\", nil)\n\
                    gg.ui.set_focus(\"hud\", \"start\")\n\
                    gg.ui.set_color(\"hud\", \"flash\", vector.create(1, 0, 0, 0.5))\n\
                    gg.ui.set_image(\"hud\", \"icon\", \"icons/heart.png\")";
        call::<()>(&mut host, &mut world, text).expect("set");
        let expected = [
            ("gold", UiSet::Text("GOLD 30")),
            ("over", UiSet::Visible(false)),
            ("start", UiSet::Disabled(true)),
            ("volume", UiSet::Number(0.25)),
            ("difficulty", UiSet::Number(2.0)),
            ("sound", UiSet::On(true)),
            ("player", UiSet::Typed("ADA")),
            ("card", UiSet::Offset(Vec2::new(4.0, -8.0))),
            ("health", UiSet::Fill(Vec2::new(0.25, 1.0))),
            ("cooldown", UiSet::Fill(Vec2::new(1.0, 0.5))),
            ("line", UiSet::Reveal(Some(12))),
            ("line", UiSet::Reveal(Some(0))),
            ("line", UiSet::Reveal(None)),
            ("start", UiSet::Focus),
            ("flash", UiSet::Color(Vec4::new(1.0, 0.0, 0.0, 0.5))),
            ("icon", UiSet::Image("icons/heart.png")),
        ];
        let expected: Vec<_> = (expected.into_iter())
            .map(|(node, set)| ("hud", node, set))
            .collect();
        assert_eq!(world.ui_sets(), expected);
        let kept = [
            "card",
            "cooldown",
            "difficulty",
            "flash",
            "gold",
            "health",
            "hud",
            "icon",
            "line",
            "over",
            "player",
            "sound",
            "start",
            "volume",
        ];
        assert_eq!(host.shared.kept(), kept);
    }

    /// `gg.ui.of(player)`'s setters queue sets for that player's run alone. Each player's table
    /// is made once.
    #[test]
    fn a_script_sets_a_ui_for_one_players_run() {
        let mut host = Host::new(None).expect("Luau starts");
        let mut world = World::default();
        let text = "local mine = gg.ui.of(1)\n\
                    mine.set_text(\"hud\", \"gold\", \"GOLD 9\")\n\
                    mine.set_fill(\"hud\", \"health\", 0.5)\n\
                    gg.ui.set_visible(\"hud\", \"over\", false)\n\
                    gg.ui.of(0).set_image(\"hud\", \"icon\", \"icons/heart.png\")\n\
                    return rawequal(mine, gg.ui.of(1)), rawequal(mine, gg.ui.of(0))";
        let same: (bool, bool) = call(&mut host, &mut world, text).expect("set");
        assert_eq!(same, (true, false));
        let nodes: Vec<_> = world
            .ui_sets()
            .into_iter()
            .map(|(_, node, _)| node)
            .collect();
        assert_eq!(nodes, ["gold", "health", "over", "icon"]);
        assert_eq!(world.ui_sets_players(), [Some(1), Some(1), None, Some(0)]);
        let bad = call::<()>(&mut host, &mut world, "gg.ui.of(-1)");
        assert_eq!(code(bad), Some("script.bad_argument"));
    }

    /// A script reads the tick's presses and changes by UI and node, with the player of each.
    #[test]
    fn a_script_reads_what_players_pressed_and_changed() {
        use crate::player_input::PlayerInput;

        let mut host = Host::new(None).expect("Luau starts");
        let mut world = World::default();
        let named = |node: &str| ("menu".to_owned(), node.to_owned());
        let (ui, node) = named("play");
        let pressed = PlayerInput::Pressed {
            player: 1,
            ui,
            node,
        };
        let (ui, node) = named("volume");
        let number = PlayerInput::Number {
            player: 0,
            ui,
            node,
            value: 0.5,
        };
        let (ui, node) = named("sound");
        let on = PlayerInput::On {
            player: 1,
            ui,
            node,
            value: false,
        };
        let (ui, node) = named("quality");
        let choice = PlayerInput::Choice {
            player: 0,
            ui,
            node,
            value: 2,
        };
        let (ui, node) = named("name");
        let text = PlayerInput::Text {
            player: 0,
            ui,
            node,
            value: "ADA".to_owned(),
        };
        world.take_player_input(&mut vec![pressed, number, on, choice, text]);
        let script = "local function both(a, b) return {a, b} end\n\
                     return gg.ui.pressed(\"menu\", \"play\"), gg.ui.pressed(\"menu\", \"quit\"),\n\
                     both(gg.ui.changed(\"menu\", \"volume\")), both(gg.ui.changed(\"menu\", \"sound\")),\n\
                     both(gg.ui.changed(\"menu\", \"quality\")), both(gg.ui.changed(\"menu\", \"name\")),\n\
                     gg.ui.changed(\"menu\", \"play\")";
        type Got = (Option<u8>, Option<u8>, Table, Table, Table, Table, Lua_);
        let got: Got = call(&mut host, &mut world, script).expect("an answer");
        assert_eq!((got.0, got.1), (Some(1), None));
        let pair = |table: &Table| {
            let value: Lua_ = table.raw_get(1).expect("a value");
            let player: u8 = table.raw_get(2).expect("a player");
            (value, player)
        };
        assert_eq!(pair(&got.2), (Lua_::Number(0.5), 0));
        assert_eq!(pair(&got.3), (Lua_::Boolean(false), 1));
        assert_eq!(pair(&got.4), (Lua_::Number(2.0), 0));
        let (name, player) = pair(&got.5);
        assert_eq!(
            (name.to_string().expect("a string"), player),
            ("ADA".to_owned(), 0)
        );
        assert!(got.6.is_nil(), "pressed, not changed");
        world.clear_player_input();
        let after: Option<u8> = call(
            &mut host,
            &mut world,
            "return gg.ui.pressed(\"menu\", \"play\")",
        )
        .expect("an answer");
        assert_eq!(after, None, "the tick is over");
    }

    /// Arguments of other kinds are refused. A mod's set and read are refused too, at any grant.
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
            "gg.ui.set_offset(\"hud\", \"card\", 4)",
            "gg.ui.set_fill(\"hud\", \"health\", \"full\")",
            "gg.ui.set_fill(\"hud\", \"health\", 1, true)",
            "gg.ui.set_reveal(\"hud\", \"line\", \"all\")",
            "gg.ui.set_reveal(\"hud\", \"line\", 0/0)",
            "gg.ui.set_focus(\"hud\", 2)",
            "gg.ui.set_color(\"hud\", \"flash\", 1)",
            "gg.ui.set_image(\"hud\", \"icon\", 3)",
            "gg.ui.pressed(\"menu\", 1)",
            "gg.ui.changed(nil, \"volume\")",
        ] {
            let ran = call::<()>(&mut host, &mut world, text);
            assert_eq!(code(ran), Some("script.bad_argument"), "{text}");
        }
        assert!(world.ui_sets().is_empty());
        let grant = Grant::parse(["write"]).expect("capabilities");
        let held = Held::new("skin".to_owned(), grant);
        let mut modded = Host::new(Some((held, 1 << 24))).expect("Luau starts");
        for text in [
            "gg.ui.set_text(\"hud\", \"gold\", \"GOLD\")",
            "gg.ui.pressed(\"menu\", \"play\")",
        ] {
            let ran = call::<()>(&mut modded, &mut world, text);
            assert_eq!(code(ran), Some("mod.ungranted"), "{text}");
        }
    }
}
